//! Thin Windows API wrappers (physical screen pixels, per-monitor DPI aware v2).

use crate::model::{Foreground, Rect, WindowRect};
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    AccessibleObjectFromWindow, IAccessible, SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, GetClassNameW, GetForegroundWindow,
    GetGUIThreadInfo, GetMessageW, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsHungAppWindow, IsWindowVisible, KillTimer, PostThreadMessageW,
    SetTimer, TranslateMessage, EVENT_OBJECT_FOCUS, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW,
    EVENT_SYSTEM_FOREGROUND, GWL_STYLE, GUITHREADINFO, MSG, OBJID_CARET, OBJID_WINDOW,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT, WM_TIMER,
};

pub const VK_ESCAPE: u16 = 0x1B;
pub const INJECT_TAG: usize = 0x7472_616E; // 'tran'
const BAR_TTL_S: f64 = 0.05;

pub fn enable_dpi_awareness() -> bool {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

pub fn foreground_hwnd() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn process_exe(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = vec![0u16; 1024];
    let mut size = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut size)
    };
    unsafe {
        let _ = CloseHandle(h);
    }
    if ok.is_err() || size == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    std::path::Path::new(&full)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub fn process_running(exe: &str) -> bool {
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return false;
    };
    let mut e = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = false;
    unsafe {
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                if name.eq_ignore_ascii_case(exe) {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    found
}

pub fn window_pid(hwnd: isize) -> u32 {
    if hwnd == 0 {
        return 0;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut pid));
    }
    pid
}

pub fn is_password_edit(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(HWND(hwnd as _), &mut buf) };
    if n <= 0 {
        return false;
    }
    let cls = String::from_utf16_lossy(&buf[..n as usize]).to_lowercase();
    if !(cls == "edit" || cls.starts_with("richedit") || cls.ends_with(".edit") || cls.contains(".edit.")) {
        return false;
    }
    let style = unsafe { GetWindowLongW(HWND(hwnd as _), GWL_STYLE) };
    (style & 0x20) != 0
}

thread_local! {
    static STA_INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn accessible_caret(hwnd: isize) -> Option<Rect> {
    if hwnd == 0 {
        return None;
    }
    if unsafe { IsHungAppWindow(HWND(hwnd as _)).as_bool() } {
        return None;
    }
    STA_INIT.with(|init| {
        if !init.get() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            init.set(true);
        }
    });
    let mut acc_ptr: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        AccessibleObjectFromWindow(
            HWND(hwnd as _),
            OBJID_CARET.0 as u32,
            &<IAccessible as windows_core::Interface>::IID,
            &mut acc_ptr,
        )
    };
    if hr.is_err() || acc_ptr.is_null() {
        return None;
    }
    // Wrap into safe COM interface (takes ownership of the AddRef'd pointer).
    let acc: IAccessible = unsafe { windows_core::Interface::from_raw(acc_ptr) };
    let child = VARIANT::from(0i32);
    let mut x = 0i32;
    let mut y = 0i32;
    let mut w = 0i32;
    let mut h = 0i32;
    let res = unsafe { acc.accLocation(&mut x, &mut y, &mut w, &mut h, &child) };
    if res.is_err() || h <= 0 || (x == 0 && y == 0) {
        return None;
    }
    Some(Rect {
        x,
        y,
        w: w.max(1),
        h,
    })
}

pub fn foreground() -> Foreground {
    let hwnd = unsafe { GetForegroundWindow() };
    let hwnd_val = hwnd.0 as isize;
    let mut pid = 0u32;
    let tid = if hwnd_val != 0 {
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) }
    } else {
        0
    };
    let mut info = Foreground {
        hwnd: hwnd_val,
        pid,
        exe: if pid != 0 {
            process_exe(pid)
        } else {
            String::new()
        },
        focus: 0,
        password: false,
        caret: None,
    };
    if tid != 0 {
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetGUIThreadInfo(tid, &mut gti).is_ok() } {
            let focus = gti.hwndFocus.0 as isize;
            info.focus = focus;
            info.password = focus != 0 && is_password_edit(focus);
            if gti.hwndCaret.0 as isize != 0 {
                let mut tl = POINT {
                    x: gti.rcCaret.left,
                    y: gti.rcCaret.top,
                };
                let mut br = POINT {
                    x: gti.rcCaret.right,
                    y: gti.rcCaret.bottom,
                };
                unsafe {
                    let _ = ClientToScreen(gti.hwndCaret, &mut tl);
                    let _ = ClientToScreen(gti.hwndCaret, &mut br);
                }
                if br.y > tl.y {
                    info.caret = Some(Rect {
                        x: tl.x,
                        y: tl.y,
                        w: (br.x - tl.x).max(1),
                        h: br.y - tl.y,
                    });
                }
            }
            if info.caret.is_none()
                && focus != 0
                && std::env::var_os("TRANSLATE_NO_A11Y_CARET").is_none()
            {
                info.caret = accessible_caret(focus);
            }
        }
    }
    info
}

pub fn window_rect(hwnd: isize) -> Option<Rect> {
    if hwnd == 0 {
        return None;
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(HWND(hwnd as _), &mut r).is_err() } {
        return None;
    }
    Some(Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    })
}

// --- WeType candidate bar detection (PrintWindow + ink_bbox) ---

type BarCacheEntry = (Instant, (i32, i32), (i32, i32, i32, i32));
static BAR_CACHE: Lazy<Mutex<HashMap<isize, BarCacheEntry>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static BAR_LAST: Lazy<Mutex<HashMap<(i32, i32, i32), (i32, i32, i32, i32)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn wide_opt(s: Option<&str>) -> Option<Vec<u16>> {
    s.map(|x| x.encode_utf16().chain(std::iter::once(0)).collect())
}

pub fn wetype_candidate_hwnd() -> isize {
    const CANDIDATES: &[(Option<&str>, Option<&str>)] = &[
        (
            Some("WeType.NativeCandidate.Direct2D.v2"),
            Some("WeType Native Candidate"),
        ),
        (None, Some("WeType Native Candidate")),
        (Some("WeType.NativeCandidate.Direct2D.v2"), None),
        (None, Some("wetype_candidate")),
    ];
    let mut first = 0isize;
    for &(cls, title) in CANDIDATES {
        let cls_w = wide_opt(cls);
        let title_w = wide_opt(title);
        let hwnd = unsafe {
            FindWindowW(
                cls_w.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null()),
                title_w.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null()),
            )
        };
        let Ok(h) = hwnd else { continue };
        let val = h.0 as isize;
        if val == 0 {
            continue;
        }
        if unsafe { IsWindowVisible(h).as_bool() } {
            return val;
        }
        if first == 0 {
            first = val;
        }
    }
    first
}

fn is_native_wetype_window(hwnd: isize) -> bool {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(HWND(hwnd as _), &mut buf) };
    if n > 0 && String::from_utf16_lossy(&buf[..n as usize]).starts_with("WeType.NativeCandidate.") {
        return true;
    }
    let n2 = unsafe { GetWindowTextW(HWND(hwnd as _), &mut buf) };
    n2 > 0 && String::from_utf16_lossy(&buf[..n2 as usize]) == "WeType Native Candidate"
}

fn render_window_bgra(hwnd: isize, w: i32, h: i32) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let sdc: HDC = unsafe { GetDC(None) };
    let mdc: HDC = unsafe { CreateCompatibleDC(Some(sdc)) };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let bmp: HBITMAP = match unsafe {
        CreateDIBSection(Some(mdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
    } {
        Ok(b) => b,
        Err(_) => {
            unsafe {
                let _ = DeleteDC(mdc);
                ReleaseDC(None, sdc);
            }
            return None;
        }
    };
    let out = if !bits.is_null() {
        let old: HGDIOBJ = unsafe { SelectObject(mdc, HGDIOBJ(bmp.0)) };
        let ok = unsafe { PrintWindow(HWND(hwnd as _), mdc, PRINT_WINDOW_FLAGS(2)).as_bool() };
        let data = if ok {
            let len = (w as usize) * (h as usize) * 4;
            Some(unsafe { std::slice::from_raw_parts(bits as *const u8, len).to_vec() })
        } else {
            None
        };
        unsafe {
            SelectObject(mdc, old);
        }
        data
    } else {
        None
    };
    unsafe {
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mdc);
        ReleaseDC(None, sdc);
    }
    out
}

pub fn ink_bbox(buf: &[u8], w: i32, h: i32) -> Option<(i32, i32, i32, i32)> {
    let wu = w as usize;
    let hu = h as usize;
    if buf.len() < wu * hu * 4 {
        return None;
    }
    let mut top: Option<usize> = None;
    let mut bottom = 0usize;
    let mut left = wu;
    let mut right = 0usize;
    for y in 0..hu {
        let row = &buf[y * wu * 4..(y + 1) * wu * 4];
        let mut row_first: Option<usize> = None;
        let mut row_last = 0usize;
        for x in 0..wu {
            let off = x * 4;
            if row[off] > 24 || row[off + 1] > 24 || row[off + 2] > 24 {
                if row_first.is_none() {
                    row_first = Some(x);
                }
                row_last = x;
            }
        }
        if let Some(rf) = row_first {
            if top.is_none() {
                top = Some(y);
            }
            bottom = y;
            left = left.min(rf);
            right = right.max(row_last);
        }
    }
    top.map(|t| (left as i32, t as i32, (right - left + 1) as i32, (bottom - t + 1) as i32))
}

pub fn plausible_bar(box_opt: Option<(i32, i32, i32, i32)>, w: i32, h: i32, scale: f64) -> bool {
    let Some((_, _, bw, bh)) = box_opt else {
        return false;
    };
    (bw as f64) >= 80.0 * scale
        && (bh as f64) >= 16.0 * scale
        && (bh as f64) <= (h as f64) * 0.8
        && !(bw >= w - 2 && bh >= h - 2)
}

pub fn plausible_native_bar(box_opt: Option<(i32, i32, i32, i32)>, w: i32, h: i32, scale: f64) -> bool {
    let Some((_, _, bw, bh)) = box_opt else {
        return false;
    };
    (bw as f64) >= 40.0 * scale && (bh as f64) >= 16.0 * scale && bw <= w && bh <= h
}

fn native_wetype_bar(hwnd: isize, rect: &Rect, scale: f64) -> ((i32, i32, i32, i32), bool) {
    let size = (rect.w, rect.h);
    let now = Instant::now();
    if let Some((t, s, b)) = BAR_CACHE.lock().get(&hwnd).copied() {
        if s == size && now.duration_since(t).as_secs_f64() < BAR_TTL_S {
            return (b, true);
        }
    }
    let box_opt = render_window_bgra(hwnd, size.0, size.1)
        .and_then(|buf| ink_bbox(&buf, size.0, size.1));
    if plausible_native_bar(box_opt, size.0, size.1, scale) {
        let b = box_opt.unwrap();
        BAR_CACHE.lock().insert(hwnd, (now, size, b));
        return (b, true);
    }
    BAR_CACHE.lock().remove(&hwnd);
    ((0, 0, size.0, size.1), size.1 <= (140.0 * scale).round() as i32)
}

fn wetype_bar(hwnd: isize, rect: &Rect, scale: f64) -> ((i32, i32, i32, i32), bool) {
    let size = (rect.w, rect.h);
    let now = Instant::now();
    if let Some((t, s, b)) = BAR_CACHE.lock().get(&hwnd).copied() {
        if s == size && now.duration_since(t).as_secs_f64() < BAR_TTL_S {
            return (b, true);
        }
    }
    let box_opt = render_window_bgra(hwnd, size.0, size.1)
        .and_then(|buf| ink_bbox(&buf, size.0, size.1));
    let key = (size.0, size.1, (scale * 96.0).round() as i32);
    if plausible_bar(box_opt, size.0, size.1, scale) {
        let b = box_opt.unwrap();
        BAR_CACHE.lock().insert(hwnd, (now, size, b));
        BAR_LAST.lock().insert(key, b);
        return (b, true);
    }
    BAR_CACHE.lock().remove(&hwnd);
    if let Some(last) = BAR_LAST.lock().get(&key).copied() {
        return (last, false);
    }
    let y = (109.0 * scale).round() as i32;
    let h = ((70.0 * scale).round() as i32).min(size.1 - y);
    ((0, y, size.0, h), false)
}

pub fn wetype_candidate_rect(hwnd_opt: Option<isize>) -> Option<WindowRect> {
    let hwnd = hwnd_opt.unwrap_or_else(wetype_candidate_hwnd);
    if hwnd == 0 || !unsafe { IsWindowVisible(HWND(hwnd as _)).as_bool() } {
        return None;
    }
    let rect = window_rect(hwnd)?;
    if rect.w <= 0 || rect.h <= 0 {
        return None;
    }
    let dpi = unsafe { GetDpiForWindow(HWND(hwnd as _)) };
    let scale = (if dpi == 0 { 96 } else { dpi }) as f64 / 96.0;
    let ((bx, by, bw, bh), measured) = if is_native_wetype_window(hwnd) {
        native_wetype_bar(hwnd, &rect, scale)
    } else {
        wetype_bar(hwnd, &rect, scale)
    };
    if bh <= 0 {
        return None;
    }
    Some(WindowRect {
        x: rect.x + bx,
        y: rect.y + by,
        w: bw,
        h: bh,
        canvas: Some(rect),
        caret: None,
        measured,
    })
}

// --- WinEvent hooks (thread-local context, event-driven, sleeps in GetMessageW) ---

struct HookCtx {
    target_hwnd: Arc<AtomicIsize>,
    on_event: Arc<dyn Fn() + Send + Sync>,
}

thread_local! {
    static HOOK_CTX: std::cell::RefCell<Option<Arc<HookCtx>>> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time_ms: u32,
) {
    HOOK_CTX.with(|cell| {
        if let Some(ctx) = cell.borrow().as_ref() {
            if event == EVENT_SYSTEM_FOREGROUND || event == EVENT_OBJECT_FOCUS {
                (ctx.on_event)();
            } else if id_object == OBJID_WINDOW.0
                && id_child == 0
                && (hwnd.0 as isize) == ctx.target_hwnd.load(Ordering::Relaxed)
            {
                (ctx.on_event)();
            }
        }
    });
}

#[derive(Clone)]
pub struct WindowEventsHandle {
    tid: Arc<AtomicU32>,
    target_hwnd: Arc<AtomicIsize>,
    stopped: Arc<AtomicBool>,
}

impl WindowEventsHandle {
    pub fn clone_for_thread(&self) -> Self {
        self.clone()
    }

    pub fn target_hwnd(&self) -> isize {
        self.target_hwnd.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        let tid = self.tid.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub fn create_window_events_handle() -> WindowEventsHandle {
    WindowEventsHandle {
        tid: Arc::new(AtomicU32::new(0)),
        target_hwnd: Arc::new(AtomicIsize::new(0)),
        stopped: Arc::new(AtomicBool::new(false)),
    }
}

pub fn run_window_events<F, E>(
    handle: &WindowEventsHandle,
    mut find_hwnd: F,
    on_event: E,
    rescan_ms: u32,
) where
    F: FnMut() -> isize,
    E: Fn() + Send + Sync + 'static,
{
    let tid = unsafe { GetCurrentThreadId() };
    handle.tid.store(tid, Ordering::Relaxed);
    if handle.stopped.load(Ordering::Relaxed) {
        return;
    }
    let on_event: Arc<dyn Fn() + Send + Sync> = Arc::new(on_event);
    let ctx = Arc::new(HookCtx {
        target_hwnd: handle.target_hwnd.clone(),
        on_event: on_event.clone(),
    });
    HOOK_CTX.with(|c| *c.borrow_mut() = Some(ctx));

    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    let h_fg = unsafe {
        SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(win_event_proc), 0, 0, flags)
    };
    let h_focus = unsafe {
        SetWinEventHook(EVENT_OBJECT_FOCUS, EVENT_OBJECT_FOCUS, None, Some(win_event_proc), 0, 0, flags)
    };
    let mut target_pid = 0u32;
    let mut target_hook = HWINEVENTHOOK::default();

    let mut retarget = |find: &mut F| {
        let hwnd = find();
        let pid = if hwnd != 0 { window_pid(hwnd) } else { 0 };
        let prev = handle.target_hwnd.swap(hwnd, Ordering::Relaxed);
        let changed = hwnd != prev;
        if pid != target_pid {
            if !target_hook.0.is_null() {
                unsafe {
                    let _ = UnhookWinEvent(target_hook);
                }
                target_hook = HWINEVENTHOOK::default();
            }
            target_pid = pid;
            if pid != 0 {
                target_hook = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_SHOW,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        None,
                        Some(win_event_proc),
                        pid,
                        0,
                        flags,
                    )
                };
            }
        }
        if changed {
            on_event();
        }
    };

    retarget(&mut find_hwnd);
    on_event();
    let timer_id = unsafe { SetTimer(None, 0, rescan_ms, None) };

    let mut msg = MSG::default();
    unsafe {
        while !handle.stopped.load(Ordering::Relaxed) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_TIMER {
                retarget(&mut find_hwnd);
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if timer_id != 0 {
            let _ = KillTimer(None, timer_id);
        }
        if !target_hook.0.is_null() {
            let _ = UnhookWinEvent(target_hook);
        }
        if !h_fg.0.is_null() {
            let _ = UnhookWinEvent(h_fg);
        }
        if !h_focus.0.is_null() {
            let _ = UnhookWinEvent(h_focus);
        }
    }
    HOOK_CTX.with(|c| *c.borrow_mut() = None);
}

// --- Input ---

fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: INJECT_TAG,
            },
        },
    }
}

pub fn send_unicode(text: &str) -> usize {
    let mut events = Vec::with_capacity(text.len() * 2);
    for code in text.encode_utf16() {
        if code == 0x0A {
            events.push(key_input(0x0D, 0, 0));
            events.push(key_input(0x0D, 0, KEYEVENTF_KEYUP.0));
        } else {
            events.push(key_input(0, code, KEYEVENTF_UNICODE.0));
            events.push(key_input(0, code, KEYEVENTF_UNICODE.0 | KEYEVENTF_KEYUP.0));
        }
    }
    if events.is_empty() {
        return 0;
    }
    unsafe { SendInput(&events, std::mem::size_of::<INPUT>() as i32) as usize }
}

pub fn send_key(vk: u16) -> usize {
    let events = [key_input(vk, 0, 0), key_input(vk, 0, KEYEVENTF_KEYUP.0)];
    unsafe { SendInput(&events, std::mem::size_of::<INPUT>() as i32) as usize }
}

pub fn modifiers_down() -> Vec<String> {
    let checks: &[(i32, &str)] = &[
        (0x10, "shift"),
        (0x11, "ctrl"),
        (0x12, "alt"),
        (0x5B, "win"),
        (0x5C, "win"),
    ];
    let mut set = HashSet::new();
    for &(vk, name) in checks {
        if (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0 {
            set.insert(name.to_string());
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    out
}
