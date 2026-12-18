//! Unix (macOS & Linux) platform integration: Unix Domain Socket IPC, single-instance guard,
//! active window context, selection capture, autostart, clipboard + auto-paste,
//! and optional `unix-global-hotkey` push-to-talk.

use super::{
    handle_ipc_request, set_event_channel, IpcRequest, IpcResponse, LogicalRect, PlatformEvent,
};
use crate::dictation::AppContextInfo;
use eframe::egui;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;

pub type Hwnd = isize;

static IPC_RUNNING: AtomicBool = AtomicBool::new(false);

pub struct SingleInstanceGuard {
    sock_path: PathBuf,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.sock_path);
    }
}

fn ipc_socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join("wispr-cli.sock");
    }
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_string());
    std::env::temp_dir().join(format!("wispr-cli-{user}.sock"))
}

pub fn attach_parent_console() {}

pub fn acquire_single_instance_guard() -> Option<SingleInstanceGuard> {
    let sock_path = ipc_socket_path();
    if sock_path.exists() {
        if send_ipc_command(&IpcRequest::GetStatus).is_ok() {
            return None;
        }
        let _ = fs::remove_file(&sock_path);
    }
    Some(SingleInstanceGuard { sock_path })
}

pub fn active_window_context() -> Option<AppContextInfo> {
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("osascript")
            .args([
                "-e",
                "tell application \"System Events\" to get {name of first application process whose frontmost is true, name of front window of first application process whose frontmost is true}",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut parts = s.splitn(2, ',');
            let app = parts.next().unwrap_or("").trim().to_string();
            let title = parts.next().unwrap_or("").trim().to_string();
            if !app.is_empty() || !title.is_empty() {
                return Some(AppContextInfo::from_foreground(app, title));
            }
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Ok(out) = Command::new("xdotool")
            .args(["getactivewindow", "getwindowname"])
            .output()
        {
            if out.status.success() {
                let title = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !title.is_empty() {
                    return Some(AppContextInfo::from_foreground(String::new(), title));
                }
            }
        }
        None
    }
}

fn autostart_file_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|s| !s.is_empty())?;
    #[cfg(target_os = "macos")]
    {
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("LaunchAgents")
                .join("com.wisprflow.cli.plist"),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(home).join(".config"));
        Some(cfg_home.join("autostart").join("flowrust.desktop"))
    }
}

#[cfg(not(target_os = "macos"))]
fn legacy_autostart_paths() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(home).join(".config"));
    vec![
        cfg_home.join("autostart").join("wispr-cli.desktop"),
        cfg_home.join("autostart").join("wispr-flow.desktop"),
    ]
}

#[cfg(not(target_os = "macos"))]
fn system_autostart_exists() -> bool {
    PathBuf::from("/etc/xdg/autostart/flowrust.desktop").exists()
        || PathBuf::from("/etc/xdg/autostart/wispr-flow.desktop").exists()
}

pub fn is_autostart_enabled() -> bool {
    let Some(path) = autostart_file_path() else {
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        path.exists()
    }
    #[cfg(not(target_os = "macos"))]
    {
        if path.exists() {
            let Ok(text) = fs::read_to_string(&path) else {
                return false;
            };
            let hidden = text
                .lines()
                .any(|l| l.trim().eq_ignore_ascii_case("Hidden=true"));
            let disabled = text
                .lines()
                .any(|l| l.trim().eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false"));
            return !hidden && !disabled;
        }
        legacy_autostart_paths().iter().any(|p| p.exists()) || system_autostart_exists()
    }
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let path = autostart_file_path()
        .ok_or_else(|| "HOME directory is not set.".to_string())?;
    #[cfg(not(target_os = "macos"))]
    for legacy in legacy_autostart_paths() {
        let _ = fs::remove_file(legacy);
    }
    if !enabled {
        #[cfg(not(target_os = "macos"))]
        if system_autostart_exists() {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
            }
            let disabled_desktop = "[Desktop Entry]\nType=Application\nName=FlowRust\nHidden=true\nX-GNOME-Autostart-enabled=false\n";
            return fs::write(&path, disabled_desktop)
                .map_err(|e| format!("Failed writing {}: {e}", path.display()));
        }
        if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("Failed removing {}: {e}", path.display()))?;
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
    }
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    #[cfg(target_os = "macos")]
    let content = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>dev.flowrust.client</string>\n  <key>ProgramArguments</key><array><string>{}</string></array>\n  <key>RunAtLoad</key><true/>\n</dict>\n</plist>\n",
        exe.display()
    );
    #[cfg(not(target_os = "macos"))]
    let content = {
        let exe_str = exe.display().to_string();
        let exec_val = if exe_str.contains(' ') {
            format!("\"{exe_str}\"")
        } else {
            exe_str
        };
        format!(
            "[Desktop Entry]\nType=Application\nName=FlowRust\nComment=Unofficial lightweight Rust dictation overlay & meeting notetaker\nExec={exec_val}\nIcon=flowrust\nTerminal=false\nStartupNotify=false\nX-GNOME-Autostart-enabled=true\nX-GNOME-Autostart-Delay=2\n"
        )
    };
    fs::write(&path, content).map_err(|e| format!("Failed writing {}: {e}", path.display()))
}

pub fn primary_work_area_logical() -> LogicalRect {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("osascript")
            .args(["-e", "tell application \"Finder\" to get bounds of window of desktop"])
            .output()
        {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                let nums: Vec<f32> = s
                    .split(',')
                    .filter_map(|p| p.trim().parse::<f32>().ok())
                    .collect();
                if nums.len() == 4 && nums[2] > 320.0 && nums[3] > 240.0 {
                    return LogicalRect {
                        left: nums[0],
                        top: nums[1],
                        width: nums[2] - nums[0],
                        height: (nums[3] - nums[1] - 48.0).max(240.0),
                    };
                }
            }
        }
    }
    LogicalRect {
        left: 0.0,
        top: 0.0,
        width: 1280.0,
        height: 720.0,
    }
}

pub fn virtual_screen_logical() -> LogicalRect {
    primary_work_area_logical()
}

pub fn cursor_pos_logical(_ppp: f32) -> Option<(f32, f32)> {
    None
}

pub fn window_rect_logical(_hwnd: Hwnd, _ppp: f32) -> Option<LogicalRect> {
    None
}

pub fn set_window_pos_logical(_hwnd: Hwnd, _x: f32, _y: f32, _ppp: f32) {}
pub fn configure_overlay_hwnd(_hwnd: Hwnd, _no_activate: bool) {}
pub fn set_no_activate(_no_activate: bool) {}
pub fn set_pill_hit_region(_hwnd: Hwnd, _l: i32, _t: i32, _r: i32, _b: i32, _rad: i32) {}
pub fn set_dual_pill_hit_region(
    _hwnd: Hwnd,
    _r1: (i32, i32, i32, i32, i32),
    _r2: (i32, i32, i32, i32, i32),
) {
}

pub fn is_cursor_inside_logical_rect(_hwnd: Hwnd, _rect: egui::Rect, _ppp: f32) -> bool {
    false
}

fn pipe_to_cmd(cmd: &str, args: &[&str], text: &str) -> bool {
    let Ok(mut child) = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().is_ok_and(|s| s.success())
}

pub fn copy_selection_text() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("osascript")
            .args([
                "-e",
                "tell application \"System Events\" to keystroke \"c\" using command down",
            ])
            .status();
        std::thread::sleep(std::time::Duration::from_millis(60));
        let out = Command::new("pbpaste").output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        (!text.trim().is_empty()).then_some(text)
    }
    #[cfg(not(target_os = "macos"))]
    {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let _ = Command::new("wtype")
                .args(["-M", "ctrl", "-k", "c", "-m", "ctrl"])
                .status();
            std::thread::sleep(std::time::Duration::from_millis(60));
            if let Ok(out) = Command::new("wl-paste").arg("--no-newline").output() {
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
        } else {
            let _ = Command::new("xdotool")
                .args(["key", "--clearmodifiers", "ctrl+c"])
                .status();
            std::thread::sleep(std::time::Duration::from_millis(60));
            if let Ok(out) = Command::new("xclip")
                .args(["-o", "-selection", "clipboard"])
                .output()
            {
                let text = String::from_utf8_lossy(&out.stdout).to_string();
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

pub fn copy_and_paste_text(text: &str, auto_paste: bool, type_to_paste: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if !pipe_to_cmd("pbcopy", &[], text) {
            if !(auto_paste && type_to_paste) {
                return Err("Failed to copy to clipboard via pbcopy.".to_string());
            }
        }
        if auto_paste {
            if type_to_paste {
                let owned = text.to_string();
                std::thread::spawn(move || {
                    let _ = Command::new("osascript")
                        .args([
                            "-e",
                            "on run argv",
                            "-e",
                            "tell application \"System Events\" to keystroke (item 1 of argv)",
                            "-e",
                            "end run",
                            "--",
                            &owned,
                        ])
                        .status();
                });
            } else {
                let _ = Command::new("osascript")
                    .args([
                        "-e",
                        "tell application \"System Events\" to keystroke \"v\" using command down",
                    ])
                    .status();
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let copied = (std::env::var_os("WAYLAND_DISPLAY").is_some()
            && pipe_to_cmd("wl-copy", &[], text))
            || pipe_to_cmd("xclip", &["-selection", "clipboard"], text)
            || pipe_to_cmd("xsel", &["--clipboard", "--input"], text);
        if !copied && !(auto_paste && type_to_paste) {
            return Err("Install wl-copy (Wayland) or xclip/xsel (X11) for clipboard support.".to_string());
        }
        if auto_paste {
            if type_to_paste {
                let owned = text.to_string();
                std::thread::spawn(move || {
                    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                        let _ = Command::new("wtype").args(["--", &owned]).status();
                    } else {
                        let _ = Command::new("xdotool")
                            .args(["type", "--clearmodifiers", "--delay", "2", "--", &owned])
                            .status();
                    }
                });
            } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                let _ = Command::new("wtype")
                    .args(["-M", "ctrl", "-k", "v", "-m", "ctrl"])
                    .status();
            } else {
                let _ = Command::new("xdotool")
                    .args(["key", "--clearmodifiers", "ctrl+v"])
                    .status();
            }
        }
        Ok(())
    }
}

fn start_unix_ipc_server() {
    if IPC_RUNNING.swap(true, Ordering::Relaxed) {
        return;
    }
    let sock_path = ipc_socket_path();
    let _ = fs::remove_file(&sock_path);
    std::thread::spawn(move || {
        let Ok(listener) = UnixListener::bind(&sock_path) else {
            return;
        };
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                let resp = match serde_json::from_str::<IpcRequest>(line.trim()) {
                    Ok(req) => handle_ipc_request(req),
                    Err(e) => IpcResponse {
                        ok: false,
                        message: format!("Invalid IPC request: {e}"),
                        meeting: None,
                    },
                };
                if let Ok(mut json) = serde_json::to_vec(&resp) {
                    json.push(b'\n');
                    let mut writer = &stream;
                    let _ = writer.write_all(&json);
                    let _ = writer.flush();
                }
            }
        }
    });
}

pub fn send_ipc_command(req: &IpcRequest) -> Result<IpcResponse, String> {
    let sock_path = ipc_socket_path();
    let mut stream = UnixStream::connect(&sock_path)
        .map_err(|e| format!("Could not connect to {}: {e}", sock_path.display()))?;
    let mut payload = serde_json::to_vec(req).map_err(|e| format!("Serialize IPC error: {e}"))?;
    payload.push(b'\n');
    stream
        .write_all(&payload)
        .map_err(|e| format!("IPC write error: {e}"))?;
    stream.flush().map_err(|e| format!("IPC flush error: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("IPC read error: {e}"))?;
    serde_json::from_str::<IpcResponse>(line.trim())
        .map_err(|e| format!("Invalid IPC response: {e}"))
}

#[cfg(feature = "unix-global-hotkey")]
fn start_unix_ptt_listener() {
    use super::emit_event;
    use rdev::{listen, EventType, Key};
    std::thread::spawn(|| {
        let mut ctrl = false;
        let mut shift = false;
        let mut space = false;
        let mut key_e = false;
        let mut active_kind: u8 = 0; // 1=dictation, 2=rewrite
        let _ = listen(move |event| match event.event_type {
            EventType::KeyPress(k) => {
                match k {
                    Key::ControlLeft | Key::ControlRight => ctrl = true,
                    Key::ShiftLeft | Key::ShiftRight => shift = true,
                    Key::Space => space = true,
                    Key::KeyE => key_e = true,
                    Key::KeyM if ctrl && shift => emit_event(PlatformEvent::ToggleMeeting),
                    Key::KeyB if ctrl && shift => emit_event(PlatformEvent::BookmarkMeeting),
                    _ => {}
                }
                if active_kind == 0 && ctrl && shift {
                    if space {
                        active_kind = 1;
                        emit_event(PlatformEvent::StartPushToTalk);
                    } else if key_e {
                        active_kind = 2;
                        emit_event(PlatformEvent::StartRewritePushToTalk);
                    }
                }
            }
            EventType::KeyRelease(k) => {
                match k {
                    Key::ControlLeft | Key::ControlRight => ctrl = false,
                    Key::ShiftLeft | Key::ShiftRight => shift = false,
                    Key::Space => space = false,
                    Key::KeyE => key_e = false,
                    _ => {}
                }
                if active_kind == 1 && !(ctrl && shift && space) {
                    active_kind = 0;
                    emit_event(PlatformEvent::StopPushToTalk);
                } else if active_kind == 2 && !(ctrl && shift && key_e) {
                    active_kind = 0;
                    emit_event(PlatformEvent::StopRewritePushToTalk);
                }
            }
            _ => {}
        });
    });
}

pub fn start_tray_and_hotkey_thread(tx: std_mpsc::Sender<PlatformEvent>, ctx: egui::Context) {
    set_event_channel(tx, ctx);
    start_unix_ipc_server();
    #[cfg(feature = "unix-global-hotkey")]
    start_unix_ptt_listener();
}

#[allow(clippy::too_many_arguments)]
pub fn update_tray_state(
    _active: bool,
    _meeting_active: bool,
    _drawer_open: bool,
    _status_code: u8,
    _auto_paste: bool,
    _type_to_paste: bool,
    _live_preview: bool,
    _sound_feedback: bool,
    _call_detected: bool,
    _has_transcript: bool,
    _lang: &str,
) {
}

pub fn reload_hotkeys() {}
pub fn show_context_menu() {}

pub fn shutdown_tray() {
    let _ = fs::remove_file(ipc_socket_path());
}

/// Persistent hardware + user identity used as key material for session sealing on macOS/Linux.
pub fn machine_key_material() -> Vec<u8> {
    let mut parts = Vec::with_capacity(128);
    #[cfg(target_os = "macos")]
    {
        parts.extend_from_slice(b"flowrust-macos-hw-v1|");
        if let Ok(out) = Command::new("ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(line) = text.lines().find(|l| l.contains("IOPlatformUUID")) {
                    parts.extend_from_slice(line.trim().as_bytes());
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        parts.extend_from_slice(b"flowrust-linux-hw-v1|");
        if let Ok(mid) = fs::read_to_string("/etc/machine-id")
            .or_else(|_| fs::read_to_string("/var/lib/dbus/machine-id"))
        {
            parts.extend_from_slice(mid.trim().as_bytes());
        } else if let Ok(host) = fs::read_to_string("/etc/hostname") {
            parts.extend_from_slice(host.trim().as_bytes());
        }
        parts.push(b'|');
        if let Ok(uuid) = fs::read_to_string("/sys/class/dmi/id/product_uuid") {
            parts.extend_from_slice(uuid.trim().as_bytes());
        }
    }
    parts.push(b'|');
    if let Ok(user) = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")) {
        parts.extend_from_slice(user.as_bytes());
    }
    parts.push(b'|');
    if let Ok(home) = std::env::var("HOME") {
        parts.extend_from_slice(home.as_bytes());
    }
    parts
}

pub fn protect_local_secret(data: &[u8], _entropy: &[u8]) -> Result<(Vec<u8>, &'static str), String> {
    Ok((data.to_vec(), "hw-aead"))
}

pub fn unprotect_local_secret(
    blob: &[u8],
    _entropy: &[u8],
    backend: &str,
) -> Result<Vec<u8>, String> {
    if backend != "hw-aead" {
        return Err(format!(
            "Session was sealed on another platform backend ({backend}) and cannot be decrypted on this system."
        ));
    }
    Ok(blob.to_vec())
}

pub fn restrict_secret_file_permissions(path: &Path) {
    if let Some(parent) = path.parent() {
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}
