//! Thin Win32 helpers for overlays, monitor DPI, clipboard, registry autostart, and shell open.

use std::ffi::c_void;
use translate_shared::layout::Rect;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, MessageBoxW, IDYES, MB_ICONINFORMATION, MB_OK, MB_YESNO, SW_SHOWNORMAL,
};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn enable_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub struct Monitor {
    pub work: Rect,
    pub scale: f64,
}

fn monitor_info(hm: HMONITOR) -> Monitor {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GetMonitorInfoW(hm, &mut mi);
    }
    let (mut dx, mut dy) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    }
    let w = mi.rcWork;
    Monitor {
        work: Rect::new(
            w.left as f64,
            w.top as f64,
            (w.right - w.left) as f64,
            (w.bottom - w.top) as f64,
        ),
        scale: dx.max(96) as f64 / 96.0,
    }
}

pub fn monitor_for(r: &Rect) -> Monitor {
    let rc = RECT {
        left: r.x as i32,
        top: r.y as i32,
        right: r.r() as i32,
        bottom: r.b() as i32,
    };
    monitor_info(unsafe { MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST) })
}

pub fn monitor_at_cursor() -> Monitor {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    monitor_info(unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) })
}

pub fn set_clipboard(text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let w = wide(text);
    unsafe {
        for _ in 0..10 {
            if OpenClipboard(None).is_ok() {
                let _ = EmptyClipboard();
                let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) else {
                    let _ = CloseClipboard();
                    return false;
                };
                let p = GlobalLock(mem) as *mut u16;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                    let _ = GlobalUnlock(mem);
                    let ok = SetClipboardData(
                        CF_UNICODETEXT,
                        Some(windows::Win32::Foundation::HANDLE(mem.0)),
                    )
                    .is_ok();
                    let _ = CloseClipboard();
                    return ok;
                }
                let _ = CloseClipboard();
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
    false
}

pub fn system_dark() -> bool {
    let path = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("AppsUseLightTheme");
    let mut v: u32 = 1;
    let mut sz = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut c_void),
            Some(&mut sz),
        )
    };
    r.is_ok() && v == 0
}

pub fn set_run_entry(on: bool, exe: &str) -> bool {
    let path = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = wide("Translate");
    let mut key = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), Some(0), KEY_SET_VALUE, &mut key) }
        .is_err()
    {
        return false;
    }
    let ok = if on {
        let v = wide(&format!("\"{exe}\""));
        let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
        unsafe { RegSetValueExW(key, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes)).is_ok() }
    } else {
        let r = unsafe { RegDeleteValueW(key, PCWSTR(name.as_ptr())) };
        r.is_ok() || r.0 == 2
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    ok
}

pub fn open_path(path: &str) {
    let op = wide("open");
    let p = wide(path);
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(p.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn message_box(title: &str, text: &str, yes_no: bool) -> bool {
    let t = wide(title);
    let m = wide(text);
    let flags = if yes_no {
        MB_YESNO | MB_ICONINFORMATION
    } else {
        MB_OK | MB_ICONINFORMATION
    };
    unsafe { MessageBoxW(None, PCWSTR(m.as_ptr()), PCWSTR(t.as_ptr()), flags) == IDYES }
}
