//! `egui` / `eframe` floating micro-pill overlay for Wispr Flow.

use crate::audio::{self, AudioMeter, ChimeKind};
use crate::auth::{self, AuthCredentials, SessionPaths};
use crate::config::{self, AppConfig};
use crate::dictation::{self, AppContextInfo, DictationConfig, LiveUpdate};
use crate::history;
use crate::meetings::{self, ActiveMeetingController};
use crate::platform::{self, Hwnd, PlatformEvent};
use crate::summarizer;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::{Duration, Instant};
use tokio::sync::mpsc as tokio_mpsc;

const OVERLAY_W: f32 = 112.0;
const OVERLAY_H: f32 = 44.0;
const PREVIEW_W: f32 = 340.0;
const PREVIEW_H: f32 = 100.0;
const TOAST_W: f32 = 240.0;
const TOAST_H: f32 = 84.0;
const DRAWER_W: f32 = 340.0;
const DRAWER_H: f32 = 186.0;
const AUTH_W: f32 = 310.0;
const AUTH_H: f32 = 138.0;
const BOTTOM_MARGIN: f32 = 6.0;
const DRAG_THRESHOLD_PX: f32 = 6.0;
const MAX_DRAWER_LINES: usize = 5;

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[inline]
fn damp(a: f32, b: f32, speed: f32, dt: f32) -> f32 {
    lerp(a, b, 1.0 - (-speed * dt).exp())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OverlayState {
    anchor_x: Option<f32>,
    anchor_y: Option<f32>,
    auto_paste: Option<bool>,
}

fn state_file_path() -> PathBuf {
    auth::app_data_dir().join("state.json")
}

fn load_overlay_state(path: &Path) -> OverlayState {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_overlay_state(path: &Path, state: &OverlayState) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = fs::write(path, json);
    }
}

fn default_anchor() -> (f32, f32) {
    let work = platform::primary_work_area_logical();
    (
        work.left + work.width * 0.5,
        work.top + work.height - BOTTOM_MARGIN,
    )
}

fn clamp_window_pos_for_anchor(anchor: (f32, f32), win_w: f32, win_h: f32) -> Pos2 {
    let vs = platform::virtual_screen_logical();
    let max_x = (vs.left + vs.width - win_w).max(vs.left);
    let max_y = (vs.top + vs.height - win_h).max(vs.top);
    Pos2::new(
        (anchor.0 - win_w * 0.5).clamp(vs.left, max_x),
        (anchor.1 - win_h).clamp(vs.top, max_y),
    )
}

fn clamp_window_top_left(x: f32, y: f32, win_w: f32, win_h: f32) -> (f32, f32) {
    let vs = platform::virtual_screen_logical();
    let max_x = (vs.left + vs.width - win_w).max(vs.left);
    let max_y = (vs.top + vs.height - win_h).max(vs.top);
    (x.clamp(vs.left, max_x), y.clamp(vs.top, max_y))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PillPhase {
    Inactive,
    Listening,
    Rewriting,
    Processing,
    Meeting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowVisualMode {
    Auth,
    CompactPill,
    LivePreview,
    ToastPill,
    MeetingDrawer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastTone {
    Success,
    Cancelled,
    Error,
}

#[derive(Debug, Clone)]
struct OverlayToast {
    message: String,
    tone: ToastTone,
    created_at: Instant,
    expires_at: Instant,
}

enum WorkerMsg {
    AuthSucceeded(AuthCredentials),
    AuthRefreshed(AuthCredentials),
    AuthFailed(String),
    LivePartial(String),
    DictationDone { text: String, app: Option<String> },
    DictationCancelled,
    DictationError(String),
    MeetingStarted(Arc<ActiveMeetingController>),
    MeetingSegment(String, String),
    MeetingDone(PathBuf),
    MeetingError(String),
}

pub fn run_overlay(
    rt: Arc<tokio::runtime::Runtime>,
    session_paths: SessionPaths,
    initial_creds: Option<AuthCredentials>,
    langs: Vec<String>,
    raw_only: bool,
    use_http: bool,
) -> Result<(), String> {
    let authenticated = initial_creds.is_some();
    let (win_w, win_h) = if authenticated {
        (OVERLAY_W, OVERLAY_H)
    } else {
        (AUTH_W, AUTH_H)
    };

    let state_path = state_file_path();
    let state = load_overlay_state(&state_path);
    let anchor = match (state.anchor_x, state.anchor_y) {
        (Some(x), Some(y)) => (x, y),
        _ => default_anchor(),
    };
    let start_pos = clamp_window_pos_for_anchor(anchor, win_w, win_h);

    let icon = Arc::new(egui::IconData {
        rgba: include_bytes!("../assets/icon_64.rgba").to_vec(),
        width: 64,
        height: 64,
    });

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FlowRust")
            .with_app_id("flowrust_overlay")
            .with_icon(icon)
            .with_inner_size([win_w, win_h])
            .with_position(start_pos)
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_has_shadow(false)
            .with_taskbar(false)
            .with_active(!authenticated)
            .with_window_level(egui::WindowLevel::AlwaysOnTop),
        renderer: eframe::Renderer::Glow,
        multisampling: 4,
        ..Default::default()
    };

    eframe::run_native(
        "Wispr Flow",
        options,
        Box::new(move |cc| {
            let hwnd = extract_hwnd(cc);
            platform::configure_overlay_hwnd(hwnd, authenticated);

            let (platform_tx, platform_rx) = std_mpsc::channel::<PlatformEvent>();
            platform::start_tray_and_hotkey_thread(platform_tx, cc.egui_ctx.clone());

            let (worker_tx, worker_rx) = std_mpsc::channel::<WorkerMsg>();

            Ok(Box::new(WisprOverlayApp::new(
                cc.egui_ctx.clone(),
                hwnd,
                rt,
                session_paths,
                state_path,
                state,
                initial_creds,
                langs,
                raw_only,
                use_http,
                platform_rx,
                worker_tx,
                worker_rx,
            )))
        }),
    )
    .map_err(|e| format!("GUI error: {e}"))
}

fn extract_hwnd(cc: &eframe::CreationContext<'_>) -> Hwnd {
    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            return win32.hwnd.get() as Hwnd;
        }
    }
    0
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from_rgba_unmultiplied(
        lerp(a.r() as f32, b.r() as f32, t).round() as u8,
        lerp(a.g() as f32, b.g() as f32, t).round() as u8,
        lerp(a.b() as f32, b.b() as f32, t).round() as u8,
        lerp(a.a() as f32, b.a() as f32, t).round() as u8,
    )
}

fn is_call_window(ctx: &AppContextInfo) -> bool {
    let hay = format!("{} {}", ctx.app_name, ctx.window_title).to_ascii_lowercase();
    hay.contains("zoom meeting")
        || hay.contains("microsoft teams")
        || hay.contains("google meet")
        || hay.contains("meet - ")
        || hay.contains("slack huddle")
        || hay.contains("webex")
        || (hay.contains("discord") && hay.contains("voice"))
}

struct WisprOverlayApp {
    ctx: egui::Context,
    hwnd: Hwnd,
    rt: Arc<tokio::runtime::Runtime>,
    session_paths: SessionPaths,
    state_path: PathBuf,
    state: OverlayState,
    app_cfg: AppConfig,
    creds: Option<AuthCredentials>,
    langs: Vec<String>,
    raw_only: bool,
    use_http: bool,

    platform_rx: std_mpsc::Receiver<PlatformEvent>,
    worker_tx: std_mpsc::Sender<WorkerMsg>,
    worker_rx: std_mpsc::Receiver<WorkerMsg>,

    phase: PillPhase,
    hovered: bool,
    auto_paste: bool,
    last_transcript: Option<String>,
    stop_flag: Option<Arc<AtomicBool>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    meeting_ctrl: Option<Arc<ActiveMeetingController>>,
    meter: Arc<AudioMeter>,

    // Bounded live preview, toast & meeting drawer state
    live_partial: String,
    live_revealed_words: usize,
    live_word_births: Vec<Instant>,
    last_word_reveal: Instant,
    last_word_fade_start: Instant,
    preview_w_anim: f32,
    preview_h_anim: f32,
    preview_open_anim: f32,
    recording_started_at: Option<Instant>,
    toast_state: Option<OverlayToast>,
    toast_open_anim: f32,
    warm_channel: Arc<tokio::sync::Mutex<Option<(tonic::transport::Channel, Instant)>>>,
    show_meeting_drawer: bool,
    drawer_lines: VecDeque<(String, String)>,
    call_detected: bool,
    last_call_check: Instant,
    #[cfg(not(windows))]
    show_unix_menu: bool,

    // Auth prompt state when unauthenticated
    auth_in_progress: bool,
    auth_error: Option<String>,

    // Brief status feedback on the pill
    flash_error_until: Option<Instant>,
    flash_success_until: Option<Instant>,

    // Smooth visual animation parameters
    hover_anim: f32,
    active_anim: f32,
    rms_glow: f32,
    smooth_bars: [f32; 15],
    last_frame: Instant,
    last_rgn: Option<[(i32, i32, i32, i32, i32); 2]>,

    // Smart click-or-hold / drag handling on the pill & auth card
    press_started_recording: bool,
    press_started_at: Option<Instant>,
    press_cursor_start: Option<(f32, f32)>,
    press_window_start: Option<(f32, f32)>,
    dragging_window: bool,
    last_visual_mode: WindowVisualMode,
}

impl WisprOverlayApp {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ctx: egui::Context,
        hwnd: Hwnd,
        rt: Arc<tokio::runtime::Runtime>,
        session_paths: SessionPaths,
        state_path: PathBuf,
        state: OverlayState,
        creds: Option<AuthCredentials>,
        cli_langs: Vec<String>,
        raw_only: bool,
        use_http: bool,
        platform_rx: std_mpsc::Receiver<PlatformEvent>,
        worker_tx: std_mpsc::Sender<WorkerMsg>,
        worker_rx: std_mpsc::Receiver<WorkerMsg>,
    ) -> Self {
        let mut app_cfg = AppConfig::load();
        if app_cfg.autostart != Some(false) {
            if let Err(e) = platform::set_autostart(true) {
                eprintln!("Autostart warning: {e}");
            } else if app_cfg.autostart.is_none() {
                app_cfg.autostart = Some(true);
                let _ = app_cfg.save();
            }
        }
        let langs = if cli_langs == ["en"] && !app_cfg.langs.is_empty() {
            app_cfg.langs.clone()
        } else {
            cli_langs
        };
        let initial_mode = if creds.is_none() {
            WindowVisualMode::Auth
        } else {
            WindowVisualMode::CompactPill
        };
        let auto_paste = state.auto_paste.unwrap_or(true);
        let set_transparent = |s: &mut egui::Style| {
            s.visuals.window_fill = Color32::TRANSPARENT;
            s.visuals.panel_fill = Color32::TRANSPARENT;
            s.visuals.window_shadow = egui::epaint::Shadow::NONE;
            s.visuals.popup_shadow = egui::epaint::Shadow::NONE;
        };
        ctx.style_mut_of(egui::Theme::Dark, set_transparent);
        ctx.style_mut_of(egui::Theme::Light, set_transparent);
        ctx.tessellation_options_mut(|opts| {
            opts.feathering = true;
            opts.bezier_tolerance = 0.04;
            opts.round_rects_to_pixels = false;
        });
        let app = Self {
            ctx,
            hwnd,
            rt,
            session_paths,
            state_path,
            state,
            app_cfg,
            creds,
            langs,
            raw_only,
            use_http,
            platform_rx,
            worker_tx,
            worker_rx,
            phase: PillPhase::Inactive,
            hovered: false,
            auto_paste,
            last_transcript: config::load_last_dictation(),
            stop_flag: None,
            cancel_flag: None,
            meeting_ctrl: None,
            meter: Arc::new(AudioMeter::new()),
            live_partial: String::new(),
            live_revealed_words: 0,
            live_word_births: Vec::new(),
            last_word_reveal: Instant::now(),
            last_word_fade_start: Instant::now(),
            preview_w_anim: 124.0,
            preview_h_anim: 30.0,
            preview_open_anim: 0.0,
            recording_started_at: None,
            toast_state: None,
            toast_open_anim: 0.0,
            warm_channel: Arc::new(tokio::sync::Mutex::new(None)),
            show_meeting_drawer: false,
            drawer_lines: VecDeque::with_capacity(MAX_DRAWER_LINES),
            call_detected: false,
            last_call_check: Instant::now() - Duration::from_secs(10),
            #[cfg(not(windows))]
            show_unix_menu: false,
            auth_in_progress: false,
            auth_error: None,
            flash_error_until: None,
            flash_success_until: None,
            hover_anim: 0.0,
            active_anim: 0.0,
            rms_glow: 0.0,
            smooth_bars: [0.0; 15],
            last_frame: Instant::now(),
            last_rgn: None,
            press_started_recording: false,
            press_started_at: None,
            press_cursor_start: None,
            press_window_start: None,
            dragging_window: false,
            last_visual_mode: initial_mode,
        };
        if app.creds.is_some() && !app.use_http {
            let cache = app.warm_channel.clone();
            app.rt.spawn(async move {
                let _ = dictation::warm_or_connect_channel(&cache).await;
            });
        }
        app.sync_tray_state();
        app
    }

    fn current_anchor(&self) -> (f32, f32) {
        match (self.state.anchor_x, self.state.anchor_y) {
            (Some(x), Some(y)) => (x, y),
            _ => default_anchor(),
        }
    }

    fn desired_visual_mode(&self) -> WindowVisualMode {
        if self.creds.is_none() {
            WindowVisualMode::Auth
        } else if self.phase == PillPhase::Meeting && self.show_meeting_drawer {
            WindowVisualMode::MeetingDrawer
        } else if self.app_cfg.show_live_preview
            && (matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting)
                || (self.phase == PillPhase::Processing && !self.live_partial.is_empty())
                || (self.phase == PillPhase::Meeting && !self.live_partial.is_empty()))
        {
            WindowVisualMode::LivePreview
        } else if self.phase == PillPhase::Inactive
            && self
                .toast_state
                .as_ref()
                .is_some_and(|t| Instant::now() < t.expires_at)
        {
            WindowVisualMode::ToastPill
        } else {
            WindowVisualMode::CompactPill
        }
    }

    fn dims_for_mode(mode: WindowVisualMode) -> (f32, f32) {
        match mode {
            WindowVisualMode::Auth => (AUTH_W, AUTH_H),
            WindowVisualMode::CompactPill => (OVERLAY_W, OVERLAY_H),
            WindowVisualMode::LivePreview => (PREVIEW_W, PREVIEW_H),
            WindowVisualMode::ToastPill => (TOAST_W, TOAST_H),
            WindowVisualMode::MeetingDrawer => (DRAWER_W, DRAWER_H),
        }
    }

    fn current_window_dims(&self) -> (f32, f32) {
        Self::dims_for_mode(self.last_visual_mode)
    }

    fn save_current_anchor_from_hwnd(&mut self, ppp: f32) {
        let (win_w, win_h) = self.current_window_dims();
        if let Some(wr) = platform::window_rect_logical(self.hwnd, ppp) {
            self.state.anchor_x = Some(wr.left + win_w * 0.5);
            self.state.anchor_y = Some(wr.top + win_h);
            save_overlay_state(&self.state_path, &self.state);
        }
    }

    fn reset_live_preview_state(&mut self) {
        self.live_partial.clear();
        self.live_revealed_words = 0;
        self.live_word_births.clear();
        self.preview_w_anim = 124.0;
        self.preview_h_anim = 30.0;
        self.preview_open_anim = 0.0;
        self.recording_started_at = None;
    }

    fn sync_window_mode(&mut self) {
        let mode = self.desired_visual_mode();
        if mode != self.last_visual_mode {
            self.last_visual_mode = mode;
            self.last_rgn = None;
            let (w, h) = Self::dims_for_mode(mode);
            platform::set_no_activate(mode != WindowVisualMode::Auth);
            let pos = clamp_window_pos_for_anchor(self.current_anchor(), w, h);
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(w, h)));
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        }
    }

    fn start_login(&mut self) {
        if self.auth_in_progress {
            return;
        }
        self.auth_in_progress = true;
        self.auth_error = None;
        let paths = self.session_paths.clone();
        let tx = self.worker_tx.clone();
        let ctx = self.ctx.clone();

        self.rt.spawn(async move {
            match auth::device_login(&paths.primary, false).await {
                Ok(creds) => {
                    auth::sync_mirrors(&paths);
                    let _ = tx.send(WorkerMsg::AuthSucceeded(creds));
                }
                Err(e) => {
                    let _ = tx.send(WorkerMsg::AuthFailed(e));
                }
            }
            ctx.request_repaint();
        });
    }

    fn start_dictation_inner(&mut self, rewrite_mode: bool) {
        if self.phase != PillPhase::Inactive {
            return;
        }
        let Some(creds) = self.creds.clone() else {
            return;
        };

        let app_ctx = platform::active_window_context();
        let selected_text = if rewrite_mode {
            match platform::copy_selection_text() {
                Some(s) => Some(s),
                None => {
                    self.flash_error_until = Some(Instant::now() + Duration::from_millis(1200));
                    return;
                }
            }
        } else {
            None
        };

        if self.app_cfg.sound_feedback {
            audio::play_feedback_chime(ChimeKind::Start);
        }

        self.phase = if rewrite_mode {
            PillPhase::Rewriting
        } else {
            PillPhase::Listening
        };
        self.reset_live_preview_state();
        self.recording_started_at = Some(Instant::now());
        self.toast_state = None;
        self.toast_open_anim = 0.0;
        self.flash_error_until = None;
        self.flash_success_until = None;
        self.meter.reset();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.stop_flag = Some(stop_flag.clone());
        self.cancel_flag = Some(cancel_flag.clone());

        let meter = self.meter.clone();
        let warm_cache = self.warm_channel.clone();
        let tx = self.worker_tx.clone();
        let ctx = self.ctx.clone();
        let session_paths = self.session_paths.clone();
        let app_cfg = self.app_cfg.clone();
        let app_name_for_hist = app_ctx.as_ref().map(|c| c.app_name.clone());
        let cfg = DictationConfig {
            langs: self.langs.clone(),
            raw_only: self.raw_only,
            use_http: self.use_http,
            wav_save_path: None,
            input_file: None,
            extra_words: Vec::new(),
            input_device: self.app_cfg.input_device.clone(),
            app_context: app_ctx,
        };

        let show_live = self.app_cfg.show_live_preview;
        let live_tx_opt = if show_live {
            let (live_tx, mut live_rx) = tokio_mpsc::unbounded_channel::<LiveUpdate>();
            let live_worker_tx = tx.clone();
            let live_ctx = ctx.clone();
            self.rt.spawn(async move {
                while let Some(ev) = live_rx.recv().await {
                    if let LiveUpdate::Partial(text) = ev {
                        let _ = live_worker_tx.send(WorkerMsg::LivePartial(text));
                        live_ctx.request_repaint();
                    }
                }
            });
            Some(live_tx)
        } else {
            None
        };

        self.rt.spawn(async move {
            let warm_for_task = warm_cache.clone();
            let channel_task = if !cfg.use_http {
                Some(tokio::spawn(async move {
                    dictation::warm_or_connect_channel(&warm_for_task).await
                }))
            } else {
                None
            };

            let active_creds = match auth::ensure_fresh_auth(&session_paths.primary, &creds).await
            {
                Ok(updated) => {
                    if updated.access_token != creds.access_token {
                        let _ = tx.send(WorkerMsg::AuthRefreshed(updated.clone()));
                    }
                    updated
                }
                Err(_) => match auth::load_or_refresh_from_paths(&session_paths).await {
                    Ok(reloaded) => {
                        let _ = tx.send(WorkerMsg::AuthRefreshed(reloaded.clone()));
                        reloaded
                    }
                    Err(_) => creds,
                },
            };

            match dictation::run_dictation_session(
                &active_creds,
                &cfg,
                stop_flag,
                Some(cancel_flag.clone()),
                Some(meter),
                live_tx_opt,
                channel_task,
            )
            .await
            {
                Ok(_) if cancel_flag.load(Ordering::Relaxed) => {
                    let _ = tx.send(WorkerMsg::DictationCancelled);
                }
                Ok((summary, _)) => {
                    if let Some(sel) = selected_text {
                        let instr = summary.text.trim();
                        if instr.is_empty() {
                            let _ = tx.send(WorkerMsg::DictationCancelled);
                        } else {
                            match summarizer::rewrite_text(&app_cfg, &sel, instr).await {
                                Ok(rewritten) => {
                                    let _ = tx.send(WorkerMsg::DictationDone {
                                        text: rewritten,
                                        app: app_name_for_hist,
                                    });
                                }
                                Err(err) => {
                                    let _ = tx.send(WorkerMsg::DictationError(err));
                                }
                            }
                        }
                    } else {
                        let _ = tx.send(WorkerMsg::DictationDone {
                            text: summary.text,
                            app: app_name_for_hist,
                        });
                    }
                }
                Err(_) if cancel_flag.load(Ordering::Relaxed) => {
                    let _ = tx.send(WorkerMsg::DictationCancelled);
                }
                Err(err) => {
                    if !cfg.use_http {
                        dictation::invalidate_warm_channel(&warm_cache).await;
                    }
                    let _ = tx.send(WorkerMsg::DictationError(err));
                }
            }
            ctx.request_repaint();
        });

        self.sync_tray_state();
    }

    fn start_dictation(&mut self) {
        self.start_dictation_inner(false);
    }

    fn start_rewrite(&mut self) {
        self.start_dictation_inner(true);
    }

    fn stop_dictation(&mut self) {
        if !matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting) {
            return;
        }
        if self.app_cfg.sound_feedback {
            audio::play_feedback_chime(ChimeKind::Stop);
        }
        if let Some(ref flag) = self.stop_flag {
            flag.store(true, Ordering::Relaxed);
        }
        self.phase = PillPhase::Processing;
        self.sync_tray_state();
    }

    fn cancel_dictation(&mut self) {
        if let Some(ref flag) = self.cancel_flag {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(ref flag) = self.stop_flag {
            flag.store(true, Ordering::Relaxed);
        }
        let was_active = matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting | PillPhase::Processing);
        self.phase = PillPhase::Inactive;
        self.reset_live_preview_state();
        self.stop_flag = None;
        self.cancel_flag = None;
        if was_active {
            let now = Instant::now();
            self.toast_state = Some(OverlayToast {
                message: "Cancelled".to_string(),
                tone: ToastTone::Cancelled,
                created_at: now,
                expires_at: now + Duration::from_millis(750),
            });
            self.toast_open_anim = 0.0;
        }
        self.sync_tray_state();
    }

    fn toggle_dictation(&mut self) {
        match self.phase {
            PillPhase::Inactive => self.start_dictation(),
            PillPhase::Listening | PillPhase::Rewriting => self.stop_dictation(),
            PillPhase::Processing | PillPhase::Meeting => {}
        }
    }

    fn start_meeting(&mut self, title_override: Option<String>) {
        if self.phase != PillPhase::Inactive {
            return;
        }
        let Some(creds) = self.creds.clone() else {
            return;
        };

        if self.app_cfg.sound_feedback {
            audio::play_feedback_chime(ChimeKind::Start);
        }

        self.phase = PillPhase::Meeting;
        self.reset_live_preview_state();
        self.call_detected = false;
        self.drawer_lines.clear();
        self.flash_error_until = None;
        self.flash_success_until = None;
        self.meter.reset();

        let stop_flag = Arc::new(AtomicBool::new(false));
        self.stop_flag = Some(stop_flag.clone());

        let meter = self.meter.clone();
        let tx = self.worker_tx.clone();
        let ctx = self.ctx.clone();
        let session_paths = self.session_paths.clone();
        let langs = self.langs.clone();
        let raw_only = self.raw_only;
        let use_http = self.use_http;
        let app_cfg = self.app_cfg.clone();

        self.rt.spawn(async move {
            let active_creds = match auth::ensure_fresh_auth(&session_paths.primary, &creds).await
            {
                Ok(updated) => {
                    if updated.access_token != creds.access_token {
                        let _ = tx.send(WorkerMsg::AuthRefreshed(updated.clone()));
                    }
                    updated
                }
                Err(_) => creds,
            };

            let (meta, out_md) = match meetings::prepare_meeting(&app_cfg, title_override).await {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(WorkerMsg::MeetingError(e));
                    ctx.request_repaint();
                    return;
                }
            };

            let ctrl = Arc::new(ActiveMeetingController {
                id: meta.id.clone(),
                title: meta.title.clone(),
                md_path: out_md,
                started_at: Instant::now(),
                stop_flag,
                segments_written: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                loopback_active: Arc::new(AtomicBool::new(false)),
            });
            platform::update_live_meeting_status(Some(ctrl.status()));
            let _ = tx.send(WorkerMsg::MeetingStarted(ctrl.clone()));
            ctx.request_repaint();

            let (seg_tx, mut seg_rx) = tokio_mpsc::unbounded_channel::<(String, String)>();
            let seg_worker_tx = tx.clone();
            let seg_ctx = ctx.clone();
            tokio::spawn(async move {
                while let Some((spk, text)) = seg_rx.recv().await {
                    let _ = seg_worker_tx.send(WorkerMsg::MeetingSegment(spk, text));
                    seg_ctx.request_repaint();
                }
            });

            match meetings::run_meeting_session(
                session_paths,
                active_creds,
                app_cfg,
                meta,
                langs,
                raw_only,
                use_http,
                Some(meter),
                ctrl,
                Some(seg_tx),
            )
            .await
            {
                Ok(path) => {
                    let _ = tx.send(WorkerMsg::MeetingDone(path));
                }
                Err(err) => {
                    let _ = tx.send(WorkerMsg::MeetingError(err));
                }
            }
            platform::update_live_meeting_status(None);
            ctx.request_repaint();
        });

        self.sync_tray_state();
    }

    fn stop_meeting(&mut self) {
        if self.phase != PillPhase::Meeting {
            return;
        }
        if self.app_cfg.sound_feedback {
            audio::play_feedback_chime(ChimeKind::Stop);
        }
        if let Some(ref ctrl) = self.meeting_ctrl {
            ctrl.stop_flag.store(true, Ordering::Relaxed);
        } else if let Some(ref flag) = self.stop_flag {
            flag.store(true, Ordering::Relaxed);
        }
        self.phase = PillPhase::Processing;
        self.sync_tray_state();
    }

    fn toggle_meeting(&mut self) {
        match self.phase {
            PillPhase::Inactive => self.start_meeting(None),
            PillPhase::Meeting => self.stop_meeting(),
            PillPhase::Listening | PillPhase::Rewriting | PillPhase::Processing => {}
        }
    }

    fn bookmark_meeting(&mut self) {
        if self.phase != PillPhase::Meeting {
            return;
        }
        let Some(ref ctrl) = self.meeting_ctrl else {
            return;
        };
        if self.app_cfg.sound_feedback {
            audio::play_feedback_chime(ChimeKind::Bookmark);
        }
        let dir = self.app_cfg.effective_meetings_dir();
        let id = ctrl.id.clone();
        let offset_ms = ctrl.started_at.elapsed().as_millis() as u64;
        self.rt.spawn(async move {
            let _ = meetings::append_bookmark(&dir, &id, offset_ms, None);
        });
        if self.drawer_lines.len() == MAX_DRAWER_LINES {
            self.drawer_lines.pop_front();
        }
        self.drawer_lines
            .push_back(("★".to_string(), "Moment bookmarked".to_string()));
        self.flash_success_until = Some(Instant::now() + Duration::from_millis(500));
    }

    fn sync_tray_state(&self) {
        let status_code = match self.phase {
            PillPhase::Inactive => 0,
            PillPhase::Listening => 1,
            PillPhase::Processing => 2,
            PillPhase::Meeting => 3,
            PillPhase::Rewriting => 4,
        };
        let active_lang = self.langs.first().map(|s| s.as_str()).unwrap_or("en");
        platform::update_tray_state(
            matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting),
            self.phase == PillPhase::Meeting,
            self.show_meeting_drawer,
            status_code,
            self.auto_paste,
            self.app_cfg.type_to_paste,
            self.app_cfg.show_live_preview,
            self.app_cfg.sound_feedback,
            self.call_detected,
            self.last_transcript.is_some(),
            active_lang,
        );
    }

    fn maybe_detect_active_call(&mut self) {
        if self.phase != PillPhase::Inactive || !self.app_cfg.call_detection || self.creds.is_none()
        {
            if self.call_detected && self.phase != PillPhase::Inactive {
                self.call_detected = false;
            }
            return;
        }
        if self.last_call_check.elapsed() < Duration::from_secs(6) {
            return;
        }
        self.last_call_check = Instant::now();
        let detected = platform::active_window_context().is_some_and(|c| is_call_window(&c));
        if detected != self.call_detected {
            self.call_detected = detected;
            self.sync_tray_state();
        }
    }

    fn process_events(&mut self) {
        while let Ok(ev) = self.platform_rx.try_recv() {
            match ev {
                PlatformEvent::StartPushToTalk => {
                    if self.phase == PillPhase::Inactive {
                        self.start_dictation();
                    }
                }
                PlatformEvent::StopPushToTalk => {
                    if self.phase == PillPhase::Listening {
                        self.stop_dictation();
                    }
                }
                PlatformEvent::StartRewritePushToTalk => {
                    if self.phase == PillPhase::Inactive {
                        self.start_rewrite();
                    }
                }
                PlatformEvent::StopRewritePushToTalk => {
                    if self.phase == PillPhase::Rewriting {
                        self.stop_dictation();
                    }
                }
                PlatformEvent::ToggleDictation => self.toggle_dictation(),
                PlatformEvent::ToggleMeeting => self.toggle_meeting(),
                PlatformEvent::StartMeeting(title) => self.start_meeting(title),
                PlatformEvent::StopMeeting => self.stop_meeting(),
                PlatformEvent::BookmarkMeeting => self.bookmark_meeting(),
                PlatformEvent::ToggleAutoPaste => {
                    self.auto_paste = !self.auto_paste;
                    self.state.auto_paste = Some(self.auto_paste);
                    save_overlay_state(&self.state_path, &self.state);
                    self.sync_tray_state();
                }
                PlatformEvent::ToggleTypeToPaste => {
                    self.app_cfg.type_to_paste = !self.app_cfg.type_to_paste;
                    let _ = self.app_cfg.save();
                    self.sync_tray_state();
                }
                PlatformEvent::ToggleLivePreview => {
                    self.app_cfg.show_live_preview = !self.app_cfg.show_live_preview;
                    let _ = self.app_cfg.save();
                    self.sync_tray_state();
                }
                PlatformEvent::ToggleMeetingDrawer => {
                    self.show_meeting_drawer = !self.show_meeting_drawer;
                    self.sync_tray_state();
                }
                PlatformEvent::ToggleSoundFeedback => {
                    self.app_cfg.sound_feedback = !self.app_cfg.sound_feedback;
                    let _ = self.app_cfg.save();
                    self.sync_tray_state();
                }
                PlatformEvent::ToggleAutostart => {
                    let next = !platform::is_autostart_enabled();
                    match platform::set_autostart(next) {
                        Ok(()) => {
                            self.app_cfg.autostart = Some(next);
                            let _ = self.app_cfg.save();
                        }
                        Err(e) => {
                            eprintln!("Autostart warning: {e}");
                        }
                    }
                    self.sync_tray_state();
                }
                PlatformEvent::SetLanguage(lang) => {
                    self.langs = if lang == "auto" {
                        Vec::new()
                    } else {
                        vec![lang.clone()]
                    };
                    self.app_cfg.langs = self.langs.clone();
                    let _ = self.app_cfg.save();
                    self.sync_tray_state();
                }
                PlatformEvent::CopyLastTranscript => {
                    if let Some(ref text) = self.last_transcript {
                        let _ = platform::copy_and_paste_text(text, false, false);
                    }
                }
                PlatformEvent::CopyHistoryItem(text) => {
                    self.last_transcript = Some(text.clone());
                    let _ = platform::copy_and_paste_text(
                        &text,
                        self.auto_paste,
                        self.app_cfg.type_to_paste,
                    );
                    self.sync_tray_state();
                }
                PlatformEvent::ReloadConfig => {
                    self.app_cfg = AppConfig::load();
                    if !self.app_cfg.langs.is_empty() {
                        self.langs = self.app_cfg.langs.clone();
                    }
                    platform::reload_hotkeys();
                    self.sync_tray_state();
                }
                PlatformEvent::ResetPosition => {
                    self.state.anchor_x = None;
                    self.state.anchor_y = None;
                    save_overlay_state(&self.state_path, &self.state);
                    let (w, h) = self.current_window_dims();
                    let pos = clamp_window_pos_for_anchor(default_anchor(), w, h);
                    self.ctx
                        .send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
                }
                PlatformEvent::Reauthenticate => {
                    self.cancel_dictation();
                    self.meeting_ctrl = None;
                    platform::update_live_meeting_status(None);
                    self.creds = None;
                    self.auth_in_progress = false;
                    self.auth_error = None;
                    self.sync_window_mode();
                    self.sync_tray_state();
                }
                PlatformEvent::Quit => {
                    if let Some(ref flag) = self.stop_flag {
                        flag.store(true, Ordering::Relaxed);
                    }
                    platform::shutdown_tray();
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        while let Ok(msg) = self.worker_rx.try_recv() {
            match msg {
                WorkerMsg::AuthSucceeded(creds) => {
                    self.auth_in_progress = false;
                    self.auth_error = None;
                    self.creds = Some(creds);
                    if !self.use_http {
                        let cache = self.warm_channel.clone();
                        self.rt.spawn(async move {
                            let _ = dictation::warm_or_connect_channel(&cache).await;
                        });
                    }
                    self.sync_window_mode();
                    self.sync_tray_state();
                }
                WorkerMsg::AuthRefreshed(creds) => {
                    self.creds = Some(creds);
                }
                WorkerMsg::AuthFailed(err) => {
                    self.auth_in_progress = false;
                    self.auth_error = Some(err);
                }
                WorkerMsg::LivePartial(text) => {
                    if matches!(
                        self.phase,
                        PillPhase::Listening | PillPhase::Rewriting | PillPhase::Processing
                    ) {
                        let word_count = text.split_whitespace().count();
                        if word_count < self.live_revealed_words {
                            self.live_revealed_words = word_count;
                            self.live_word_births.truncate(word_count);
                        }
                        self.live_partial = text;
                    }
                }
                WorkerMsg::DictationDone { text, app } => {
                    self.phase = PillPhase::Inactive;
                    self.reset_live_preview_state();
                    self.stop_flag = None;
                    self.cancel_flag = None;
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        self.last_transcript = Some(trimmed.to_string());
                        config::save_last_dictation(trimmed);
                        history::append_dictation(trimmed, app.as_deref());
                        if let Err(err) = platform::copy_and_paste_text(
                            trimmed,
                            self.auto_paste,
                            self.app_cfg.type_to_paste,
                        ) {
                            eprintln!("Clipboard/paste warning: {err}");
                        }
                        let now = Instant::now();
                        self.flash_success_until = Some(now + Duration::from_millis(850));
                        let wc = trimmed.split_whitespace().count();
                        let verb = if !self.auto_paste {
                            "Copied"
                        } else if self.app_cfg.type_to_paste {
                            "Typed"
                        } else {
                            "Pasted"
                        };
                        let unit = if wc == 1 { "word" } else { "words" };
                        self.toast_state = Some(OverlayToast {
                            message: format!("{verb} {wc} {unit}"),
                            tone: ToastTone::Success,
                            created_at: now,
                            expires_at: now + Duration::from_millis(1350),
                        });
                        self.toast_open_anim = 0.0;
                    }
                    self.sync_tray_state();
                }
                WorkerMsg::DictationCancelled => {
                    self.phase = PillPhase::Inactive;
                    self.reset_live_preview_state();
                    self.stop_flag = None;
                    self.cancel_flag = None;
                    let now = Instant::now();
                    self.toast_state = Some(OverlayToast {
                        message: "Cancelled".to_string(),
                        tone: ToastTone::Cancelled,
                        created_at: now,
                        expires_at: now + Duration::from_millis(750),
                    });
                    self.toast_open_anim = 0.0;
                    self.sync_tray_state();
                }
                WorkerMsg::DictationError(err) => {
                    eprintln!("Dictation error: {err}");
                    self.phase = PillPhase::Inactive;
                    self.reset_live_preview_state();
                    self.stop_flag = None;
                    self.cancel_flag = None;
                    let cache = self.warm_channel.clone();
                    self.rt.spawn(async move {
                        *cache.lock().await = None;
                    });
                    let lower = err.to_ascii_lowercase();
                    if err.contains("401") || lower.contains("unauthenticated") {
                        self.creds = None;
                        self.auth_error = Some("Session expired. Please sign in again.".to_string());
                        self.sync_window_mode();
                    } else {
                        let now = Instant::now();
                        self.flash_error_until = Some(now + Duration::from_secs(2));
                        self.toast_state = Some(OverlayToast {
                            message: "Dictation error".to_string(),
                            tone: ToastTone::Error,
                            created_at: now,
                            expires_at: now + Duration::from_millis(1800),
                        });
                        self.toast_open_anim = 0.0;
                    }
                    self.sync_tray_state();
                }
                WorkerMsg::MeetingStarted(ctrl) => {
                    self.meeting_ctrl = Some(ctrl);
                    self.sync_tray_state();
                }
                WorkerMsg::MeetingSegment(speaker, text) => {
                    if self.app_cfg.show_live_preview && !self.show_meeting_drawer {
                        self.live_partial = format!("{speaker}: {text}");
                        self.live_revealed_words = 1;
                        let now = Instant::now();
                        self.live_word_births = vec![now];
                        self.last_word_reveal = now;
                        self.last_word_fade_start = now;
                    }
                    if self.drawer_lines.len() == MAX_DRAWER_LINES {
                        self.drawer_lines.pop_front();
                    }
                    self.drawer_lines.push_back((speaker, text));
                }
                WorkerMsg::MeetingDone(_path) => {
                    self.phase = PillPhase::Inactive;
                    self.reset_live_preview_state();
                    self.stop_flag = None;
                    self.meeting_ctrl = None;
                    self.drawer_lines.clear();
                    let now = Instant::now();
                    self.flash_success_until = Some(now + Duration::from_millis(850));
                    self.toast_state = Some(OverlayToast {
                        message: "Meeting notes saved".to_string(),
                        tone: ToastTone::Success,
                        created_at: now,
                        expires_at: now + Duration::from_millis(1500),
                    });
                    self.toast_open_anim = 0.0;
                    self.sync_tray_state();
                }
                WorkerMsg::MeetingError(err) => {
                    eprintln!("Meeting error: {err}");
                    self.phase = PillPhase::Inactive;
                    self.reset_live_preview_state();
                    self.stop_flag = None;
                    self.meeting_ctrl = None;
                    self.drawer_lines.clear();
                    let now = Instant::now();
                    self.flash_error_until = Some(now + Duration::from_secs(2));
                    self.toast_state = Some(OverlayToast {
                        message: "Meeting error".to_string(),
                        tone: ToastTone::Error,
                        created_at: now,
                        expires_at: now + Duration::from_millis(1800),
                    });
                    self.toast_open_anim = 0.0;
                    self.sync_tray_state();
                }
            }
        }
        if self
            .toast_state
            .as_ref()
            .is_some_and(|t| Instant::now() >= t.expires_at)
        {
            self.toast_state = None;
            self.toast_open_anim = 0.0;
        }
    }

    fn draw_auth_card(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect().shrink(4.0);
        let ppp = ui.ctx().pixels_per_point();
        let auth_rgn = [
            (
                (rect.min.x * ppp).floor() as i32,
                (rect.min.y * ppp).floor() as i32,
                (rect.max.x * ppp).ceil() as i32,
                (rect.max.y * ppp).ceil() as i32,
                (16.0 * ppp).ceil() as i32,
            ),
            (0, 0, 0, 0, 0),
        ];
        if self.last_rgn != Some(auth_rgn) {
            let r = auth_rgn[0];
            platform::set_pill_hit_region(self.hwnd, r.0, r.1, r.2, r.3, r.4);
            self.last_rgn = Some(auth_rgn);
        }

        let painter = ui.painter();
        painter.rect_filled(
            rect,
            CornerRadius::same(16),
            Color32::from_rgba_unmultiplied(18, 18, 22, 248),
        );
        painter.rect_stroke(
            rect,
            CornerRadius::same(16),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(90, 90, 102, 210)),
            StrokeKind::Inside,
        );
        let bg_resp = ui.interact(rect, ui.scope_id().with("wispr_auth_drag"), Sense::drag());
        if bg_resp.drag_started_by(egui::PointerButton::Primary) {
            self.press_cursor_start = platform::cursor_pos_logical(ppp);
            self.press_window_start =
                platform::window_rect_logical(self.hwnd, ppp).map(|r| (r.left, r.top));
            self.dragging_window = true;
        }
        if self.dragging_window && bg_resp.dragged_by(egui::PointerButton::Primary) {
            if let (Some((sx, sy)), Some((cx, cy)), Some((wx, wy))) = (
                self.press_cursor_start,
                platform::cursor_pos_logical(ppp),
                self.press_window_start,
            ) {
                let (nx, ny) =
                    clamp_window_top_left(wx + (cx - sx), wy + (cy - sy), AUTH_W, AUTH_H);
                platform::set_window_pos_logical(self.hwnd, nx, ny, ppp);
            }
        }
        if self.dragging_window
            && ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary))
        {
            self.dragging_window = false;
            self.press_cursor_start = None;
            self.press_window_start = None;
            self.save_current_anchor_from_hwnd(ppp);
        }

        ui.scope_builder(egui::UiBuilder::new().max_rect(rect.shrink(14.0)), |ui| {
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new("FlowRust")
                        .size(15.0)
                        .strong()
                        .color(Color32::from_rgb(245, 245, 248)),
                );
                ui.add_space(4.0);

                if self.auth_in_progress {
                    ui.label(
                        egui::RichText::new("Complete sign-in in your browser...")
                            .size(12.0)
                            .color(Color32::from_rgb(178, 178, 188)),
                    );
                    ui.ctx().request_repaint_after(Duration::from_millis(120));
                } else if let Some(ref err) = self.auth_error {
                    ui.label(
                        egui::RichText::new(err)
                            .size(11.0)
                            .color(Color32::from_rgb(240, 110, 110)),
                    );
                } else {
                    ui.label(
                        egui::RichText::new("Requires an active Wispr Flow account")
                            .size(11.5)
                            .color(Color32::from_rgb(178, 178, 188)),
                    );
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let btn_text = if self.auth_in_progress {
                        "Waiting..."
                    } else {
                        "Sign in with Browser"
                    };
                    let sign_in_btn = egui::Button::new(
                        egui::RichText::new(btn_text)
                            .size(12.5)
                            .color(Color32::from_rgb(18, 18, 20)),
                    )
                    .fill(Color32::from_rgb(242, 242, 246))
                    .corner_radius(CornerRadius::same(12));

                    if ui.add_enabled(!self.auth_in_progress, sign_in_btn).clicked() {
                        self.start_login();
                    }

                    let quit_btn = egui::Button::new(
                        egui::RichText::new("Quit")
                            .size(12.0)
                            .color(Color32::from_rgb(200, 200, 208)),
                    )
                    .fill(Color32::from_rgb(42, 42, 48))
                    .corner_radius(CornerRadius::same(12));
                    if ui.add(quit_btn).clicked() {
                        platform::shutdown_tray();
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        });
    }

    fn draw_live_preview_bubble(&mut self, ui: &mut egui::Ui, pill_top: f32, dt: f32) -> Rect {
        let canvas = ui.max_rect();
        let now = Instant::now();
        let t = ui.input(|i| i.time) as f32;

        self.preview_open_anim = damp(self.preview_open_anim, 1.0, 20.0, dt);
        if (1.0 - self.preview_open_anim).abs() < 0.004 {
            self.preview_open_anim = 1.0;
        }
        let open_ease = ease_out_cubic(self.preview_open_anim);

        let all_words: Vec<&str> = self.live_partial.split_whitespace().collect();
        let total_words = all_words.len();

        if total_words == 0 {
            self.live_revealed_words = 0;
            self.live_word_births.clear();
        } else {
            if self.live_revealed_words > total_words {
                self.live_revealed_words = total_words;
                self.live_word_births.truncate(total_words);
            }
            if self.live_word_births.len() < self.live_revealed_words {
                self.live_word_births
                    .resize(self.live_revealed_words, now);
            }
            if self.live_revealed_words < total_words {
                let backlog = total_words - self.live_revealed_words;
                let interval_ms = if backlog > 8 {
                    14
                } else if backlog > 3 {
                    22
                } else {
                    32
                };
                if self.last_word_reveal.elapsed() >= Duration::from_millis(interval_ms) {
                    self.live_revealed_words += 1;
                    self.live_word_births.push(now);
                    self.last_word_reveal = now;
                    self.last_word_fade_start = now;
                }
            }
        }

        let is_placeholder = self.live_revealed_words == 0;
        let (visible_words, visible_start_idx): (Vec<&str>, usize) = if is_placeholder {
            (Vec::new(), 0)
        } else {
            // Keep trailing words fitting cleanly within ~82 chars for responsive scrolling
            let slice = &all_words[..self.live_revealed_words];
            let mut char_sum = 0usize;
            let mut start_idx = slice.len();
            while start_idx > 0 {
                let wlen = slice[start_idx - 1].chars().count() + 1;
                if char_sum + wlen > 82 && start_idx < slice.len() {
                    break;
                }
                char_sum += wlen;
                start_idx -= 1;
            }
            (slice[start_idx..].to_vec(), start_idx)
        };

        let prefix = if self.phase == PillPhase::Rewriting && !is_placeholder {
            "Edit: "
        } else {
            ""
        };
        let display_text = if is_placeholder {
            match self.phase {
                PillPhase::Rewriting => "Speak edit...".to_string(),
                _ => "Listening...".to_string(),
            }
        } else {
            format!("{prefix}{}", visible_words.join(" "))
        };

        let has_timer = self.recording_started_at.is_some()
            && matches!(
                self.phase,
                PillPhase::Listening | PillPhase::Rewriting | PillPhase::Processing
            );
        let has_cancel_btn = matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting);
        let side_chrome = if has_timer { 44.0 } else { 14.0 }
            + if has_cancel_btn { 22.0 } else { 8.0 };

        let char_len = display_text.chars().count() as f32;
        let max_w = (canvas.width() - 10.0).max(132.0);
        let target_w = (char_len * 6.5 + 30.0 + side_chrome).clamp(132.0, max_w);
        let target_h = if char_len > 40.0 { 42.0 } else { 30.0 };

        self.preview_w_anim = damp(self.preview_w_anim, target_w, 24.0, dt);
        self.preview_h_anim = damp(self.preview_h_anim, target_h, 24.0, dt);
        if (self.preview_w_anim - target_w).abs() < 0.35 {
            self.preview_w_anim = target_w;
        }
        if (self.preview_h_anim - target_h).abs() < 0.35 {
            self.preview_h_anim = target_h;
        }

        let pill_w = lerp(target_w * 0.88, self.preview_w_anim, open_ease);
        let pill_h = self.preview_h_anim;
        let slide_y = (1.0 - open_ease) * 6.0;
        let bottom = (pill_top - 6.0 + slide_y).max(canvas.min.y + pill_h + 4.0);
        let top = (bottom - pill_h).max(canvas.min.y + 4.0);
        let cx = canvas.center().x;
        let bubble = Rect::from_min_max(
            Pos2::new(cx - pill_w * 0.5, top),
            Pos2::new(cx + pill_w * 0.5, bottom),
        );

        let alpha_mul = open_ease.clamp(0.15, 1.0);
        let corner = CornerRadius::same(((bottom - top) * 0.5).round() as u8);
        let painter = ui.painter();
        painter.rect_filled(
            bubble,
            corner,
            Color32::from_rgba_unmultiplied(15, 16, 21, (244.0 * alpha_mul).round() as u8),
        );

        let border_col = match self.phase {
            PillPhase::Rewriting => Color32::from_rgba_unmultiplied(
                162,
                138,
                248,
                (225.0 * alpha_mul).round() as u8,
            ),
            PillPhase::Processing => {
                let pulse = (t * 6.5).sin() * 0.5 + 0.5;
                Color32::from_rgba_unmultiplied(
                    130,
                    205,
                    245,
                    ((165.0 + 70.0 * pulse) * alpha_mul).round() as u8,
                )
            }
            _ => {
                let glow_mix = (self.rms_glow * 0.9).clamp(0.0, 1.0);
                lerp_color(
                    Color32::from_rgba_unmultiplied(
                        130,
                        135,
                        154,
                        (210.0 * alpha_mul).round() as u8,
                    ),
                    Color32::from_rgba_unmultiplied(
                        110,
                        215,
                        250,
                        (240.0 * alpha_mul).round() as u8,
                    ),
                    glow_mix,
                )
            }
        };
        painter.rect_stroke(
            bubble,
            corner,
            Stroke::new(1.0, border_col),
            StrokeKind::Inside,
        );
        // Subtle 1px inner top rim specular highlight
        if bubble.width() > 36.0 {
            let inset_x = (bubble.height() * 0.42).min(bubble.width() * 0.25);
            painter.line_segment(
                [
                    Pos2::new(bubble.min.x + inset_x, bubble.min.y + 1.5),
                    Pos2::new(bubble.max.x - inset_x, bubble.min.y + 1.5),
                ],
                Stroke::new(
                    0.9,
                    Color32::from_rgba_unmultiplied(255, 255, 255, (32.0 * alpha_mul).round() as u8),
                ),
            );
        }

        // Left status indicator: pulsing live dot + elapsed timer
        let left_pad = if has_timer {
            let elapsed = self
                .recording_started_at
                .map(|s| s.elapsed().as_secs())
                .unwrap_or(0);
            let pulse = (t * 5.0).sin() * 0.5 + 0.5;
            let dot_col = match self.phase {
                PillPhase::Rewriting => Color32::from_rgba_unmultiplied(
                    178,
                    148,
                    255,
                    ((170.0 + 85.0 * pulse) * alpha_mul).round() as u8,
                ),
                PillPhase::Processing => Color32::from_rgba_unmultiplied(
                    118,
                    218,
                    248,
                    ((160.0 + 95.0 * pulse) * alpha_mul).round() as u8,
                ),
                _ => Color32::from_rgba_unmultiplied(
                    245,
                    92,
                    108,
                    ((170.0 + 85.0 * pulse) * alpha_mul).round() as u8,
                ),
            };
            let dot_pos = Pos2::new(bubble.min.x + 14.0, bubble.center().y);
            painter.circle_filled(dot_pos, 3.0 + 0.6 * pulse, dot_col);
            let secs_text = format!("{}:{:02}", elapsed / 60, elapsed % 60);
            painter.text(
                Pos2::new(bubble.min.x + 22.0, bubble.center().y),
                egui::Align2::LEFT_CENTER,
                secs_text,
                egui::FontId::monospace(10.0),
                Color32::from_rgba_unmultiplied(156, 162, 180, (220.0 * alpha_mul).round() as u8),
            );
            46.0
        } else {
            12.0
        };

        // Right micro-control: quick Cancel button during live dictation
        let mut cancel_clicked = false;
        let right_pad = if has_cancel_btn {
            let cancel_rect = Rect::from_center_size(
                Pos2::new(bubble.max.x - 14.0, bubble.center().y),
                Vec2::new(16.0, 16.0),
            );
            let c_resp = ui.interact(
                cancel_rect,
                ui.scope_id().with("wispr_live_cancel"),
                Sense::click(),
            );
            let hovered_x = c_resp.hovered();
            if hovered_x {
                ui.painter().circle_filled(
                    cancel_rect.center(),
                    7.5,
                    Color32::from_rgba_unmultiplied(235, 85, 95, 48),
                );
            }
            let x_col = if hovered_x {
                Color32::from_rgba_unmultiplied(255, 130, 135, (245.0 * alpha_mul).round() as u8)
            } else {
                Color32::from_rgba_unmultiplied(152, 156, 174, (200.0 * alpha_mul).round() as u8)
            };
            let d = 3.2;
            let cc = cancel_rect.center();
            ui.painter().line_segment(
                [Pos2::new(cc.x - d, cc.y - d), Pos2::new(cc.x + d, cc.y + d)],
                Stroke::new(1.3, x_col),
            );
            ui.painter().line_segment(
                [Pos2::new(cc.x + d, cc.y - d), Pos2::new(cc.x - d, cc.y + d)],
                Stroke::new(1.3, x_col),
            );
            if c_resp.clicked() {
                cancel_clicked = true;
            }
            24.0
        } else {
            12.0
        };

        let mut job = egui::text::LayoutJob::default();
        let font_id = egui::FontId::proportional(11.5);
        let painter_clip = bubble.shrink2(Vec2::new(0.0, 2.0));
        if is_placeholder {
            let base_label = if self.phase == PillPhase::Rewriting {
                "Speak edit"
            } else {
                "Listening"
            };
            job.append(
                base_label,
                0.0,
                egui::TextFormat {
                    font_id: font_id.clone(),
                    color: Color32::from_rgba_unmultiplied(
                        178,
                        184,
                        202,
                        (235.0 * alpha_mul).round() as u8,
                    ),
                    ..Default::default()
                },
            );
            for d in 0..3 {
                let wave = (t * 6.0 - d as f32 * 0.85).sin() * 0.5 + 0.5;
                let da = ((70.0 + 170.0 * wave) * alpha_mul).round() as u8;
                job.append(
                    ".",
                    0.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        color: Color32::from_rgba_unmultiplied(150, 215, 245, da),
                        ..Default::default()
                    },
                );
            }
        } else {
            if !prefix.is_empty() {
                job.append(
                    prefix,
                    0.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        color: Color32::from_rgba_unmultiplied(
                            182,
                            160,
                            252,
                            (245.0 * alpha_mul).round() as u8,
                        ),
                        ..Default::default()
                    },
                );
            }
            let total_vis = visible_words.len();
            for (idx, word) in visible_words.iter().enumerate() {
                let global_idx = visible_start_idx + idx;
                let birth_age = self
                    .live_word_births
                    .get(global_idx)
                    .map(|b| b.elapsed().as_secs_f32())
                    .unwrap_or(1.0);
                let fade_t = (birth_age / 0.095).clamp(0.22, 1.0);
                let shimmer_t = (1.0 - (birth_age / 0.17)).clamp(0.0, 1.0);

                // Gentle carousel dim on the oldest overflowing word
                let edge_dim = if visible_start_idx > 0 && idx == 0 {
                    0.52
                } else if visible_start_idx > 0 && idx == 1 {
                    0.78
                } else {
                    1.0
                };
                let eff_alpha = ((fade_t * edge_dim * alpha_mul) * 255.0).round() as u8;
                if idx > 0 {
                    job.append(
                        " ",
                        0.0,
                        egui::TextFormat {
                            font_id: font_id.clone(),
                            color: Color32::from_rgba_unmultiplied(235, 238, 248, eff_alpha),
                            ..Default::default()
                        },
                    );
                }
                let fresh_col = Color32::from_rgba_unmultiplied(152, 230, 255, eff_alpha);
                let settled_col = Color32::from_rgba_unmultiplied(240, 242, 250, eff_alpha);
                let word_col = lerp_color(settled_col, fresh_col, shimmer_t);
                job.append(
                    word,
                    0.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        color: word_col,
                        ..Default::default()
                    },
                );
            }
            if matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting) && total_vis > 0 {
                let blink = (t * 6.2).sin() * 0.5 + 0.5;
                let ca = ((60.0 + 185.0 * blink) * alpha_mul).round() as u8;
                job.append(
                    "|",
                    1.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        color: Color32::from_rgba_unmultiplied(128, 224, 255, ca),
                        ..Default::default()
                    },
                );
            } else if self.phase == PillPhase::Processing {
                let pulse = (t * 7.0).sin() * 0.5 + 0.5;
                let ca = ((120.0 + 120.0 * pulse) * alpha_mul).round() as u8;
                job.append(
                    " ...",
                    0.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        color: Color32::from_rgba_unmultiplied(140, 218, 250, ca),
                        ..Default::default()
                    },
                );
            }
        }
        job.halign = egui::Align::Center;

        let text_rect = Rect::from_min_max(
            Pos2::new(bubble.min.x + left_pad, painter_clip.min.y + 1.0),
            Pos2::new(
                (bubble.max.x - right_pad).max(bubble.min.x + left_pad + 20.0),
                painter_clip.max.y - 1.0,
            ),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(text_rect), |ui| {
            ui.centered_and_justified(|ui| {
                ui.add(egui::Label::new(job).wrap());
            });
        });

        if cancel_clicked {
            self.cancel_dictation();
        }
        bubble
    }

    fn draw_toast_bubble(&mut self, ui: &mut egui::Ui, pill_top: f32, dt: f32) -> Option<Rect> {
        let toast = self.toast_state.clone()?;
        let canvas = ui.max_rect();
        let now = Instant::now();
        if now >= toast.expires_at {
            self.toast_state = None;
            return None;
        }

        self.toast_open_anim = damp(self.toast_open_anim, 1.0, 22.0, dt);
        if (1.0 - self.toast_open_anim).abs() < 0.004 {
            self.toast_open_anim = 1.0;
        }
        let open_ease = ease_out_cubic(self.toast_open_anim);
        let remaining = toast.expires_at.saturating_duration_since(now).as_secs_f32();
        let exit_alpha = (remaining / 0.22).clamp(0.0, 1.0);
        let alpha_mul = (open_ease * exit_alpha).clamp(0.05, 1.0);

        let text_w = toast.message.chars().count() as f32 * 6.5 + 46.0;
        let pill_w = text_w.clamp(112.0, (canvas.width() - 12.0).max(120.0));
        let pill_h = 28.0;
        let slide_y = (1.0 - open_ease) * 6.0 + (1.0 - exit_alpha) * 4.0;
        let bottom = (pill_top - 6.0 + slide_y).max(canvas.min.y + pill_h + 4.0);
        let top = (bottom - pill_h).max(canvas.min.y + 4.0);
        let cx = canvas.center().x;
        let bubble = Rect::from_min_max(
            Pos2::new(cx - pill_w * 0.5, top),
            Pos2::new(cx + pill_w * 0.5, bottom),
        );

        let (accent_col, border_col) = match toast.tone {
            ToastTone::Success => (
                Color32::from_rgba_unmultiplied(110, 232, 168, (250.0 * alpha_mul).round() as u8),
                Color32::from_rgba_unmultiplied(105, 220, 158, (220.0 * alpha_mul).round() as u8),
            ),
            ToastTone::Cancelled => (
                Color32::from_rgba_unmultiplied(245, 195, 95, (245.0 * alpha_mul).round() as u8),
                Color32::from_rgba_unmultiplied(220, 175, 95, (200.0 * alpha_mul).round() as u8),
            ),
            ToastTone::Error => (
                Color32::from_rgba_unmultiplied(245, 102, 108, (245.0 * alpha_mul).round() as u8),
                Color32::from_rgba_unmultiplied(235, 92, 98, (220.0 * alpha_mul).round() as u8),
            ),
        };

        let corner = CornerRadius::same((pill_h * 0.5).round() as u8);
        let painter = ui.painter();
        painter.rect_filled(
            bubble,
            corner,
            Color32::from_rgba_unmultiplied(15, 18, 22, (242.0 * alpha_mul).round() as u8),
        );
        painter.rect_stroke(bubble, corner, Stroke::new(1.0, border_col), StrokeKind::Inside);

        // Animated checkmark or status dot on the left
        let ic = Pos2::new(bubble.min.x + 16.0, bubble.center().y);
        match toast.tone {
            ToastTone::Success => {
                let draw_p = (toast.created_at.elapsed().as_secs_f32() / 0.24).clamp(0.0, 1.0);
                let p0 = Pos2::new(ic.x - 4.0, ic.y + 0.2);
                let p1 = Pos2::new(ic.x - 1.2, ic.y + 3.0);
                let p2 = Pos2::new(ic.x + 4.4, ic.y - 3.0);
                if draw_p <= 0.45 {
                    let k = draw_p / 0.45;
                    let mid = Pos2::new(lerp(p0.x, p1.x, k), lerp(p0.y, p1.y, k));
                    painter.line_segment([p0, mid], Stroke::new(1.8, accent_col));
                } else {
                    painter.line_segment([p0, p1], Stroke::new(1.8, accent_col));
                    let k = (draw_p - 0.45) / 0.55;
                    let end = Pos2::new(lerp(p1.x, p2.x, k), lerp(p1.y, p2.y, k));
                    painter.line_segment([p1, end], Stroke::new(1.8, accent_col));
                }
            }
            ToastTone::Cancelled | ToastTone::Error => {
                painter.circle_filled(ic, 3.2, accent_col);
            }
        }

        painter.text(
            Pos2::new(bubble.min.x + 28.0, bubble.center().y),
            egui::Align2::LEFT_CENTER,
            &toast.message,
            egui::FontId::proportional(11.5),
            Color32::from_rgba_unmultiplied(238, 242, 248, (245.0 * alpha_mul).round() as u8),
        );

        let resp = ui.interact(
            bubble,
            ui.scope_id().with("wispr_toast_click"),
            Sense::click(),
        );
        if resp.clicked() && toast.tone == ToastTone::Success {
            if let Some(ref txt) = self.last_transcript {
                let _ = platform::copy_and_paste_text(txt, false, false);
                self.flash_success_until = Some(Instant::now() + Duration::from_millis(550));
            }
        }

        Some(bubble)
    }

    fn draw_meeting_drawer(&mut self, ui: &mut egui::Ui, pill_top: f32) -> Rect {
        let canvas = ui.max_rect();
        let box_rect = Rect::from_min_max(
            Pos2::new(canvas.min.x + 6.0, canvas.min.y + 4.0),
            Pos2::new(canvas.max.x - 6.0, (pill_top - 6.0).max(canvas.min.y + 60.0)),
        );
        let painter = ui.painter();
        painter.rect_filled(
            box_rect,
            CornerRadius::same(12),
            Color32::from_rgba_unmultiplied(16, 16, 20, 244),
        );
        painter.rect_stroke(
            box_rect,
            CornerRadius::same(12),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(110, 110, 125, 200)),
            StrokeKind::Inside,
        );

        ui.scope_builder(egui::UiBuilder::new().max_rect(box_rect.shrink(8.0)), |ui| {
            ui.horizontal(|ui| {
                let title = self
                    .meeting_ctrl
                    .as_ref()
                    .map(|c| c.title.as_str())
                    .unwrap_or("Meeting Notes");
                let short: String = title.chars().take(24).collect();
                ui.label(
                    egui::RichText::new(short)
                        .size(11.5)
                        .strong()
                        .color(Color32::from_rgb(238, 238, 245)),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button(egui::RichText::new("Hide").size(10.5))
                        .clicked()
                    {
                        self.show_meeting_drawer = false;
                        self.sync_tray_state();
                    }
                    if ui
                        .small_button(egui::RichText::new("★ Bookmark").size(10.5))
                        .clicked()
                    {
                        self.bookmark_meeting();
                    }
                });
            });
            ui.separator();
            if self.drawer_lines.is_empty() {
                ui.label(
                    egui::RichText::new("Listening for speech...")
                        .size(11.0)
                        .color(Color32::from_rgb(160, 160, 174)),
                );
            } else {
                for (spk, txt) in &self.drawer_lines {
                    let preview: String = txt.chars().take(46).collect();
                    ui.label(
                        egui::RichText::new(format!("{spk}: {preview}"))
                            .size(11.0)
                            .color(Color32::from_rgb(220, 222, 232)),
                    );
                }
            }
        });
        box_rect
    }

    fn draw_floating_pill(&mut self, ui: &mut egui::Ui, dt: f32) {
        let now = Instant::now();
        let canvas = ui.max_rect();

        let is_active = self.phase != PillPhase::Inactive;
        let is_error = self.flash_error_until.is_some_and(|t| now < t);
        let is_success = self.flash_success_until.is_some_and(|t| now < t);

        let target_hover = if self.hovered || is_error || is_success || self.call_detected {
            1.0
        } else {
            0.0
        };
        let target_active = if is_active { 1.0 } else { 0.0 };

        self.hover_anim = damp(self.hover_anim, target_hover, 24.0, dt);
        self.active_anim = damp(self.active_anim, target_active, 26.0, dt);

        if (self.hover_anim - target_hover).abs() < 0.003 {
            self.hover_anim = target_hover;
        }
        if (self.active_anim - target_active).abs() < 0.003 {
            self.active_anim = target_active;
        }

        let idle_w = 40.0;
        let idle_h = 10.0;
        let hover_w = 56.0;
        let hover_h = 30.0;
        let active_w = match self.phase {
            PillPhase::Processing => 74.0,
            PillPhase::Meeting => 104.0,
            _ => 98.0,
        };
        let active_h = 32.0;

        if matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting) {
            let (rms, _) = self.meter.snapshot();
            self.rms_glow = damp(self.rms_glow, (rms * 1.45).clamp(0.0, 1.0), 18.0, dt);
        } else {
            self.rms_glow = damp(self.rms_glow, 0.0, 16.0, dt);
        }

        if let Some(ref ctrl) = self.meeting_ctrl {
            if self.phase == PillPhase::Meeting {
                platform::update_live_meeting_status(Some(ctrl.status()));
            }
        }

        let base_w = lerp(idle_w, hover_w, self.hover_anim);
        let base_h = lerp(idle_h, hover_h, self.hover_anim);
        let pill_w = lerp(base_w, active_w, self.active_anim);
        let pill_h = lerp(base_h, active_h, self.active_anim);

        let center_x = canvas.center().x;
        let bottom_y = canvas.bottom() - 4.0;
        let pill_rect = Rect::from_min_max(
            Pos2::new(center_x - pill_w * 0.5, bottom_y - pill_h),
            Pos2::new(center_x + pill_w * 0.5, bottom_y),
        );

        let top_rect_opt = match self.last_visual_mode {
            WindowVisualMode::LivePreview => {
                Some((self.draw_live_preview_bubble(ui, pill_rect.min.y, dt), 0.5f32))
            }
            WindowVisualMode::ToastPill => self
                .draw_toast_bubble(ui, pill_rect.min.y, dt)
                .map(|r| (r, 0.5f32)),
            WindowVisualMode::MeetingDrawer => {
                Some((self.draw_meeting_drawer(ui, pill_rect.min.y), 0.0f32))
            }
            _ => None,
        };

        let ppp = ui.ctx().pixels_per_point();
        let pad = 3.0;
        let bot_rgn = (
            ((pill_rect.min.x - pad) * ppp).floor() as i32,
            ((pill_rect.min.y - pad) * ppp).floor() as i32,
            ((pill_rect.max.x + pad) * ppp).ceil() as i32,
            ((pill_rect.max.y + pad) * ppp).ceil() as i32,
            (((pill_h * 0.5) + pad) * ppp).ceil() as i32,
        );
        let top_rgn = if let Some((tr, radius_ratio)) = top_rect_opt {
            let rad = if radius_ratio > 0.0 {
                (tr.height() * radius_ratio) + pad
            } else {
                12.0 + pad
            };
            (
                ((tr.min.x - pad) * ppp).floor() as i32,
                ((tr.min.y - pad) * ppp).floor() as i32,
                ((tr.max.x + pad) * ppp).ceil() as i32,
                ((tr.max.y + pad) * ppp).ceil() as i32,
                (rad * ppp).ceil() as i32,
            )
        } else {
            (0, 0, 0, 0, 0)
        };
        let combined = [bot_rgn, top_rgn];
        if self.last_rgn != Some(combined) {
            if top_rect_opt.is_some() {
                platform::set_dual_pill_hit_region(self.hwnd, top_rgn, bot_rgn);
            } else {
                platform::set_pill_hit_region(
                    self.hwnd, bot_rgn.0, bot_rgn.1, bot_rgn.2, bot_rgn.3, bot_rgn.4,
                );
            }
            self.last_rgn = Some(combined);
        }

        let response = ui.interact(
            pill_rect,
            ui.scope_id().with("wispr_pill"),
            Sense::click_and_drag(),
        );
        let cursor_in_pill = response.hovered()
            || platform::is_cursor_inside_logical_rect(self.hwnd, pill_rect, ppp);
        if cursor_in_pill != self.hovered {
            self.hovered = cursor_in_pill;
        }

        if response.is_pointer_button_down_on()
            && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary))
        {
            self.press_started_at = Some(now);
            self.press_cursor_start = platform::cursor_pos_logical(ppp);
            self.press_window_start =
                platform::window_rect_logical(self.hwnd, ppp).map(|r| (r.left, r.top));
            self.dragging_window = false;
            if self.phase == PillPhase::Inactive {
                self.press_started_recording = true;
                self.start_dictation();
            } else if matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting) {
                self.press_started_recording = false;
                self.stop_dictation();
            } else if self.phase == PillPhase::Meeting {
                self.press_started_recording = false;
                self.stop_meeting();
            }
        }
        if self.press_started_at.is_some()
            && ui.input(|i| i.pointer.button_down(egui::PointerButton::Primary))
        {
            if let (Some((sx, sy)), Some((cx, cy)), Some((wx, wy))) = (
                self.press_cursor_start,
                platform::cursor_pos_logical(ppp),
                self.press_window_start,
            ) {
                let dx = cx - sx;
                let dy = cy - sy;
                if !self.dragging_window && (dx * dx + dy * dy).sqrt() > DRAG_THRESHOLD_PX {
                    self.dragging_window = true;
                    if self.press_started_recording
                        && matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting)
                    {
                        self.cancel_dictation();
                        self.press_started_recording = false;
                    }
                }
                if self.dragging_window {
                    let (win_w, win_h) = self.current_window_dims();
                    let (nx, ny) = clamp_window_top_left(wx + dx, wy + dy, win_w, win_h);
                    platform::set_window_pos_logical(self.hwnd, nx, ny, ppp);
                }
            }
        }
        if ui.input(|i| i.pointer.button_released(egui::PointerButton::Primary)) {
            if self.dragging_window {
                self.dragging_window = false;
                self.press_started_at = None;
                self.press_started_recording = false;
                self.press_cursor_start = None;
                self.press_window_start = None;
                self.save_current_anchor_from_hwnd(ppp);
            } else if let Some(pressed_at) = self.press_started_at.take() {
                if self.press_started_recording
                    && matches!(self.phase, PillPhase::Listening | PillPhase::Rewriting)
                    && pressed_at.elapsed() > Duration::from_millis(320)
                {
                    self.stop_dictation();
                }
                self.press_started_recording = false;
                self.press_cursor_start = None;
                self.press_window_start = None;
            }
        }
        if response.secondary_clicked() {
            #[cfg(windows)]
            platform::show_context_menu();
            #[cfg(not(windows))]
            {
                self.show_unix_menu = !self.show_unix_menu;
            }
        }

        #[cfg(not(windows))]
        if self.show_unix_menu {
            let mut close_menu = false;
            egui::Area::new(egui::Id::new("wispr_unix_menu"))
                .fixed_pos(Pos2::new(pill_rect.min.x, pill_rect.min.y - 12.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        let meeting_lbl = if self.phase == PillPhase::Meeting {
                            "Stop Meeting Notes"
                        } else {
                            "Start Meeting Notes"
                        };
                        if ui.button(meeting_lbl).clicked() {
                            self.toggle_meeting();
                            close_menu = true;
                        }
                        if self.phase == PillPhase::Meeting {
                            if ui.button("Bookmark Moment").clicked() {
                                self.bookmark_meeting();
                                close_menu = true;
                            }
                            if ui.button("Toggle Live Transcript").clicked() {
                                self.show_meeting_drawer = !self.show_meeting_drawer;
                                close_menu = true;
                            }
                        }
                        if ui.button("Toggle Dictation").clicked() {
                            self.toggle_dictation();
                            close_menu = true;
                        }
                        if ui.checkbox(&mut self.auto_paste, "Auto-Paste").changed() {
                            self.state.auto_paste = Some(self.auto_paste);
                            save_overlay_state(&self.state_path, &self.state);
                            close_menu = true;
                        }
                        if ui
                            .checkbox(&mut self.app_cfg.type_to_paste, "Type Instead of Ctrl+V")
                            .changed()
                        {
                            let _ = self.app_cfg.save();
                            close_menu = true;
                        }
                        if ui
                            .checkbox(&mut self.app_cfg.show_live_preview, "Live Preview")
                            .changed()
                        {
                            let _ = self.app_cfg.save();
                            close_menu = true;
                        }
                        if ui
                            .checkbox(&mut self.app_cfg.sound_feedback, "Audio Chimes")
                            .changed()
                        {
                            let _ = self.app_cfg.save();
                            close_menu = true;
                        }
                        let mut autostart_ui = platform::is_autostart_enabled();
                        if ui.checkbox(&mut autostart_ui, "Launch at Login").changed() {
                            if platform::set_autostart(autostart_ui).is_ok() {
                                self.app_cfg.autostart = Some(autostart_ui);
                                let _ = self.app_cfg.save();
                            }
                            close_menu = true;
                        }
                        if ui.button("Re-authenticate").clicked() {
                            self.cancel_dictation();
                            self.creds = None;
                            close_menu = true;
                        }
                        if ui.button("Quit").clicked() {
                            platform::shutdown_tray();
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                });
            if close_menu {
                self.show_unix_menu = false;
            }
        }

        let idle_fill = Color32::from_rgba_unmultiplied(12, 12, 14, 236);
        let hover_fill = Color32::from_rgba_unmultiplied(36, 36, 40, 248);
        let active_fill = Color32::from_rgba_unmultiplied(18, 18, 22, 248);

        let idle_border = Color32::from_rgba_unmultiplied(150, 150, 158, 220);
        let hover_border = Color32::from_rgba_unmultiplied(110, 110, 118, 215);
        let active_border = Color32::from_rgba_unmultiplied(165, 165, 178, 225);

        let fill = lerp_color(
            lerp_color(idle_fill, hover_fill, self.hover_anim),
            active_fill,
            self.active_anim,
        );
        let mut border = lerp_color(
            lerp_color(idle_border, hover_border, self.hover_anim),
            active_border,
            self.active_anim,
        );
        if is_error {
            border = Color32::from_rgba_unmultiplied(235, 92, 92, 240);
        } else if is_success {
            border = Color32::from_rgba_unmultiplied(115, 232, 168, 242);
        } else if self.phase == PillPhase::Rewriting {
            border = Color32::from_rgba_unmultiplied(165, 138, 250, 240);
        } else if matches!(self.phase, PillPhase::Listening) {
            border = lerp_color(
                border,
                Color32::from_rgba_unmultiplied(115, 222, 252, 245),
                (0.25 + self.rms_glow * 0.75).clamp(0.0, 1.0),
            );
        } else if self.call_detected && !is_active {
            border = Color32::from_rgba_unmultiplied(92, 200, 230, 235);
        }

        let border_w = lerp(1.2, 1.0, self.hover_anim);
        let corner = CornerRadius::same((pill_h * 0.5).round() as u8);

        let painter = ui.painter();
        painter.rect_filled(pill_rect, corner, fill);
        painter.rect_stroke(
            pill_rect,
            corner,
            Stroke::new(border_w, border),
            StrokeKind::Inside,
        );
        if pill_h >= 16.0 && pill_w >= 28.0 {
            let inset_x = (pill_h * 0.45).min(pill_w * 0.28);
            painter.line_segment(
                [
                    Pos2::new(pill_rect.min.x + inset_x, pill_rect.min.y + 1.4),
                    Pos2::new(pill_rect.max.x - inset_x, pill_rect.min.y + 1.4),
                ],
                Stroke::new(0.9, Color32::from_rgba_unmultiplied(255, 255, 255, 30)),
            );
        }

        let mic_alpha = ((self.hover_anim * (1.0 - self.active_anim)) * 255.0).round() as u8;
        if mic_alpha > 4 {
            draw_mic_icon(painter, pill_rect.center(), mic_alpha, is_error);
            if self.call_detected && !is_active {
                painter.circle_filled(
                    Pos2::new(pill_rect.max.x - 10.0, pill_rect.min.y + 8.0),
                    3.0,
                    Color32::from_rgba_unmultiplied(92, 205, 235, mic_alpha),
                );
            }
        }

        if self.active_anim > 0.05 {
            let wave_alpha = (self.active_anim * 255.0).round() as u8;
            let t = ui.input(|i| i.time) as f32;
            match self.phase {
                PillPhase::Listening | PillPhase::Rewriting => {
                    let (rms, hist) = self.meter.snapshot();
                    self.draw_live_waveform(
                        painter,
                        pill_rect.center(),
                        t,
                        dt,
                        rms,
                        &hist,
                        wave_alpha,
                    );
                }
                PillPhase::Processing => {
                    draw_processing_wave(painter, pill_rect.center(), t, wave_alpha);
                }
                PillPhase::Meeting => {
                    let elapsed = self
                        .meeting_ctrl
                        .as_ref()
                        .map(|c| c.started_at.elapsed().as_secs())
                        .unwrap_or(0);
                    draw_meeting_indicator(painter, pill_rect.center(), t, elapsed, wave_alpha);
                }
                PillPhase::Inactive => {
                    let (_, hist) = self.meter.snapshot();
                    self.draw_live_waveform(
                        painter,
                        pill_rect.center(),
                        t,
                        dt,
                        0.0,
                        &hist,
                        wave_alpha,
                    );
                }
            }
        }

        let animating = is_active
            || is_error
            || is_success
            || self.toast_state.is_some()
            || self.dragging_window
            || (self.hover_anim - target_hover).abs() > 0.001
            || (self.active_anim - target_active).abs() > 0.001;
        if animating {
            ui.ctx().request_repaint();
        } else if self.hovered {
            ui.ctx().request_repaint_after(Duration::from_millis(24));
        } else if self.app_cfg.call_detection {
            ui.ctx().request_repaint_after(Duration::from_secs(6));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_live_waveform(
        &mut self,
        painter: &egui::Painter,
        center: Pos2,
        t: f32,
        dt: f32,
        rms: f32,
        hist: &[f32; 16],
        alpha: u8,
    ) {
        let count = self.smooth_bars.len();
        let bar_w = 2.2;
        let pitch = 4.6;
        let total_w = (count as f32 - 1.0) * pitch;
        let start_x = center.x - total_w * 0.5;
        let is_rewrite = self.phase == PillPhase::Rewriting;

        for i in 0..count {
            let norm = (i as f32 / (count as f32 - 1.0)) * 2.0 - 1.0;
            let bell = (1.0 - norm.abs().powf(1.35)).max(0.18);

            let hist_idx = ((i * 15) / (count - 1)).min(15);
            let band_energy = hist[hist_idx] * 0.65 + rms * 0.35;
            let wave_mod = 0.72 + 0.28 * (t * 11.2 + i as f32 * 0.75).sin();
            let idle_ripple = 0.07 + 0.07 * (t * 4.5 + i as f32 * 0.65).sin().abs();

            let target = (idle_ripple + band_energy * wave_mod * 1.2) * bell;
            self.smooth_bars[i] = damp(self.smooth_bars[i], target.clamp(0.0, 1.0), 32.0, dt);

            let level = self.smooth_bars[i];
            let bar_h = 2.8 + level * 17.5;
            let x = start_x + i as f32 * pitch;
            let rect = Rect::from_center_size(Pos2::new(x, center.y), Vec2::new(bar_w, bar_h));
            let base_col = if is_rewrite {
                Color32::from_rgba_unmultiplied(212, 198, 255, alpha)
            } else {
                Color32::from_rgba_unmultiplied(218, 224, 240, alpha)
            };
            let peak_col = if is_rewrite {
                Color32::from_rgba_unmultiplied(178, 145, 255, alpha)
            } else {
                Color32::from_rgba_unmultiplied(128, 228, 255, alpha)
            };
            let color = lerp_color(base_col, peak_col, (level * 1.15).clamp(0.0, 1.0));
            painter.rect_filled(rect, CornerRadius::same(2), color);
        }
    }
}

fn draw_mic_icon(painter: &egui::Painter, center: Pos2, alpha: u8, is_error: bool) {
    let color = if is_error {
        Color32::from_rgba_unmultiplied(245, 115, 115, alpha)
    } else {
        Color32::from_rgba_unmultiplied(245, 246, 250, alpha)
    };

    let capsule = Rect::from_center_size(Pos2::new(center.x, center.y - 2.3), Vec2::new(5.2, 9.0));
    painter.rect_filled(capsule, CornerRadius::same(3), color);
    // Subtle acoustic grille slots for crisp vector definition
    let slot_col = Color32::from_rgba_unmultiplied(28, 29, 34, (alpha as f32 * 0.55).round() as u8);
    for dy in [-3.4f32, -1.6f32] {
        painter.line_segment(
            [
                Pos2::new(center.x - 1.2, center.y + dy),
                Pos2::new(center.x + 1.2, center.y + dy),
            ],
            Stroke::new(0.9, slot_col),
        );
    }

    let arc_center = Pos2::new(center.x, center.y - 0.9);
    let rx = 4.9;
    let ry = 4.7;
    let steps = 36;
    let mut arc_pts = Vec::with_capacity(steps + 1);
    for s in 0..=steps {
        let angle = std::f32::consts::PI * (s as f32 / steps as f32);
        arc_pts.push(Pos2::new(
            arc_center.x + rx * angle.cos(),
            arc_center.y + ry * angle.sin(),
        ));
    }
    let stroke = Stroke::new(1.5, color);
    if let (Some(&first), Some(&last)) = (arc_pts.first(), arc_pts.last()) {
        painter.circle_filled(first, 0.75, color);
        painter.circle_filled(last, 0.75, color);
    }
    painter.add(egui::epaint::PathShape::line(arc_pts, stroke));

    let stem_top = Pos2::new(center.x, arc_center.y + ry);
    let stem_bot = Pos2::new(center.x, arc_center.y + ry + 2.5);
    painter.line_segment([stem_top, stem_bot], stroke);
    let foot_left = Pos2::new(center.x - 2.3, stem_bot.y);
    let foot_right = Pos2::new(center.x + 2.3, stem_bot.y);
    painter.line_segment([foot_left, foot_right], stroke);
    painter.circle_filled(foot_left, 0.75, color);
    painter.circle_filled(foot_right, 0.75, color);
}

fn draw_processing_wave(painter: &egui::Painter, center: Pos2, t: f32, alpha: u8) {
    let count = 5usize;
    let pitch = 8.0;
    let start_x = center.x - ((count as f32 - 1.0) * pitch) * 0.5;
    for i in 0..count {
        let phase = (t * 7.5 - i as f32 * 0.65).sin() * 0.5 + 0.5;
        let r = 1.6 + phase * 1.1;
        let a = ((alpha as f32) * (0.42 + 0.58 * phase)).round() as u8;
        let pos = Pos2::new(start_x + i as f32 * pitch, center.y - phase * 1.5);
        painter.circle_filled(pos, r, Color32::from_rgba_unmultiplied(240, 240, 246, a));
    }
}

fn draw_meeting_indicator(
    painter: &egui::Painter,
    center: Pos2,
    t: f32,
    elapsed_secs: u64,
    alpha: u8,
) {
    let pulse = (t * 4.0).sin() * 0.5 + 0.5;
    let dot_a = ((alpha as f32) * (0.55 + 0.45 * pulse)).round() as u8;
    let dot_pos = Pos2::new(center.x - 24.0, center.y);
    painter.circle_filled(
        dot_pos,
        4.2,
        Color32::from_rgba_unmultiplied(235, 78, 78, dot_a),
    );

    let mins = elapsed_secs / 60;
    let secs = elapsed_secs % 60;
    let label = format!("REC {mins:02}:{secs:02}");
    painter.text(
        Pos2::new(center.x + 8.0, center.y),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(11.5),
        Color32::from_rgba_unmultiplied(242, 242, 248, alpha),
    );
}

impl eframe::App for WisprOverlayApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt = (now - self.last_frame).as_secs_f32().clamp(0.001, 0.033);
        self.last_frame = now;

        self.process_events();
        self.maybe_detect_active_call();
        self.sync_window_mode();

        if self.creds.is_none() {
            self.draw_auth_card(ui);
        } else {
            self.draw_floating_pill(ui, dt);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(ref flag) = self.stop_flag {
            flag.store(true, Ordering::Relaxed);
        }
        platform::shutdown_tray();
    }
}
