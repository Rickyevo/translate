//! Native Win32 system tray icon (Shell_NotifyIconW) with localized menu.

use crate::win::wide;
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use std::sync::mpsc::Sender;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, PostMessageW, RegisterClassW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, HICON, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_LBUTTONUP,
    WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

#[derive(Debug, Clone)]
pub enum TrayAction {
    LeftClick,
    InputTranslate,
    SelectionTranslate,
    OcrRecognize,
    OcrTranslate,
    OpenVocab,
    ToggleClipboardMonitor,
    SetAutoCopy(String),
    OpenSettings,
    TogglePaused,
    CheckUpdates,
    OpenLogs,
    Restart,
    Quit,
}

#[derive(Debug, Clone, Default)]
pub struct TrayState {
    pub paused: bool,
    pub clipboard_monitor: bool,
    pub auto_copy: String,
    pub lang: String,
}

const WM_TRAY: u32 = WM_APP + 20;
const WM_TRAY_STOP: u32 = WM_APP + 21;

const ID_INPUT: usize = 1001;
const ID_SELECTION: usize = 1002;
const ID_OCR_REC: usize = 1003;
const ID_OCR_TRANS: usize = 1004;
const ID_VOCAB: usize = 1005;
const ID_CLIP_MON: usize = 1006;
const ID_COPY_OFF: usize = 1010;
const ID_COPY_SRC: usize = 1011;
const ID_COPY_TGT: usize = 1012;
const ID_COPY_BOTH: usize = 1013;
const ID_SETTINGS: usize = 1020;
const ID_PAUSE: usize = 1021;
const ID_UPDATES: usize = 1022;
const ID_LOGS: usize = 1023;
const ID_RESTART: usize = 1024;
const ID_QUIT: usize = 1025;

struct Shared {
    tx: Sender<TrayAction>,
    state: TrayState,
    hwnd: isize,
}

static SHARED: OnceCell<Mutex<Shared>> = OnceCell::new();

fn is_zh(lang: &str) -> bool {
    lang == "zh-CN" || lang == "zh"
}

fn show_menu(hwnd: HWND) {
    let st = SHARED.get().map(|s| s.lock().state.clone()).unwrap_or_default();
    let zh = is_zh(&st.lang);
    let ac = st.auto_copy.as_str();

    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let Ok(sub_copy) = CreatePopupMenu() else {
            let _ = DestroyMenu(menu);
            return;
        };

        let add = |m, id: usize, label: &str, checked: bool| {
            let w = wide(label);
            let flags = MF_STRING | if checked { MF_CHECKED } else { Default::default() };
            let _ = AppendMenuW(m, flags, id, PCWSTR(w.as_ptr()));
        };
        let sep = |m| {
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
        };

        add(menu, ID_INPUT, if zh { "输入翻译" } else { "Input translate" }, false);
        add(menu, ID_SELECTION, if zh { "划词翻译" } else { "Selection translate" }, false);
        add(menu, ID_OCR_REC, if zh { "截图文字识别" } else { "Screenshot OCR" }, false);
        add(menu, ID_OCR_TRANS, if zh { "截图翻译" } else { "Screenshot translate" }, false);
        sep(menu);
        add(menu, ID_VOCAB, if zh { "生词本 & 收藏" } else { "Vocabulary & Stars" }, false);
        add(
            menu,
            ID_CLIP_MON,
            if zh { "监听剪贴板" } else { "Monitor clipboard" },
            st.clipboard_monitor,
        );

        add(sub_copy, ID_COPY_OFF, if zh { "关闭" } else { "Off" }, ac == "off" || ac.is_empty());
        add(sub_copy, ID_COPY_SRC, if zh { "原文" } else { "Source" }, ac == "source");
        add(sub_copy, ID_COPY_TGT, if zh { "译文" } else { "Translation" }, ac == "target");
        add(sub_copy, ID_COPY_BOTH, if zh { "原文 + 译文" } else { "Source + translation" }, ac == "both");
        let sub_label = wide(if zh { "自动复制" } else { "Auto copy" });
        let _ = AppendMenuW(menu, MF_POPUP, sub_copy.0 as usize, PCWSTR(sub_label.as_ptr()));

        sep(menu);
        add(menu, ID_SETTINGS, if zh { "偏好设置" } else { "Settings" }, false);
        add(menu, ID_PAUSE, if zh { "暂停翻译" } else { "Pause translation" }, st.paused);
        sep(menu);
        add(menu, ID_UPDATES, if zh { "检查更新" } else { "Check updates" }, false);
        add(menu, ID_LOGS, if zh { "查看日志" } else { "Open logs" }, false);
        add(menu, ID_RESTART, if zh { "重启" } else { "Restart" }, false);
        add(menu, ID_QUIT, if zh { "退出" } else { "Quit" }, false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        )
        .0 as usize;
        let _ = PostMessageW(Some(hwnd), windows::Win32::UI::WindowsAndMessaging::WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        let act = match cmd {
            ID_INPUT => Some(TrayAction::InputTranslate),
            ID_SELECTION => Some(TrayAction::SelectionTranslate),
            ID_OCR_REC => Some(TrayAction::OcrRecognize),
            ID_OCR_TRANS => Some(TrayAction::OcrTranslate),
            ID_VOCAB => Some(TrayAction::OpenVocab),
            ID_CLIP_MON => Some(TrayAction::ToggleClipboardMonitor),
            ID_COPY_OFF => Some(TrayAction::SetAutoCopy("off".into())),
            ID_COPY_SRC => Some(TrayAction::SetAutoCopy("source".into())),
            ID_COPY_TGT => Some(TrayAction::SetAutoCopy("target".into())),
            ID_COPY_BOTH => Some(TrayAction::SetAutoCopy("both".into())),
            ID_SETTINGS => Some(TrayAction::OpenSettings),
            ID_PAUSE => Some(TrayAction::TogglePaused),
            ID_UPDATES => Some(TrayAction::CheckUpdates),
            ID_LOGS => Some(TrayAction::OpenLogs),
            ID_RESTART => Some(TrayAction::Restart),
            ID_QUIT => Some(TrayAction::Quit),
            _ => None,
        };
        if let (Some(a), Some(s)) = (act, SHARED.get()) {
            let _ = s.lock().tx.send(a);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            let ev = (lp.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                if let Some(s) = SHARED.get() {
                    let _ = s.lock().tx.send(TrayAction::LeftClick);
                }
            } else if ev == WM_RBUTTONUP {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_TRAY_STOP => {
            remove_icon(hwnd);
            windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn fill_nid(hwnd: HWND, paused: bool, zh: bool) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        if let Ok(ic) = LoadIconW(Some(inst.into()), PCWSTR(1usize as *const u16)) {
            nid.hIcon = ic;
        } else {
            nid.hIcon = HICON::default();
        }
    }
    let tip = if paused {
        if zh { "Translate（已暂停）" } else { "Translate (Paused)" }
    } else {
        "Translate"
    };
    let w: Vec<u16> = tip.encode_utf16().collect();
    for (i, &u) in w.iter().take(nid.szTip.len().saturating_sub(1)).enumerate() {
        nid.szTip[i] = u;
    }
    nid
}

fn add_icon(hwnd: HWND, paused: bool, zh: bool) {
    let nid = fill_nid(hwnd, paused, zh);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn modify_icon(hwnd: HWND, paused: bool, zh: bool) {
    let nid = fill_nid(hwnd, paused, zh);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

pub fn start(tx: Sender<TrayAction>, initial: TrayState) {
    let _ = SHARED.set(Mutex::new(Shared {
        tx,
        state: initial.clone(),
        hwnd: 0,
    }));
    std::thread::Builder::new()
        .name("tray-icon".into())
        .spawn(move || unsafe {
            let cls = wide("TranslateTrayWindow");
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: PCWSTR(cls.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(cls.as_ptr()),
                PCWSTR(cls.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(inst.into()),
                None,
            ) else {
                return;
            };
            if let Some(s) = SHARED.get() {
                s.lock().hwnd = hwnd.0 as isize;
            }
            add_icon(hwnd, initial.paused, is_zh(&initial.lang));
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
}

pub fn update(state: TrayState) {
    if let Some(s) = SHARED.get() {
        let mut g = s.lock();
        let paused_changed = g.state.paused != state.paused;
        let lang_changed = g.state.lang != state.lang;
        let hwnd = g.hwnd;
        g.state = state;
        if (paused_changed || lang_changed) && hwnd != 0 {
            modify_icon(HWND(hwnd as _), g.state.paused, is_zh(&g.state.lang));
        }
    }
}

pub fn stop() {
    if let Some(s) = SHARED.get() {
        let hwnd = s.lock().hwnd;
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as _)), WM_TRAY_STOP, WPARAM(0), LPARAM(0));
            }
        }
    }
}
