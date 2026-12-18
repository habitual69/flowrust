//! Cross-platform desktop integration: floating overlay, configurable global push-to-talk,
//! active-app context, selection capture, autostart, system tray, clipboard + auto-paste, and IPC.

use crate::meetings::LiveMeetingStatus;
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::sync::{mpsc as std_mpsc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformEvent {
    StartPushToTalk,
    StopPushToTalk,
    StartRewritePushToTalk,
    StopRewritePushToTalk,
    ToggleDictation,
    ToggleMeeting,
    StartMeeting(Option<String>),
    StopMeeting,
    BookmarkMeeting,
    ToggleAutoPaste,
    ToggleTypeToPaste,
    ToggleLivePreview,
    ToggleMeetingDrawer,
    ToggleSoundFeedback,
    ToggleAutostart,
    SetLanguage(String),
    CopyLastTranscript,
    CopyHistoryItem(String),
    ReloadConfig,
    ResetPosition,
    Reauthenticate,
    Quit,
}

#[derive(Debug, Clone, Copy)]
pub struct LogicalRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    StartMeeting { title: Option<String> },
    StopMeeting,
    ToggleMeeting,
    BookmarkMeeting,
    ToggleDictation,
    StartPushToTalk,
    StopPushToTalk,
    StartRewrite,
    StopRewrite,
    ReloadConfig,
    GetStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub message: String,
    pub meeting: Option<LiveMeetingStatus>,
}

static EVENT_TX: Mutex<Option<(std_mpsc::Sender<PlatformEvent>, egui::Context)>> = Mutex::new(None);
static LIVE_MEETING: Mutex<Option<LiveMeetingStatus>> = Mutex::new(None);

pub(crate) fn set_event_channel(tx: std_mpsc::Sender<PlatformEvent>, ctx: egui::Context) {
    if let Ok(mut guard) = EVENT_TX.lock() {
        *guard = Some((tx, ctx));
    }
}

pub(crate) fn emit_event(ev: PlatformEvent) {
    if let Ok(guard) = EVENT_TX.lock() {
        if let Some((ref tx, ref ctx)) = *guard {
            let _ = tx.send(ev);
            ctx.request_repaint();
        }
    }
}

pub fn update_live_meeting_status(status: Option<LiveMeetingStatus>) {
    if let Ok(mut guard) = LIVE_MEETING.lock() {
        *guard = status;
    }
}

pub fn current_live_meeting_status() -> Option<LiveMeetingStatus> {
    LIVE_MEETING.lock().ok().and_then(|g| g.clone())
}

pub(crate) fn handle_ipc_request(req: IpcRequest) -> IpcResponse {
    match req {
        IpcRequest::StartMeeting { title } => {
            let status = current_live_meeting_status();
            if status.as_ref().is_some_and(|s| s.active) {
                return IpcResponse {
                    ok: false,
                    message: "A meeting recording is already active.".to_string(),
                    meeting: status,
                };
            }
            emit_event(PlatformEvent::StartMeeting(title));
            IpcResponse {
                ok: true,
                message: "Starting meeting recording.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::StopMeeting => {
            let status = current_live_meeting_status();
            if !status.as_ref().is_some_and(|s| s.active) {
                return IpcResponse {
                    ok: false,
                    message: "No meeting recording is currently active.".to_string(),
                    meeting: status,
                };
            }
            emit_event(PlatformEvent::StopMeeting);
            IpcResponse {
                ok: true,
                message: "Stopping meeting recording.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::ToggleMeeting => {
            emit_event(PlatformEvent::ToggleMeeting);
            IpcResponse {
                ok: true,
                message: "Toggled meeting recording.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::BookmarkMeeting => {
            emit_event(PlatformEvent::BookmarkMeeting);
            IpcResponse {
                ok: true,
                message: "Bookmarked moment.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::ToggleDictation => {
            emit_event(PlatformEvent::ToggleDictation);
            IpcResponse {
                ok: true,
                message: "Toggled dictation.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::StartPushToTalk => {
            emit_event(PlatformEvent::StartPushToTalk);
            IpcResponse {
                ok: true,
                message: "Started push-to-talk.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::StopPushToTalk => {
            emit_event(PlatformEvent::StopPushToTalk);
            IpcResponse {
                ok: true,
                message: "Stopped push-to-talk.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::StartRewrite => {
            emit_event(PlatformEvent::StartRewritePushToTalk);
            IpcResponse {
                ok: true,
                message: "Started voice rewrite.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::StopRewrite => {
            emit_event(PlatformEvent::StopRewritePushToTalk);
            IpcResponse {
                ok: true,
                message: "Stopped voice rewrite.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::ReloadConfig => {
            emit_event(PlatformEvent::ReloadConfig);
            IpcResponse {
                ok: true,
                message: "Reloaded config and hotkeys.".to_string(),
                meeting: current_live_meeting_status(),
            }
        }
        IpcRequest::GetStatus => IpcResponse {
            ok: true,
            message: "ok".to_string(),
            meeting: current_live_meeting_status(),
        },
    }
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(windows))]
mod unix;
#[cfg(not(windows))]
pub use unix::*;
