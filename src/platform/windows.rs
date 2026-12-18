//! Windows platform integration: non-activating always-on-top overlay, hit regions,
//! configurable global push-to-talk + rewrite + meeting hotkeys, active-app context,
//! selection copy, autostart registry key, system tray + submenus, clipboard, and Named Pipe IPC.

use super::{
    emit_event, handle_ipc_request, set_event_channel, IpcRequest, IpcResponse, LogicalRect,
    PlatformEvent,
};
use crate::config::{AppConfig, HotkeyKey, HotkeySpec};
use crate::dictation::AppContextInfo;
use crate::history;
use eframe::egui;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::{mpsc as std_mpsc, Mutex};

pub type Handle = *mut c_void;
pub type Hwnd = isize;

const PIPE_NAME: &str = r"\\.\pipe\WisprFlowCLI";
const INVALID_HANDLE_VALUE: isize = -1;
const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
const PIPE_WAIT: u32 = 0x0000_0000;
const ERROR_PIPE_CONNECTED: u32 = 535;

const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
const ERROR_ALREADY_EXISTS: u32 = 183;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
const KEY_READ: u32 = 0x0002_0019;
const KEY_WOW64_64KEY: u32 = 0x0100;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x01;
const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const AUTOSTART_VALUE_NAME: &str = "WisprFlowCLI";

const GWL_EXSTYLE: i32 = -20;
const GWLP_WNDPROC: i32 = -4;

const WS_EX_TOPMOST: isize = 0x0000_0008;
const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
const WS_EX_APPWINDOW: isize = 0x0004_0000;
const WS_EX_NOACTIVATE: isize = 0x0800_0000;

const HWND_TOPMOST: Hwnd = -1;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_FRAMECHANGED: u32 = 0x0020;

const WM_MOUSEACTIVATE: u32 = 0x0021;
const MA_NOACTIVATE: isize = 3;

const SPI_GETWORKAREA: u32 = 0x0030;
const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;

const INPUT_KEYBOARD: u32 = 1;
const KEYEVENTF_KEYUP: u32 = 0x0002;
const KEYEVENTF_UNICODE: u32 = 0x0004;
const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LWIN: u16 = 0x5B;
const VK_RWIN: u16 = 0x5C;
const VK_SPACE: u32 = 0x20;
const VK_RETURN: u32 = 0x0D;
const VK_TAB: u32 = 0x09;
const VK_C: u16 = 0x43;
const VK_V: u16 = 0x56;

const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const MOD_NOREPEAT: u32 = 0x4000;

const WM_DESTROY: u32 = 0x0002;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_HOTKEY: u32 = 0x0312;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_USER: u32 = 0x0400;
const WM_APP: u32 = 0x8000;

const WM_TRAY_CALLBACK: u32 = WM_USER + 42;
const WM_APP_SHOW_MENU: u32 = WM_APP + 1;
const WM_APP_UPDATE_TIP: u32 = WM_APP + 2;
const WM_APP_EXIT_TRAY: u32 = WM_APP + 3;
const WM_APP_RELOAD_HOTKEYS: u32 = WM_APP + 4;

const NIM_ADD: u32 = 0x0000_0000;
const NIM_MODIFY: u32 = 0x0000_0001;
const NIM_DELETE: u32 = 0x0000_0002;
const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;

const TPM_RIGHTALIGN: u32 = 0x0008;
const TPM_BOTTOMALIGN: u32 = 0x0020;
const TPM_RIGHTBUTTON: u32 = 0x0002;

const MF_STRING: u32 = 0x0000_0000;
const MF_CHECKED: u32 = 0x0000_0008;
const MF_POPUP: u32 = 0x0000_0010;
const MF_SEPARATOR: u32 = 0x0000_0800;

const CMD_TOGGLE: usize = 1001;
const CMD_MEETING: usize = 1002;
const CMD_BOOKMARK: usize = 1003;
const CMD_MEETING_DRAWER: usize = 1004;
const CMD_AUTOPASTE: usize = 1005;
const CMD_LIVE_PREVIEW: usize = 1006;
const CMD_SOUND: usize = 1007;
const CMD_AUTOSTART: usize = 1008;
const CMD_COPY_LAST: usize = 1009;
const CMD_RESET_POS: usize = 1010;
const CMD_REAUTH: usize = 1011;
const CMD_QUIT: usize = 1012;
const CMD_TYPE_TO_PASTE: usize = 1013;
const CMD_LANG_BASE: usize = 1100;
const CMD_HIST_BASE: usize = 1200;

const LANG_OPTIONS: [(&str, &str); 7] = [
    ("en", "English (en)"),
    ("auto", "Auto / Multilingual"),
    ("es", "Spanish (es)"),
    ("fr", "French (fr)"),
    ("de", "German (de)"),
    ("hi", "Hindi (hi)"),
    ("ja", "Japanese (ja)"),
];

const HOTKEY_DICTATION_ID: i32 = 1;
const HOTKEY_REWRITE_ID: i32 = 2;
const HOTKEY_MEETING_ID: i32 = 3;
const HOTKEY_BOOKMARK_ID: i32 = 4;

const PTT_POLL_TIMER_ID: usize = 1;
const PTT_POLL_INTERVAL_MS: u32 = 15;

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: Handle,
    h_icon: Handle,
    h_cursor: Handle,
    hbr_background: Handle,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: Handle,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
    l_private: u32,
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    h_wnd: Hwnd,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: Handle,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_version_or_timeout: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: [u8; 16],
    h_balloon_icon: Handle,
}

#[repr(C)]
struct KeybdInput {
    w_vk: u16,
    w_scan: u16,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
union InputUnion {
    ki: std::mem::ManuallyDrop<KeybdInput>,
    _padding: [u8; 32],
}

#[repr(C)]
struct Input {
    r#type: u32,
    u: InputUnion,
}

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct IconInfo {
    f_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: Handle,
    hbm_color: Handle,
}

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "kernel32")]
extern "system" {
    fn AttachConsole(dw_process_id: u32) -> i32;
    fn CreateMutexW(
        lp_mutex_attributes: *mut c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> Handle;
    fn CloseHandle(h_object: Handle) -> i32;
    fn GetLastError() -> u32;
    fn GetModuleHandleW(lp_module_name: *const u16) -> Handle;
    fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> Handle;
    fn GlobalFree(h_mem: Handle) -> Handle;
    fn LocalFree(h_mem: Handle) -> Handle;
    fn GlobalLock(h_mem: Handle) -> *mut c_void;
    fn GlobalUnlock(h_mem: Handle) -> i32;
    fn GetVolumeInformationW(
        lp_root_path_name: *const u16,
        lp_volume_name_buffer: *mut u16,
        n_volume_name_size: u32,
        lp_volume_serial_number: *mut u32,
        lp_maximum_component_length: *mut u32,
        lp_file_system_flags: *mut u32,
        lp_file_system_name_buffer: *mut u16,
        n_file_system_name_size: u32,
    ) -> i32;
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> Handle;
    fn QueryFullProcessImageNameW(
        h_process: Handle,
        dw_flags: u32,
        lp_exe_name: *mut u16,
        lpdw_size: *mut u32,
    ) -> i32;
    fn CreateNamedPipeW(
        lp_name: *const u16,
        dw_open_mode: u32,
        dw_pipe_mode: u32,
        n_max_instances: u32,
        n_out_buffer_size: u32,
        n_in_buffer_size: u32,
        n_default_time_out: u32,
        lp_security_attributes: *mut c_void,
    ) -> Handle;
    fn ConnectNamedPipe(h_named_pipe: Handle, lp_overlapped: *mut c_void) -> i32;
    fn DisconnectNamedPipe(h_named_pipe: Handle) -> i32;
    fn ReadFile(
        h_file: Handle,
        lp_buffer: *mut c_void,
        n_number_of_bytes_to_read: u32,
        lp_number_of_bytes_read: *mut u32,
        lp_overlapped: *mut c_void,
    ) -> i32;
    fn WriteFile(
        h_file: Handle,
        lp_buffer: *const c_void,
        n_number_of_bytes_to_write: u32,
        lp_number_of_bytes_written: *mut u32,
        lp_overlapped: *mut c_void,
    ) -> i32;
    fn FlushFileBuffers(h_file: Handle) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn GetWindowLongPtrW(h_wnd: Hwnd, n_index: i32) -> isize;
    fn SetWindowLongPtrW(h_wnd: Hwnd, n_index: i32, dw_new_long: isize) -> isize;
    fn CallWindowProcW(
        lp_prev_wnd_func: isize,
        h_wnd: Hwnd,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize;
    fn SetWindowPos(
        h_wnd: Hwnd,
        h_wnd_insert_after: Hwnd,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: u32,
    ) -> i32;
    fn SetWindowRgn(h_wnd: Hwnd, h_rgn: Handle, b_redraw: i32) -> i32;
    fn SystemParametersInfoW(
        ui_action: u32,
        ui_param: u32,
        pv_param: *mut c_void,
        f_win_ini: u32,
    ) -> i32;
    fn GetSystemMetrics(n_index: i32) -> i32;
    fn GetDpiForSystem() -> u32;
    fn GetCursorPos(lp_point: *mut Point) -> i32;
    fn GetWindowRect(h_wnd: Hwnd, lp_rect: *mut Rect) -> i32;
    fn GetForegroundWindow() -> Hwnd;
    fn GetWindowTextW(h_wnd: Hwnd, lp_string: *mut u16, n_max_count: i32) -> i32;
    fn GetWindowThreadProcessId(h_wnd: Hwnd, lpdw_process_id: *mut u32) -> u32;
    fn OpenClipboard(h_wnd_new_owner: Hwnd) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(u_format: u32, h_mem: Handle) -> Handle;
    fn GetClipboardData(u_format: u32) -> Handle;
    fn GetClipboardSequenceNumber() -> u32;
    fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
    fn GetAsyncKeyState(v_key: i32) -> i16;
    fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: Hwnd,
        h_menu: Handle,
        h_instance: Handle,
        lp_param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(h_wnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> isize;
    fn DestroyWindow(h_wnd: Hwnd) -> i32;
    fn GetMessageW(
        lp_msg: *mut Msg,
        h_wnd: Hwnd,
        w_msg_filter_min: u32,
        w_msg_filter_max: u32,
    ) -> i32;
    fn TranslateMessage(lp_msg: *const Msg) -> i32;
    fn DispatchMessageW(lp_msg: *const Msg) -> isize;
    fn PostMessageW(h_wnd: Hwnd, msg: u32, w_param: usize, l_param: isize) -> i32;
    fn PostQuitMessage(n_exit_code: i32);
    fn RegisterHotKey(h_wnd: Hwnd, id: i32, fs_modifiers: u32, vk: u32) -> i32;
    fn UnregisterHotKey(h_wnd: Hwnd, id: i32) -> i32;
    fn SetTimer(
        h_wnd: Hwnd,
        n_id_event: usize,
        u_elapse: u32,
        lp_timer_func: *const c_void,
    ) -> usize;
    fn KillTimer(h_wnd: Hwnd, u_id_event: usize) -> i32;
    fn CreatePopupMenu() -> Handle;
    fn AppendMenuW(
        h_menu: Handle,
        u_flags: u32,
        u_id_new_item: usize,
        lp_new_item: *const u16,
    ) -> i32;
    fn TrackPopupMenu(
        h_menu: Handle,
        u_flags: u32,
        x: i32,
        y: i32,
        n_reserved: i32,
        h_wnd: Hwnd,
        prc_rect: *const Rect,
    ) -> i32;
    fn DestroyMenu(h_menu: Handle) -> i32;
    fn SetForegroundWindow(h_wnd: Hwnd) -> i32;
    fn CreateIconIndirect(piconinfo: *const IconInfo) -> Handle;
    fn DestroyIcon(h_icon: Handle) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> Handle;
    fn CombineRgn(hrgn_dst: Handle, hrgn_src1: Handle, hrgn_src2: Handle, i_mode: i32) -> i32;
    fn CreateDIBSection(
        hdc: Handle,
        pbmi: *const BitmapInfoHeader,
        usage: u32,
        ppv_bits: *mut *mut c_void,
        h_section: Handle,
        offset: u32,
    ) -> Handle;
    fn CreateBitmap(
        n_width: i32,
        n_height: i32,
        n_planes: u32,
        n_bit_count: u32,
        lp_bits: *const c_void,
    ) -> Handle;
    fn DeleteObject(ho: Handle) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        p_data_in: *const DataBlob,
        sz_data_descr: *const u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        p_data_in: *const DataBlob,
        ppsz_data_descr: *mut *mut u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        h_key: isize,
        lp_sub_key: *const u16,
        ul_options: u32,
        sam_desired: u32,
        phk_result: *mut isize,
    ) -> i32;
    fn RegQueryValueExW(
        h_key: isize,
        lp_value_name: *const u16,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        h_key: isize,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(h_key: isize, lp_value_name: *const u16) -> i32;
    fn RegCloseKey(h_key: isize) -> i32;
}

static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static OVERLAY_NOACTIVATE: AtomicBool = AtomicBool::new(true);
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

static TRAY_ACTIVE: AtomicBool = AtomicBool::new(false);
static TRAY_MEETING_ACTIVE: AtomicBool = AtomicBool::new(false);
static TRAY_MEETING_DRAWER: AtomicBool = AtomicBool::new(false);
static TRAY_AUTOPASTE: AtomicBool = AtomicBool::new(true);
static TRAY_TYPE_TO_PASTE: AtomicBool = AtomicBool::new(false);
static TYPING_LOCK: Mutex<()> = Mutex::new(());
static TRAY_LIVE_PREVIEW: AtomicBool = AtomicBool::new(true);
static TRAY_SOUND: AtomicBool = AtomicBool::new(true);
static TRAY_CALL_DETECTED: AtomicBool = AtomicBool::new(false);
static TRAY_HAS_TRANSCRIPT: AtomicBool = AtomicBool::new(false);
static TRAY_STATUS: AtomicU8 = AtomicU8::new(0); // 0=idle, 1=listening, 2=processing, 3=meeting

static PTT_KIND: AtomicU8 = AtomicU8::new(0); // 0=none, 1=dictation, 2=rewrite
static ACTIVE_LANG: Mutex<String> = Mutex::new(String::new());
static RECENT_HISTORY_CACHE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static HOTKEY_STATE: Mutex<ActiveHotkeys> = Mutex::new(ActiveHotkeys::default_const());

#[derive(Clone, Copy)]
struct ActiveHotkeys {
    dictation: HotkeySpec,
    rewrite: HotkeySpec,
    meeting: HotkeySpec,
    bookmark: HotkeySpec,
}

impl ActiveHotkeys {
    const fn default_const() -> Self {
        Self {
            dictation: HotkeySpec {
                ctrl: true,
                shift: true,
                alt: false,
                key: HotkeyKey::Space,
            },
            rewrite: HotkeySpec {
                ctrl: true,
                shift: true,
                alt: false,
                key: HotkeyKey::Letter(b'E'),
            },
            meeting: HotkeySpec {
                ctrl: true,
                shift: true,
                alt: false,
                key: HotkeyKey::Letter(b'M'),
            },
            bookmark: HotkeySpec {
                ctrl: true,
                shift: true,
                alt: false,
                key: HotkeyKey::Letter(b'B'),
            },
        }
    }

    fn from_config(cfg: &AppConfig) -> Self {
        let def = Self::default_const();
        Self {
            dictation: HotkeySpec::parse(&cfg.dictation_hotkey).unwrap_or(def.dictation),
            rewrite: HotkeySpec::parse(&cfg.rewrite_hotkey).unwrap_or(def.rewrite),
            meeting: HotkeySpec::parse(&cfg.meeting_hotkey).unwrap_or(def.meeting),
            bookmark: HotkeySpec::parse(&cfg.bookmark_hotkey).unwrap_or(def.bookmark),
        }
    }
}

fn spec_to_win32(spec: HotkeySpec) -> (u32, u32) {
    let mut mods = MOD_NOREPEAT;
    if spec.ctrl {
        mods |= MOD_CONTROL;
    }
    if spec.shift {
        mods |= MOD_SHIFT;
    }
    if spec.alt {
        mods |= MOD_ALT;
    }
    let vk = match spec.key {
        HotkeyKey::Space => VK_SPACE,
        HotkeyKey::Enter => VK_RETURN,
        HotkeyKey::Tab => VK_TAB,
        HotkeyKey::Letter(b) => b as u32,
        HotkeyKey::Digit(d) => d as u32,
        HotkeyKey::Fn(n) => 0x6F + (n as u32), // VK_F1 = 0x70
    };
    (mods, vk)
}

fn is_hotkey_spec_down(spec: HotkeySpec) -> bool {
    let (_, vk) = spec_to_win32(spec);
    unsafe {
        if spec.ctrl && GetAsyncKeyState(VK_CONTROL as i32) >= 0 {
            return false;
        }
        if spec.shift && GetAsyncKeyState(VK_SHIFT as i32) >= 0 {
            return false;
        }
        if spec.alt && GetAsyncKeyState(VK_MENU as i32) >= 0 {
            return false;
        }
        GetAsyncKeyState(vk as i32) < 0
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: Hwnd,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    if msg == WM_MOUSEACTIVATE && OVERLAY_NOACTIVATE.load(Ordering::Relaxed) {
        return MA_NOACTIVATE;
    }
    let orig = ORIG_WNDPROC.load(Ordering::Relaxed);
    if orig != 0 {
        CallWindowProcW(orig, hwnd, msg, w_param, l_param)
    } else {
        DefWindowProcW(hwnd, msg, w_param, l_param)
    }
}

pub struct SingleInstanceGuard(Handle);
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

pub fn attach_parent_console() {
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn acquire_single_instance_guard() -> Option<SingleInstanceGuard> {
    let name = to_wide("Local\\WisprFlowEguiOverlayMutex");
    let h = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    if h.is_null() {
        return Some(SingleInstanceGuard(std::ptr::null_mut()));
    }
    let err = unsafe { GetLastError() };
    if err == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(h);
        }
        return None;
    }
    Some(SingleInstanceGuard(h))
}

pub fn active_window_context() -> Option<AppContextInfo> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg == 0 || fg == OVERLAY_HWND.load(Ordering::Relaxed) {
            return None;
        }
        let mut title_buf = [0u16; 256];
        let tlen = GetWindowTextW(fg, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = if tlen > 0 {
            String::from_utf16_lossy(&title_buf[..tlen as usize])
        } else {
            String::new()
        };

        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, &mut pid);
        let mut app_name = String::new();
        if pid != 0 {
            let hp = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !hp.is_null() {
                let mut path_buf = [0u16; 512];
                let mut sz = path_buf.len() as u32;
                if QueryFullProcessImageNameW(hp, 0, path_buf.as_mut_ptr(), &mut sz) != 0 && sz > 0
                {
                    let full = String::from_utf16_lossy(&path_buf[..sz as usize]);
                    app_name = std::path::Path::new(&full)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&full)
                        .to_string();
                }
                CloseHandle(hp);
            }
        }
        Some(AppContextInfo::from_foreground(app_name, title))
    }
}

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = 0isize;
        let subkey = to_wide(RUN_SUBKEY);
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let val_name = to_wide(AUTOSTART_VALUE_NAME);
        let mut typ = 0u32;
        let mut sz = 0u32;
        let rc = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            &mut typ,
            std::ptr::null_mut(),
            &mut sz,
        );
        RegCloseKey(hkey);
        rc == 0 && sz > 2
    }
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut hkey = 0isize;
        let subkey = to_wide(RUN_SUBKEY);
        let rc = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if rc != 0 {
            return Err(format!("Failed opening HKCU Run key (code {rc})"));
        }
        let val_name = to_wide(AUTOSTART_VALUE_NAME);
        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("current_exe failed: {e}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let wide = to_wide(&quoted);
            let byte_len = (wide.len() * 2) as u32;
            RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                wide.as_ptr().cast(),
                byte_len,
            )
        } else {
            let r = RegDeleteValueW(hkey, val_name.as_ptr());
            if r == 2 { 0 } else { r } // ERROR_FILE_NOT_FOUND is fine
        };
        RegCloseKey(hkey);
        if res == 0 {
            Ok(())
        } else {
            Err(format!("Registry update failed (code {res})"))
        }
    }
}

fn read_hklm_string(subkey_name: &str, value_name: &str) -> Option<String> {
    unsafe {
        let mut hkey = 0isize;
        let subkey = to_wide(subkey_name);
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        ) != 0
        {
            return None;
        }
        let val = to_wide(value_name);
        let mut typ = 0u32;
        let mut buf = [0u8; 512];
        let mut sz = buf.len() as u32;
        let rc = RegQueryValueExW(
            hkey,
            val.as_ptr(),
            std::ptr::null_mut(),
            &mut typ,
            buf.as_mut_ptr(),
            &mut sz,
        );
        RegCloseKey(hkey);
        if rc != 0 || sz < 2 || typ != REG_SZ {
            return None;
        }
        let words = (sz as usize / 2).min(buf.len() / 2);
        let u16s: Vec<u16> = buf[..words * 2]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        let s = String::from_utf16_lossy(&u16s).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Persistent machine + Windows account fingerprint used as key material for session sealing.
pub fn machine_key_material() -> Vec<u8> {
    let mut parts = Vec::with_capacity(128);
    parts.extend_from_slice(b"flowrust-win32-hw-v1|");
    if let Some(guid) = read_hklm_string(r"SOFTWARE\Microsoft\Cryptography", "MachineGuid") {
        parts.extend_from_slice(guid.as_bytes());
    }
    parts.push(b'|');
    unsafe {
        let root = to_wide("C:\\");
        let mut serial = 0u32;
        if GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            parts.extend_from_slice(&serial.to_le_bytes());
        }
    }
    parts.push(b'|');
    if let Ok(comp) = std::env::var("COMPUTERNAME") {
        parts.extend_from_slice(comp.as_bytes());
    }
    parts.push(b'|');
    if let Ok(user) = std::env::var("USERNAME") {
        parts.extend_from_slice(user.as_bytes());
    }
    parts
}

pub fn protect_local_secret(data: &[u8], entropy: &[u8]) -> Result<(Vec<u8>, &'static str), String> {
    let in_blob = DataBlob {
        cb_data: u32::try_from(data.len()).map_err(|_| "Secret too large for DPAPI".to_string())?,
        pb_data: data.as_ptr() as *mut u8,
    };
    let ent_blob = DataBlob {
        cb_data: u32::try_from(entropy.len())
            .map_err(|_| "Entropy too large for DPAPI".to_string())?,
        pb_data: entropy.as_ptr() as *mut u8,
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let descr = to_wide("FlowRust Session Vault");
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            descr.as_ptr(),
            &ent_blob,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pb_data.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!("Windows DPAPI encryption failed (code {err})"));
    }
    let slice =
        unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize) };
    let wrapped = slice.to_vec();
    unsafe {
        LocalFree(out_blob.pb_data.cast());
    }
    Ok((wrapped, "dpapi+hw-aead"))
}

pub fn unprotect_local_secret(
    blob: &[u8],
    entropy: &[u8],
    backend: &str,
) -> Result<Vec<u8>, String> {
    if backend != "dpapi+hw-aead" {
        return Err(format!(
            "Session was sealed on another platform backend ({backend}) and cannot be decrypted on Windows."
        ));
    }
    let in_blob = DataBlob {
        cb_data: u32::try_from(blob.len()).map_err(|_| "DPAPI payload too large".to_string())?,
        pb_data: blob.as_ptr() as *mut u8,
    };
    let ent_blob = DataBlob {
        cb_data: u32::try_from(entropy.len()).map_err(|_| "Entropy too large".to_string())?,
        pb_data: entropy.as_ptr() as *mut u8,
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            &ent_blob,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 || out_blob.pb_data.is_null() {
        return Err(
            "Failed to unlock session.json with Windows DPAPI (wrong machine or Windows user)."
                .to_string(),
        );
    }
    let slice =
        unsafe { std::slice::from_raw_parts_mut(out_blob.pb_data, out_blob.cb_data as usize) };
    let plain = slice.to_vec();
    slice.fill(0);
    unsafe {
        LocalFree(out_blob.pb_data.cast());
    }
    Ok(plain)
}

pub fn restrict_secret_file_permissions(_path: &Path) {}

pub fn primary_work_area_logical() -> LogicalRect {
    let mut rc = Rect::default();
    unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut rc as *mut Rect).cast(), 0);
    }
    let dpi = unsafe { GetDpiForSystem() };
    let scale = if dpi >= 96 { dpi as f32 / 96.0 } else { 1.0 };
    LogicalRect {
        left: rc.left as f32 / scale,
        top: rc.top as f32 / scale,
        width: (rc.right - rc.left).max(320) as f32 / scale,
        height: (rc.bottom - rc.top).max(240) as f32 / scale,
    }
}

pub fn virtual_screen_logical() -> LogicalRect {
    let (x, y, w, h, dpi) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            GetDpiForSystem(),
        )
    };
    if w <= 0 || h <= 0 {
        return primary_work_area_logical();
    }
    let scale = if dpi >= 96 { dpi as f32 / 96.0 } else { 1.0 };
    LogicalRect {
        left: x as f32 / scale,
        top: y as f32 / scale,
        width: w as f32 / scale,
        height: h as f32 / scale,
    }
}

pub fn cursor_pos_logical(ppp: f32) -> Option<(f32, f32)> {
    let mut pt = Point::default();
    let ok = unsafe { GetCursorPos(&mut pt) };
    if ok == 0 {
        return None;
    }
    let scale = ppp.max(0.5);
    Some((pt.x as f32 / scale, pt.y as f32 / scale))
}

pub fn window_rect_logical(hwnd: Hwnd, ppp: f32) -> Option<LogicalRect> {
    if hwnd == 0 {
        return None;
    }
    let mut wr = Rect::default();
    let ok = unsafe { GetWindowRect(hwnd, &mut wr) };
    if ok == 0 {
        return None;
    }
    let scale = ppp.max(0.5);
    Some(LogicalRect {
        left: wr.left as f32 / scale,
        top: wr.top as f32 / scale,
        width: (wr.right - wr.left).max(1) as f32 / scale,
        height: (wr.bottom - wr.top).max(1) as f32 / scale,
    })
}

pub fn set_window_pos_logical(hwnd: Hwnd, x: f32, y: f32, ppp: f32) {
    if hwnd == 0 {
        return;
    }
    let scale = ppp.max(0.5);
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            (x * scale).round() as i32,
            (y * scale).round() as i32,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

pub fn configure_overlay_hwnd(hwnd: Hwnd, no_activate: bool) {
    if hwnd == 0 {
        return;
    }
    OVERLAY_HWND.store(hwnd, Ordering::Relaxed);
    OVERLAY_NOACTIVATE.store(no_activate, Ordering::Relaxed);
    unsafe {
        let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        ex |= WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        ex &= !WS_EX_APPWINDOW;
        if no_activate {
            ex |= WS_EX_NOACTIVATE;
        } else {
            ex &= !WS_EX_NOACTIVATE;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);

        if ORIG_WNDPROC.load(Ordering::Relaxed) == 0 {
            let prev = SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                overlay_wnd_proc as *const () as isize,
            );
            ORIG_WNDPROC.store(prev, Ordering::Relaxed);
        }

        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

pub fn set_no_activate(no_activate: bool) {
    OVERLAY_NOACTIVATE.store(no_activate, Ordering::Relaxed);
    let hwnd = OVERLAY_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    unsafe {
        let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if no_activate {
            ex |= WS_EX_NOACTIVATE;
        } else {
            ex &= !WS_EX_NOACTIVATE;
        }
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
    }
}

pub fn set_pill_hit_region(
    hwnd: Hwnd,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let diam = (radius * 2).max(2);
        let rgn = CreateRoundRectRgn(left, top, right, bottom, diam, diam);
        if !rgn.is_null() && SetWindowRgn(hwnd, rgn, 1) == 0 {
            DeleteObject(rgn);
        }
    }
}

pub fn set_dual_pill_hit_region(
    hwnd: Hwnd,
    r1: (i32, i32, i32, i32, i32),
    r2: (i32, i32, i32, i32, i32),
) {
    if hwnd == 0 {
        return;
    }
    const RGN_OR: i32 = 2;
    unsafe {
        let d1 = (r1.4 * 2).max(2);
        let d2 = (r2.4 * 2).max(2);
        let rgn1 = CreateRoundRectRgn(r1.0, r1.1, r1.2, r1.3, d1, d1);
        let rgn2 = CreateRoundRectRgn(r2.0, r2.1, r2.2, r2.3, d2, d2);
        if !rgn1.is_null() && !rgn2.is_null() {
            CombineRgn(rgn1, rgn1, rgn2, RGN_OR);
            DeleteObject(rgn2);
            if SetWindowRgn(hwnd, rgn1, 1) == 0 {
                DeleteObject(rgn1);
            }
        } else {
            if !rgn1.is_null() {
                DeleteObject(rgn1);
            }
            if !rgn2.is_null() {
                DeleteObject(rgn2);
            }
        }
    }
}

pub fn is_cursor_inside_logical_rect(hwnd: Hwnd, rect: egui::Rect, ppp: f32) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut pt = Point::default();
    let mut wr = Rect::default();
    unsafe {
        if GetCursorPos(&mut pt) == 0 || GetWindowRect(hwnd, &mut wr) == 0 {
            return false;
        }
    }
    let lx = (pt.x - wr.left) as f32 / ppp;
    let ly = (pt.y - wr.top) as f32 / ppp;
    rect.expand(2.0).contains(egui::pos2(lx, ly))
}

fn read_clipboard_text() -> Option<String> {
    unsafe {
        let mut opened = false;
        for _ in 0..6 {
            if OpenClipboard(0) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !opened {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            CloseClipboard();
            return None;
        }
        let ptr = GlobalLock(handle) as *const u16;
        let out = if ptr.is_null() {
            None
        } else {
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 262_144 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            GlobalUnlock(handle);
            Some(String::from_utf16_lossy(slice))
        };
        CloseClipboard();
        out
    }
}

/// Trigger `Ctrl+C` in the foreground window and return the newly copied selection text.
pub fn copy_selection_text() -> Option<String> {
    let before_seq = unsafe { GetClipboardSequenceNumber() };
    let mut inputs = Vec::with_capacity(6);
    unsafe {
        if GetAsyncKeyState(VK_SHIFT as i32) < 0 {
            inputs.push(key_input(VK_SHIFT, true));
        }
        if GetAsyncKeyState(VK_MENU as i32) < 0 {
            inputs.push(key_input(VK_MENU, true));
        }
    }
    inputs.push(key_input(VK_CONTROL, false));
    inputs.push(key_input(VK_C, false));
    inputs.push(key_input(VK_C, true));
    inputs.push(key_input(VK_CONTROL, true));
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<Input>() as i32,
        );
    }

    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(15));
        let now_seq = unsafe { GetClipboardSequenceNumber() };
        if now_seq != before_seq {
            return read_clipboard_text().filter(|s| !s.trim().is_empty());
        }
    }
    None
}

fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * std::mem::size_of::<u16>();

    unsafe {
        let mut opened = false;
        for _ in 0..8 {
            if OpenClipboard(0) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        if !opened {
            return Err("Could not open Windows clipboard.".to_string());
        }

        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            CloseClipboard();
            return Err("GlobalAlloc failed for clipboard.".to_string());
        }
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("GlobalLock failed for clipboard.".to_string());
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
        GlobalUnlock(hmem);

        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("SetClipboardData failed.".to_string());
        }
        CloseClipboard();
    }
    Ok(())
}

fn wait_for_modifiers_release(include_ctrl: bool) {
    let max_checks = if include_ctrl { 16 } else { 10 };
    for _ in 0..max_checks {
        let ctrl_down = include_ctrl && unsafe { GetAsyncKeyState(VK_CONTROL as i32) < 0 };
        let shift_down = unsafe { GetAsyncKeyState(VK_SHIFT as i32) < 0 };
        let alt_down = unsafe { GetAsyncKeyState(VK_MENU as i32) < 0 };
        let win_down = unsafe {
            GetAsyncKeyState(VK_LWIN as i32) < 0 || GetAsyncKeyState(VK_RWIN as i32) < 0
        };
        if !ctrl_down && !shift_down && !alt_down && !win_down {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

pub fn copy_and_paste_text(
    text: &str,
    auto_paste: bool,
    type_to_paste: bool,
) -> Result<(), String> {
    let clipboard_res = copy_text_to_clipboard(text);
    if let Err(ref err) = clipboard_res {
        if !(auto_paste && type_to_paste) {
            return Err(err.clone());
        }
    }

    if auto_paste {
        if type_to_paste {
            send_unicode_text(text);
        } else {
            wait_for_modifiers_release(false);
            send_ctrl_v();
        }
    }
    Ok(())
}

fn key_input(vk: u16, up: bool) -> Input {
    Input {
        r#type: INPUT_KEYBOARD,
        u: InputUnion {
            ki: std::mem::ManuallyDrop::new(KeybdInput {
                w_vk: vk,
                w_scan: 0,
                dw_flags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dw_extra_info: 0,
            }),
        },
    }
}

fn unicode_input(scan: u16, up: bool) -> Input {
    Input {
        r#type: INPUT_KEYBOARD,
        u: InputUnion {
            ki: std::mem::ManuallyDrop::new(KeybdInput {
                w_vk: 0,
                w_scan: scan,
                dw_flags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dw_extra_info: 0,
            }),
        },
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TypingStep {
    Key(u16),
    UnicodeUnits(Vec<u16>),
}

fn typing_steps_for_text(text: &str) -> Vec<TypingStep> {
    let mut steps = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                steps.push(TypingStep::Key(VK_RETURN as u16));
            }
            '\n' => steps.push(TypingStep::Key(VK_RETURN as u16)),
            '\t' => steps.push(TypingStep::Key(VK_TAB as u16)),
            _ => {
                let mut buf = [0u16; 2];
                let units = ch.encode_utf16(&mut buf);
                steps.push(TypingStep::UnicodeUnits(units.to_vec()));
            }
        }
    }
    steps
}

/// Inject text directly as OS-level Unicode keyboard events (`KEYEVENTF_UNICODE`)
/// so websites/apps that disable `Ctrl+V` or `paste` events still receive the text.
fn send_unicode_text(text: &str) {
    let steps = typing_steps_for_text(text);
    if steps.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let _guard = TYPING_LOCK.lock();
        wait_for_modifiers_release(true);

        let mut release_inputs = Vec::with_capacity(3);
        unsafe {
            if GetAsyncKeyState(VK_CONTROL as i32) < 0 {
                release_inputs.push(key_input(VK_CONTROL, true));
            }
            if GetAsyncKeyState(VK_SHIFT as i32) < 0 {
                release_inputs.push(key_input(VK_SHIFT, true));
            }
            if GetAsyncKeyState(VK_MENU as i32) < 0 {
                release_inputs.push(key_input(VK_MENU, true));
            }
            if !release_inputs.is_empty() {
                SendInput(
                    release_inputs.len() as u32,
                    release_inputs.as_ptr(),
                    std::mem::size_of::<Input>() as i32,
                );
            }
        }

        for step in steps {
            let mut inputs = Vec::with_capacity(4);
            match step {
                TypingStep::Key(vk) => {
                    inputs.push(key_input(vk, false));
                    inputs.push(key_input(vk, true));
                }
                TypingStep::UnicodeUnits(units) => {
                    for &u in &units {
                        inputs.push(unicode_input(u, false));
                    }
                    for &u in &units {
                        inputs.push(unicode_input(u, true));
                    }
                }
            }
            let sent = unsafe {
                SendInput(
                    inputs.len() as u32,
                    inputs.as_ptr(),
                    std::mem::size_of::<Input>() as i32,
                )
            };
            if sent == 0 {
                eprintln!(
                    "Warning: Direct typing SendInput was blocked (target window may be elevated)."
                );
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    });
}

fn send_ctrl_v() {
    let mut inputs = Vec::with_capacity(6);
    unsafe {
        if GetAsyncKeyState(VK_SHIFT as i32) < 0 {
            inputs.push(key_input(VK_SHIFT, true));
        }
        if GetAsyncKeyState(VK_MENU as i32) < 0 {
            inputs.push(key_input(VK_MENU, true));
        }
    }
    inputs.push(key_input(VK_CONTROL, false));
    inputs.push(key_input(VK_V, false));
    inputs.push(key_input(VK_V, true));
    inputs.push(key_input(VK_CONTROL, true));
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<Input>() as i32,
        );
    }
}

unsafe fn create_mic_tray_icon() -> Handle {
    let size = 32i32;
    let bmi = BitmapInfoHeader {
        bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
        bi_width: size,
        bi_height: -size,
        bi_planes: 1,
        bi_bit_count: 32,
        bi_compression: 0,
        bi_size_image: 0,
        bi_x_pels_per_meter: 0,
        bi_y_pels_per_meter: 0,
        bi_clr_used: 0,
        bi_clr_important: 0,
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let color_bmp = CreateDIBSection(
        std::ptr::null_mut(),
        &bmi,
        0,
        &mut bits,
        std::ptr::null_mut(),
        0,
    );
    if color_bmp.is_null() || bits.is_null() {
        return std::ptr::null_mut();
    }
    let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (size * size) as usize);
    pixels.fill(0);

    let sd_seg = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let vx = bx - ax;
        let vy = by - ay;
        let len_sq = vx * vx + vy * vy;
        let t = if len_sq > 0.0 {
            (((px - ax) * vx + (py - ay) * vy) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let dx = px - (ax + vx * t);
        let dy = py - (ay + vy * t);
        (dx * dx + dy * dy).sqrt()
    };

    let cx = 15.5f32;
    for y in 0..size {
        for x in 0..size {
            let px = x as f32;
            let py = y as f32;
            // Capsule head
            let d_cap = sd_seg(px, py, cx, 7.0, cx, 14.5) - 3.9;
            // U-cradle arc (semicircle from y=14 downward, r=7.2) + vertical tips
            let dy_arc = py - 14.0;
            let d_arc = if dy_arc >= 0.0 {
                ((px - cx).hypot(dy_arc) - 7.1).abs() - 1.15
            } else {
                sd_seg(px, py, cx - 7.1, 11.5, cx - 7.1, 14.0)
                    .min(sd_seg(px, py, cx + 7.1, 11.5, cx + 7.1, 14.0))
                    - 1.15
            };
            // Stem + horizontal base stand
            let d_stem = sd_seg(px, py, cx, 21.1, cx, 26.2) - 1.15;
            let d_foot = sd_seg(px, py, cx - 4.8, 26.2, cx + 4.8, 26.2) - 1.15;

            let dist = d_cap.min(d_arc).min(d_stem).min(d_foot);
            let cov = (0.65 - dist).clamp(0.0, 1.0);
            if cov > 0.005 {
                let a = (cov * 255.0).round() as u32;
                let rgb = (245.0 * cov).round() as u32; // premultiplied alpha ARGB
                pixels[(y * size + x) as usize] = (a << 24) | (rgb << 16) | (rgb << 8) | rgb;
            }
        }
    }

    let mask_bmp = CreateBitmap(size, size, 1, 1, std::ptr::null());
    let icon_info = IconInfo {
        f_icon: 1,
        x_hotspot: 0,
        y_hotspot: 0,
        hbm_mask: mask_bmp,
        hbm_color: color_bmp,
    };
    let icon = CreateIconIndirect(&icon_info);
    if !mask_bmp.is_null() {
        DeleteObject(mask_bmp);
    }
    DeleteObject(color_bmp);
    icon
}

fn show_tray_context_menu(hwnd: Hwnd) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let active = TRAY_ACTIVE.load(Ordering::Relaxed);
        let meeting_active = TRAY_MEETING_ACTIVE.load(Ordering::Relaxed);
        let drawer_open = TRAY_MEETING_DRAWER.load(Ordering::Relaxed);
        let auto_paste = TRAY_AUTOPASTE.load(Ordering::Relaxed);
        let type_to_paste = TRAY_TYPE_TO_PASTE.load(Ordering::Relaxed);
        let live_preview = TRAY_LIVE_PREVIEW.load(Ordering::Relaxed);
        let sound = TRAY_SOUND.load(Ordering::Relaxed);
        let autostart = is_autostart_enabled();
        let has_tx = TRAY_HAS_TRANSCRIPT.load(Ordering::Relaxed);

        let toggle_label = if active {
            to_wide("Stop Dictation")
        } else {
            to_wide("Start Dictation")
        };
        let meeting_label = if meeting_active {
            to_wide("Stop Meeting Notes")
        } else {
            to_wide("Start Meeting Notes")
        };

        AppendMenuW(menu, MF_STRING, CMD_TOGGLE, toggle_label.as_ptr());
        AppendMenuW(
            menu,
            MF_STRING | if meeting_active { MF_CHECKED } else { 0 },
            CMD_MEETING,
            meeting_label.as_ptr(),
        );
        if meeting_active {
            let drawer_label = if drawer_open {
                to_wide("Hide Live Transcript")
            } else {
                to_wide("Show Live Transcript")
            };
            let bm_label = to_wide("Bookmark Moment (★)");
            AppendMenuW(menu, MF_STRING, CMD_MEETING_DRAWER, drawer_label.as_ptr());
            AppendMenuW(menu, MF_STRING, CMD_BOOKMARK, bm_label.as_ptr());
        }

        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());

        let paste_label = to_wide("Auto-Paste into Active App");
        let type_label = to_wide("Type Instead of Ctrl+V (Bypass Paste Blocks)");
        let preview_label = to_wide("Live Streaming Preview");
        let sound_label = to_wide("Audio Feedback Chimes");
        let start_label = to_wide("Launch at Startup");
        AppendMenuW(
            menu,
            MF_STRING | if auto_paste { MF_CHECKED } else { 0 },
            CMD_AUTOPASTE,
            paste_label.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if type_to_paste { MF_CHECKED } else { 0 },
            CMD_TYPE_TO_PASTE,
            type_label.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if live_preview { MF_CHECKED } else { 0 },
            CMD_LIVE_PREVIEW,
            preview_label.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if sound { MF_CHECKED } else { 0 },
            CMD_SOUND,
            sound_label.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING | if autostart { MF_CHECKED } else { 0 },
            CMD_AUTOSTART,
            start_label.as_ptr(),
        );

        // Language submenu
        let lang_menu = CreatePopupMenu();
        let current_lang = ACTIVE_LANG
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "en".to_string());
        if !lang_menu.is_null() {
            for (idx, (code, label)) in LANG_OPTIONS.iter().enumerate() {
                let w = to_wide(label);
                let checked = if current_lang.eq_ignore_ascii_case(code) {
                    MF_CHECKED
                } else {
                    0
                };
                AppendMenuW(lang_menu, MF_STRING | checked, CMD_LANG_BASE + idx, w.as_ptr());
            }
            let lang_sub_lbl = to_wide("Language");
            AppendMenuW(
                menu,
                MF_POPUP,
                lang_menu as usize,
                lang_sub_lbl.as_ptr(),
            );
        }

        // Recent dictations submenu
        let recent = history::recent_dictations(5);
        if let Ok(mut cache) = RECENT_HISTORY_CACHE.lock() {
            *cache = recent.iter().map(|r| r.text.clone()).collect();
        }
        if !recent.is_empty() {
            let hist_menu = CreatePopupMenu();
            if !hist_menu.is_null() {
                for (idx, item) in recent.iter().enumerate() {
                    let preview: String = item.text.chars().take(44).collect();
                    let label = if item.text.chars().count() > 44 {
                        format!("{preview}...")
                    } else {
                        preview
                    };
                    let w = to_wide(&label);
                    AppendMenuW(hist_menu, MF_STRING, CMD_HIST_BASE + idx, w.as_ptr());
                }
                let hist_sub_lbl = to_wide("Recent Dictations");
                AppendMenuW(menu, MF_POPUP, hist_menu as usize, hist_sub_lbl.as_ptr());
            }
        }

        if has_tx {
            let copy_label = to_wide("Copy Last Transcript");
            AppendMenuW(menu, MF_STRING, CMD_COPY_LAST, copy_label.as_ptr());
        }
        let reset_pos_label = to_wide("Reset Pill Position");
        AppendMenuW(menu, MF_STRING, CMD_RESET_POS, reset_pos_label.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        let auth_label = to_wide("Re-authenticate...");
        let quit_label = to_wide("Quit flowRust");
        AppendMenuW(menu, MF_STRING, CMD_REAUTH, auth_label.as_ptr());
        AppendMenuW(menu, MF_STRING, CMD_QUIT, quit_label.as_ptr());

        let mut pt = Point::default();
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            menu,
            TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
    }
}

fn tray_tip_text() -> &'static str {
    match TRAY_STATUS.load(Ordering::Relaxed) {
        1 => "Wispr Flow — Listening... (Release hotkey to transcribe)",
        2 => "Wispr Flow — Processing...",
        3 => "Wispr Flow — Recording Meeting Notes...",
        4 => "Wispr Flow — Rewriting Selection...",
        _ => {
            if TRAY_CALL_DETECTED.load(Ordering::Relaxed) {
                "Wispr Flow — Call detected (Right-click to Start Meeting Notes)"
            } else {
                "Wispr Flow — Ready"
            }
        }
    }
}

fn fill_tip(nid: &mut NotifyIconDataW, tip: &str) {
    nid.sz_tip.fill(0);
    for (i, ch) in tip.encode_utf16().take(127).enumerate() {
        nid.sz_tip[i] = ch;
    }
}

unsafe fn register_configured_hotkeys(hwnd: Hwnd) {
    let cfg = AppConfig::load();
    let hk = ActiveHotkeys::from_config(&cfg);
    if let Ok(mut guard) = HOTKEY_STATE.lock() {
        *guard = hk;
    }
    UnregisterHotKey(hwnd, HOTKEY_DICTATION_ID);
    UnregisterHotKey(hwnd, HOTKEY_REWRITE_ID);
    UnregisterHotKey(hwnd, HOTKEY_MEETING_ID);
    UnregisterHotKey(hwnd, HOTKEY_BOOKMARK_ID);

    let (m1, v1) = spec_to_win32(hk.dictation);
    if RegisterHotKey(hwnd, HOTKEY_DICTATION_ID, m1, v1) == 0 {
        eprintln!("Warning: Failed to register dictation hotkey ({}).", cfg.dictation_hotkey);
    }
    let (m2, v2) = spec_to_win32(hk.rewrite);
    let _ = RegisterHotKey(hwnd, HOTKEY_REWRITE_ID, m2, v2);
    let (m3, v3) = spec_to_win32(hk.meeting);
    let _ = RegisterHotKey(hwnd, HOTKEY_MEETING_ID, m3, v3);
    let (m4, v4) = spec_to_win32(hk.bookmark);
    let _ = RegisterHotKey(hwnd, HOTKEY_BOOKMARK_ID, m4, v4);
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: Hwnd,
    msg: u32,
    w_param: usize,
    l_param: isize,
) -> isize {
    match msg {
        WM_HOTKEY => {
            match w_param as i32 {
                HOTKEY_DICTATION_ID => {
                    if PTT_KIND.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed).is_ok()
                    {
                        emit_event(PlatformEvent::StartPushToTalk);
                        SetTimer(hwnd, PTT_POLL_TIMER_ID, PTT_POLL_INTERVAL_MS, std::ptr::null());
                    }
                }
                HOTKEY_REWRITE_ID => {
                    if PTT_KIND.compare_exchange(0, 2, Ordering::Relaxed, Ordering::Relaxed).is_ok()
                    {
                        emit_event(PlatformEvent::StartRewritePushToTalk);
                        SetTimer(hwnd, PTT_POLL_TIMER_ID, PTT_POLL_INTERVAL_MS, std::ptr::null());
                    }
                }
                HOTKEY_MEETING_ID => emit_event(PlatformEvent::ToggleMeeting),
                HOTKEY_BOOKMARK_ID => emit_event(PlatformEvent::BookmarkMeeting),
                _ => {}
            }
            0
        }
        WM_TIMER => {
            if w_param == PTT_POLL_TIMER_ID {
                let kind = PTT_KIND.load(Ordering::Relaxed);
                let spec = HOTKEY_STATE.lock().ok().map(|g| match kind {
                    2 => g.rewrite,
                    _ => g.dictation,
                });
                if kind != 0 && spec.is_some_and(|s| !is_hotkey_spec_down(s)) {
                    PTT_KIND.store(0, Ordering::Relaxed);
                    KillTimer(hwnd, PTT_POLL_TIMER_ID);
                    if kind == 2 {
                        emit_event(PlatformEvent::StopRewritePushToTalk);
                    } else {
                        emit_event(PlatformEvent::StopPushToTalk);
                    }
                }
            }
            0
        }
        WM_TRAY_CALLBACK => {
            let ev = (l_param as u32) & 0xFFFF;
            if ev == WM_LBUTTONUP {
                emit_event(PlatformEvent::ToggleDictation);
            } else if ev == WM_RBUTTONUP {
                show_tray_context_menu(hwnd);
            }
            0
        }
        WM_APP_SHOW_MENU => {
            show_tray_context_menu(hwnd);
            0
        }
        WM_APP_UPDATE_TIP => {
            let mut nid: NotifyIconDataW = std::mem::zeroed();
            nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
            nid.h_wnd = hwnd;
            nid.u_id = 1;
            nid.u_flags = NIF_TIP;
            fill_tip(&mut nid, tray_tip_text());
            Shell_NotifyIconW(NIM_MODIFY, &nid);
            0
        }
        WM_APP_RELOAD_HOTKEYS => {
            register_configured_hotkeys(hwnd);
            0
        }
        WM_APP_EXIT_TRAY => {
            DestroyWindow(hwnd);
            0
        }
        WM_COMMAND => {
            let cmd = w_param & 0xFFFF;
            if (CMD_LANG_BASE..CMD_LANG_BASE + LANG_OPTIONS.len()).contains(&cmd) {
                let code = LANG_OPTIONS[cmd - CMD_LANG_BASE].0.to_string();
                emit_event(PlatformEvent::SetLanguage(code));
                return 0;
            }
            if (CMD_HIST_BASE..CMD_HIST_BASE + 10).contains(&cmd) {
                let idx = cmd - CMD_HIST_BASE;
                if let Ok(cache) = RECENT_HISTORY_CACHE.lock() {
                    if let Some(txt) = cache.get(idx) {
                        emit_event(PlatformEvent::CopyHistoryItem(txt.clone()));
                    }
                }
                return 0;
            }
            match cmd {
                CMD_TOGGLE => emit_event(PlatformEvent::ToggleDictation),
                CMD_MEETING => emit_event(PlatformEvent::ToggleMeeting),
                CMD_BOOKMARK => emit_event(PlatformEvent::BookmarkMeeting),
                CMD_MEETING_DRAWER => emit_event(PlatformEvent::ToggleMeetingDrawer),
                CMD_AUTOPASTE => emit_event(PlatformEvent::ToggleAutoPaste),
                CMD_TYPE_TO_PASTE => emit_event(PlatformEvent::ToggleTypeToPaste),
                CMD_LIVE_PREVIEW => emit_event(PlatformEvent::ToggleLivePreview),
                CMD_SOUND => emit_event(PlatformEvent::ToggleSoundFeedback),
                CMD_AUTOSTART => emit_event(PlatformEvent::ToggleAutostart),
                CMD_COPY_LAST => emit_event(PlatformEvent::CopyLastTranscript),
                CMD_RESET_POS => emit_event(PlatformEvent::ResetPosition),
                CMD_REAUTH => emit_event(PlatformEvent::Reauthenticate),
                CMD_QUIT => emit_event(PlatformEvent::Quit),
                _ => {}
            }
            0
        }
        WM_DESTROY => {
            if PTT_KIND.swap(0, Ordering::Relaxed) != 0 {
                KillTimer(hwnd, PTT_POLL_TIMER_ID);
            }
            UnregisterHotKey(hwnd, HOTKEY_DICTATION_ID);
            UnregisterHotKey(hwnd, HOTKEY_REWRITE_ID);
            UnregisterHotKey(hwnd, HOTKEY_MEETING_ID);
            UnregisterHotKey(hwnd, HOTKEY_BOOKMARK_ID);
            let nid = NotifyIconDataW {
                cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
                h_wnd: hwnd,
                u_id: 1,
                u_flags: 0,
                u_callback_message: 0,
                h_icon: std::ptr::null_mut(),
                sz_tip: [0; 128],
                dw_state: 0,
                dw_state_mask: 0,
                sz_info: [0; 256],
                u_version_or_timeout: 0,
                sz_info_title: [0; 64],
                dw_info_flags: 0,
                guid_item: [0; 16],
                h_balloon_icon: std::ptr::null_mut(),
            };
            Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

fn start_named_pipe_ipc_server() {
    std::thread::spawn(|| unsafe {
        let pipe_w = to_wide(PIPE_NAME);
        loop {
            let h_pipe = CreateNamedPipeW(
                pipe_w.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                4,
                4096,
                4096,
                0,
                std::ptr::null_mut(),
            );
            if h_pipe.is_null() || h_pipe as isize == INVALID_HANDLE_VALUE {
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }
            let connected = ConnectNamedPipe(h_pipe, std::ptr::null_mut()) != 0
                || GetLastError() == ERROR_PIPE_CONNECTED;
            if connected {
                let mut buf = [0u8; 4096];
                let mut read_bytes = 0u32;
                if ReadFile(
                    h_pipe,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut read_bytes,
                    std::ptr::null_mut(),
                ) != 0
                    && read_bytes > 0
                {
                    let line = String::from_utf8_lossy(&buf[..read_bytes as usize]);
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
                        let mut written = 0u32;
                        WriteFile(
                            h_pipe,
                            json.as_ptr().cast(),
                            json.len() as u32,
                            &mut written,
                            std::ptr::null_mut(),
                        );
                        FlushFileBuffers(h_pipe);
                    }
                }
            }
            DisconnectNamedPipe(h_pipe);
            CloseHandle(h_pipe);
        }
    });
}

pub fn send_ipc_command(req: &IpcRequest) -> Result<IpcResponse, String> {
    let mut stream = OpenOptions::new()
        .read(true)
        .write(true)
        .open(PIPE_NAME)
        .map_err(|e| format!("Could not connect to overlay IPC pipe: {e}"))?;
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

pub fn start_tray_and_hotkey_thread(tx: std_mpsc::Sender<PlatformEvent>, ctx: egui::Context) {
    set_event_channel(tx, ctx);
    start_named_pipe_ipc_server();

    std::thread::spawn(|| unsafe {
        let class_name = to_wide("WisprFlowTrayMsgWindow");
        let hinst = GetModuleHandleW(std::ptr::null());
        let wcex = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: Some(tray_wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: std::ptr::null_mut(),
            h_cursor: std::ptr::null_mut(),
            hbr_background: std::ptr::null_mut(),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wcex);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd == 0 {
            return;
        }
        TRAY_HWND.store(hwnd, Ordering::Relaxed);
        register_configured_hotkeys(hwnd);

        let icon = create_mic_tray_icon();
        let mut nid: NotifyIconDataW = std::mem::zeroed();
        nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
        nid.h_wnd = hwnd;
        nid.u_id = 1;
        nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.u_callback_message = WM_TRAY_CALLBACK;
        nid.h_icon = icon;
        fill_tip(&mut nid, tray_tip_text());
        Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        TRAY_HWND.store(0, Ordering::Relaxed);
        if !icon.is_null() {
            DestroyIcon(icon);
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub fn update_tray_state(
    active: bool,
    meeting_active: bool,
    drawer_open: bool,
    status_code: u8,
    auto_paste: bool,
    type_to_paste: bool,
    live_preview: bool,
    sound_feedback: bool,
    call_detected: bool,
    has_transcript: bool,
    lang: &str,
) {
    TRAY_ACTIVE.store(active, Ordering::Relaxed);
    TRAY_MEETING_ACTIVE.store(meeting_active, Ordering::Relaxed);
    TRAY_MEETING_DRAWER.store(drawer_open, Ordering::Relaxed);
    TRAY_AUTOPASTE.store(auto_paste, Ordering::Relaxed);
    TRAY_TYPE_TO_PASTE.store(type_to_paste, Ordering::Relaxed);
    TRAY_LIVE_PREVIEW.store(live_preview, Ordering::Relaxed);
    TRAY_SOUND.store(sound_feedback, Ordering::Relaxed);
    TRAY_HAS_TRANSCRIPT.store(has_transcript, Ordering::Relaxed);
    if let Ok(mut g) = ACTIVE_LANG.lock() {
        *g = lang.to_string();
    }
    let prev_call = TRAY_CALL_DETECTED.swap(call_detected, Ordering::Relaxed);
    let prev_status = TRAY_STATUS.swap(status_code, Ordering::Relaxed);
    if prev_status != status_code || prev_call != call_detected {
        let hwnd = TRAY_HWND.load(Ordering::Relaxed);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd, WM_APP_UPDATE_TIP, 0, 0);
            }
        }
    }
}

pub fn reload_hotkeys() {
    let hwnd = TRAY_HWND.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd, WM_APP_RELOAD_HOTKEYS, 0, 0);
        }
    }
}

pub fn show_context_menu() {
    let hwnd = TRAY_HWND.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd, WM_APP_SHOW_MENU, 0, 0);
        }
    }
}

pub fn shutdown_tray() {
    let hwnd = TRAY_HWND.load(Ordering::Relaxed);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd, WM_APP_EXIT_TRAY, 0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_steps_handles_newlines_tabs_unicode_and_surrogates() {
        let steps = typing_steps_for_text("Hi\r\nthere\t₹🚀!");
        assert_eq!(
            steps,
            vec![
                TypingStep::UnicodeUnits(vec![b'H' as u16]),
                TypingStep::UnicodeUnits(vec![b'i' as u16]),
                TypingStep::Key(VK_RETURN as u16),
                TypingStep::UnicodeUnits(vec![b't' as u16]),
                TypingStep::UnicodeUnits(vec![b'h' as u16]),
                TypingStep::UnicodeUnits(vec![b'e' as u16]),
                TypingStep::UnicodeUnits(vec![b'r' as u16]),
                TypingStep::UnicodeUnits(vec![b'e' as u16]),
                TypingStep::Key(VK_TAB as u16),
                TypingStep::UnicodeUnits(vec![0x20B9]),
                TypingStep::UnicodeUnits(vec![0xD83D, 0xDE80]),
                TypingStep::UnicodeUnits(vec![b'!' as u16]),
            ]
        );
    }
}
