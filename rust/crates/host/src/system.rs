//! Global shortcuts (RegisterHotKey), single-instance mutex, and WM_SETTINGCHANGE theme events.

use crate::log;
use crate::win::wide;
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use std::collections::HashMap;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetMessageW, KillTimer,
    PostMessageW, RegisterClassW, SetTimer, TranslateMessage, MSG, WM_APP, WM_HOTKEY,
    WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

pub enum SysEvent {
    Hotkey(String),
    HotkeysUnavailable(Vec<String>),
    OpenSettings,
    ThemeChanged,
}

const WM_APP_OPEN: u32 = WM_APP + 1;
const WM_APP_HOTKEYS: u32 = WM_APP + 2;
const RETRY_TIMER: usize = 7;

struct Shared {
    tx: Box<dyn Fn(SysEvent) + Send>,
    wanted: Vec<String>,
    registered: HashMap<i32, String>,
    retries: u32,
    unavailable: Vec<String>,
}

static SHARED: OnceCell<Mutex<Shared>> = OnceCell::new();
static HWND_CELL: OnceCell<isize> = OnceCell::new();

pub fn fnv(s: &str) -> u32 {
    s.to_lowercase()
        .bytes()
        .fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

fn class_name(profile: &str) -> String {
    format!("TranslateHost-{:08x}", fnv(profile))
}

pub fn already_running(profile: &str) -> bool {
    let name = wide(&format!("Local\\Translate-{:08x}", fnv(profile)));
    unsafe {
        let m = CreateMutexW(None, true, PCWSTR(name.as_ptr()));
        if m.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS {
            let cls = wide(&class_name(profile));
            for _ in 0..50 {
                if let Ok(h) = FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) {
                    if !h.0.is_null() {
                        let _ = PostMessageW(Some(h), WM_APP_OPEN, WPARAM(0), LPARAM(0));
                        break;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            return true;
        }
        false
    }
}

pub fn parse_accel(acc: &str) -> Option<(u32, u32)> {
    let mut mods = 0x4000u32; // MOD_NOREPEAT
    let mut vk = None;
    for part in acc.split('+') {
        match part.trim().to_ascii_lowercase().as_str() {
            "alt" | "option" => mods |= 0x1,
            "ctrl" | "control" | "cmdorctrl" | "commandorcontrol" => mods |= 0x2,
            "shift" => mods |= 0x4,
            "win" | "super" | "meta" => mods |= 0x8,
            "`" => vk = Some(0xC0),
            "up" => vk = Some(0x26),
            "down" => vk = Some(0x28),
            "left" => vk = Some(0x25),
            "right" => vk = Some(0x27),
            "pageup" => vk = Some(0x21),
            "pagedown" => vk = Some(0x22),
            "space" => vk = Some(0x20),
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                vk = Some(k.to_ascii_uppercase().as_bytes()[0] as u32)
            }
            k if k.starts_with('f') => {
                let n = k[1..].parse::<u32>().ok()?;
                if (1..=24).contains(&n) {
                    vk = Some(0x6F + n);
                } else {
                    return None;
                }
            }
            _ => return None,
        }
    }
    vk.map(|v| (mods, v))
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            if let Some(s) = SHARED.get() {
                let g = s.lock();
                if let Some(name) = g.registered.get(&(wp.0 as i32)) {
                    (g.tx)(SysEvent::Hotkey(name.clone()));
                }
            }
            LRESULT(0)
        }
        WM_APP_OPEN => {
            if let Some(s) = SHARED.get() {
                (s.lock().tx)(SysEvent::OpenSettings);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == RETRY_TIMER => {
            let _ = KillTimer(Some(h), RETRY_TIMER);
            let _ = PostMessageW(Some(h), WM_APP_HOTKEYS, WPARAM(1), LPARAM(0));
            LRESULT(0)
        }
        WM_APP_HOTKEYS => {
            let mut failed = false;
            let mut missing = Vec::new();
            if let Some(s) = SHARED.get() {
                let mut g = s.lock();
                if wp.0 == 0 {
                    g.retries = 0;
                }
                let want = g.wanted.clone();
                let to_drop: Vec<i32> = g
                    .registered
                    .iter()
                    .filter(|(_, n)| !want.contains(n))
                    .map(|(id, _)| *id)
                    .collect();
                for id in to_drop {
                    let _ = UnregisterHotKey(Some(h), id);
                    g.registered.remove(&id);
                }
                for name in want {
                    if g.registered.values().any(|n| *n == name) {
                        continue;
                    }
                    if let Some((mods, vk)) = parse_accel(&name) {
                        let id = (1..0xBFFF).find(|i| !g.registered.contains_key(i)).unwrap();
                        if RegisterHotKey(Some(h), id, HOT_KEY_MODIFIERS(mods), vk).is_ok() {
                            g.registered.insert(id, name);
                        } else {
                            failed = true;
                            missing.push(name.clone());
                            if g.retries == 0 {
                                log::warn(format!("shortcut unavailable: {name} (retrying)"));
                            }
                        }
                    }
                }
                if failed && g.retries < 30 {
                    g.retries += 1;
                    let _ = SetTimer(Some(h), RETRY_TIMER, 2000, None);
                } else if !failed && g.retries > 0 {
                    log::info("shortcuts registered after retrying");
                    g.retries = 0;
                }
                if missing != g.unavailable {
                    g.unavailable = missing.clone();
                    (g.tx)(SysEvent::HotkeysUnavailable(missing));
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if lp.0 != 0 {
                let p = lp.0 as *const u16;
                let len = (0..256).take_while(|&i| *p.add(i) != 0).count();
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
                if s == "ImmersiveColorSet" {
                    if let Some(sh) = SHARED.get() {
                        (sh.lock().tx)(SysEvent::ThemeChanged);
                    }
                }
            }
            DefWindowProcW(h, msg, wp, lp)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

pub fn start(profile: &str, tx: impl Fn(SysEvent) + Send + 'static) {
    let _ = SHARED.set(Mutex::new(Shared {
        tx: Box::new(tx),
        wanted: vec![],
        registered: HashMap::new(),
        retries: 0,
        unavailable: vec![],
    }));
    let cls = class_name(profile);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || unsafe {
        let name = wide(&cls);
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: PCWSTR(name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let h = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(name.as_ptr()),
            PCWSTR(name.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .unwrap_or_default();
        let _ = HWND_CELL.set(h.0 as isize);
        let _ = ready_tx.send(());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
    let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
}

pub fn set_hotkeys(names: Vec<String>) {
    if let (Some(s), Some(h)) = (SHARED.get(), HWND_CELL.get()) {
        s.lock().wanted = names;
        unsafe {
            let _ = PostMessageW(Some(HWND(*h as _)), WM_APP_HOTKEYS, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn hotkey_available(name: &str) -> bool {
    let Some((mods, vk)) = parse_accel(name) else {
        return false;
    };
    if let Some(s) = SHARED.get() {
        if s.lock()
            .registered
            .values()
            .any(|n| n.eq_ignore_ascii_case(name))
        {
            return true;
        }
    }
    unsafe {
        if RegisterHotKey(None, 0xBFF0, HOT_KEY_MODIFIERS(mods), vk).is_err() {
            return false;
        }
        let _ = UnregisterHotKey(None, 0xBFF0);
    }
    true
}
