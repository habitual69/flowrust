#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod auth;
mod calendar;
mod config;
mod dictation;
mod history;
mod mcp;
mod meetings;
mod overlay;
mod platform;
mod proto;
mod summarizer;

use clap::{Parser, Subcommand};
use config::{AppConfig, DictionaryConfig};
use dictation::{DictationConfig, LiveUpdate, OutputSummary};
use platform::IpcRequest;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

const MAX_LIVE_PREVIEW_CHARS: usize = 68;

#[derive(Parser, Debug)]
#[command(
    name = "flowrust",
    about = "FlowRust — unofficial lightweight Rust overlay & streaming dictation CLI (requires an active account)"
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// Transcribe an existing 16 kHz 16-bit mono PCM .wav file (runs in CLI mode)
    #[arg(long, global = true)]
    file: Option<PathBuf>,

    /// Path to session.json (defaults to session.json in CWD or next to executable)
    #[arg(long, global = true)]
    session: Option<PathBuf>,

    /// Output .wav path when recording in CLI mode
    #[arg(long, global = true)]
    out: Option<PathBuf>,

    /// Fixed recording duration in seconds (runs in CLI mode)
    #[arg(long, global = true)]
    duration: Option<f64>,

    /// Language codes to hint (default: en)
    #[arg(long, global = true, num_args = 1.., default_values_t = vec!["en".to_string()])]
    lang: Vec<String>,

    /// Skip LLM formatting and request raw ASR transcript
    #[arg(long, global = true)]
    raw: bool,

    /// Use HTTP POST (/llm/dictation) directly instead of streaming gRPC
    #[arg(long, global = true)]
    http: bool,

    /// Delete the recorded .wav file after CLI transcription finishes
    #[arg(long, global = true)]
    no_save: bool,

    /// Hide live partial preview while speaking in CLI mode
    #[arg(long, global = true)]
    no_live: bool,

    /// Print full JSON result (runs in CLI mode)
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Launch the background floating micro-pill overlay (default when run with no arguments)
    Overlay,
    /// Run one-shot interactive CLI dictation in the terminal
    Dictate,
    /// Run headless stdio MCP (Model Context Protocol) server for Claude, Gemini, etc.
    Mcp,
    /// Record and manage meeting notes & transcripts
    Meeting {
        #[command(subcommand)]
        action: MeetingAction,
    },
    /// Manage personal vocabulary dictionary & text replacements
    Dict {
        #[command(subcommand)]
        action: DictAction,
    },
    /// List upcoming or active meetings from configured ICS calendar feeds
    Calendar {
        /// Lookahead window in hours (default 24)
        #[arg(long, default_value_t = 24)]
        hours: i64,
    },
    /// View or update application configuration (meetings dir, ICS feeds, hotkeys, audio/LLM settings)
    Config {
        #[arg(long)]
        meetings_dir: Option<PathBuf>,
        #[arg(long)]
        add_ics: Option<String>,
        #[arg(long)]
        input_device: Option<String>,
        #[arg(long)]
        loopback_device: Option<String>,
        #[arg(long)]
        dictation_hotkey: Option<String>,
        #[arg(long)]
        rewrite_hotkey: Option<String>,
        #[arg(long)]
        meeting_hotkey: Option<String>,
        #[arg(long)]
        bookmark_hotkey: Option<String>,
        #[arg(long)]
        autostart: Option<bool>,
        #[arg(long)]
        no_loopback: bool,
        #[arg(long)]
        loopback: bool,
        #[arg(long)]
        save_audio: bool,
        #[arg(long)]
        no_save_audio: bool,
        #[arg(long)]
        type_to_paste: bool,
        #[arg(long)]
        no_type_to_paste: bool,
    },
    /// List available microphone and loopback audio devices
    Audio,
    /// View or search recent dictation history
    History {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        search: Option<String>,
    },
    /// Enable, disable, or check auto-start at desktop login
    Autostart {
        #[arg(value_parser = ["on", "off", "status"], default_value = "status")]
        mode: String,
    },
    /// Send a lightweight IPC control command to the running overlay (great for Wayland/scripts)
    Ctl {
        #[arg(value_parser = ["toggle", "push-start", "push-stop", "rewrite-start", "rewrite-stop", "meeting-start", "meeting-stop", "meeting-toggle", "bookmark", "status"])]
        action: String,
        #[arg(long)]
        title: Option<String>,
    },
    /// Sign in via browser (device-code flow) and save tokens to session.json
    Login {
        /// Print the login URL without launching a browser window
        #[arg(long)]
        no_browser: bool,
    },
    /// Refresh the access token in session.json using the stored refresh token
    Refresh,
    /// Print the current access token (auto-refreshing first if expired) and account details
    Token,
}

#[derive(Subcommand, Debug)]
enum MeetingAction {
    /// Start a live meeting recording (headlessly in terminal, or in running overlay with --overlay)
    Start {
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        overlay: bool,
        #[arg(long)]
        no_loopback: bool,
        #[arg(long)]
        save_audio: bool,
    },
    /// Stop the active meeting recording in the running overlay
    Stop,
    /// Show live meeting recording status from the running overlay
    Status,
    /// List recent recorded meetings
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        query: Option<String>,
    },
    /// Print a meeting transcript & notes (use 'latest' for the most recent meeting)
    Show {
        #[arg(default_value = "latest")]
        id: String,
        #[arg(long)]
        tail: Option<usize>,
    },
    /// Search across all recorded meetings
    Search {
        query: String,
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Append a note to a meeting
    Note {
        id: String,
        text: String,
    },
    /// Rename a speaker label across a meeting (e.g. Them -> Alice)
    RenameSpeaker {
        id: String,
        from: String,
        to: String,
    },
    /// Generate and save an AI summary & action items for a meeting
    Summarize {
        #[arg(default_value = "latest")]
        id: String,
    },
    /// Ask a question across recorded meetings
    Ask {
        question: String,
    },
    /// Drop a timestamped bookmark in a meeting
    Bookmark {
        #[arg(default_value = "latest")]
        id: String,
        label: Option<String>,
    },
    /// Export a meeting transcript as SRT or WebVTT subtitles
    Export {
        #[arg(default_value = "latest")]
        id: String,
        #[arg(long, default_value = "srt")]
        format: String,
    },
}

#[derive(Subcommand, Debug)]
enum DictAction {
    /// Show all custom vocabulary words, replacements, and voice snippets
    List,
    /// Add a word to personal vocabulary
    Add {
        word: String,
        #[arg(long)]
        star: bool,
    },
    /// Remove a word, replacement, or snippet
    Remove { word: String },
    /// Add a phrase replacement rule
    Replace { from: String, to: String },
    /// Add a voice snippet trigger expansion
    Snippet { trigger: String, expansion: String },
}

fn format_live_line(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    let char_count = trimmed.chars().count();
    if char_count <= MAX_LIVE_PREVIEW_CHARS {
        format!("[live] {trimmed}")
    } else {
        let tail: String = trimmed
            .chars()
            .skip(char_count - (MAX_LIVE_PREVIEW_CHARS - 3))
            .collect();
        format!("[live] ...{tail}")
    }
}

fn clear_live_line(last_width: &mut usize) {
    if *last_width > 0 {
        eprint!("\r{}\r", " ".repeat(*last_width));
        let _ = io::stderr().flush();
        *last_width = 0;
    }
}

fn print_creds(creds: &auth::AuthCredentials, session_path: &Path, json_out: bool) {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&creds).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        println!("{}", creds.access_token);
        eprintln!(
            "[user_id: {} | email: {} | client_id: {} | expires_at: {} | saved: {}]",
            creds.user_id,
            if creds.email.is_empty() {
                "-"
            } else {
                &creds.email
            },
            creds.client_id,
            creds
                .expires_at
                .map(|e| e.to_string())
                .unwrap_or_else(|| "-".to_string()),
            session_path.display()
        );
    }
}

async fn run_cli_dictation(
    creds: &auth::AuthCredentials,
    args: &Args,
    channel_task: Option<tokio::task::JoinHandle<Result<tonic::transport::Channel, String>>>,
) -> Result<(OutputSummary, Option<serde_json::Value>), String> {
    let wav_save_path = if args.file.is_none() && !args.no_save {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Some(
            args.out
                .clone()
                .unwrap_or_else(|| PathBuf::from("recordings").join(format!("rec_{ts}.wav"))),
        )
    } else {
        None
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let trigger_flag = stop_flag.clone();

    if args.file.is_none() {
        if let Some(dur) = args.duration {
            if !args.json {
                eprintln!(
                    "Recording (16000 Hz, 16-bit mono, streaming live) for {:.1}s...",
                    dur
                );
            }
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs_f64(dur.max(0.1))).await;
                trigger_flag.store(true, Ordering::Relaxed);
            });
        } else {
            if !args.json {
                eprintln!(
                    "Recording (16000 Hz, 16-bit mono, streaming live)... Press Enter to stop."
                );
            }
            tokio::spawn(async move {
                let mut stdin = BufReader::new(tokio::io::stdin());
                let mut line = String::new();
                let _ = stdin.read_line(&mut line).await;
                trigger_flag.store(true, Ordering::Relaxed);
            });
        }
    }

    let (live_tx, mut live_rx) = mpsc::unbounded_channel::<LiveUpdate>();
    let show_live = !args.json && !args.no_live;
    let live_printer = tokio::spawn(async move {
        let mut last_width = 0usize;
        while let Some(ev) = live_rx.recv().await {
            match ev {
                LiveUpdate::Partial(text) if show_live => {
                    let line = format_live_line(&text);
                    let width = line.chars().count();
                    let pad = last_width.saturating_sub(width);
                    eprint!("\r{line}{}", " ".repeat(pad));
                    let _ = io::stderr().flush();
                    last_width = width;
                }
                LiveUpdate::Partial(_) => {}
                LiveUpdate::Committing => clear_live_line(&mut last_width),
            }
        }
        clear_live_line(&mut last_width);
    });

    let app_cfg = AppConfig::load();
    let cfg = DictationConfig {
        langs: args.lang.clone(),
        raw_only: args.raw,
        use_http: args.http,
        wav_save_path,
        input_file: args.file.clone(),
        extra_words: Vec::new(),
        input_device: app_cfg.input_device,
        app_context: None,
    };

    let result = dictation::run_dictation_session(
        creds,
        &cfg,
        stop_flag,
        None,
        None,
        show_live.then_some(live_tx),
        channel_task,
    )
    .await;
    let _ = live_printer.await;
    result
}

fn is_cli_mode(args: &Args) -> bool {
    matches!(
        args.command,
        Some(
            Command::Dictate
                | Command::Mcp
                | Command::Meeting { .. }
                | Command::Dict { .. }
                | Command::Calendar { .. }
                | Command::Config { .. }
                | Command::Audio
                | Command::History { .. }
                | Command::Ctl { .. }
                | Command::Login { .. }
                | Command::Refresh
                | Command::Token
        )
    ) || args.file.is_some()
        || args.duration.is_some()
        || args.out.is_some()
        || args.no_save
        || args.no_live
        || args.json
}

fn exit_err(e: impl std::fmt::Display) -> ! {
    eprintln!("Error: {e}");
    std::process::exit(1);
}

fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args
        .iter()
        .any(|a| a == "-h" || a == "--help" || a == "-V" || a == "--version")
    {
        platform::attach_parent_console();
    }

    let args = Args::parse();
    let session_paths = auth::resolve_session_paths(args.session.as_deref());

    if matches!(args.command, Some(Command::Mcp)) {
        // Minimal single-threaded runtime: zero GUI, zero audio, zero console attach interference.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("Failed to create Tokio runtime");
        if let Err(e) = rt.block_on(mcp::run_stdio_server()) {
            exit_err(e);
        }
        return;
    }

    if !is_cli_mode(&args) {
        let _instance_guard = match platform::acquire_single_instance_guard() {
            Some(g) => g,
            None => return,
        };

        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("Failed to create Tokio runtime"),
        );

        let initial_creds = rt
            .block_on(auth::load_or_refresh_from_paths(&session_paths))
            .ok();
        if let Err(err) = overlay::run_overlay(
            rt,
            session_paths,
            initial_creds,
            args.lang,
            args.raw,
            args.http,
        ) {
            exit_err(err);
        }
        return;
    }

    platform::attach_parent_console();

    if let Some(Command::Ctl { ref action, ref title }) = args.command {
        let req = match action.as_str() {
            "toggle" => IpcRequest::ToggleDictation,
            "push-start" => IpcRequest::StartPushToTalk,
            "push-stop" => IpcRequest::StopPushToTalk,
            "rewrite-start" => IpcRequest::StartRewrite,
            "rewrite-stop" => IpcRequest::StopRewrite,
            "meeting-start" => IpcRequest::StartMeeting {
                title: title.clone(),
            },
            "meeting-stop" => IpcRequest::StopMeeting,
            "meeting-toggle" => IpcRequest::ToggleMeeting,
            "bookmark" => IpcRequest::BookmarkMeeting,
            _ => IpcRequest::GetStatus,
        };
        match platform::send_ipc_command(&req) {
            Ok(resp) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.message)
                );
                if !resp.ok {
                    std::process::exit(1);
                }
            }
            Err(e) => exit_err(e),
        }
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to create Tokio runtime");

    rt.block_on(async move {
        let session_path = &session_paths.primary;
        match args.command {
            Some(Command::Login { no_browser }) => {
                match auth::device_login(session_path, no_browser).await {
                    Ok(creds) => {
                        auth::sync_mirrors(&session_paths);
                        eprintln!("Signed in successfully.");
                        print_creds(&creds, session_path, args.json);
                    }
                    Err(e) => exit_err(e),
                }
                return;
            }
            Some(Command::Refresh) => {
                let current = auth::load_or_refresh_from_paths(&session_paths)
                    .await
                    .unwrap_or_else(|e| exit_err(e));
                match auth::refresh_workos_session(session_path, &current).await {
                    Ok(updated) => {
                        auth::sync_mirrors(&session_paths);
                        eprintln!("Token refreshed.");
                        print_creds(&updated, session_path, args.json);
                    }
                    Err(e) => exit_err(e),
                }
                return;
            }
            Some(Command::Token) => {
                match auth::load_or_refresh_from_paths(&session_paths).await {
                    Ok(creds) => print_creds(&creds, session_path, args.json),
                    Err(e) => exit_err(e),
                }
                return;
            }
            Some(Command::Dict { action }) => {
                let mut dict = DictionaryConfig::load();
                match action {
                    DictAction::List => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&dict).unwrap_or_else(|_| "{}".to_string())
                        );
                    }
                    DictAction::Add { word, star } => {
                        dict.add_word(&word, star);
                        dict.save().unwrap_or_else(|e| exit_err(e));
                        println!("Added '{word}' to dictionary.");
                    }
                    DictAction::Remove { word } => {
                        if dict.remove_word(&word) {
                            dict.save().unwrap_or_else(|e| exit_err(e));
                            println!("Removed '{word}'.");
                        } else {
                            println!("'{word}' not found.");
                        }
                    }
                    DictAction::Replace { from, to } => {
                        dict.add_replacement(&from, &to);
                        dict.save().unwrap_or_else(|e| exit_err(e));
                        println!("Added replacement: '{from}' -> '{to}'.");
                    }
                    DictAction::Snippet { trigger, expansion } => {
                        dict.add_snippet(&trigger, &expansion);
                        dict.save().unwrap_or_else(|e| exit_err(e));
                        println!("Added snippet: '{trigger}' -> '{expansion}'.");
                    }
                }
                return;
            }
            Some(Command::Audio) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "input_devices": audio::list_input_devices(),
                        "loopback_devices": audio::list_loopback_devices(),
                    }))
                    .unwrap_or_else(|_| "{}".to_string())
                );
                return;
            }
            Some(Command::History { limit, search }) => {
                let items = match search {
                    Some(q) => history::search_dictations_from(&history::history_path(), &q, limit),
                    None => history::recent_dictations(limit),
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).unwrap_or_else(|_| "[]".to_string())
                );
                return;
            }
            Some(Command::Config {
                meetings_dir,
                add_ics,
                input_device,
                loopback_device,
                dictation_hotkey,
                rewrite_hotkey,
                meeting_hotkey,
                bookmark_hotkey,
                autostart,
                no_loopback,
                loopback,
                save_audio,
                no_save_audio,
                type_to_paste,
                no_type_to_paste,
            }) => {
                let mut cfg = AppConfig::load();
                let mut changed = false;
                if let Some(d) = meetings_dir {
                    cfg.meetings_dir = Some(d);
                    changed = true;
                }
                if let Some(url) = add_ics {
                    if !cfg.calendar_ics_urls.contains(&url) {
                        cfg.calendar_ics_urls.push(url);
                    }
                    changed = true;
                }
                if let Some(dev) = input_device {
                    cfg.input_device = (!dev.trim().is_empty()).then_some(dev);
                    changed = true;
                }
                if let Some(dev) = loopback_device {
                    cfg.loopback_device = (!dev.trim().is_empty()).then_some(dev);
                    changed = true;
                }
                if let Some(hk) = dictation_hotkey {
                    if config::HotkeySpec::parse(&hk).is_none() {
                        exit_err(format!("Invalid hotkey syntax: {hk}"));
                    }
                    cfg.dictation_hotkey = hk;
                    changed = true;
                }
                if let Some(hk) = rewrite_hotkey {
                    if config::HotkeySpec::parse(&hk).is_none() {
                        exit_err(format!("Invalid hotkey syntax: {hk}"));
                    }
                    cfg.rewrite_hotkey = hk;
                    changed = true;
                }
                if let Some(hk) = meeting_hotkey {
                    if config::HotkeySpec::parse(&hk).is_none() {
                        exit_err(format!("Invalid hotkey syntax: {hk}"));
                    }
                    cfg.meeting_hotkey = hk;
                    changed = true;
                }
                if let Some(hk) = bookmark_hotkey {
                    if config::HotkeySpec::parse(&hk).is_none() {
                        exit_err(format!("Invalid hotkey syntax: {hk}"));
                    }
                    cfg.bookmark_hotkey = hk;
                    changed = true;
                }
                if let Some(enable) = autostart {
                    platform::set_autostart(enable).unwrap_or_else(|e| exit_err(e));
                    cfg.autostart = Some(enable);
                    changed = true;
                }
                if no_loopback {
                    cfg.capture_loopback = false;
                    changed = true;
                } else if loopback {
                    cfg.capture_loopback = true;
                    changed = true;
                }
                if save_audio {
                    cfg.save_meeting_audio = true;
                    changed = true;
                } else if no_save_audio {
                    cfg.save_meeting_audio = false;
                    changed = true;
                }
                if type_to_paste {
                    cfg.type_to_paste = true;
                    changed = true;
                } else if no_type_to_paste {
                    cfg.type_to_paste = false;
                    changed = true;
                }
                if changed {
                    cfg.save().unwrap_or_else(|e| exit_err(e));
                    let _ = platform::send_ipc_command(&IpcRequest::ReloadConfig);
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&cfg).unwrap_or_else(|_| "{}".to_string())
                );
                return;
            }
            Some(Command::Autostart { mode }) => {
                match mode.as_str() {
                    "on" => {
                        platform::set_autostart(true).unwrap_or_else(|e| exit_err(e));
                        let mut cfg = AppConfig::load();
                        cfg.autostart = Some(true);
                        cfg.save().unwrap_or_else(|e| exit_err(e));
                        let _ = platform::send_ipc_command(&IpcRequest::ReloadConfig);
                        println!("Autostart at login: enabled");
                    }
                    "off" => {
                        platform::set_autostart(false).unwrap_or_else(|e| exit_err(e));
                        let mut cfg = AppConfig::load();
                        cfg.autostart = Some(false);
                        cfg.save().unwrap_or_else(|e| exit_err(e));
                        let _ = platform::send_ipc_command(&IpcRequest::ReloadConfig);
                        println!("Autostart at login: disabled");
                    }
                    _ => {
                        let enabled = platform::is_autostart_enabled();
                        println!(
                            "Autostart at login: {}",
                            if enabled { "enabled" } else { "disabled" }
                        );
                    }
                }
                return;
            }
            Some(Command::Calendar { hours }) => {
                let cfg = AppConfig::load();
                match calendar::fetch_upcoming_events(&cfg, hours).await {
                    Ok(events) => println!(
                        "{}",
                        serde_json::to_string_pretty(&events).unwrap_or_else(|_| "[]".to_string())
                    ),
                    Err(e) => exit_err(e),
                }
                return;
            }
            Some(Command::Meeting { action }) => {
                let mut cfg = AppConfig::load();
                let dir = cfg.effective_meetings_dir();
                match action {
                    MeetingAction::Stop => match platform::send_ipc_command(&IpcRequest::StopMeeting) {
                        Ok(r) => println!("{}", r.message),
                        Err(e) => exit_err(e),
                    },
                    MeetingAction::Status => match platform::send_ipc_command(&IpcRequest::GetStatus) {
                        Ok(r) => println!(
                            "{}",
                            serde_json::to_string_pretty(&r).unwrap_or_else(|_| r.message)
                        ),
                        Err(e) => exit_err(e),
                    },
                    MeetingAction::List { limit, query } => {
                        let list = meetings::list_meetings(&dir, limit, query.as_deref())
                            .unwrap_or_else(|e| exit_err(e));
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_string())
                        );
                    }
                    MeetingAction::Show { id, tail } => {
                        let md = meetings::read_meeting_markdown(&dir, &id, tail)
                            .unwrap_or_else(|e| exit_err(e));
                        print!("{md}");
                    }
                    MeetingAction::Search { query, limit } => {
                        let hits = meetings::search_meetings(&dir, &query, limit)
                            .unwrap_or_else(|e| exit_err(e));
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&hits).unwrap_or_else(|_| "[]".to_string())
                        );
                    }
                    MeetingAction::Note { id, text } => {
                        let resolved = if id.eq_ignore_ascii_case("latest") {
                            meetings::resolve_latest_meeting_id(&dir).unwrap_or_else(|e| exit_err(e))
                        } else {
                            id
                        };
                        let path = meetings::append_note(&dir, &resolved, "note", &text)
                            .unwrap_or_else(|e| exit_err(e));
                        println!("Updated {}", path.display());
                    }
                    MeetingAction::RenameSpeaker { id, from, to } => {
                        let resolved = if id.eq_ignore_ascii_case("latest") {
                            meetings::resolve_latest_meeting_id(&dir).unwrap_or_else(|e| exit_err(e))
                        } else {
                            id
                        };
                        let path = meetings::rename_speaker(&dir, &resolved, &from, &to)
                            .unwrap_or_else(|e| exit_err(e));
                        println!("Updated {}", path.display());
                    }
                    MeetingAction::Summarize { id } => {
                        match summarizer::summarize_meeting(&cfg, &id).await {
                            Ok(s) => println!("{s}"),
                            Err(e) => exit_err(e),
                        }
                    }
                    MeetingAction::Ask { question } => {
                        match summarizer::ask_meetings(&cfg, &question).await {
                            Ok(a) => println!("{a}"),
                            Err(e) => exit_err(e),
                        }
                    }
                    MeetingAction::Bookmark { id, label } => {
                        let resolved = if id.eq_ignore_ascii_case("latest") {
                            meetings::resolve_latest_meeting_id(&dir).unwrap_or_else(|e| exit_err(e))
                        } else {
                            id
                        };
                        let path = meetings::append_bookmark(&dir, &resolved, 0, label.as_deref())
                            .unwrap_or_else(|e| exit_err(e));
                        println!("Bookmarked in {}", path.display());
                    }
                    MeetingAction::Export { id, format } => {
                        let out = meetings::export_subtitles(&dir, &id, &format)
                            .unwrap_or_else(|e| exit_err(e));
                        print!("{out}");
                    }
                    MeetingAction::Start {
                        title,
                        overlay,
                        no_loopback,
                        save_audio,
                    } => {
                        if overlay {
                            match platform::send_ipc_command(&IpcRequest::StartMeeting { title }) {
                                Ok(r) => println!("{}", r.message),
                                Err(e) => exit_err(e),
                            }
                            return;
                        }
                        if no_loopback {
                            cfg.capture_loopback = false;
                        }
                        if save_audio {
                            cfg.save_meeting_audio = true;
                        }
                        let creds = auth::load_or_refresh_from_paths(&session_paths)
                            .await
                            .unwrap_or_else(|e| exit_err(e));
                        let (meta, out_md) = meetings::prepare_meeting(&cfg, title)
                            .await
                            .unwrap_or_else(|e| exit_err(e));
                        eprintln!(
                            "Recording meeting '{}' -> {}\nPress Enter to stop.",
                            meta.title,
                            out_md.display()
                        );
                        let stop_flag = Arc::new(AtomicBool::new(false));
                        let trigger = stop_flag.clone();
                        tokio::spawn(async move {
                            let mut stdin = BufReader::new(tokio::io::stdin());
                            let mut line = String::new();
                            let _ = stdin.read_line(&mut line).await;
                            trigger.store(true, Ordering::Relaxed);
                        });
                        let ctrl = Arc::new(meetings::ActiveMeetingController {
                            id: meta.id.clone(),
                            title: meta.title.clone(),
                            md_path: out_md.clone(),
                            started_at: Instant::now(),
                            stop_flag,
                            segments_written: Arc::new(AtomicU64::new(0)),
                            loopback_active: Arc::new(AtomicBool::new(false)),
                        });
                        let (seg_tx, mut seg_rx) = mpsc::unbounded_channel::<(String, String)>();
                        let printer = tokio::spawn(async move {
                            while let Some((spk, txt)) = seg_rx.recv().await {
                                println!("[{spk}] {txt}");
                            }
                        });
                        let res = meetings::run_meeting_session(
                            session_paths,
                            creds,
                            cfg,
                            meta,
                            args.lang,
                            args.raw,
                            args.http,
                            None,
                            ctrl,
                            Some(seg_tx),
                        )
                        .await;
                        let _ = printer.await;
                        match res {
                            Ok(p) => eprintln!("Meeting saved: {}", p.display()),
                            Err(e) => exit_err(e),
                        }
                    }
                }
                return;
            }
            Some(Command::Overlay) | Some(Command::Dictate) | None => {}
            _ => {}
        }

        let creds = match auth::load_or_refresh_from_paths(&session_paths).await {
            Ok(c) => c,
            Err(e) => exit_err(e),
        };

        let channel_task = if !args.http {
            Some(tokio::spawn(dictation::connect_grpc_channel()))
        } else {
            None
        };

        match run_cli_dictation(&creds, &args, channel_task).await {
            Ok((summary, raw_http_json)) => {
                config::save_last_dictation(&summary.text);
                history::append_dictation(&summary.text, None);
                if args.json {
                    if let Some(j) = raw_http_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&j).unwrap_or_else(|_| "{}".to_string())
                        );
                    } else {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&summary)
                                .unwrap_or_else(|_| "{}".to_string())
                        );
                    }
                } else {
                    println!("{}", summary.text);
                    eprintln!(
                        "[{} | status: {} | commit->result: {}ms{}]",
                        summary.transport,
                        summary.status,
                        summary.client_commit_to_result_ms,
                        summary
                            .server_total_ms
                            .map(|ms| format!(" | server: {ms}ms"))
                            .unwrap_or_default()
                    );
                }
            }
            Err(e) => {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
    });
}
