//! On-demand pure-Rust Settings window (`Translate.exe --settings`) built with Slint.
//! Frameless window visually aligned with `prototype/src/settings/` (OKLCH -> sRGB tokens,
//! custom 32 px title bar with `overlap` app mark, Lucide vector nav icons, custom controls).
//! Spawned on demand and destroyed on close (0 MB RAM while typing).

use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::io::{BufRead, BufReader, Write};
use std::rc::Rc;
use std::sync::Arc;
use translate_shared::config;
use translate_shared::i18n::{native_name, resolve_lang, system_lang, target_code, t, t_vars};

pub mod ocr_ui;
pub mod popup;
pub mod vocab_ui;

pub(crate) mod win_chrome {
    use parking_lot::Mutex;
    use serde_json::{json, Map, Value};
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, EnumWindows, GetClassNameW, GetClientRect, GetWindow,
        GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        IsZoomed, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_WNDPROC,
        GWL_EXSTYLE, GWL_STYLE, GW_OWNER, HWND_NOTOPMOST, HWND_TOPMOST, MINMAXINFO,
        NCCALCSIZE_PARAMS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SWP_SHOWWINDOW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_EXITSIZEMOVE,
        WM_GETMINMAXINFO, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST, WM_SIZE, WNDPROC,
        WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SYSMENU, WS_THICKFRAME,
    };

    const HTCLIENT: isize = 1;
    const HTCAPTION: isize = 2;
    const HTLEFT: isize = 10;
    const HTRIGHT: isize = 11;
    const HTTOP: isize = 12;
    const HTTOPLEFT: isize = 13;
    const HTTOPRIGHT: isize = 14;
    const HTBOTTOM: isize = 15;
    const HTBOTTOMLEFT: isize = 16;
    const HTBOTTOMRIGHT: isize = 17;

    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_ROUND: u32 = 2;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: RECT,
        rc_work: RECT,
        dw_flags: u32,
    }

    #[repr(C)]
    struct Margins {
        cx_left_width: i32,
        cx_right_width: i32,
        cy_top_height: i32,
        cy_bottom_height: i32,
    }

    static PREV_WNDPROC: AtomicIsize = AtomicIsize::new(0);
    static BTN_W_PX: AtomicIsize = AtomicIsize::new(132);
    static MIN_W_DP: AtomicI32 = AtomicI32::new(680);
    static MIN_H_DP: AtomicI32 = AtomicI32::new(460);
    static LAST_ZOOMED: AtomicBool = AtomicBool::new(false);
    static RESTORING: AtomicBool = AtomicBool::new(false);
    static PERSIST: Mutex<Option<(String, PathBuf)>> = Mutex::new(None);
    static MAX_CB: Mutex<Option<Box<dyn Fn(bool) + Send + 'static>>> = Mutex::new(None);

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
        fn DwmExtendFrameIntoClientArea(hwnd: *mut c_void, margins: *const Margins) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn ScreenToClient(hwnd: HWND, lp_point: *mut POINT) -> BOOL;
        fn GetDpiForWindow(hwnd: HWND) -> u32;
        fn MonitorFromWindow(hwnd: HWND, dw_flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(hmonitor: *mut c_void, lpmi: *mut MonitorInfo) -> BOOL;
    }

    pub struct ChromeOpts {
        pub key: &'static str,
        pub btn_w_dp: f64,
        pub min_w_dp: i32,
        pub min_h_dp: i32,
        pub user_data: Option<PathBuf>,
        pub on_max_changed: Option<Box<dyn Fn(bool) + Send + 'static>>,
    }

    pub fn parse_user_data_arg() -> Option<PathBuf> {
        std::env::args()
            .find_map(|a| a.strip_prefix("--user-data-dir=").map(PathBuf::from))
    }

    fn state_path(dir: &std::path::Path) -> PathBuf {
        dir.join("window-state.json")
    }

    fn load_saved_entry(dir: &std::path::Path, key: &str) -> Option<(i32, i32, bool)> {
        let text = std::fs::read_to_string(state_path(dir)).ok()?;
        let root: Value = serde_json::from_str(&text).ok()?;
        let entry = root.get(key)?.as_object()?;
        let w = entry.get("w").and_then(Value::as_i64).unwrap_or(0) as i32;
        let h = entry.get("h").and_then(Value::as_i64).unwrap_or(0) as i32;
        let maximized = entry.get("maximized").and_then(Value::as_bool).unwrap_or(false);
        Some((w, h, maximized))
    }

    fn persist_window_state(hwnd: HWND, update_size: bool, maximized_opt: Option<bool>) {
        if RESTORING.load(Ordering::Acquire) {
            return;
        }
        let Some((key, dir)) = PERSIST.lock().clone() else {
            return;
        };
        let path = state_path(&dir);
        let mut root: Map<String, Value> = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        let mut entry = root
            .get(&key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if update_size {
            unsafe {
                if !IsZoomed(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                    let mut rc = RECT::default();
                    if GetWindowRect(hwnd, &mut rc).is_ok() {
                        let dpi = GetDpiForWindow(hwnd).max(96) as f64;
                        let scale = dpi / 96.0;
                        let w = ((rc.right - rc.left) as f64 / scale).round() as i32;
                        let h = ((rc.bottom - rc.top) as f64 / scale).round() as i32;
                        let min_w = MIN_W_DP.load(Ordering::Acquire);
                        let min_h = MIN_H_DP.load(Ordering::Acquire);
                        if w >= min_w && h >= min_h {
                            entry.insert("w".into(), json!(w));
                            entry.insert("h".into(), json!(h));
                        }
                    }
                }
            }
        }
        if let Some(m) = maximized_opt {
            entry.insert("maximized".into(), json!(m));
        }
        root.insert(key, Value::Object(entry));
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(text) = serde_json::to_string_pretty(&Value::Object(root)) {
            let _ = std::fs::write(&path, text);
        }
    }

    unsafe fn monitor_info_for(hwnd: HWND) -> Option<MonitorInfo> {
        let mut mi = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: RECT::default(),
            rc_work: RECT::default(),
            dw_flags: 0,
        };
        let hm = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !hm.is_null() && GetMonitorInfoW(hm, &mut mi).as_bool() {
            Some(mi)
        } else {
            None
        }
    }

    unsafe extern "system" fn find_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId()
            && IsWindowVisible(hwnd).as_bool()
            && GetWindow(hwnd, GW_OWNER).map(|h| h.0.is_null()).unwrap_or(true)
        {
            let mut cls = [0u16; 128];
            let len = GetClassNameW(hwnd, &mut cls);
            let cls_name = String::from_utf16_lossy(&cls[..len as usize]);
            if cls_name != "Winit Thread Event Target" {
                *(lp.0 as *mut isize) = hwnd.0 as isize;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    fn own_hwnd() -> Option<HWND> {
        let mut found = 0isize;
        unsafe {
            let _ = EnumWindows(Some(find_cb), LPARAM(&mut found as *mut isize as isize));
        }
        if found != 0 {
            Some(HWND(found as _))
        } else {
            None
        }
    }

    unsafe extern "system" fn chrome_wndproc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> LRESULT {
        let prev_raw = PREV_WNDPROC.load(Ordering::Acquire);
        let prev: WNDPROC = if prev_raw != 0 {
            Some(std::mem::transmute::<
                isize,
                unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            >(prev_raw))
        } else {
            None
        };

        if msg == WM_NCCALCSIZE && wp.0 != 0 {
            if IsZoomed(hwnd).as_bool() {
                if let Some(mi) = monitor_info_for(hwnd) {
                    let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                    params.rgrc[0] = mi.rc_work;
                }
            }
            return LRESULT(0);
        }

        if msg == WM_NCACTIVATE {
            return DefWindowProcW(hwnd, msg, wp, LPARAM(-1));
        }

        if msg == WM_GETMINMAXINFO {
            let mmi = &mut *(lp.0 as *mut MINMAXINFO);
            let dpi = GetDpiForWindow(hwnd).max(96) as f64;
            let scale = dpi / 96.0;
            let min_w = MIN_W_DP.load(Ordering::Acquire).max(200) as f64;
            let min_h = MIN_H_DP.load(Ordering::Acquire).max(160) as f64;
            mmi.ptMinTrackSize.x = (min_w * scale).round() as i32;
            mmi.ptMinTrackSize.y = (min_h * scale).round() as i32;
            if let Some(mi) = monitor_info_for(hwnd) {
                mmi.ptMaxPosition.x = mi.rc_work.left - mi.rc_monitor.left;
                mmi.ptMaxPosition.y = mi.rc_work.top - mi.rc_monitor.top;
                mmi.ptMaxSize.x = mi.rc_work.right - mi.rc_work.left;
                mmi.ptMaxSize.y = mi.rc_work.bottom - mi.rc_work.top;
            }
            return LRESULT(0);
        }

        let res = CallWindowProcW(prev, hwnd, msg, wp, lp);

        if msg == WM_NCHITTEST && res.0 == HTCLIENT && !IsIconic(hwnd).as_bool() {
            let sx = (lp.0 & 0xFFFF) as i16 as i32;
            let sy = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut pt);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let client_w = rc.right - rc.left;
            let client_h = rc.bottom - rc.top;
            let dpi = GetDpiForWindow(hwnd).max(96) as f64;
            let scale = dpi / 96.0;

            if !IsZoomed(hwnd).as_bool() {
                let edge = (6.0 * scale).round().max(5.0) as i32;
                let top_edge = (5.0 * scale).round().max(4.0) as i32;
                let corner = (12.0 * scale).round().max(10.0) as i32;
                let near_l = pt.x >= 0 && pt.x < edge;
                let near_r = pt.x <= client_w && pt.x >= client_w - edge;
                let near_t = pt.y >= 0 && pt.y < top_edge;
                let near_b = pt.y <= client_h && pt.y >= client_h - edge;
                let c_l = pt.x >= 0 && pt.x < corner;
                let c_r = pt.x <= client_w && pt.x >= client_w - corner;
                let c_t = pt.y >= 0 && pt.y < corner;
                let c_b = pt.y <= client_h && pt.y >= client_h - corner;

                if (near_t && c_l) || (near_l && c_t) {
                    return LRESULT(HTTOPLEFT);
                }
                if (near_t && c_r) || (near_r && c_t) {
                    return LRESULT(HTTOPRIGHT);
                }
                if (near_b && c_l) || (near_l && c_b) {
                    return LRESULT(HTBOTTOMLEFT);
                }
                if (near_b && c_r) || (near_r && c_b) {
                    return LRESULT(HTBOTTOMRIGHT);
                }
                if near_l {
                    return LRESULT(HTLEFT);
                }
                if near_r {
                    return LRESULT(HTRIGHT);
                }
                if near_t {
                    return LRESULT(HTTOP);
                }
                if near_b {
                    return LRESULT(HTBOTTOM);
                }
            }

            let title_h = (32.0 * scale).round() as i32;
            let btn_px = BTN_W_PX.load(Ordering::Acquire).max(40) as f64;
            let btn_w = (btn_px * scale).round() as i32;
            if pt.y >= 0 && pt.y < title_h && pt.x >= 0 && pt.x < (client_w - btn_w) {
                return LRESULT(HTCAPTION);
            }
        }

        if msg == WM_SIZE {
            let zoomed = IsZoomed(hwnd).as_bool();
            let prev_zoomed = LAST_ZOOMED.swap(zoomed, Ordering::AcqRel);
            if prev_zoomed != zoomed {
                if let Some(cb) = MAX_CB.lock().as_ref() {
                    cb(zoomed);
                }
                if !IsIconic(hwnd).as_bool() {
                    persist_window_state(hwnd, false, Some(zoomed));
                }
            }
        }

        if msg == WM_EXITSIZEMOVE {
            persist_window_state(hwnd, true, Some(IsZoomed(hwnd).as_bool()));
        }

        res
    }

    pub fn install_chrome_ex(opts: ChromeOpts) {
        BTN_W_PX.store(opts.btn_w_dp.round() as isize, Ordering::Release);
        MIN_W_DP.store(opts.min_w_dp, Ordering::Release);
        MIN_H_DP.store(opts.min_h_dp, Ordering::Release);
        *MAX_CB.lock() = opts.on_max_changed;
        *PERSIST.lock() = opts.user_data.clone().map(|d| (opts.key.to_string(), d));

        if let Some(hwnd) = own_hwnd() {
            unsafe {
                let pref = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    hwnd.0,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &pref as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );
                let margins = Margins {
                    cx_left_width: 0,
                    cx_right_width: 0,
                    cy_top_height: 0,
                    cy_bottom_height: 1,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd.0, &margins);

                let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
                let wanted = style
                    | WS_THICKFRAME.0
                    | WS_MAXIMIZEBOX.0
                    | WS_MINIMIZEBOX.0
                    | WS_SYSMENU.0;
                if wanted != style {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, wanted as usize as isize);
                }

                if PREV_WNDPROC.load(Ordering::Acquire) == 0 {
                    let prev = SetWindowLongPtrW(
                        hwnd,
                        GWLP_WNDPROC,
                        chrome_wndproc as *const () as usize as isize,
                    );
                    if prev != 0 {
                        PREV_WNDPROC.store(prev, Ordering::Release);
                    }
                }

                let mut applied_pos = false;
                if opts.key != "ocr" {
                    if let Some(dir) = opts.user_data.as_deref() {
                        if let Some((sw, sh, smax)) = load_saved_entry(dir, opts.key) {
                            RESTORING.store(true, Ordering::Release);
                            let dpi = GetDpiForWindow(hwnd).max(96) as f64;
                            let scale = dpi / 96.0;
                            if sw >= opts.min_w_dp && sh >= opts.min_h_dp {
                                if let Some(mi) = monitor_info_for(hwnd) {
                                    let work_w = (mi.rc_work.right - mi.rc_work.left).max(320);
                                    let work_h = (mi.rc_work.bottom - mi.rc_work.top).max(240);
                                    let pw = ((sw as f64 * scale).round() as i32)
                                        .clamp((opts.min_w_dp as f64 * scale).round() as i32, work_w);
                                    let ph = ((sh as f64 * scale).round() as i32)
                                        .clamp((opts.min_h_dp as f64 * scale).round() as i32, work_h);
                                    let nx = mi.rc_work.left + ((work_w - pw) / 2).max(0);
                                    let ny = mi.rc_work.top + ((work_h - ph) / 2).max(0);
                                    let _ = SetWindowPos(
                                        hwnd,
                                        None,
                                        nx,
                                        ny,
                                        pw,
                                        ph,
                                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                                    );
                                    applied_pos = true;
                                }
                            }
                            if smax {
                                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                            }
                            RESTORING.store(false, Ordering::Release);
                        }
                    }
                }

                if !applied_pos {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    );
                }

                let zoomed = IsZoomed(hwnd).as_bool();
                LAST_ZOOMED.store(zoomed, Ordering::Release);
                if zoomed {
                    if let Some(cb) = MAX_CB.lock().as_ref() {
                        cb(true);
                    }
                }
            }
        }
    }

    pub fn set_topmost(topmost: bool) {
        if let Some(hwnd) = own_hwnd() {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    pub fn minimize() {
        if let Some(hwnd) = own_hwnd() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    }

    pub fn toggle_maximize() {
        if let Some(hwnd) = own_hwnd() {
            unsafe {
                let cmd = if IsZoomed(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                };
                let _ = ShowWindow(hwnd, cmd);
            }
        }
    }

    #[repr(C)]
    struct Size {
        cx: i32,
        cy: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetDC(hwnd: HWND) -> *mut c_void;
        fn ReleaseDC(hwnd: HWND, hdc: *mut c_void) -> i32;
        fn AllowSetForegroundWindow(dw_process_id: u32) -> BOOL;
    }

    pub fn allow_any_foreground() {
        unsafe {
            let _ = AllowSetForegroundWindow(0xFFFF_FFFF);
        }
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateFontW(
            c_height: i32,
            c_width: i32,
            c_escapement: i32,
            c_orientation: i32,
            c_weight: i32,
            b_italic: u32,
            b_underline: u32,
            b_strike_out: u32,
            i_char_set: u32,
            i_out_precision: u32,
            i_clip_precision: u32,
            i_quality: u32,
            i_pitch_and_family: u32,
            psz_face_name: *const u16,
        ) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> BOOL;
        fn GetTextExtentPoint32W(
            hdc: *mut c_void,
            lp_string: *const u16,
            c: i32,
            psizl: *mut Size,
        ) -> BOOL;
    }

    /// Resize the OCR window snugly to match the actual rendered width & height of `text`
    /// (Microsoft YaHei UI 13dp) so unmerged narrow columns never leave half a blank window.
    pub fn fit_ocr_window_to_text(text: &str, merge_lines: bool, center: bool) {
        let Some(hwnd) = own_hwnd() else { return };
        unsafe {
            if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return;
            }
            let Some(mi) = monitor_info_for(hwnd) else { return };
            let dpi = GetDpiForWindow(hwnd).max(96) as f64;
            let scale = dpi / 96.0;
            let work_w = (mi.rc_work.right - mi.rc_work.left).max(480);
            let work_h = (mi.rc_work.bottom - mi.rc_work.top).max(320);
            let work_w_dp = work_w as f64 / scale;
            let work_h_dp = work_h as f64 / scale;
            let min_w_dp = MIN_W_DP.load(Ordering::Acquire).max(420) as f64;
            let min_h_dp = MIN_H_DP.load(Ordering::Acquire).max(220) as f64;
            let max_w_dp = (work_w_dp * 0.84).min(980.0).max(min_w_dp);
            let max_h_dp = (work_h_dp * 0.82).min(780.0).max(min_h_dp);

            let hdc = GetDC(hwnd);
            if hdc.is_null() {
                return;
            }
            let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
            let fh = -(13.0 * scale).round() as i32;
            let hfont = CreateFontW(fh, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            let old_f = if !hfont.is_null() {
                SelectObject(hdc, hfont)
            } else {
                std::ptr::null_mut()
            };

            let mut max_line_dp = 0.0f64;
            let mut line_h_dp = 18.5f64;
            let mut line_widths_dp = Vec::new();
            for line in text.lines() {
                let u16s: Vec<u16> = line.encode_utf16().collect();
                let mut sz = Size { cx: 0, cy: 0 };
                if !u16s.is_empty()
                    && GetTextExtentPoint32W(hdc, u16s.as_ptr(), u16s.len() as i32, &mut sz)
                        .as_bool()
                {
                    let wd = sz.cx as f64 / scale;
                    let hd = sz.cy as f64 / scale;
                    if wd > max_line_dp {
                        max_line_dp = wd;
                    }
                    if hd > line_h_dp {
                        line_h_dp = hd;
                    }
                    line_widths_dp.push(wd);
                } else {
                    line_widths_dp.push(0.0);
                }
            }
            if !old_f.is_null() {
                SelectObject(hdc, old_f);
            }
            if !hfont.is_null() {
                let _ = DeleteObject(hfont);
            }
            let _ = ReleaseDC(hwnd, hdc);

            let pad_w_dp = 86.0; // outer 24 + card 20 + sv 16 + scrollbar & wrap safety 26
            let pad_h_dp = 166.0; // title 32 + paddings + header + bottom bar + slack

            let target_w_dp = if merge_lines {
                if max_line_dp + pad_w_dp <= 680.0 {
                    (max_line_dp + pad_w_dp).clamp(min_w_dp, max_w_dp)
                } else {
                    680.0f64.clamp(min_w_dp, max_w_dp)
                }
            } else {
                (max_line_dp + pad_w_dp).clamp(min_w_dp, max_w_dp)
            };

            let inner_w_dp = (target_w_dp - pad_w_dp).max(160.0);
            let mut total_lines = 0usize;
            for wd in line_widths_dp {
                total_lines += ((wd / inner_w_dp).ceil() as usize).max(1);
            }
            let total_lines = total_lines.max(2);
            let target_h_dp = ((total_lines as f64) * line_h_dp * 1.06 + pad_h_dp)
                .clamp(min_h_dp, max_h_dp);

            let pw = (target_w_dp * scale).round() as i32;
            let ph = (target_h_dp * scale).round() as i32;

            let (nx, ny) = if center {
                (
                    mi.rc_work.left + ((work_w - pw) / 2).max(0),
                    mi.rc_work.top + ((work_h - ph) / 2).max(0),
                )
            } else {
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                let x = rc.left.clamp(mi.rc_work.left, (mi.rc_work.right - pw).max(mi.rc_work.left));
                let y = rc.top.clamp(mi.rc_work.top, (mi.rc_work.bottom - ph).max(mi.rc_work.top));
                (x, y)
            };

            let _ = SetWindowPos(
                hwnd,
                None,
                nx,
                ny,
                pw,
                ph,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn focus() {
        if let Some(hwnd) = own_hwnd() {
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                // Cross-process SetForegroundWindow can be blocked when launched from Settings;
                // a transient TOPMOST -> NOTOPMOST pop reliably places the window visually above
                // Settings without locking it topmost.
                let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
                if (ex & WS_EX_TOPMOST.0) == 0 {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_NOTOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

slint::slint! {
    import { ScrollView } from "std-widgets.slint";

    export struct DenyItem {
        name: string,
    }

    export struct PopupEngineRow {
        id: string,
        name: string,
        desc: string,
        enabled: bool,
        can-up: bool,
        can-down: bool,
    }

    // ---- Design-system primitives matching prototype/src/ui/primitives.tsx ----

    component PButton inherits Rectangle {
        in property <string> text;
        in property <string> variant: "secondary"; // secondary | primary | ghost | danger
        in property <bool> sm: false;
        in property <bool> enabled: true;
        in property <string> icon-kind: ""; // "" | plus | trash | folder | power | ext
        in property <bool> is-dark: false;
        in property <color> fg;
        in property <color> fg2;
        in property <color> fg3;
        in property <color> fg4;
        in property <color> raised;
        in property <color> sunken;
        in property <color> hover-bg;
        in property <color> press-bg;
        in property <color> line;
        in property <color> line-soft;
        in property <color> accent;
        in property <color> accent-hover;
        in property <color> on-accent;
        in property <color> danger-text;
        in property <color> danger-soft;
        callback clicked;

        property <bool> hov: ta.has-hover && enabled;
        property <bool> prs: ta.pressed && enabled;

        height: sm ? 24px : 32px;
        min-width: sm ? 44px : 56px;
        horizontal-stretch: 0;
        border-radius: 6px;
        opacity: (enabled || variant == "primary") ? 1.0 : 0.45;
        background: variant == "primary"
            ? (enabled ? (prs ? accent-hover : (hov ? accent-hover : accent)) : sunken)
            : variant == "ghost"
            ? (prs ? press-bg : (hov ? hover-bg : transparent))
            : variant == "danger"
            ? ((prs || hov) ? danger-soft : raised)
            : (prs ? (is-dark ? #2d3135 : #edf0f3) : (hov ? (is-dark ? #272b2f : #f6f8fa) : raised));
        border-width: variant == "ghost" ? 0px : 1px;
        border-color: variant == "primary"
            ? (enabled ? transparent : line-soft)
            : line;
        drop-shadow-blur: (variant == "ghost" || (variant == "primary" && !enabled)) ? 0px : 2px;
        drop-shadow-offset-y: (variant == "ghost" || (variant == "primary" && !enabled)) ? 0px : 1px;
        drop-shadow-color: is-dark ? #00000040 : #262f380f;

        HorizontalLayout {
            padding-left: sm ? 8px : 12px;
            padding-right: sm ? 8px : 12px;
            spacing: 6px;
            alignment: center;

            if icon-kind != "": VerticalLayout {
                alignment: center;
                if icon-kind == "plus": Image {
                    source: @image-url("../assets/icons/plus.svg");
                    width: 14px; height: 14px;
                    colorize: variant == "danger" ? danger-text : fg2;
                }
                if icon-kind == "trash": Image {
                    source: @image-url("../assets/icons/trash-2.svg");
                    width: 14px; height: 14px;
                    colorize: danger-text;
                }
                if icon-kind == "folder": Image {
                    source: @image-url("../assets/icons/folder-open.svg");
                    width: 14px; height: 14px;
                    colorize: fg2;
                }
                if icon-kind == "power": Image {
                    source: @image-url("../assets/icons/power.svg");
                    width: 14px; height: 14px;
                    colorize: danger-text;
                }
            }

            Text {
                text: root.text;
                font-size: sm ? 12px : 13px;
                font-weight: 500;
                color: variant == "primary"
                    ? (enabled ? on-accent : fg4)
                    : variant == "danger"
                    ? danger-text
                    : variant == "ghost"
                    ? (hov ? fg : fg2)
                    : fg;
                vertical-alignment: center;
                horizontal-alignment: center;
            }
        }
        ta := TouchArea {
            enabled: root.enabled;
            mouse-cursor: root.enabled ? pointer : default;
            clicked => { root.clicked(); }
        }
    }

    component PIconBtn inherits Rectangle {
        in property <string> kind; // reset | eye | eye-off | x
        in property <bool> sm: true;
        in property <bool> reveal: true;
        in property <color> fg;
        in property <color> fg3;
        in property <color> hover-bg;
        in property <color> press-bg;
        out property <bool> hovered: ta.has-hover;
        callback clicked;

        width: sm ? 24px : 28px;
        height: sm ? 24px : 28px;
        border-radius: 4px;
        opacity: (reveal || ta.has-hover) ? 1.0 : 0.0;
        background: ta.pressed ? press-bg : (ta.has-hover ? hover-bg : transparent);

        if kind == "reset": Image {
            source: @image-url("../assets/icons/rotate-ccw.svg");
            width: 14px; height: 14px;
            x: (parent.width - 14px) / 2;
            y: (parent.height - 14px) / 2;
            colorize: ta.has-hover ? fg : fg3;
        }
        if kind == "eye": Image {
            source: @image-url("../assets/icons/eye.svg");
            width: 14px; height: 14px;
            x: (parent.width - 14px) / 2;
            y: (parent.height - 14px) / 2;
            colorize: ta.has-hover ? fg : fg3;
        }
        if kind == "eye-off": Image {
            source: @image-url("../assets/icons/eye-off.svg");
            width: 14px; height: 14px;
            x: (parent.width - 14px) / 2;
            y: (parent.height - 14px) / 2;
            colorize: ta.has-hover ? fg : fg3;
        }
        if kind == "x": Image {
            source: @image-url("../assets/icons/x.svg");
            width: 14px; height: 14px;
            x: (parent.width - 14px) / 2;
            y: (parent.height - 14px) / 2;
            colorize: ta.has-hover ? fg : fg3;
        }
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.clicked(); }
        }
    }

    component PSwitch inherits Rectangle {
        in-out property <bool> checked: false;
        in property <bool> enabled: true;
        in property <color> accent;
        in property <color> line-strong;
        callback toggled(bool);

        width: 30px;
        height: 18px;
        border-radius: 9px;
        opacity: enabled ? 1.0 : 0.45;
        background: checked ? accent : line-strong;
        animate background { duration: 140ms; easing: ease-out; }

        Rectangle {
            width: 14px;
            height: 14px;
            y: 2px;
            x: checked ? 14px : 2px;
            border-radius: 7px;
            background: #ffffff;
            drop-shadow-blur: 2px;
            drop-shadow-offset-y: 1px;
            drop-shadow-color: #00000040;
            animate x { duration: 140ms; easing: ease-out; }
        }
        ta := TouchArea {
            enabled: root.enabled;
            mouse-cursor: root.enabled ? pointer : default;
            clicked => {
                if (root.enabled) {
                    root.checked = !root.checked;
                    root.toggled(root.checked);
                }
            }
        }
    }

    component PKbd inherits Rectangle {
        in property <string> label;
        in property <color> sunken;
        in property <color> line;
        in property <color> fg2;

        height: 18px;
        min-width: 18px;
        border-radius: 4px;
        background: sunken;
        border-width: 1px;
        border-color: line;

        HorizontalLayout {
            padding-left: 4px;
            padding-right: 4px;
            alignment: center;
            Text {
                text: label;
                font-size: 11px;
                font-weight: 500;
                color: fg2;
                vertical-alignment: center;
                horizontal-alignment: center;
            }
        }
    }

    component PShortcut inherits HorizontalLayout {
        in property <[string]> keys;
        in property <string> off-label;
        in property <color> sunken;
        in property <color> line;
        in property <color> fg2;
        in property <color> fg3;
        spacing: 2px;
        alignment: center;

        if keys.length == 0: Text {
            text: off-label;
            font-size: 12px;
            color: fg3;
            vertical-alignment: center;
        }
        for k in keys: VerticalLayout {
            alignment: center;
            PKbd {
                label: k;
                sunken: sunken;
                line: line;
                fg2: fg2;
            }
        }
    }

    component PTextInput inherits Rectangle {
        in-out property <string> text;
        in property <string> placeholder: "";
        in property <bool> password: false;
        in property <bool> invalid: false;
        in property <bool> enabled: true;
        in property <string> suffix-text: "";
        in property <bool> right-align: false;
        in property <bool> allow-step: false;
        in property <color> raised;
        in property <color> line;
        in property <color> line-strong;
        in property <color> accent;
        in property <color> danger;
        in property <color> fg;
        in property <color> fg4;
        callback edited;
        callback accepted;
        callback key-step(int);

        height: 32px;
        border-radius: 6px;
        opacity: enabled ? 1.0 : 0.5;
        background: raised;
        border-width: 1px;
        border-color: invalid ? danger : (ti.has-focus ? accent : (hov.has-hover ? line-strong : line));
        drop-shadow-blur: ti.has-focus ? 0px : 2px;
        drop-shadow-offset-y: ti.has-focus ? 0px : 1px;
        drop-shadow-color: #262f380f;

        hov := TouchArea { enabled: false; }

        HorizontalLayout {
            padding-left: 10px;
            padding-right: suffix-text != "" ? 8px : 6px;
            spacing: 4px;

            Rectangle {
                horizontal-stretch: 1;
                clip: true;

                if text == "" && placeholder != "" && !ti.has-focus: Text {
                    x: 0px;
                    width: parent.width;
                    height: parent.height;
                    text: placeholder;
                    font-size: 13px;
                    color: fg4;
                    vertical-alignment: center;
                    horizontal-alignment: right-align ? right : left;
                }
                FocusScope {
                    width: parent.width;
                    height: parent.height;
                    capture-key-pressed(ev) => {
                        if (root.allow-step) {
                            if (ev.text == Key.UpArrow) {
                                root.key-step(1);
                                return accept;
                            }
                            if (ev.text == Key.DownArrow) {
                                root.key-step(-1);
                                return accept;
                            }
                        }
                        reject
                    }
                    ti := TextInput {
                        x: 0px;
                        width: parent.width;
                        height: parent.height;
                        text <=> root.text;
                        input-type: password ? InputType.password : InputType.text;
                        enabled: root.enabled;
                        font-size: 13px;
                        color: fg;
                        selection-background-color: accent;
                        selection-foreground-color: (fg.red < 128) ? #fcfcfc : #061a14;
                        vertical-alignment: center;
                        horizontal-alignment: right-align ? right : left;
                        single-line: true;
                        edited => { root.edited(); }
                        accepted => { root.accepted(); }
                    }
                }
            }
            @children
            if suffix-text != "": Text {
                text: suffix-text;
                font-size: 12px;
                color: fg4;
                vertical-alignment: center;
            }
        }
    }

    component PSelect inherits Rectangle {
        in property <[string]> options;
        in property <[string]> hints: [];
        in-out property <int> current-index: 0;
        in property <bool> enabled: true;
        in property <color> raised;
        in property <color> hover-bg;
        in property <color> line;
        in property <color> line-strong;
        in property <color> accent;
        in property <color> accent-text;
        in property <color> fg;
        in property <color> fg3;
        callback selected(int);

        height: 32px;
        border-radius: 6px;
        background: raised;
        border-width: 1px;
        border-color: ta.has-hover ? line-strong : line;
        opacity: enabled ? 1.0 : 0.5;
        drop-shadow-blur: 2px;
        drop-shadow-offset-y: 1px;
        drop-shadow-color: #262f380f;

        HorizontalLayout {
            padding-left: 10px;
            padding-right: 8px;
            spacing: 8px;
            Text {
                text: (current-index >= 0 && current-index < options.length) ? options[current-index] : "";
                font-size: 13px;
                color: fg;
                vertical-alignment: center;
                horizontal-stretch: 1;
                overflow: elide;
            }
            VerticalLayout {
                alignment: center;
                Image {
                    source: @image-url("../assets/icons/chevron-down.svg");
                    width: 14px; height: 14px;
                    colorize: fg3;
                }
            }
        }

        ta := TouchArea {
            enabled: root.enabled;
            mouse-cursor: root.enabled ? pointer : default;
            clicked => { pop.show(); }
        }

        pop := PopupWindow {
            x: 0px;
            y: root.height + 4px;
            width: max(root.width, 168px);
            close-policy: close-on-click-outside;

            Rectangle {
                border-radius: 8px;
                background: raised;
                border-width: 1px;
                border-color: line;
                drop-shadow-blur: 14px;
                drop-shadow-offset-y: 6px;
                drop-shadow-color: #00000024;

                VerticalLayout {
                    padding: 4px;
                    spacing: 1px;

                    for opt[idx] in options: Rectangle {
                        height: 30px;
                        border-radius: 4px;
                        background: item-ta.has-hover ? hover-bg : transparent;

                        HorizontalLayout {
                            padding-left: 8px;
                            padding-right: 8px;
                            spacing: 6px;
                            Text {
                                text: opt;
                                font-size: 13px;
                                color: fg;
                                vertical-alignment: center;
                                horizontal-stretch: 1;
                                overflow: elide;
                            }
                            if idx < hints.length && hints[idx] != "": Text {
                                text: hints[idx];
                                font-size: 11px;
                                color: fg3;
                                vertical-alignment: center;
                            }
                            if idx == current-index: VerticalLayout {
                                alignment: center;
                                Image {
                                    source: @image-url("../assets/icons/check.svg");
                                    width: 14px; height: 14px;
                                    colorize: accent-text;
                                }
                            }
                        }
                        item-ta := TouchArea {
                            mouse-cursor: pointer;
                            clicked => {
                                root.current-index = idx;
                                root.selected(idx);
                                pop.close();
                            }
                        }
                    }
                }
            }
        }
    }

    component PSegmented inherits Rectangle {
        in property <[string]> options;
        in property <[string]> icons: []; // optional: monitor | sun | moon
        in-out property <int> current-index: 0;
        in property <color> sunken;
        in property <color> raised;
        in property <color> line-soft;
        in property <color> fg;
        in property <color> fg3;
        callback changed(int);

        height: 32px;
        border-radius: 6px;
        background: sunken;
        border-width: 1px;
        border-color: line-soft;

        HorizontalLayout {
            padding: 2px;
            spacing: 2px;
            for opt[idx] in options: Rectangle {
                border-radius: 4px;
                background: idx == current-index ? raised : transparent;
                border-width: idx == current-index ? 1px : 0px;
                border-color: line-soft;

                HorizontalLayout {
                    padding-left: 10px;
                    padding-right: 10px;
                    spacing: 5px;
                    alignment: center;
                    if idx < icons.length && icons[idx] != "": VerticalLayout {
                        alignment: center;
                        if icons[idx] == "monitor": Image {
                            source: @image-url("../assets/icons/monitor.svg");
                            width: 14px; height: 14px;
                            colorize: idx == current-index ? fg : (sta.has-hover ? fg : fg3);
                        }
                        if icons[idx] == "sun": Image {
                            source: @image-url("../assets/icons/sun.svg");
                            width: 14px; height: 14px;
                            colorize: idx == current-index ? fg : (sta.has-hover ? fg : fg3);
                        }
                        if icons[idx] == "moon": Image {
                            source: @image-url("../assets/icons/moon.svg");
                            width: 14px; height: 14px;
                            colorize: idx == current-index ? fg : (sta.has-hover ? fg : fg3);
                        }
                    }
                    Text {
                        text: opt;
                        font-size: 12px;
                        font-weight: 500;
                        color: idx == current-index ? fg : (sta.has-hover ? fg : fg3);
                        vertical-alignment: center;
                    }
                }
                sta := TouchArea {
                    mouse-cursor: pointer;
                    clicked => {
                        if (root.current-index != idx) {
                            root.current-index = idx;
                            root.changed(idx);
                        }
                    }
                }
            }
        }
    }

    component PSlider inherits HorizontalLayout {
        in-out property <int> value;
        in property <int> minimum;
        in property <int> maximum;
        in property <string> readout;
        in property <color> accent;
        in property <color> line-strong;
        in property <color> fg2;
        callback changed(int);

        spacing: 12px;
        alignment: center;

        track := Rectangle {
            width: 140px;
            height: 20px;
            property <float> ratio: clamp((value - minimum) / max(1, maximum - minimum), 0.0, 1.0);

            Rectangle {
                y: 8.5px;
                height: 3px;
                width: parent.width;
                border-radius: 1.5px;
                background: line-strong;
                Rectangle {
                    x: 0px;
                    y: 0px;
                    height: 3px;
                    width: parent.width * track.ratio;
                    border-radius: 1.5px;
                    background: accent;
                }
            }
            Rectangle {
                width: 14px;
                height: 14px;
                y: 3px;
                x: clamp(track.ratio * (parent.width - 14px), 0px, parent.width - 14px);
                border-radius: 7px;
                background: #ffffff;
                border-width: 1px;
                border-color: line-strong;
                drop-shadow-blur: 3px;
                drop-shadow-offset-y: 1px;
                drop-shadow-color: #00000033;
            }
            ta := TouchArea {
                mouse-cursor: pointer;
                moved => {
                    if (self.pressed) {
                        root.value = clamp(
                            Math.round(minimum + (maximum - minimum) * clamp(self.mouse-x / track.width, 0.0, 1.0)),
                            minimum,
                            maximum
                        );
                        root.changed(root.value);
                    }
                }
                pointer-event(ev) => {
                    if (ev.kind == PointerEventKind.down) {
                        root.value = clamp(
                            Math.round(minimum + (maximum - minimum) * clamp(self.mouse-x / track.width, 0.0, 1.0)),
                            minimum,
                            maximum
                        );
                        root.changed(root.value);
                    }
                }
            }
        }
        Text {
            width: 40px;
            text: readout;
            font-size: 12px;
            color: fg2;
            horizontal-alignment: right;
            vertical-alignment: center;
        }
    }

    component NavBtn inherits Rectangle {
        in property <string> label;
        in property <string> icon; // overview | general | translation | appearance | privacy | about
        in property <bool> active;
        in property <color> fg;
        in property <color> fg2;
        in property <color> fg3;
        in property <color> surface;
        in property <color> hover-bg;
        in property <color> line-soft;
        in property <color> accent-text;
        callback clicked;

        height: 28px;
        border-radius: 6px;
        background: active ? surface : (ta.has-hover ? hover-bg : transparent);
        border-width: active ? 1px : 0px;
        border-color: line-soft;
        drop-shadow-blur: active ? 2px : 0px;
        drop-shadow-offset-y: active ? 1px : 0px;
        drop-shadow-color: #262f380f;

        HorizontalLayout {
            padding-left: 10px;
            padding-right: 10px;
            spacing: 10px;
            alignment: start;

        VerticalLayout {
            alignment: center;
            if icon == "overview": Image {
                source: @image-url("../assets/icons/gauge.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "general": Image {
                source: @image-url("../assets/icons/settings-2.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "translation": Image {
                source: @image-url("../assets/icons/languages.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "appearance": Image {
                source: @image-url("../assets/icons/palette.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "privacy": Image {
                source: @image-url("../assets/icons/shield-check.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "about": Image {
                source: @image-url("../assets/icons/info.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "shortcuts": Image {
                source: @image-url("../assets/icons/keyboard.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "popup": Image {
                source: @image-url("../assets/icons/app-window.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "ai": Image {
                source: @image-url("../assets/icons/sparkles.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
            if icon == "engines": Image {
                source: @image-url("../assets/icons/globe.svg");
                width: 16px; height: 16px;
                colorize: active ? accent-text : fg3;
            }
        }
            Text {
                text: root.label;
                font-size: 13px;
                font-weight: 500;
                color: active ? fg : (ta.has-hover ? fg : fg2);
                vertical-alignment: center;
            }
        }
        ta := TouchArea {
            mouse-cursor: pointer;
            clicked => { root.clicked(); }
        }
    }

    component Card inherits Rectangle {
        in property <color> bg;
        in property <color> bd;
        background: bg;
        border-radius: 12px;
        border-width: 1px;
        border-color: bd;
        drop-shadow-blur: 2px;
        drop-shadow-offset-y: 1px;
        drop-shadow-color: #262f380f;
        clip: true;
        VerticalLayout {
            padding: 0px;
            spacing: 0px;
            @children
        }
    }

    component SectionHeader inherits HorizontalLayout {
        in property <string> title;
        in property <string> desc: "";
        in property <color> fg;
        in property <color> fg3;
        padding-left: 16px;
        padding-right: 16px;
        padding-top: 14px;
        padding-bottom: 4px;
        spacing: 16px;
        VerticalLayout {
            horizontal-stretch: 1;
            spacing: 2px;
            Text { text: title; font-size: 14px; font-weight: 600; color: fg; }
            if desc != "": Text { text: desc; font-size: 12px; color: fg3; wrap: word-wrap; }
        }
        @children
    }

    component ShortcutCapture inherits Rectangle {
        in property <[string]> keys;
        in property <string> off-label;
        in property <string> recording-label;
        in property <bool> recording;
        in property <bool> warn: false;
        in property <color> raised;
        in property <color> bg-rec;
        in property <color> hover-bg;
        in property <color> sunken;
        in property <color> line;
        in property <color> warn-col;
        in property <color> accent;
        in property <color> fg2;
        in property <color> fg3;
        in property <color> accent-text;
        callback start-record;
        callback lost-focus;
        callback key-captured(string, bool, bool, bool, bool);

        width: 140px;
        height: 32px;
        border-radius: 6px;
        background: recording ? bg-rec : (ta.has-hover ? hover-bg : raised);
        border-width: 1px;
        border-color: recording ? accent : (warn ? warn-col : line);

        fs := FocusScope {
            changed has-focus => {
                if (!self.has-focus && root.recording) {
                    root.lost-focus();
                }
            }
            key-pressed(ev) => {
                if (!root.recording) {
                    return reject;
                }
                root.key-captured(
                    ev.text,
                    ev.modifiers.control,
                    ev.modifiers.alt,
                    ev.modifiers.shift,
                    ev.modifiers.meta
                );
                accept
            }
            ta := TouchArea {
                mouse-cursor: pointer;
                clicked => {
                    root.start-record();
                    fs.focus();
                }
            }
        }
        if recording: Text {
            text: recording-label;
            font-size: 12px;
            font-weight: 500;
            color: accent-text;
            horizontal-alignment: center;
            vertical-alignment: center;
        }
        if !recording: PShortcut {
            keys: root.keys;
            off-label: root.off-label;
            sunken: sunken;
            line: line;
            fg2: fg2;
            fg3: fg3;
        }
    }

    export component SettingsApp inherits Window {
        title: root.win-title;
        icon: @image-url("../assets/app-mark-48.svg");
        no-frame: true;
        default-font-family: "Microsoft YaHei UI";
        preferred-width: 860px;
        preferred-height: 620px;
        min-width: 680px;
        min-height: 460px;
        background: root.c-app;
        in-out property <bool> is-maximized: false;

        // Exact OKLCH -> sRGB design tokens from prototype/src/styles/tokens.css
        in-out property <bool> is-dark: false;
        property <color> c-app: is-dark ? #121416 : #f5f7f9;
        property <color> c-surface: is-dark ? #191c1f : #ffffff;
        property <color> c-raised: is-dark ? #202326 : #ffffff;
        property <color> c-sunken: is-dark ? #0d1012 : #f0f3f5;
        property <color> c-hover: is-dark ? #f0f6fc0e : #262f380d;
        property <color> c-press: is-dark ? #f0f6fc17 : #262f3816;
        property <color> c-line-soft: is-dark ? #f0f6fc0f : #262f3812;
        property <color> c-line: is-dark ? #f0f6fc18 : #262f381c;
        property <color> c-line-strong: is-dark ? #f0f6fc29 : #262f3830;
        property <color> c-fg: is-dark ? #eaedf0 : #1b2025;
        property <color> c-fg2: is-dark ? #b0b5b9 : #50565c;
        property <color> c-fg3: is-dark ? #808488 : #767b80;
        property <color> c-fg4: is-dark ? #5a5e62 : rgb(158, 162, 166);
        property <color> c-accent: is-dark ? #3fae90 : #00896d;
        property <color> c-accent-hover: is-dark ? #51bea0 : #007a5f;
        property <color> c-accent-soft: is-dark ? #3fae902b : #00896d1f;
        property <color> c-accent-text: is-dark ? rgb(110, 204, 176) : #006c54;
        property <color> c-on-accent: is-dark ? #061a14 : #fcfcfc;
        property <color> c-danger: is-dark ? #e8605b : #d33b36;
        property <color> c-danger-soft: is-dark ? #e8605b21 : #d33b3614;
        property <color> c-danger-text: is-dark ? #f58b84 : #ba2b28;
        property <color> c-warning: is-dark ? #eba941 : #df911a;
        property <color> c-warning-text: is-dark ? #edbf71 : #8d5406;
        property <color> c-success: is-dark ? #44b782 : #2b9667;
        property <color> c-success-text: is-dark ? #70ca9c : #176e4a;

        // Navigation & global labels
        in-out property <bool> is-zh: false;
        in-out property <string> win-title: "Translate";
        in-out property <string> app-name: "Translate";
        in-out property <int> active-page: 0;
        in-out property <bool> paused: false;
        in-out property <int> dirty-count: 0;
        in-out property <bool> just-saved: false;

        in-out property <string> lbl-status: "Ready";
        in-out property <string> lbl-nav-overview: "Overview";
        in-out property <string> lbl-nav-general: "General";
        in-out property <string> lbl-nav-translation: "Translation";
        in-out property <string> lbl-nav-appearance: "Appearance";
        in-out property <string> lbl-nav-privacy: "Privacy";
        in-out property <string> lbl-nav-about: "About";
        in-out property <string> lbl-footer-msg: "All changes saved";
        in-out property <string> lbl-cancel: "Cancel";
        in-out property <string> lbl-save: "Save";

        // Overview
        in-out property <string> ov-headline: "Translation is on";
        in-out property <string> ov-service-line: "";
        in-out property <bool> ov-dict-only: false;
        in-out property <string> ov-setup-lbl: "Set up service";
        in-out property <string> ov-target-lbl: "Translate to";
        in-out property <int> target-idx: 0;
        in-out property <[string]> target-options: ["English", "日本語", "한국어", "Français", "Deutsch", "Español", "Русский"];
        in-out property <string> ov-imes-title: "Input methods";
        in-out property <string> ov-wetype-lbl: "WeChat Input Method";
        in-out property <string> ov-wetype-state: "Starting…";
        in-out property <int> ov-wetype-tone: 0; // 0 muted, 1 ok, 2 warn
        in-out property <bool> ime-wetype: true;
        in-out property <string> ov-mspy-lbl: "Microsoft Pinyin";
        in-out property <string> ov-mspy-state: "Starting…";
        in-out property <int> ov-mspy-tone: 0;
        in-out property <bool> ime-mspy: true;
        in-out property <string> ov-keys-title: "Shortcuts";
        in-out property <string> ov-keys-desc: "";
        in-out property <string> ov-customize: "Customize";

        // General
        in-out property <string> gen-uilang-lbl: "Language";
        in-out property <int> uilang-idx: 0;
        in-out property <[string]> uilang-options: ["System", "English", "简体中文", "日本語", "한국어"];
        in-out property <string> gen-count-lbl: "Candidates to translate";
        in-out property <string> gen-count-desc: "";
        in-out property <int> count-idx: 2; // maps 0..6 -> 3..9
        in-out property <[string]> count-options: ["3", "4", "5", "6", "7", "8", "9"];
        in-out property <string> gen-autostart-lbl: "Launch at startup";
        in-out property <string> gen-autostart-desc: "";
        in-out property <bool> autostart: true;
        in-out property <string> gen-shortcuts-title: "Shortcuts";
        in-out property <string> gen-shortcuts-desc: "";
        in-out property <string> gen-sc-insert-lbl: "Insert translation";
        in-out property <string> gen-sc-copy-lbl: "Copy translation";
        in-out property <string> gen-sc-preview-lbl: "Show or hide full preview";
        in-out property <string> gen-sc-step-lbl: "Preview another candidate";
        in-out property <string> gen-sc-scroll-lbl: "Scroll full preview";
        in-out property <string> gen-sc-pause-lbl: "Pause or resume";
        in-out property <string> sc-pause: "Ctrl+Alt+P";
        in-out property <[string]> sc-pause-keys: ["Ctrl", "Alt", "P"];
        in-out property <string> gen-sc-settings-lbl: "Open Settings";
        in-out property <string> sc-settings: "Ctrl+Alt+O";
        in-out property <[string]> sc-settings-keys: ["Ctrl", "Alt", "O"];
        in-out property <string> gen-sc-toggle-lbl: "Show or hide panel";
        in-out property <string> sc-toggle: "Alt+0";
        in-out property <[string]> sc-toggle-keys: ["Alt", "0"];
        in-out property <string> sc-err: "";
        in-out property <string> sc-err-id: "";
        in-out property <string> sc-recording-id: "";
        in-out property <string> gen-recording-lbl: "Press keys…";
        in-out property <string> gen-record-hint: "Esc to cancel, Backspace to turn off.";
        in-out property <string> gen-off-lbl: "Off";
        in-out property <string> gen-panel-keys-title: "While panel is shown";
        in-out property <string> gen-key-taken: "";
        in-out property <string> gen-sc-unavailable: "";
        in-out property <bool> pause-taken: false;
        in-out property <bool> settings-taken: false;
        in-out property <bool> toggle-taken: false;

        // Translation
        in-out property <string> tr-service-title: "Translation service";
        in-out property <string> tr-service-desc: "";
        in-out property <string> tr-localonly-banner: "";
        in-out property <string> tr-provider-lbl: "Provider";
        in-out property <int> provider-idx: 0;
        in-out property <[string]> provider-options: ["OpenAI", "Claude", "Gemini", "Grok", "OpenCode Go", "DeepSeek", "Custom"];
        in-out property <[string]> provider-hints: [];
        in-out property <string> tr-format-lbl: "API format";
        in-out property <string> tr-format-desc: "";
        in-out property <int> format-idx: 0;
        in-out property <[string]> format-options: ["OpenAI compatible", "Claude", "Gemini"];
        in-out property <string> tr-endpoint-lbl: "Endpoint";
        in-out property <string> endpoint: "";
        in-out property <bool> endpoint-invalid: false;
        in-out property <string> tr-auth-lbl: "Authentication";
        in-out property <int> auth-idx: 0;
        in-out property <[string]> auth-options: [];
        in-out property <string> current-auth: "bearer";
        in-out property <bool> show-auth-select: false;
        in-out property <bool> show-auth-name: false;
        in-out property <bool> needs-key: true;
        in-out property <string> tr-authname-lbl: "Header name";
        in-out property <string> auth-name: "";
        in-out property <string> tr-key-lbl: "API key";
        in-out property <string> tr-key-desc: "";
        in-out property <string> api-key: "";
        in-out property <string> key-placeholder: "";
        in-out property <bool> key-invalid: false;
        in-out property <bool> show-key: false;
        in-out property <string> tr-model-lbl: "Model";
        in-out property <string> model: "";
        in-out property <string> model-placeholder: "";
        in-out property <string> tr-load-models-lbl: "Load models";
        in-out property <bool> loading-models: false;
        in-out property <bool> can-load-models: true;
        in-out property <[string]> model-list: [];
        in-out property <int> model-pick-idx: -1;
        in-out property <string> tr-timeout-lbl: "Timeout";
        in-out property <string> tr-seconds-lbl: "s";
        in-out property <string> timeout-text: "8";
        in-out property <string> tr-json-lbl: "Request JSON output";
        in-out property <string> tr-json-desc: "";
        in-out property <bool> json-mode: true;
        in-out property <string> tr-test-lbl: "Test connection";
        in-out property <bool> testing: false;
        in-out property <string> tr-test-msg: "";
        in-out property <string> tr-test-detail: "";
        in-out property <bool> tr-test-ok: false;
        in-out property <bool> tr-test-err: false;
        in-out property <string> tr-localdict-lbl: "Local dictionary";
        in-out property <string> tr-localdict-desc: "";
        in-out property <bool> local-dict: true;

        // Appearance
        in-out property <string> ap-preview-lbl: "Live preview";
        in-out property <string> ap-preview-desc: "Actual size. Reverts when you cancel.";
        in-out property <string> target-code: "EN";
        in-out property <string> preview-tr-1: "time";
        in-out property <string> preview-tr-2: "event";
        in-out property <string> preview-tr-3: "practice";
        in-out property <string> preview-tr-5: "test a sword";
        in-out property <string> preview-tr-6: "we";
        in-out property <string> preview-tr-7: "I";
        in-out property <string> preview-tr-8: "hello";
        in-out property <string> preview-tr-9: "thanks";
        in-out property <string> ap-theme-lbl: "Theme";
        in-out property <int> theme-idx: 0;
        in-out property <[string]> theme-options: ["System", "Light", "Dark"];
        in-out property <string> ap-size-lbl: "Translation font size";
        in-out property <int> text-size: 13;
        in-out property <string> ap-density-lbl: "Density";
        in-out property <string> ap-density-desc: "";
        in-out property <int> density-idx: 0;
        in-out property <[string]> density-options: ["Comfortable", "Compact"];
        in-out property <string> ap-opacity-lbl: "Panel opacity";
        in-out property <int> opacity-pct: 100;
        in-out property <string> ap-offset-lbl: "Offset";
        in-out property <string> ap-offset-desc: "";
        in-out property <string> offset-x-text: "0";
        in-out property <string> offset-y-text: "4";
        in-out property <int> offset-x: 0;
        in-out property <int> offset-y: 4;
        in-out property <string> ap-clickable-lbl: "Keep panel clickable";
        in-out property <string> ap-clickable-desc: "";
        in-out property <bool> clickable: false;
        in-out property <string> ap-lead-lbl: "Lead candidate full preview";
        in-out property <string> ap-lead-desc: "";
        in-out property <int> lead-idx: 0;
        in-out property <[string]> lead-options: ["Auto", "On request", "Off"];
        in-out property <string> ap-orig-lbl: "Show original";
        in-out property <string> ap-orig-desc: "";
        in-out property <int> orig-idx: 1;
        in-out property <[string]> orig-options: ["On hover", "Always", "Never"];

        // Privacy
        in-out property <string> pr-local-lbl: "Local-only mode";
        in-out property <string> pr-local-desc: "";
        in-out property <bool> local-only: false;
        in-out property <string> pr-deny-title: "Do not translate in these apps";
        in-out property <string> pr-deny-desc: "";
        in-out property <[DenyItem]> denylist: [];
        in-out property <string> new-deny-app: "";
        in-out property <bool> new-deny-can-add: false;
        in-out property <string> pr-add-lbl: "Add";
        in-out property <string> pr-store-title: "Local storage";
        in-out property <string> pr-key-lbl: "API keys";
        in-out property <string> pr-key-val: "";
        in-out property <string> pr-cache-lbl: "Saved translations";
        in-out property <string> pr-cache-info: "…";
        in-out property <bool> cache-can-clear: false;
        in-out property <string> pr-clear-lbl: "Clear cache";
        in-out property <string> pr-logs-lbl: "Diagnostic logs";
        in-out property <string> pr-logs-desc: "";
        in-out property <string> pr-open-logs-lbl: "Open folder";

        // About
        in-out property <string> ab-version: "Version 0.3.0 · MIT";
        in-out property <string> ab-updates: "Updates & release notes";
        in-out property <string> ab-report: "Report an issue";
        in-out property <string> ab-notices: "Third-party notices";
        in-out property <string> ab-dict-lbl: "Dictionary";
        in-out property <string> ab-quit-lbl: "Quit Translate";
        in-out property <string> ab-quit-desc: "";

        // Merged popup / OCR / clipboard / free engines / vocab additions
        in-out property <string> sc-sel: "Alt+Q";
        in-out property <[string]> sc-sel-keys: ["Alt", "Q"];
        in-out property <bool> sel-taken: false;
        in-out property <string> sc-inp: "Alt+W";
        in-out property <[string]> sc-inp-keys: ["Alt", "W"];
        in-out property <bool> inp-taken: false;
        in-out property <string> sc-ocr-rec: "Alt+S";
        in-out property <[string]> sc-ocr-rec-keys: ["Alt", "S"];
        in-out property <bool> ocr-rec-taken: false;
        in-out property <string> sc-ocr-tr: "Alt+D";
        in-out property <[string]> sc-ocr-tr-keys: ["Alt", "D"];
        in-out property <bool> ocr-tr-taken: false;
        in-out property <bool> clipboard-monitor: false;
        in-out property <int> auto-copy-idx: 0;
        in-out property <[string]> auto-copy-options: ["Off", "Source", "Translation", "Source + Translation"];
        in-out property <int> tray-click-idx: 0;
        in-out property <[string]> tray-click-options: ["Open Settings", "Input Translate", "Screenshot OCR", "Screenshot Translate", "Vocabulary", "None"];
        in-out property <[PopupEngineRow]> popup-engines: [];
        in-out property <string> google-mirror: "https://translate.google.com";
        in-out property <bool> ai-override-on: false;
        in-out property <bool> ai-auto-translate: false;
        in-out property <bool> ocr-merge-lines: false;
        in-out property <bool> selection-merge-lines: false;
        in-out property <string> ai-ov-endpoint: "";
        in-out property <string> ai-ov-model: "";
        in-out property <string> ai-ov-key: "";
        in-out property <string> vocab-info: "Local SQLite (vocab.db)";
        in-out property <bool> popup-pinned: true;
        in-out property <int> panel-insert-mod-idx: 0;
        in-out property <[string]> insert-mod-options: ["Alt", "Ctrl", "Ctrl+Alt", "Alt+Shift"];
        in-out property <int> panel-copy-mod-idx: 0;
        in-out property <[string]> copy-mod-options: ["Alt+Shift", "Ctrl+Shift", "Ctrl+Alt", "Alt"];
        in-out property <string> sc-panel-preview: "Alt+`";
        in-out property <[string]> sc-panel-preview-keys: ["Alt", "`"];
        in-out property <string> sc-panel-prev: "Alt+Up";
        in-out property <[string]> sc-panel-prev-keys: ["Alt", "Up"];
        in-out property <string> sc-panel-next: "Alt+Down";
        in-out property <[string]> sc-panel-next-keys: ["Alt", "Down"];
        in-out property <string> sc-panel-su: "Alt+PageUp";
        in-out property <[string]> sc-panel-su-keys: ["Alt", "PgUp"];
        in-out property <string> sc-panel-sd: "Alt+PageDown";
        in-out property <[string]> sc-panel-sd-keys: ["Alt", "PgDn"];

        // Callbacks
        callback minimize-window();
        callback toggle-maximize();
        callback close-window();
        callback page-changed(int);
        callback toggle-paused(bool);
        callback changed();
        callback toggle-popup-engine(int);
        callback move-popup-engine(int, int);
        callback open-vocab();
        callback open-popup();
        callback trigger-ocr();
        callback trigger-ocr-translate();
        callback provider-changed(int);
        callback model-picked(int);
        callback save-clicked();
        callback cancel-clicked();
        callback reset-shortcut(string);
        callback shortcut-toggle-record(string);
        callback shortcut-blur(string);
        callback shortcut-key(string, string, bool, bool, bool, bool);
        callback offset-step(string, int);
        callback deny-text-edited(string);
        callback timeout-edited(string);
        callback offset-edited(string, string);
        callback test-connection();
        callback load-models();
        callback add-deny(string);
        callback remove-deny(int);
        callback clear-cache();
        callback open-logs();
        callback open-link(string);
        callback quit-app();

        // Root frame: layout spans full 860x620 with NO 1px shrink; crisp border overlays on top.
        Rectangle {
            width: 100%;
            height: 100%;
            background: c-app;

            VerticalLayout {
                // ---- Custom 32px frameless title bar matching SettingsWindow.tsx ----
                Rectangle {
                    height: 32px;
                    background: c-app;

                    HorizontalLayout {
                        // Draggable left region: AppMark(16px) + title (handled natively via WM_NCHITTEST -> HTCAPTION)
                        Rectangle {
                            horizontal-stretch: 1;
                            HorizontalLayout {
                                padding-left: 12px;
                                spacing: 8px;
                                alignment: start;
                                Image {
                                    source: @image-url("../assets/app-mark-16.svg");
                                    width: 16px;
                                    height: 16px;
                                    y: 8px;
                                }
                                Text {
                                    text: win-title;
                                    font-size: 12px;
                                    color: c-fg3;
                                    vertical-alignment: center;
                                }
                            }
                        }

                        // Minimize button (44x32, exact Lucide Minus 14x14 strokeWidth=1.5)
                        Rectangle {
                            width: 44px;
                            height: 32px;
                            background: min-ta.has-hover ? c-hover : transparent;
                            Image {
                                source: @image-url("../assets/icons/minus.svg");
                                width: 14px;
                                height: 14px;
                                x: 15px;
                                y: 9px;
                                colorize: c-fg3;
                            }
                            min-ta := TouchArea {
                                mouse-cursor: pointer;
                                clicked => { root.minimize-window(); }
                            }
                        }

                        // Maximize / Restore button (44x32)
                        Rectangle {
                            width: 44px;
                            height: 32px;
                            background: max-ta.has-hover ? c-hover : transparent;
                            Image {
                                source: is-maximized
                                    ? @image-url("../assets/icons/restore.svg")
                                    : @image-url("../assets/icons/maximize.svg");
                                width: 13px;
                                height: 13px;
                                x: 15.5px;
                                y: 9.5px;
                                colorize: c-fg3;
                            }
                            max-ta := TouchArea {
                                mouse-cursor: pointer;
                                clicked => { root.toggle-maximize(); }
                            }
                        }

                        // Close button (44x32, exact oklch(0.58 0.21 27) = #db2c2b hover, Lucide X 14x14 strokeWidth=1.5)
                        Rectangle {
                            width: 44px;
                            height: 32px;
                            background: cls-ta.has-hover ? #db2c2b : transparent;
                            Image {
                                source: @image-url("../assets/icons/x-win.svg");
                                width: 14px;
                                height: 14px;
                                x: 15px;
                                y: 9px;
                                colorize: cls-ta.has-hover ? #ffffff : c-fg3;
                            }
                            cls-ta := TouchArea {
                                mouse-cursor: pointer;
                                clicked => { root.close-window(); }
                            }
                        }
                    }
                }

                // ---- Main body: seamless 216px sidebar + scrollable content + footer ----
                HorizontalLayout {
                    vertical-stretch: 1;

                    // Sidebar (NO divider line — matches connections-about.png & SettingsWindow.tsx)
                    Rectangle {
                        width: 216px;
                        background: c-app;

                        VerticalLayout {
                            padding-left: 12px;
                            padding-right: 12px;
                            padding-top: 4px;
                            padding-bottom: 8px;
                            spacing: 10px;

                            // Brand mark + status
                            HorizontalLayout {
                                padding-left: 6px;
                                padding-right: 6px;
                                spacing: 10px;
                                Image {
                                    source: @image-url("../assets/app-mark-48.svg");
                                    width: 28px;
                                    height: 28px;
                                    y: 4px;
                                }
                                VerticalLayout {
                                    alignment: center;
                                    spacing: 1px;
                                    Text {
                                        text: app-name;
                                        font-size: 14px;
                                        font-weight: 600;
                                        color: c-fg;
                                    }
                                    HorizontalLayout {
                                        spacing: 6px;
                                        alignment: start;
                                        Rectangle {
                                            width: 6px;
                                            height: 6px;
                                            y: 5px;
                                            border-radius: 3px;
                                            background: paused ? c-fg4 : c-success;
                                        }
                                        Text {
                                            text: lbl-status;
                                            font-size: 12px;
                                            color: c-fg3;
                                        }
                                    }
                                }
                            }

                            // Grouped 9-page navigation (Scheme A approved, scrollable when window is short)
                            Rectangle {
                                vertical-stretch: 1;
                                clip: true;
                                nav-sv := ScrollView {
                                    width: 100%; height: 100%;
                                    horizontal-scrollbar-policy: always-off;
                                    vertical-scrollbar-policy: as-needed;
                                VerticalLayout {
                                    width: nav-sv.visible-width;
                                    spacing: 6px;
                                    alignment: start;

                                    VerticalLayout {
                                        spacing: 2px;
                                        NavBtn { label: lbl-nav-overview; icon: "overview"; active: active-page == 0; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 0; page-changed(0); } }
                                    }

                                    VerticalLayout {
                                        spacing: 2px;
                                        HorizontalLayout { padding-left: 10px; padding-bottom: 2px; Text { text: is-zh ? "操控与界面" : "Controls & UI"; font-size: 11px; font-weight: 500; color: c-fg4; } }
                                        NavBtn { label: lbl-nav-general; icon: "general"; active: active-page == 1; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 1; page-changed(1); } }
                                        NavBtn { label: is-zh ? "快捷键" : "Shortcuts"; icon: "shortcuts"; active: active-page == 2; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 2; page-changed(2); } }
                                        NavBtn { label: is-zh ? "弹窗与托盘" : "Popup & Tray"; icon: "popup"; active: active-page == 3; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 3; page-changed(3); } }
                                        NavBtn { label: lbl-nav-appearance; icon: "appearance"; active: active-page == 4; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 4; page-changed(4); } }
                                    }

                                    VerticalLayout {
                                        spacing: 2px;
                                        HorizontalLayout { padding-left: 10px; padding-bottom: 2px; Text { text: is-zh ? "翻译服务" : "Services"; font-size: 11px; font-weight: 500; color: c-fg4; } }
                                        NavBtn { label: is-zh ? "AI 服务" : "AI Service"; icon: "ai"; active: active-page == 5; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 5; page-changed(5); } }
                                        NavBtn { label: is-zh ? "弹窗引擎" : "Popup Engines"; icon: "engines"; active: active-page == 6; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 6; page-changed(6); } }
                                    }

                                    VerticalLayout {
                                        spacing: 2px;
                                        HorizontalLayout { padding-left: 10px; padding-bottom: 2px; Text { text: is-zh ? "数据与系统" : "Data & System"; font-size: 11px; font-weight: 500; color: c-fg4; } }
                                        NavBtn { label: is-zh ? "词库与隐私" : "Vocab & Privacy"; icon: "privacy"; active: active-page == 7; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 7; page-changed(7); } }
                                        NavBtn { label: lbl-nav-about; icon: "about"; active: active-page == 8; fg: c-fg; fg2: c-fg2; fg3: c-fg3; surface: c-surface; hover-bg: c-hover; line-soft: c-line-soft; accent-text: c-accent-text; clicked => { active-page = 8; page-changed(8); } }
                                    }
                                }
                                }
                            }
                        }
                    }

                    // Right column: scroll area + 52px footer
                    VerticalLayout {
                        horizontal-stretch: 1;

                        Rectangle {
                            vertical-stretch: 1;
                            clip: true;
                            sv := ScrollView {
                                width: 100%; height: 100%;
                                content-width: self.width;

                            HorizontalLayout {
                                alignment: center;
                                padding-left: 28px;
                                padding-right: 28px;
                                padding-top: 20px;
                                padding-bottom: 32px;

                                VerticalLayout {
                                    width: min(720px, max(280px, sv.visible-width - 56px));
                                    alignment: start;
                                    spacing: 0px;

                                    // ==================== PAGE 0: OVERVIEW ====================
                                    if active-page == 0: VerticalLayout {
                                        spacing: 20px;
                                        padding-top: 8px;

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px;
                                                padding-top: 14px; padding-bottom: 14px;
                                                spacing: 12px;

                                                Rectangle {
                                                    width: 36px; height: 36px;
                                                    border-radius: 8px;
                                                    background: paused ? c-sunken : c-accent-soft;
                                                    if paused: Image {
                                                        source: @image-url("../assets/icons/pause.svg");
                                                        width: 16px; height: 16px;
                                                        x: 10px; y: 10px;
                                                        colorize: c-fg3;
                                                    }
                                                    if !paused: Image {
                                                        source: @image-url("../assets/icons/check.svg");
                                                        width: 16px; height: 16px;
                                                        x: 10px; y: 10px;
                                                        colorize: c-accent-text;
                                                    }
                                                }
                                                VerticalLayout {
                                                    horizontal-stretch: 1;
                                                    alignment: center;
                                                    spacing: 2px;
                                                    Text { text: ov-headline; font-size: 14px; font-weight: 600; color: c-fg; }
                                                    Text { text: ov-service-line; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                    if ov-dict-only: Rectangle {
                                                        height: 18px;
                                                        HorizontalLayout {
                                                            spacing: 2px; alignment: start;
                                                            Text { text: ov-setup-lbl; font-size: 12px; font-weight: 500; color: c-accent-text; vertical-alignment: center; }
                                                            VerticalLayout {
                                                                alignment: center;
                                                                Image {
                                                                    source: @image-url("../assets/icons/arrow-right.svg");
                                                                    width: 12px; height: 12px;
                                                                    colorize: c-accent-text;
                                                                }
                                                            }
                                                        }
                                                        TouchArea {
                                                            mouse-cursor: pointer;
                                                            clicked => { active-page = 5; page-changed(5); }
                                                        }
                                                    }
                                                }
                                                Rectangle {
                                                    width: 30px;
                                                    VerticalLayout {
                                                        alignment: center;
                                                        PSwitch {
                                                            checked: !paused;
                                                            accent: c-accent;
                                                            line-strong: c-line-strong;
                                                            toggled(v) => {
                                                                paused = !v;
                                                                toggle-paused(!v);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px;
                                                padding-top: 10px; padding-bottom: 10px;
                                                spacing: 24px;
                                                Text { text: ov-target-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSelect {
                                                    width: 184px;
                                                    options: target-options;
                                                    current-index <=> target-idx;
                                                    raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong;
                                                    accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3;
                                                    selected => { changed(); }
                                                }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: ov-imes-title; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px;
                                                padding-top: 12px; padding-bottom: 12px;
                                                spacing: 8px;
                                                Text { text: ov-wetype-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                Text {
                                                    text: ov-wetype-state;
                                                    font-size: 12px;
                                                    color: ov-wetype-tone == 1 ? c-success-text : (ov-wetype-tone == 2 ? c-warning-text : c-fg3);
                                                    vertical-alignment: center;
                                                }
                                                Rectangle { width: 4px; }
                                                VerticalLayout {
                                                    alignment: center;
                                                    PSwitch {
                                                        checked <=> ime-wetype;
                                                        enabled: !ime-wetype || ime-mspy;
                                                        accent: c-accent; line-strong: c-line-strong;
                                                        toggled => { changed(); }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px;
                                                padding-top: 12px; padding-bottom: 12px;
                                                spacing: 8px;
                                                Text { text: ov-mspy-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                Text {
                                                    text: ov-mspy-state;
                                                    font-size: 12px;
                                                    color: ov-mspy-tone == 1 ? c-success-text : (ov-mspy-tone == 2 ? c-warning-text : c-fg3);
                                                    vertical-alignment: center;
                                                }
                                                Rectangle { width: 4px; }
                                                VerticalLayout {
                                                    alignment: center;
                                                    PSwitch {
                                                        checked <=> ime-mspy;
                                                        enabled: !ime-mspy || ime-wetype;
                                                        accent: c-accent; line-strong: c-line-strong;
                                                        toggled => { changed(); }
                                                    }
                                                }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "常用入口" : "Quick actions"; desc: is-zh ? "按需子进程打开，平时后台 0 额外内存" : "Opens on demand with zero idle RAM overhead"; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 14px; spacing: 8px;
                                                PButton {
                                                    horizontal-stretch: 1; text: is-zh ? "输入翻译" : "Input";
                                                    is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                    raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                    line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                    on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                    clicked => { open-popup(); }
                                                }
                                                PButton {
                                                    horizontal-stretch: 1; text: is-zh ? "截图翻译" : "OCR Translate";
                                                    is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                    raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                    line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                    on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                    clicked => { trigger-ocr-translate(); }
                                                }
                                                PButton {
                                                    horizontal-stretch: 1; text: is-zh ? "截图识字" : "OCR Text";
                                                    is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                    raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                    line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                    on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                    clicked => { trigger-ocr(); }
                                                }
                                                PButton {
                                                    horizontal-stretch: 1; text: is-zh ? "生词本" : "Vocabulary";
                                                    is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                    raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                    line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                    on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                    clicked => { open-vocab(); }
                                                }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 1: GENERAL ====================
                                    if active-page == 1: VerticalLayout {
                                        spacing: 24px;
                                        Text { text: lbl-nav-general; font-size: 22px; font-weight: 600; color: c-fg; }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 24px;
                                                Text { text: gen-uilang-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSelect {
                                                    width: 206px; options: uilang-options; current-index <=> uilang-idx;
                                                    raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong;
                                                    accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3;
                                                    selected => { changed(); }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: gen-count-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: gen-count-desc; font-size: 12px; color: c-fg3; }
                                                }
                                                PSelect {
                                                    width: 72px; options: count-options; current-index <=> count-idx;
                                                    raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong;
                                                    accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3;
                                                    selected => { changed(); }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: gen-autostart-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: gen-autostart-desc; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    PSwitch { checked <=> autostart; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } }
                                                }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 2: SHORTCUTS (ALL CUSTOMIZABLE) ====================
                                    if active-page == 2: VerticalLayout {
                                        spacing: 24px;
                                        Text { text: is-zh ? "快捷键" : "Shortcuts"; font-size: 22px; font-weight: 600; color: c-fg; }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "弹窗与截图" : "Popup & Screenshot"; desc: is-zh ? "在任意应用里全局生效，点击按键即可重录，Backspace 可关闭" : "Global shortcuts across apps. Click to record, Backspace to clear."; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "划词翻译" : "Selection translate"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "selectionTranslate" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "selectionTranslate" && !(sc-err-id == "selectionTranslate" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-sel != "Alt+Q" && sc-recording-id != "selectionTranslate": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("selectionTranslate"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-sel-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "selectionTranslate"; warn: sel-taken; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("selectionTranslate"); } lost-focus => { shortcut-blur("selectionTranslate"); } key-captured(txt, c, a, s, m) => { shortcut-key("selectionTranslate", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "输入翻译" : "Input translate"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "inputTranslate" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "inputTranslate" && !(sc-err-id == "inputTranslate" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-inp != "Alt+W" && sc-recording-id != "inputTranslate": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("inputTranslate"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-inp-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "inputTranslate"; warn: inp-taken; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("inputTranslate"); } lost-focus => { shortcut-blur("inputTranslate"); } key-captured(txt, c, a, s, m) => { shortcut-key("inputTranslate", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "截图文字识别（系统 OCR）" : "Screenshot OCR (Windows)"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "ocrRecognize" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "ocrRecognize" && !(sc-err-id == "ocrRecognize" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-ocr-rec != "Alt+S" && sc-recording-id != "ocrRecognize": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("ocrRecognize"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-ocr-rec-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "ocrRecognize"; warn: ocr-rec-taken; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("ocrRecognize"); } lost-focus => { shortcut-blur("ocrRecognize"); } key-captured(txt, c, a, s, m) => { shortcut-key("ocrRecognize", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "截图翻译（OCR → 弹窗）" : "Screenshot translate"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "ocrTranslate" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "ocrTranslate" && !(sc-err-id == "ocrTranslate" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-ocr-tr != "Alt+D" && sc-recording-id != "ocrTranslate": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("ocrTranslate"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-ocr-tr-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "ocrTranslate"; warn: ocr-tr-taken; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("ocrTranslate"); } lost-focus => { shortcut-blur("ocrTranslate"); } key-captured(txt, c, a, s, m) => { shortcut-key("ocrTranslate", txt, c, a, s, m); } } }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "输入法控制" : "Input method controls"; desc: gen-shortcuts-desc; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: gen-sc-pause-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "pause" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "pause" && !(sc-err-id == "pause" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                    if sc-recording-id != "pause" && !(sc-err-id == "pause" && sc-err != "") && pause-taken: Text { text: gen-sc-unavailable; font-size: 12px; color: c-warning-text; wrap: word-wrap; }
                                                }
                                                if sc-pause != "Ctrl+Alt+P" && sc-recording-id != "pause": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("pause"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-pause-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "pause"; warn: pause-taken; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("pause"); } lost-focus => { shortcut-blur("pause"); } key-captured(txt, c, a, s, m) => { shortcut-key("pause", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: gen-sc-settings-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "settings" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "settings" && !(sc-err-id == "settings" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                    if sc-recording-id != "settings" && !(sc-err-id == "settings" && sc-err != "") && settings-taken: Text { text: gen-sc-unavailable; font-size: 12px; color: c-warning-text; wrap: word-wrap; }
                                                }
                                                if sc-settings != "Ctrl+Alt+O" && sc-recording-id != "settings": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("settings"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-settings-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "settings"; warn: settings-taken; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("settings"); } lost-focus => { shortcut-blur("settings"); } key-captured(txt, c, a, s, m) => { shortcut-key("settings", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: gen-sc-toggle-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "toggleBar" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "toggleBar" && !(sc-err-id == "toggleBar" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                    if sc-recording-id != "toggleBar" && !(sc-err-id == "toggleBar" && sc-err != "") && toggle-taken: Text { text: gen-sc-unavailable; font-size: 12px; color: c-warning-text; wrap: word-wrap; }
                                                }
                                                if sc-toggle != "Alt+0" && sc-recording-id != "toggleBar": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("toggleBar"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-toggle-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "toggleBar"; warn: toggle-taken; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("toggleBar"); } lost-focus => { shortcut-blur("toggleBar"); } key-captured(txt, c, a, s, m) => { shortcut-key("toggleBar", txt, c, a, s, m); } } }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "译文栏显示时（全部可自定义）" : "While candidate panel is shown"; desc: is-zh ? "仅在打字弹出候选译文栏时生效，不冲突日常按键" : "Active only while typing with the panel visible. All keys customizable."; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                VerticalLayout { horizontal-stretch: 1; spacing: 2px; Text { text: is-zh ? "上屏译文（搭配数字键 1–9）" : "Insert translation (with 1–9)"; font-size: 13px; font-weight: 500; color: c-fg; } }
                                                PSelect { width: 132px; options: insert-mod-options; current-index <=> panel-insert-mod-idx; raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong; accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3; selected => { changed(); } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                VerticalLayout { horizontal-stretch: 1; spacing: 2px; Text { text: is-zh ? "复制译文（搭配数字键 1–9）" : "Copy translation (with 1–9)"; font-size: 13px; font-weight: 500; color: c-fg; } }
                                                PSelect { width: 132px; options: copy-mod-options; current-index <=> panel-copy-mod-idx; raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong; accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3; selected => { changed(); } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: gen-sc-preview-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "panelPreview" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "panelPreview" && !(sc-err-id == "panelPreview" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-panel-preview != "Alt+`" && sc-recording-id != "panelPreview": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("panelPreview"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-panel-preview-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "panelPreview"; warn: false; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("panelPreview"); } lost-focus => { shortcut-blur("panelPreview"); } key-captured(txt, c, a, s, m) => { shortcut-key("panelPreview", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "预览上一个候选词" : "Preview previous candidate"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "panelPrev" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "panelPrev" && !(sc-err-id == "panelPrev" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-panel-prev != "Alt+Up" && sc-recording-id != "panelPrev": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("panelPrev"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-panel-prev-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "panelPrev"; warn: false; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("panelPrev"); } lost-focus => { shortcut-blur("panelPrev"); } key-captured(txt, c, a, s, m) => { shortcut-key("panelPrev", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "预览下一个候选词" : "Preview next candidate"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "panelNext" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "panelNext" && !(sc-err-id == "panelNext" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-panel-next != "Alt+Down" && sc-recording-id != "panelNext": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("panelNext"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-panel-next-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "panelNext"; warn: false; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("panelNext"); } lost-focus => { shortcut-blur("panelNext"); } key-captured(txt, c, a, s, m) => { shortcut-key("panelNext", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "向上滚动完整预览" : "Scroll preview up"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "panelScrollUp" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "panelScrollUp" && !(sc-err-id == "panelScrollUp" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-panel-su != "Alt+PageUp" && sc-recording-id != "panelScrollUp": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("panelScrollUp"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-panel-su-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "panelScrollUp"; warn: false; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("panelScrollUp"); } lost-focus => { shortcut-blur("panelScrollUp"); } key-captured(txt, c, a, s, m) => { shortcut-key("panelScrollUp", txt, c, a, s, m); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 8px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; alignment: center; spacing: 2px;
                                                    Text { text: is-zh ? "向下滚动完整预览" : "Scroll preview down"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    if sc-err-id == "panelScrollDown" && sc-err != "": Text { text: sc-err; font-size: 12px; color: c-danger-text; wrap: word-wrap; }
                                                    if sc-recording-id == "panelScrollDown" && !(sc-err-id == "panelScrollDown" && sc-err != ""): Text { text: gen-record-hint; font-size: 12px; color: c-fg3; }
                                                }
                                                if sc-panel-sd != "Alt+PageDown" && sc-recording-id != "panelScrollDown": VerticalLayout { alignment: center; PIconBtn { kind: "reset"; fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press; clicked => { reset-shortcut("panelScrollDown"); } } }
                                                VerticalLayout { alignment: center; ShortcutCapture { keys: sc-panel-sd-keys; off-label: gen-off-lbl; recording-label: gen-recording-lbl; recording: sc-recording-id == "panelScrollDown"; warn: false; raised: c-raised; bg-rec: c-accent-soft; hover-bg: c-hover; sunken: c-sunken; line: c-line; warn-col: c-warning; accent: c-accent; fg2: c-fg2; fg3: c-fg3; accent-text: c-accent-text; start-record => { shortcut-toggle-record("panelScrollDown"); } lost-focus => { shortcut-blur("panelScrollDown"); } key-captured(txt, c, a, s, m) => { shortcut-key("panelScrollDown", txt, c, a, s, m); } } }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 3: POPUP & TRAY ====================
                                    if active-page == 3: VerticalLayout {
                                        spacing: 24px;
                                        Text { text: is-zh ? "弹窗与托盘" : "Popup & Tray"; font-size: 22px; font-weight: 600; color: c-fg; }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "剪贴板与自动化" : "Clipboard & Automation"; desc: is-zh ? "也可在系统托盘右键随时切换" : "Also toggleable from the system tray menu"; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "监听剪贴板自动翻译" : "Monitor clipboard"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: is-zh ? "复制文本后自动弹出翻译窗口（默认关闭）" : "Open popup automatically after copying text (off by default)"; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> clipboard-monitor; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 24px;
                                                Text { text: is-zh ? "翻译完成后自动复制" : "Auto copy after translate"; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSelect { width: 156px; options: auto-copy-options; current-index <=> auto-copy-idx; raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong; accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3; selected => { changed(); } }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "弹窗行为与托盘" : "Popup & Tray Behavior"; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "弹窗默认置顶" : "Pin popup on top by default"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: is-zh ? "也可在弹窗右上角随时用图钉切换" : "Toggle anytime using the pin button in the popup header"; font-size: 12px; color: c-fg3; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> popup-pinned; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 24px;
                                                Text { text: is-zh ? "托盘图标左键动作" : "Tray left-click action"; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSelect { width: 156px; options: tray-click-options; current-index <=> tray-click-idx; raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong; accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3; selected => { changed(); } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "截图 OCR 引擎" : "Screenshot OCR engine"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: is-zh ? "离线免 Key · 调用系统自带 Windows.Media.Ocr，平时 0 额外内存" : "Offline & keyless via built-in Windows.Media.Ocr (zero idle RAM)"; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    Rectangle { height: 22px; border-radius: 5px; background: c-sunken; HorizontalLayout { padding-left: 8px; padding-right: 8px; Text { text: is-zh ? "内置" : "Built-in"; font-size: 12px; color: c-fg3; vertical-alignment: center; } } }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "OCR 识别合并换行（不换行）" : "Merge OCR line breaks"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: is-zh ? "将多行识别结果合并为连续段落；英文断词连字符会自动连接，中文不加多余空格" : "Join multi-line OCR output into one paragraph (de-hyphenates English, no extra CJK spaces)"; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> ocr-merge-lines; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "划词 / 剪贴板自动合并换行" : "Merge line breaks for selection & clipboard"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: is-zh ? "PDF 或网页多行划词（Alt+Q）与剪贴板监听送入弹窗前自动合并硬换行并去断词" : "Join hard line breaks and de-hyphenate multi-line PDF/web text from Alt+Q and clipboard monitor"; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> selection-merge-lines; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 5: AI SERVICE ====================
                                    if active-page == 5: VerticalLayout {
                                        spacing: 24px;
                                        Text { text: is-zh ? "AI 服务" : "AI Service"; font-size: 22px; font-weight: 600; color: c-fg; }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: tr-service-title; desc: tr-service-desc; fg: c-fg; fg3: c-fg3; }

                                            if local-only: HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 8px; padding-bottom: 8px;
                                                Rectangle {
                                                    border-radius: 6px; background: c-sunken;
                                                    HorizontalLayout {
                                                        padding-left: 12px; padding-right: 12px; padding-top: 8px; padding-bottom: 8px; spacing: 8px;
                                                        VerticalLayout {
                                                            alignment: start;
                                                            padding-top: 2px;
                                                            Image {
                                                                source: @image-url("../assets/icons/info-sm.svg");
                                                                width: 14px; height: 14px;
                                                                colorize: c-fg3;
                                                            }
                                                        }
                                                        Text { horizontal-stretch: 1; text: tr-localonly-banner; font-size: 13px; color: c-fg2; wrap: word-wrap; }
                                                    }
                                                }
                                            }

                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 24px;
                                                opacity: local-only ? 0.5 : 1.0;
                                                Text { text: tr-provider-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSelect {
                                                    width: 184px; options: provider-options; hints: provider-hints; current-index <=> provider-idx; enabled: !local-only;
                                                    raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong;
                                                    accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3;
                                                    selected(i) => { provider-changed(i); }
                                                }
                                            }
                                            if provider-idx == 9: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                    opacity: local-only ? 0.5 : 1.0;
                                                    VerticalLayout {
                                                        horizontal-stretch: 1; spacing: 2px;
                                                        Text { text: tr-format-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                        Text { text: tr-format-desc; font-size: 12px; color: c-fg3; }
                                                    }
                                                    PSegmented {
                                                        options: format-options; current-index <=> format-idx;
                                                        sunken: c-sunken; raised: c-raised; line-soft: c-line-soft; fg: c-fg; fg3: c-fg3;
                                                        changed => { changed(); }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            VerticalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 8px;
                                                opacity: local-only ? 0.5 : 1.0;
                                                Text { text: tr-endpoint-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                PTextInput {
                                                    text <=> endpoint; placeholder: "https://…/v1"; invalid: endpoint-invalid; enabled: !local-only;
                                                    raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                    edited => { endpoint-invalid = false; changed(); }
                                                }
                                            }
                                            if show-auth-select: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 24px;
                                                    opacity: local-only ? 0.5 : 1.0;
                                                    Text { text: tr-auth-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                    PSelect {
                                                        width: 184px; options: auth-options; current-index <=> auth-idx; enabled: !local-only;
                                                        raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong;
                                                        accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3;
                                                        selected => { changed(); }
                                                    }
                                                }
                                            }
                                            if show-auth-name: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                VerticalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 8px;
                                                    opacity: local-only ? 0.5 : 1.0;
                                                    Text { text: tr-authname-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    PTextInput {
                                                        text <=> auth-name; placeholder: current-auth == "header" ? "api-key" : "key"; enabled: !local-only;
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { changed(); }
                                                    }
                                                }
                                            }
                                            if needs-key: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                VerticalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 6px;
                                                    opacity: local-only ? 0.5 : 1.0;
                                                    Text { text: tr-key-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: tr-key-desc; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                    PTextInput {
                                                        text <=> api-key; placeholder: key-placeholder; invalid: key-invalid; password: !show-key; enabled: !local-only;
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { key-invalid = false; changed(); }
                                                        VerticalLayout {
                                                            alignment: center;
                                                            PIconBtn {
                                                                kind: show-key ? "eye-off" : "eye";
                                                                fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press;
                                                                clicked => { show-key = !show-key; }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 16px;
                                                opacity: local-only ? 0.5 : 1.0;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 8px;
                                                    HorizontalLayout {
                                                        Text { text: tr-model-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                        if can-load-models: PButton {
                                                            text: tr-load-models-lbl; variant: "ghost"; sm: true; enabled: !local-only && !loading-models;
                                                            is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                            raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                            line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                            on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                            clicked => { load-models(); }
                                                        }
                                                    }
                                                    PTextInput {
                                                        text <=> model; placeholder: model-placeholder; enabled: !local-only;
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { changed(); }
                                                    }
                                                    if model-list.length > 0: PSelect {
                                                        options: model-list; current-index <=> model-pick-idx; enabled: !local-only;
                                                        raised: c-raised; hover-bg: c-hover; line: c-line; line-strong: c-line-strong;
                                                        accent: c-accent; accent-text: c-accent-text; fg: c-fg; fg3: c-fg3;
                                                        selected(i) => { model-picked(i); }
                                                    }
                                                }
                                                VerticalLayout {
                                                    width: 120px; spacing: 8px;
                                                    Text { height: 24px; text: tr-timeout-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; }
                                                    PTextInput {
                                                        text <=> timeout-text; suffix-text: tr-seconds-lbl; enabled: !local-only;
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { timeout-edited(timeout-text); }
                                                    }
                                                }
                                            }
                                            if provider-idx == 9 && format-idx == 0: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                    opacity: local-only ? 0.5 : 1.0;
                                                    VerticalLayout {
                                                        horizontal-stretch: 1; spacing: 2px;
                                                        Text { text: tr-json-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                        Text { text: tr-json-desc; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                    }
                                                    VerticalLayout { alignment: center; PSwitch { checked <=> json-mode; enabled: !local-only; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            VerticalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 14px; padding-bottom: 14px; spacing: 10px;
                                                HorizontalLayout {
                                                    spacing: 12px; alignment: start;
                                                    PButton {
                                                        text: tr-test-lbl; enabled: !local-only && !testing;
                                                        is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                        raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                        line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                        on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                        clicked => { test-connection(); }
                                                    }
                                                    if tr-test-ok && tr-test-msg != "": HorizontalLayout {
                                                        spacing: 6px; alignment: start;
                                                        VerticalLayout {
                                                            alignment: center;
                                                            Image {
                                                                source: @image-url("../assets/icons/check.svg");
                                                                width: 14px; height: 14px;
                                                                colorize: c-success-text;
                                                            }
                                                        }
                                                        Text { text: tr-test-msg; font-size: 12px; color: c-success-text; vertical-alignment: center; }
                                                    }
                                                }
                                                if tr-test-err && tr-test-msg != "": Rectangle {
                                                    border-radius: 6px; background: c-danger-soft;
                                                    HorizontalLayout {
                                                        padding-left: 12px; padding-right: 12px; padding-top: 8px; padding-bottom: 8px; spacing: 8px;
                                                        VerticalLayout {
                                                            alignment: start;
                                                            padding-top: 2px;
                                                            Image {
                                                                source: @image-url("../assets/icons/circle-alert.svg");
                                                                width: 14px; height: 14px;
                                                                colorize: c-danger;
                                                            }
                                                        }
                                                        VerticalLayout {
                                                            horizontal-stretch: 1; spacing: 4px;
                                                            Text { text: tr-test-msg; font-size: 13px; color: c-danger-text; wrap: word-wrap; }
                                                            if tr-test-detail != "": Text { text: tr-test-detail; font-size: 12px; color: c-danger-text; opacity: 0.85; wrap: word-wrap; }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: tr-localdict-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: tr-localdict-desc; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> local-dict; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "文献翻译 / 英语批改专用模型（可选）" : "Dedicated model for Literature / Practice (optional)"; desc: is-zh ? "关闭时默认共用上方已配置的 AI 服务" : "Uses the primary AI service above when turned off"; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                Text { text: is-zh ? "单独指定接口与模型" : "Use separate endpoint & model"; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> ai-override-on; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                            if ai-override-on: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                    Text { text: "Base URL"; font-size: 13px; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                    PTextInput {
                                                        width: 260px; text <=> ai-ov-endpoint; placeholder: "https://api.deepseek.com";
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { changed(); }
                                                    }
                                                }
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                    Text { text: is-zh ? "模型名" : "Model"; font-size: 13px; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                    PTextInput {
                                                        width: 260px; text <=> ai-ov-model; placeholder: "deepseek-v4-flash / MiniMax-M3.1-Flash";
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { changed(); }
                                                    }
                                                }
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                    Text { text: "API Key"; font-size: 13px; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                    PTextInput {
                                                        width: 260px; text <=> ai-ov-key; password: true; placeholder: is-zh ? "留空则保持已存 Key" : "Leave blank to keep saved key";
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { changed(); }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 6: POPUP ENGINES ====================
                                    if active-page == 6: VerticalLayout {
                                        spacing: 24px;
                                        Text { text: is-zh ? "弹窗引擎" : "Popup Engines"; font-size: 22px; font-weight: 600; color: c-fg; }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "免费网络翻译与排序" : "Free web engines & order"; desc: is-zh ? "免 Key，自动跟随系统代理；弹窗内直接按这里的开关与顺序展示" : "Keyless and proxy-aware. Popup displays enabled engines in this order."; fg: c-fg; fg3: c-fg3; }
                                            for eng[eidx] in popup-engines: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                    HorizontalLayout {
                                                        padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 10px;
                                                        VerticalLayout {
                                                            horizontal-stretch: 1; spacing: 2px;
                                                            Text { text: eng.name; font-size: 13px; font-weight: 500; color: c-fg; overflow: elide; }
                                                            Text { text: eng.desc; font-size: 12px; color: c-fg3; overflow: elide; }
                                                        }
                                                        HorizontalLayout {
                                                            width: 92px;
                                                            spacing: 4px; alignment: end;
                                                            if eng.enabled: Rectangle {
                                                                width: 24px; height: 24px; border-radius: 5px;
                                                                opacity: eng.can-up ? 1.0 : 0.3;
                                                                background: (up-ta.has-hover && eng.can-up) ? c-hover : c-sunken;
                                                                Text { text: "↑"; font-size: 12px; color: c-fg2; horizontal-alignment: center; vertical-alignment: center; }
                                                                up-ta := TouchArea { enabled: eng.can-up; mouse-cursor: eng.can-up ? pointer : default; clicked => { move-popup-engine(eidx, -1); } }
                                                            }
                                                            if eng.enabled: Rectangle {
                                                                width: 24px; height: 24px; border-radius: 5px;
                                                                opacity: eng.can-down ? 1.0 : 0.3;
                                                                background: (dn-ta.has-hover && eng.can-down) ? c-hover : c-sunken;
                                                                Text { text: "↓"; font-size: 12px; color: c-fg2; horizontal-alignment: center; vertical-alignment: center; }
                                                                dn-ta := TouchArea { enabled: eng.can-down; mouse-cursor: eng.can-down ? pointer : default; clicked => { move-popup-engine(eidx, 1); } }
                                                            }
                                                            Rectangle { width: 4px; }
                                                            VerticalLayout {
                                                                alignment: center;
                                                                PSwitch {
                                                                    checked: eng.enabled;
                                                                    accent: c-accent; line-strong: c-line-strong;
                                                                    toggled => { toggle-popup-engine(eidx); }
                                                                }
                                                            }
                                                        }
                                                    }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: is-zh ? "AI 与网络镜像" : "AI & Mirror"; fg: c-fg; fg3: c-fg3; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "弹窗自动调用 AI 翻译" : "Auto-run AI translate in popup"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: is-zh ? "默认关闭以节省费用；关闭时弹窗仍保留 AI 卡片，点击按钮才发送请求" : "Off by default to save API cost. Keeps the AI card ready for one-click translation"; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> ai-auto-translate; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 12px; spacing: 16px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "Google 镜像地址" : "Google mirror URL"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: is-zh ? "默认走系统代理直连官方域名，遇到 429 可切换代理或填写镜像" : "Uses system proxy by default; switch node or set a mirror on HTTP 429"; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                PTextInput {
                                                    width: 230px; text <=> google-mirror; placeholder: "https://translate.google.com";
                                                    raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                    edited => { changed(); }
                                                }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 4: APPEARANCE ====================
                                    if active-page == 4: VerticalLayout {
                                        spacing: 24px;
                                        Text { text: lbl-nav-appearance; font-size: 22px; font-weight: 600; color: c-fg; }

                                        VerticalLayout {
                                            spacing: 8px;
                                            HorizontalLayout {
                                                padding-left: 2px; padding-right: 2px;
                                                Text { text: ap-preview-lbl; font-size: 14px; font-weight: 600; color: c-fg; horizontal-stretch: 1; }
                                                Text { text: ap-preview-desc; font-size: 12px; color: c-fg3; vertical-alignment: center; }
                                            }
                                            Rectangle {
                                                border-radius: 12px;
                                                border-width: 1px;
                                                border-color: c-line-soft;
                                                clip: true;

                                                Image {
                                                    source: @image-url("../assets/preview-backdrop.png");
                                                    width: 100%;
                                                    height: 100%;
                                                    image-fit: cover;
                                                }

                                                VerticalLayout {
                                                    padding: 20px;
                                                    alignment: start;
                                                    spacing: max(0px, offset-y * 1px);

                                                    // Fake WeChat IME window (light skin, matches FakeImeWindow in pages.tsx)
                                                    HorizontalLayout {
                                                        alignment: start;
                                                        Rectangle {
                                                            border-radius: 8px;
                                                            background: #ffffff;
                                                            border-width: 1px;
                                                            border-color: #0000001a;
                                                            drop-shadow-blur: 16px;
                                                            drop-shadow-offset-y: 6px;
                                                            drop-shadow-color: #00000024;
                                                            VerticalLayout {
                                                                padding-left: 12px; padding-right: 12px; padding-top: 6px; padding-bottom: 8px; spacing: 2px;
                                                                Text { text: "shi'jian"; font-family: "Microsoft YaHei UI"; font-size: 13px; color: #6c7075; }
                                                                HorizontalLayout {
                                                                    spacing: 12px;
                                                                    Text { text: "1. 时间"; font-family: "Microsoft YaHei UI"; font-size: 16px; color: #1f8a52; }
                                                                    Text { text: "2. 事件"; font-family: "Microsoft YaHei UI"; font-size: 16px; color: #333333; }
                                                                    Text { text: "3. 实践"; font-family: "Microsoft YaHei UI"; font-size: 16px; color: #333333; }
                                                                    Text { text: "4. 世间"; font-family: "Microsoft YaHei UI"; font-size: 16px; color: #333333; }
                                                                    Text { text: "5. 试剑"; font-family: "Microsoft YaHei UI"; font-size: 16px; color: #333333; }
                                                                }
                                                            }
                                                        }
                                                    }

                                                    // Live Translate panel preview
                                                    HorizontalLayout {
                                                        alignment: start;
                                                        padding-left: max(0px, offset-x * 1px);
                                                        Rectangle {
                                                            property <color> p-bg: (is-dark ? #1f2225 : #fcfdff).with-alpha(opacity-pct / 100.0);
                                                            property <color> p-bd: is-dark ? #f0f6fc29 : #1a222b24;
                                                            property <color> p-fg: is-dark ? #eaedf0 : #1b2025;
                                                            property <color> p-fg3: is-dark ? #808488 : #767b80;
                                                            property <color> p-sunk: is-dark ? #0d1012 : #f0f3f5;
                                                            property <color> p-ls: is-dark ? #f0f6fc0f : #262f3812;
                                                            property <length> p-row-h: (density-idx == 1 ? Math.round(text-size * 1.85) : Math.round(text-size * 2.15)) * 1px;
                                                            property <length> p-chip: (density-idx == 1 ? 15 : 16) * 1px;
                                                            property <int> cnt: count-idx + 3;

                                                            width: max(224px, (text-size * 18.5) * 1px);
                                                            border-radius: 12px;
                                                            border-width: 1px;
                                                            border-color: p-bd;
                                                            background: p-bg;

                                                            VerticalLayout {
                                                                padding: 4px;
                                                                spacing: 1px;
                                                                for row[ridx] in [
                                                                    { n: "1", tr: preview-tr-1, zh: "时间", skel: false },
                                                                    { n: "2", tr: preview-tr-2, zh: "事件", skel: false },
                                                                    { n: "3", tr: preview-tr-3, zh: "实践", skel: false },
                                                                    { n: "4", tr: "", zh: "世间", skel: true },
                                                                    { n: "5", tr: preview-tr-5, zh: "试剑", skel: false },
                                                                    { n: "6", tr: preview-tr-6, zh: "我们", skel: false },
                                                                    { n: "7", tr: preview-tr-7, zh: "我", skel: false },
                                                                    { n: "8", tr: preview-tr-8, zh: "你好", skel: false },
                                                                    { n: "9", tr: preview-tr-9, zh: "谢谢", skel: false },
                                                                ]: Rectangle {
                                                                    visible: ridx < cnt;
                                                                    height: ridx < cnt ? p-row-h : 0px;
                                                                    HorizontalLayout {
                                                                        padding-left: 6px; padding-right: 8px; spacing: 8px;
                                                                        Rectangle {
                                                                            width: p-chip; height: p-chip; y: (p-row-h - p-chip) / 2;
                                                                            border-radius: 4px; background: p-sunk; border-width: 1px; border-color: p-ls;
                                                                            Text { text: row.n; font-size: 11px; font-weight: 600; color: p-fg3; horizontal-alignment: center; vertical-alignment: center; }
                                                                        }
                                                                        if !row.skel: Text { text: row.tr; font-family: "Microsoft YaHei UI"; font-size: text-size * 1px; font-weight: 500; color: p-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                                        if row.skel: HorizontalLayout {
                                                                            horizontal-stretch: 1; alignment: start;
                                                                            Rectangle { width: 68px; height: 7px; y: (p-row-h - 7px) / 2; border-radius: 3.5px; background: p-ls; }
                                                                        }
                                                                        if orig-idx == 1: Text { text: row.zh; font-family: "Microsoft YaHei UI"; font-size: 12px; color: p-fg3; vertical-alignment: center; }
                                                                    }
                                                                }
                                                                Rectangle { height: 1px; background: p-ls; }
                                                                HorizontalLayout {
                                                                    height: 24px; padding-left: 7px; spacing: 6px; alignment: start;
                                                                    Rectangle { width: 6px; height: 6px; y: 9px; border-radius: 3px; background: is-dark ? #44b782 : #2b9667; }
                                                                    Text { text: "中 → " + target-code; font-family: "Microsoft YaHei UI"; font-size: 12px; color: p-fg3; vertical-alignment: center; }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                Text { text: ap-theme-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSegmented {
                                                    options: theme-options; icons: ["monitor", "sun", "moon"]; current-index <=> theme-idx;
                                                    sunken: c-sunken; raised: c-raised; line-soft: c-line-soft; fg: c-fg; fg3: c-fg3;
                                                    changed => { changed(); }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 14px; padding-bottom: 14px; spacing: 16px;
                                                Text { text: ap-size-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSlider {
                                                    value <=> text-size; minimum: 12; maximum: 16; readout: text-size + " px";
                                                    accent: c-accent; line-strong: c-line-strong; fg2: c-fg2;
                                                    changed => { changed(); }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: ap-density-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: ap-density-desc; font-size: 12px; color: c-fg3; }
                                                }
                                                PSegmented {
                                                    options: density-options; current-index <=> density-idx;
                                                    sunken: c-sunken; raised: c-raised; line-soft: c-line-soft; fg: c-fg; fg3: c-fg3;
                                                    changed => { changed(); }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 14px; padding-bottom: 14px; spacing: 16px;
                                                Text { text: ap-opacity-lbl; font-size: 13px; font-weight: 500; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                PSlider {
                                                    value <=> opacity-pct; minimum: 90; maximum: 100; readout: opacity-pct + "%";
                                                    accent: c-accent; line-strong: c-line-strong; fg2: c-fg2;
                                                    changed => { changed(); }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: ap-offset-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: ap-offset-desc; font-size: 12px; color: c-fg3; }
                                                }
                                                HorizontalLayout {
                                                    spacing: 8px; alignment: center;
                                                    Text { text: "X"; font-size: 12px; color: c-fg3; vertical-alignment: center; }
                                                    PTextInput {
                                                        width: 64px; text <=> offset-x-text; suffix-text: "px"; right-align: true; allow-step: true;
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { offset-edited("x", offset-x-text); }
                                                        key-step(d) => { offset-step("x", d); }
                                                    }
                                                    Text { text: "Y"; font-size: 12px; color: c-fg3; vertical-alignment: center; }
                                                    PTextInput {
                                                        width: 64px; text <=> offset-y-text; suffix-text: "px"; right-align: true; allow-step: true;
                                                        raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                        edited => { offset-edited("y", offset-y-text); }
                                                        key-step(d) => { offset-step("y", d); }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: ap-clickable-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: ap-clickable-desc; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> clickable; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: ap-lead-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: ap-lead-desc; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                PSegmented {
                                                    options: lead-options; current-index <=> lead-idx;
                                                    sunken: c-sunken; raised: c-raised; line-soft: c-line-soft; fg: c-fg; fg3: c-fg3;
                                                    changed => { changed(); }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px; spacing: 16px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: ap-orig-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: ap-orig-desc; font-size: 12px; color: c-fg3; }
                                                }
                                                PSegmented {
                                                    options: orig-options; current-index <=> orig-idx;
                                                    sunken: c-sunken; raised: c-raised; line-soft: c-line-soft; fg: c-fg; fg3: c-fg3;
                                                    changed => { changed(); }
                                                }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 7: VOCAB & PRIVACY ====================
                                    if active-page == 7: VerticalLayout {
                                        spacing: 24px;
                                        Text { text: is-zh ? "词库与隐私" : "Vocab & Privacy"; font-size: 22px; font-weight: 600; color: c-fg; }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: pr-local-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: pr-local-desc; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                                }
                                                VerticalLayout { alignment: center; PSwitch { checked <=> local-only; accent: c-accent; line-strong: c-line-strong; toggled => { changed(); } } }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: pr-deny-title; desc: pr-deny-desc; fg: c-fg; fg3: c-fg3; }
                                            if denylist.length == 0: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px; padding-top: 10px; padding-bottom: 10px;
                                                    Text {
                                                        text: is-zh ? "暂未排除任何应用（可输入进程名如 KeePassXC.exe）" : "No excluded apps yet (e.g. KeePassXC.exe)";
                                                        font-size: 12px; color: c-fg3; vertical-alignment: center;
                                                    }
                                                }
                                            }
                                            for item[idx] in denylist: VerticalLayout {
                                                Rectangle { height: 1px; background: c-line-soft; }
                                                Rectangle {
                                                    height: 44px;
                                                    row-ta := TouchArea {}
                                                    HorizontalLayout {
                                                        padding-left: 16px; padding-right: 16px; spacing: 10px;
                                                        VerticalLayout {
                                                            alignment: center;
                                                            Image {
                                                                source: @image-url("../assets/icons/app-window.svg");
                                                                width: 16px; height: 16px;
                                                                colorize: c-fg3;
                                                            }
                                                        }
                                                        Text { text: item.name; font-size: 13px; color: c-fg; vertical-alignment: center; horizontal-stretch: 1; }
                                                        VerticalLayout {
                                                            alignment: center;
                                                            PIconBtn {
                                                                kind: "x"; reveal: row-ta.has-hover;
                                                                fg: c-fg; fg3: c-fg3; hover-bg: c-hover; press-bg: c-press;
                                                                clicked => { remove-deny(idx); }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 8px;
                                                PTextInput {
                                                    horizontal-stretch: 1; text <=> new-deny-app; placeholder: "app.exe";
                                                    raised: c-raised; line: c-line; line-strong: c-line-strong; accent: c-accent; danger: c-danger; fg: c-fg; fg4: c-fg4;
                                                    edited => { deny-text-edited(new-deny-app); }
                                                    accepted => {
                                                        if (new-deny-can-add) {
                                                            add-deny(new-deny-app);
                                                            new-deny-app = "";
                                                            new-deny-can-add = false;
                                                        }
                                                    }
                                                }
                                                PButton {
                                                    text: pr-add-lbl; icon-kind: "plus"; enabled: new-deny-can-add;
                                                    is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                    raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                    line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                    on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                    clicked => {
                                                        add-deny(new-deny-app);
                                                        new-deny-app = "";
                                                        new-deny-can-add = false;
                                                    }
                                                }
                                            }
                                        }

                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            SectionHeader { title: pr-store-title; fg: c-fg; fg3: c-fg3; }
                                            VerticalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 2px;
                                                Text { text: pr-key-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                Text { text: pr-key-val; font-size: 12px; color: c-fg3; wrap: word-wrap; }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: pr-cache-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: pr-cache-info; font-size: 12px; color: c-fg3; }
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    PButton {
                                                        text: pr-clear-lbl; variant: "danger"; icon-kind: "trash"; enabled: cache-can-clear;
                                                        is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                        raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                        line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                        on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                        clicked => { clear-cache(); }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: is-zh ? "独立生词本 & 收藏" : "Vocabulary & Stars"; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: vocab-info; font-size: 12px; color: c-fg3; }
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    PButton {
                                                        text: is-zh ? "打开词库" : "Open Library";
                                                        is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                        raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                        line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                        on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                        clicked => { open-vocab(); }
                                                    }
                                                }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: pr-logs-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: pr-logs-desc; font-size: 12px; color: c-fg3; }
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    PButton {
                                                        text: pr-open-logs-lbl; icon-kind: "folder";
                                                        is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                        raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                        line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                        on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                        clicked => { open-logs(); }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // ==================== PAGE 8: ABOUT ====================
                                    if active-page == 8: VerticalLayout {
                                        spacing: 24px;
                                        HorizontalLayout {
                                            spacing: 14px;
                                            Image {
                                                source: @image-url("../assets/app-mark-48.svg");
                                                width: 48px;
                                                height: 48px;
                                            }
                                            VerticalLayout {
                                                alignment: center; spacing: 2px;
                                                Text { text: app-name; font-size: 22px; font-weight: 600; color: c-fg; }
                                                Text { text: ab-version; font-size: 13px; color: c-fg3; }
                                            }
                                        }
                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            Rectangle {
                                                height: 44px;
                                                background: l1.has-hover ? c-hover : transparent;
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px;
                                                    Text { text: ab-updates; font-size: 13px; color: l1.has-hover ? c-fg : c-fg2; vertical-alignment: center; horizontal-stretch: 1; }
                                                    VerticalLayout { alignment: center; Image { source: @image-url("../assets/icons/external-link.svg"); width: 14px; height: 14px; colorize: l1.has-hover ? c-fg3 : c-fg4; } }
                                                }
                                                l1 := TouchArea { mouse-cursor: pointer; clicked => { open-link("releases"); } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            Rectangle {
                                                height: 44px;
                                                background: l2.has-hover ? c-hover : transparent;
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px;
                                                    Text { text: ab-report; font-size: 13px; color: l2.has-hover ? c-fg : c-fg2; vertical-alignment: center; horizontal-stretch: 1; }
                                                    VerticalLayout { alignment: center; Image { source: @image-url("../assets/icons/external-link.svg"); width: 14px; height: 14px; colorize: l2.has-hover ? c-fg3 : c-fg4; } }
                                                }
                                                l2 := TouchArea { mouse-cursor: pointer; clicked => { open-link("issues"); } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            Rectangle {
                                                height: 44px;
                                                background: l3.has-hover ? c-hover : transparent;
                                                HorizontalLayout {
                                                    padding-left: 16px; padding-right: 16px;
                                                    Text { text: ab-notices; font-size: 13px; color: l3.has-hover ? c-fg : c-fg2; vertical-alignment: center; horizontal-stretch: 1; }
                                                    VerticalLayout { alignment: center; Image { source: @image-url("../assets/icons/external-link.svg"); width: 14px; height: 14px; colorize: l3.has-hover ? c-fg3 : c-fg4; } }
                                                }
                                                l3 := TouchArea { mouse-cursor: pointer; clicked => { open-link("notices"); } }
                                            }
                                            Rectangle { height: 1px; background: c-line-soft; }
                                            HorizontalLayout {
                                                height: 44px; padding-left: 16px; padding-right: 16px; spacing: 24px;
                                                Text { text: ab-dict-lbl; font-size: 13px; color: c-fg2; vertical-alignment: center; horizontal-stretch: 1; }
                                                Text { text: "ECDICT (MIT) · CC-CEDICT (CC BY-SA 4.0)"; font-size: 12px; color: c-fg; vertical-alignment: center; }
                                            }
                                        }
                                        Card {
                                            bg: c-surface; bd: c-line-soft;
                                            HorizontalLayout {
                                                padding-left: 16px; padding-right: 16px; padding-top: 12px; padding-bottom: 12px; spacing: 24px;
                                                VerticalLayout {
                                                    horizontal-stretch: 1; spacing: 2px;
                                                    Text { text: ab-quit-lbl; font-size: 13px; font-weight: 500; color: c-fg; }
                                                    Text { text: ab-quit-desc; font-size: 12px; color: c-fg3; }
                                                }
                                                VerticalLayout {
                                                    alignment: center;
                                                    PButton {
                                                        text: ab-quit-lbl; variant: "danger"; icon-kind: "power";
                                                        is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                                        raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                                        line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                                        on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                                        clicked => { quit-app(); }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        }

                        // ---- Footer bar (52px, matches SettingsWindow.tsx) ----
                        Rectangle { height: 1px; background: c-line-soft; }
                        Rectangle {
                            height: 52px;
                            background: c-app;
                            HorizontalLayout {
                                padding-left: 20px;
                                padding-right: 20px;
                                spacing: 8px;
                                VerticalLayout {
                                    horizontal-stretch: 1;
                                    alignment: center;
                                    HorizontalLayout {
                                        spacing: 8px;
                                        alignment: start;
                                        if dirty-count > 0: VerticalLayout {
                                            alignment: center;
                                            Rectangle {
                                                width: 6px; height: 6px;
                                                border-radius: 3px;
                                                background: c-warning;
                                            }
                                        }
                                        Text {
                                            text: lbl-footer-msg;
                                            font-size: 13px;
                                            color: dirty-count > 0 ? c-fg2 : c-fg3;
                                            vertical-alignment: center;
                                        }
                                    }
                                }
                                VerticalLayout {
                                    alignment: center;
                                    PButton {
                                        text: lbl-cancel; enabled: dirty-count > 0;
                                        is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                        raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                        line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                        on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                        clicked => { cancel-clicked(); }
                                    }
                                }
                                VerticalLayout {
                                    alignment: center;
                                    PButton {
                                        text: lbl-save; variant: "primary"; enabled: dirty-count > 0;
                                        is-dark: is-dark; fg: c-fg; fg2: c-fg2; fg3: c-fg3; fg4: c-fg4;
                                        raised: c-raised; sunken: c-sunken; hover-bg: c-hover; press-bg: c-press;
                                        line: c-line; line-soft: c-line-soft; accent: c-accent; accent-hover: c-accent-hover;
                                        on-accent: c-on-accent; danger-text: c-danger-text; danger-soft: c-danger-soft;
                                        clicked => { save-clicked(); }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Non-layout-shrinking 1px outer frame edge (hidden when maximized)
            Rectangle {
                width: 100%;
                height: 100%;
                background: transparent;
                border-width: is-maximized ? 0px : 1px;
                border-color: c-line;
            }
        }
    }
}

const PROVIDERS: &[(&str, &str, &str, &str, &str, bool)] = &[
    ("deepseek", "DeepSeek", "openai", "https://api.deepseek.com", "deepseek-v4-flash", false),
    ("minimax", "MiniMax（国内）", "openai", "https://api.minimaxi.com/v1", "MiniMax-M3.1-Flash", false),
    ("glm", "智谱 GLM", "openai", "https://open.bigmodel.cn/api/paas/v4", "glm-5.3-flash", false),
    ("siliconflow", "硅基流动 SiliconFlow", "openai", "https://api.siliconflow.cn/v1", "zai-org/GLM-5.3-Flash", false),
    ("qwen", "通义千问 Qwen", "openai", "https://dashscope.aliyuncs.com/compatible-mode/v1", "qwen3.8-flash", false),
    ("kimi", "Kimi / Moonshot", "openai", "https://api.moonshot.cn/v1", "kimi-k3", false),
    ("openrouter", "OpenRouter", "openai", "https://openrouter.ai/api/v1", "deepseek/deepseek-chat", false),
    ("opencode-go", "OpenCode Go", "openai", "https://opencode.ai/zen/go/v1", "deepseek-v4-flash", true),
    ("ollama", "Ollama（本地）", "openai", "http://127.0.0.1:11434/v1", "qwen2.5:7b", false),
    ("custom", "Custom", "openai", "", "", false),
];
const INSERT_MODS: &[&str] = &["Alt", "Ctrl", "Ctrl+Alt", "Alt+Shift"];
const COPY_MODS: &[&str] = &["Alt+Shift", "Ctrl+Shift", "Ctrl+Alt", "Alt"];
const TARGETS: &[&str] = &["en", "ja", "ko", "fr", "de", "es", "ru"];
const UI_LANGS: &[&str] = &["system", "en", "zh-CN", "ja", "ko"];
const FORMATS: &[&str] = &["openai", "anthropic", "gemini"];
const THEMES: &[&str] = &["system", "light", "dark"];
const DENSITIES: &[&str] = &["comfortable", "compact"];
const LEADS: &[&str] = &["auto", "request", "off"];
const ORIGS: &[&str] = &["hover", "always", "never"];

fn auth_options_for(pid: &str) -> &'static [&'static str] {
    match pid {
        "ollama" => &["none"],
        "claude" => &["x-api-key", "bearer"],
        "gemini" => &["x-goog-api-key"],
        "custom" => &["bearer", "x-api-key", "header", "query", "none"],
        _ => &["bearer"],
    }
}

fn auth_label_key(auth: &str) -> &'static str {
    match auth {
        "bearer" => "settings.translation.authKind.bearer",
        "x-api-key" => "settings.translation.authKind.xApiKey",
        "x-goog-api-key" => "settings.translation.authKind.xGoogApiKey",
        "header" => "settings.translation.authKind.header",
        "query" => "settings.translation.authKind.query",
        _ => "settings.translation.authKind.none",
    }
}

fn effective_auth<'a>(map: &'a Map<String, Value>, pid: &str) -> &'a str {
    let allowed = auth_options_for(pid);
    if let Some(a) = map
        .get("services")
        .and_then(|s| s.get(pid))
        .and_then(|o| o.get("auth"))
        .and_then(Value::as_str)
    {
        if allowed.contains(&a) {
            return a;
        }
    }
    allowed[0]
}

fn idx_of(slice: &[&str], val: &str) -> i32 {
    slice.iter().position(|&x| x == val).unwrap_or(0) as i32
}

fn provider_display_name(pid: &str, default_label: &str, zh: bool) -> String {
    match pid {
        "minimax" => if zh { "MiniMax（国内）" } else { "MiniMax (CN)" }.into(),
        "glm" => if zh { "智谱 GLM" } else { "Zhipu GLM" }.into(),
        "siliconflow" => if zh { "硅基流动 SiliconFlow" } else { "SiliconFlow" }.into(),
        "qwen" => if zh { "通义千问 Qwen" } else { "Qwen" }.into(),
        "ollama" => if zh { "Ollama（本地）" } else { "Ollama (Local)" }.into(),
        _ => default_label.to_string(),
    }
}

fn popup_engine_meta(id: &str, zh: bool) -> (&'static str, &'static str) {
    if zh {
        match id {
            "bing_dict" => ("Bing 词典", "免 Key · 单词音标、词性释义与变形"),
            "google" => ("Google 翻译", "免 Key · 走系统代理，同时支持词典模式与例句"),
            "bing" => ("Bing 翻译", "免 Key · 新版直连无须 token"),
            "transmart" => ("腾讯 TransMart", "免 Key · 国内直连稳定"),
            "yandex" => ("Yandex", "免 Key · 备用对照"),
            "ai" => ("AI 翻译", "复用已配置的 AI 接口与 Key"),
            _ => ("未知引擎", ""),
        }
    } else {
        match id {
            "bing_dict" => ("Bing Dictionary", "Keyless · phonetics, definitions, Youdao fallback"),
            "google" => ("Google Translate", "Keyless · system proxy, dict & examples"),
            "bing" => ("Bing Translate", "Keyless · direct Edge endpoint (no token)"),
            "transmart" => ("Tencent TransMart", "Keyless · direct connection in mainland CN"),
            "yandex" => ("Yandex", "Keyless · secondary comparison"),
            "ai" => ("AI Translate", "Reuses configured AI service & key"),
            _ => ("Unknown engine", ""),
        }
    }
}

fn popup_engines_ordered(map: &Map<String, Value>) -> Vec<(String, bool)> {
    let active = config::get_popup_engines(map);
    let mut out: Vec<(String, bool)> = active.iter().map(|id| (id.clone(), true)).collect();
    for &id in config::ALL_POPUP_ENGINES {
        if !active.iter().any(|x| x == id) {
            out.push((id.to_string(), false));
        }
    }
    out
}

fn sync_popup_engines_model(ui: &SettingsApp, map: &Map<String, Value>) {
    let zh = resolve_lang(config::get_s(map, "uiLang", "system")) == "zh-CN";
    let ordered = popup_engines_ordered(map);
    let enabled_count = ordered.iter().filter(|(_, on)| *on).count();
    let rows: Vec<PopupEngineRow> = ordered
        .into_iter()
        .enumerate()
        .map(|(i, (id, enabled))| {
            let (name, desc) = popup_engine_meta(&id, zh);
            PopupEngineRow {
                id: id.into(),
                name: name.into(),
                desc: desc.into(),
                enabled,
                can_up: enabled && i > 0,
                can_down: enabled && i + 1 < enabled_count,
            }
        })
        .collect();
    ui.set_popup_engines(ModelRc::from(Rc::new(VecModel::from(rows))));
}

fn key_model(accel: &str) -> ModelRc<SharedString> {
    if accel.is_empty() {
        return ModelRc::from(Rc::new(VecModel::from(Vec::<SharedString>::new())));
    }
    let items: Vec<SharedString> = accel
        .replace("PageUp", "PgUp")
        .replace("PageDown", "PgDn")
        .split('+')
        .filter(|s| !s.is_empty())
        .map(SharedString::from)
        .collect();
    ModelRc::from(Rc::new(VecModel::from(items)))
}

struct AppState {
    saved: Map<String, Value>,
    draft: Map<String, Value>,
    version: String,
    paused: bool,
    dark: bool,
    keys: Map<String, Value>,
    ime_states: Map<String, Value>,
    hotkeys_unavailable: Vec<String>,
    models: Vec<String>,
    models_provider: String,
    loading_models: bool,
    testing: bool,
    test_req_id: u64,
    models_req_id: u64,
    save_toast_seq: u64,
    cache_count: Option<u64>,
    cache_bytes: u64,
    cache_cleared: bool,
    standalone: bool,
    next_id: u64,
    recording_id: Option<String>,
    pending_shortcut: Option<(String, String)>,
    current_provider_idx: usize,
}

fn send_host(msg: Value) {
    let Ok(mut line) = serde_json::to_string(&msg) else {
        return;
    };
    line.push('\n');
    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    let _ = handle.write_all(line.as_bytes());
    let _ = handle.flush();
}

fn validate_shortcut(accel: &str, id: &str, all: &Map<String, Value>) -> Option<(&'static str, Option<&'static str>)> {
    if accel.is_empty() {
        return None;
    }
    let parts: Vec<String> = accel.split('+').map(|s| s.trim().to_ascii_lowercase()).collect();
    let has_alt = parts.iter().any(|p| p == "alt");
    let has_ctrl = parts.iter().any(|p| p == "ctrl");
    let has_shift = parts.iter().any(|p| p == "shift");
    if !has_alt && !(has_ctrl && has_shift) {
        return Some(("modifier", None));
    }
    let sys_keys = [
        "alt+tab", "alt+f4", "alt+space", "alt+escape", "ctrl+escape",
        "ctrl+alt+delete", "ctrl+shift+escape", "alt+shift+tab",
    ];
    let low = accel.to_ascii_lowercase();
    if sys_keys.contains(&low.as_str()) {
        return Some(("system", None));
    }
    let is_panel_key = matches!(
        id,
        "panelPreview" | "panelPrev" | "panelNext" | "panelScrollUp" | "panelScrollDown"
    );
    if !is_panel_key
        && (1..=9).any(|k| low == format!("alt+{k}") || low == format!("alt+shift+{k}"))
    {
        return Some(("panel", None));
    }
    for other in [
        "pause",
        "settings",
        "toggleBar",
        "selectionTranslate",
        "inputTranslate",
        "ocrRecognize",
        "ocrTranslate",
        "panelPreview",
        "panelPrev",
        "panelNext",
        "panelScrollUp",
        "panelScrollDown",
    ] {
        if other != id {
            if let Some(ov) = all.get(other).and_then(Value::as_str) {
                if !ov.is_empty() && ov.eq_ignore_ascii_case(accel) {
                    return Some(("duplicate", Some(other)));
                }
            }
        }
    }
    None
}

fn format_shortcut_err(lang: &str, kind: &str, accel: &str, other_id: Option<&str>) -> String {
    let nice = accel.split('+').collect::<Vec<_>>().join(" + ");
    let other_lbl = other_id
        .map(|o| t(lang, &format!("settings.general.sc.{o}")))
        .unwrap_or_default();
    t_vars(
        lang,
        &format!("settings.general.err.{kind}"),
        &[("keys", &nice), ("other", &other_lbl)],
    )
}

fn json_eq_canonical(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(xf), Some(yf)) = (x.as_f64(), y.as_f64()) {
                (xf - yf).abs() < 1e-9
            } else {
                x == y
            }
        }
        (Value::Object(xm), Value::Object(ym)) => {
            if xm.len() != ym.len() {
                return false;
            }
            xm.iter().all(|(k, xv)| ym.get(k).map(|yv| json_eq_canonical(xv, yv)).unwrap_or(false))
        }
        (Value::Array(xa), Value::Array(ya)) => {
            xa.len() == ya.len() && xa.iter().zip(ya.iter()).all(|(x, y)| json_eq_canonical(x, y))
        }
        _ => a == b,
    }
}

fn effective_service_obj(map: &Map<String, Value>, pid: &str) -> Map<String, Value> {
    let (_, _, p_proto, p_ep, p_mod, _) = PROVIDERS.iter().find(|p| p.0 == pid).copied().unwrap_or(PROVIDERS[0]);
    let scfg = map.get("services").and_then(|s| s.get(pid)).and_then(Value::as_object);
    let ep = scfg.and_then(|m| m.get("endpoint")).and_then(Value::as_str).unwrap_or(p_ep);
    let model = scfg.and_then(|m| m.get("model")).and_then(Value::as_str).unwrap_or(p_mod);
    let proto = if pid == "custom" {
        scfg.and_then(|m| m.get("protocol")).and_then(Value::as_str).unwrap_or(p_proto)
    } else {
        p_proto
    };
    let auth = effective_auth(map, pid);
    let auth_name = scfg.and_then(|m| m.get("authName")).and_then(Value::as_str).unwrap_or("");
    let mut out = Map::new();
    out.insert("endpoint".into(), json!(if ep.is_empty() { p_ep } else { ep }));
    out.insert("model".into(), json!(if model.is_empty() { p_mod } else { model }));
    out.insert("protocol".into(), json!(proto));
    out.insert("auth".into(), json!(auth));
    out.insert("authName".into(), json!(auth_name));
    out
}

fn dirty_count(saved: &Map<String, Value>, draft: &Map<String, Value>) -> i32 {
    let mut keys: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for k in saved.keys() {
        keys.insert(k.as_str());
    }
    for k in draft.keys() {
        keys.insert(k.as_str());
    }
    let mut c = 0;
    for k in keys {
        if k == "apiKey" {
            let sa = saved.get("apiKey").and_then(Value::as_str).unwrap_or("");
            let da = draft.get("apiKey").and_then(Value::as_str).unwrap_or("");
            if sa != da {
                c += 1;
            }
            continue;
        }
        if k == "services" {
            let changed = PROVIDERS.iter().any(|p| {
                effective_service_obj(saved, p.0) != effective_service_obj(draft, p.0)
            });
            if changed {
                c += 1;
            }
            continue;
        }
        match (saved.get(k), draft.get(k)) {
            (Some(sv), Some(dv)) => {
                if !json_eq_canonical(sv, dv) {
                    c += 1;
                }
            }
            (None, None) => {}
            _ => c += 1,
        }
    }
    c
}

fn format_bytes(b: u64) -> String {
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{} KB", (b + 512) / 1024)
    } else {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    }
}

fn format_test_error(lang: &str, err_key_raw: &str, status: Option<u64>, detail: &str) -> (String, String) {
    let err_key = format!("settings.translation.err.{err_key_raw}");
    let looked = t(lang, &err_key);
    let msg = if looked == err_key {
        t(lang, "settings.translation.err.http")
    } else {
        looked
    };
    let mut parts = Vec::new();
    if let Some(code) = status.filter(|&c| c > 0) {
        parts.push(format!("HTTP {code}"));
    }
    if !detail.is_empty() {
        parts.push(detail.to_string());
    }
    let detail_line = if parts.is_empty() {
        String::new()
    } else {
        t_vars(lang, "settings.translation.serviceSaid", &[("detail", &parts.join(" · "))])
    };
    (msg, detail_line)
}

fn stop_recording(ui: &SettingsApp, st: &mut AppState) {
    if st.recording_id.is_some() || st.pending_shortcut.is_some() {
        st.recording_id = None;
        st.pending_shortcut = None;
        ui.set_sc_recording_id("".into());
        if !st.standalone {
            send_host(json!({"type": "recordShortcut", "on": false}));
        }
    }
}

fn apply_labels(ui: &SettingsApp, st: &AppState) {
    let pref = config::get_s(&st.draft, "uiLang", "system");
    let lang = resolve_lang(pref);
    let zh = lang == "zh-CN";
    ui.set_is_zh(zh);
    ui.set_auto_copy_options(ModelRc::from(Rc::new(VecModel::from(if zh {
        vec!["关闭".into(), "原文".into(), "译文".into(), "原文 + 译文".into()]
    } else {
        vec!["Off".into(), "Source".into(), "Translation".into(), "Source + Translation".into()]
    }))));
    ui.set_tray_click_options(ModelRc::from(Rc::new(VecModel::from(if zh {
        vec!["打开设置".into(), "输入翻译".into(), "截图识别".into(), "截图翻译".into(), "生词本".into(), "无动作".into()]
    } else {
        vec!["Open Settings".into(), "Input Translate".into(), "Screenshot OCR".into(), "Screenshot Translate".into(), "Vocabulary".into(), "None".into()]
    }))));
    ui.set_vocab_info(if zh {
        "本地 SQLite（vocab.db），零外部软件依赖"
    } else {
        "Local SQLite (vocab.db), zero external apps"
    }.into());
    sync_popup_engines_model(ui, &st.draft);
    let sys_name = native_name(system_lang());
    ui.set_win_title(t(lang, "settings.title").into());
    ui.set_lbl_status(t(lang, if st.paused { "bar.status.paused" } else { "bar.status.ready" }).into());
    ui.set_lbl_nav_overview(t(lang, "settings.nav.overview").into());
    ui.set_lbl_nav_general(t(lang, "settings.nav.general").into());
    ui.set_lbl_nav_translation(t(lang, "settings.nav.translation").into());
    ui.set_lbl_nav_appearance(t(lang, "settings.nav.appearance").into());
    ui.set_lbl_nav_privacy(t(lang, "settings.nav.privacy").into());
    ui.set_lbl_nav_about(t(lang, "settings.nav.about").into());
    ui.set_lbl_cancel(t(lang, "settings.footer.cancel").into());
    ui.set_lbl_save(t(lang, "settings.footer.save").into());

    let dc = dirty_count(&st.saved, &st.draft);
    ui.set_dirty_count(dc);
    let fmsg = if dc > 0 {
        let key = if dc == 1 { "settings.footer.unsavedCount_one" } else { "settings.footer.unsavedCount_other" };
        t_vars(lang, key, &[("count", &dc.to_string())])
    } else if ui.get_just_saved() {
        t(lang, "settings.footer.saved")
    } else {
        t(lang, "settings.footer.allSaved")
    };
    ui.set_lbl_footer_msg(fmsg.into());

    // Overview
    ui.set_ov_headline(t(lang, if st.paused { "settings.overview.paused" } else { "settings.overview.on" }).into());
    let pid = config::get_s(&st.saved, "provider", "openai");
    let (_, plabel, _, _, pmodel, _) = PROVIDERS.iter().find(|p| p.0 == pid).copied().unwrap_or(PROVIDERS[0]);
    let model = st
        .saved
        .get("services")
        .and_then(|s| s.get(pid))
        .and_then(|o| o.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(pmodel);
    let has_key = st.keys.get(pid).and_then(Value::as_bool).unwrap_or(false);
    let saved_auth = effective_auth(&st.saved, pid);
    let local_only_saved = config::get_b(&st.saved, "localOnly", false);
    let service_ready = has_key || saved_auth == "none";
    let dict_only = !local_only_saved && !service_ready;
    ui.set_ov_dict_only(dict_only);
    ui.set_ov_setup_lbl(t(lang, "settings.overview.setUp").into());
    let svc_line = if local_only_saved {
        t(lang, "settings.overview.localOnly")
    } else if service_ready {
        let sname = if pid == "custom" {
            t(lang, "settings.translation.custom")
        } else {
            provider_display_name(pid, plabel, zh)
        };
        t_vars(lang, "settings.overview.via", &[("service", &sname), ("model", model)])
    } else {
        t(lang, "settings.overview.dictOnly")
    };
    ui.set_ov_service_line(svc_line.into());
    ui.set_ov_target_lbl(t(lang, "settings.general.target").into());
    ui.set_ov_imes_title(t(lang, "settings.overview.imes").into());
    ui.set_ov_wetype_lbl(t(lang, "settings.about.imeVal").into());
    ui.set_ov_mspy_lbl(t(lang, "settings.about.imeMsPinyin").into());
    ui.set_ov_keys_title(t(lang, "settings.general.shortcuts").into());
    ui.set_ov_keys_desc(t(lang, "settings.overview.keysDesc").into());
    ui.set_ov_customize(t(lang, "settings.overview.customize").into());

    let ime_meta = |id: &str| -> (String, i32) {
        let ime_pref = config::get_s(&st.draft, "ime", "auto");
        let saved_pref = config::get_s(&st.saved, "ime", "auto");
        let on = ime_pref == "auto" || ime_pref == id;
        let saved_on = saved_pref == "auto" || saved_pref == id;
        let state = st.ime_states.get(id).and_then(Value::as_str).unwrap_or("");
        let (key, tone) = if !on {
            ("off", 0)
        } else if !saved_on {
            ("afterSave", 0)
        } else {
            match state {
                "connected" => ("ready", 1),
                "failed" => ("failed", 2),
                "waiting" if id == "wetype" => ("notRunning", 0),
                _ => ("starting", 0),
            }
        };
        (t(lang, &format!("settings.overview.ime.{key}")), tone)
    };
    let (wt_lbl, wt_tone) = ime_meta("wetype");
    let (ms_lbl, ms_tone) = ime_meta("mspinyin");
    ui.set_ov_wetype_state(wt_lbl.into());
    ui.set_ov_wetype_tone(wt_tone);
    ui.set_ov_mspy_state(ms_lbl.into());
    ui.set_ov_mspy_tone(ms_tone);

    // General
    ui.set_gen_uilang_lbl(t(lang, "settings.general.uiLang").into());
    ui.set_uilang_options(ModelRc::from(Rc::new(VecModel::from(vec![
        SharedString::from(t_vars(lang, "lang.systemWith", &[("name", sys_name)])),
        "English".into(),
        "简体中文".into(),
        "日本語".into(),
        "한국어".into(),
    ]))));
    let cnt = config::get_f(&st.draft, "count", 5.0).clamp(3.0, 9.0) as i32;
    ui.set_gen_count_lbl(t(lang, "settings.general.count").into());
    ui.set_gen_count_desc(t_vars(lang, "settings.general.countDesc", &[("n", &cnt.to_string())]).into());
    ui.set_gen_autostart_lbl(t(lang, "settings.general.autostart").into());
    ui.set_gen_autostart_desc(t(lang, "settings.general.autostartDesc").into());
    ui.set_gen_shortcuts_title(t(lang, "settings.general.shortcuts").into());
    ui.set_gen_shortcuts_desc(t(lang, "settings.general.shortcutsDesc").into());
    ui.set_gen_sc_insert_lbl(t(lang, "settings.general.sc.insert").into());
    ui.set_gen_sc_copy_lbl(t(lang, "settings.general.sc.copy").into());
    ui.set_gen_sc_preview_lbl(t(lang, "settings.general.sc.preview").into());
    ui.set_gen_sc_step_lbl(t(lang, "settings.general.sc.step").into());
    ui.set_gen_sc_scroll_lbl(t(lang, "settings.general.sc.scroll").into());
    ui.set_gen_sc_pause_lbl(t(lang, "settings.general.sc.pause").into());
    ui.set_gen_sc_settings_lbl(t(lang, "settings.general.sc.settings").into());
    ui.set_gen_sc_toggle_lbl(t(lang, "settings.general.sc.toggleBar").into());
    ui.set_gen_recording_lbl(t(lang, "settings.general.recording").into());
    ui.set_gen_record_hint(t(lang, "settings.general.recordHint").into());
    ui.set_gen_off_lbl(t(lang, "settings.general.off").into());
    ui.set_gen_panel_keys_title(t(lang, "settings.general.panelKeys").into());
    ui.set_gen_key_taken(t(lang, "settings.overview.keyTaken").into());
    ui.set_gen_sc_unavailable(t(lang, "settings.general.unavailable").into());
    let saved_sc = st.saved.get("shortcuts").and_then(Value::as_object);
    let draft_sc = st.draft.get("shortcuts").and_then(Value::as_object);
    let is_taken = |id: &str| {
        let sa = saved_sc.and_then(|m| m.get(id)).and_then(Value::as_str).unwrap_or("");
        let da = draft_sc.and_then(|m| m.get(id)).and_then(Value::as_str).unwrap_or(sa);
        !sa.is_empty()
            && sa == da
            && st.hotkeys_unavailable.iter().any(|u| u.eq_ignore_ascii_case(sa))
    };
    ui.set_pause_taken(is_taken("pause"));
    ui.set_settings_taken(is_taken("settings"));
    ui.set_toggle_taken(is_taken("toggleBar"));

    // Preview
    ui.set_ap_preview_lbl(t(lang, "settings.appearance.preview").into());
    ui.set_ap_preview_desc(t(lang, "settings.appearance.previewDesc").into());
    let tgt = config::get_s(&st.draft, "target", "en");
    ui.set_target_code(target_code(tgt).into());
    let (p1, p2, p3, p5, p6, p7, p8, p9) = match tgt {
        "ja" => ("時間", "出来事", "実践", "試し斬り", "私たち", "私", "こんにちは", "ありがとう"),
        "ko" => ("시간", "사건", "실천", "칼을 시험하다", "우리", "나", "안녕하세요", "감사합니다"),
        "fr" => ("temps", "événement", "pratique", "tester une épée", "nous", "je", "bonjour", "merci"),
        "de" => ("Zeit", "Ereignis", "Praxis", "Schwert testen", "wir", "ich", "hallo", "danke"),
        "es" => ("tiempo", "evento", "práctica", "probar espada", "nosotros", "yo", "hola", "gracias"),
        "ru" => ("время", "событие", "практика", "испытать меч", "мы", "я", "привет", "спасибо"),
        _ => ("time", "event", "practice", "test a sword", "we", "I", "hello", "thanks"),
    };
    ui.set_preview_tr_1(p1.into());
    ui.set_preview_tr_2(p2.into());
    ui.set_preview_tr_3(p3.into());
    ui.set_preview_tr_5(p5.into());
    ui.set_preview_tr_6(p6.into());
    ui.set_preview_tr_7(p7.into());
    ui.set_preview_tr_8(p8.into());
    ui.set_preview_tr_9(p9.into());

    // Translation
    ui.set_tr_service_title(t(lang, "settings.translation.service").into());
    ui.set_tr_service_desc(
        if lang == "zh-CN" {
            "DeepSeek、MiniMax、智谱 GLM、硅基流动、通义千问、Kimi、OpenRouter、OpenCode Go、Ollama 或任意兼容接口。"
        } else {
            "DeepSeek, MiniMax, GLM, SiliconFlow, Qwen, Kimi, OpenRouter, OpenCode Go, Ollama, or any compatible service."
        }
        .into(),
    );
    ui.set_tr_localonly_banner(t(lang, "bar.status.localOnlyLong").into());
    ui.set_tr_provider_lbl(t(lang, "settings.translation.provider").into());
    let prov_items: Vec<SharedString> = PROVIDERS
        .iter()
        .map(|&(id, lbl, _, _, _, _)| {
            let base = if id == "custom" {
                t(lang, "settings.translation.custom")
            } else {
                provider_display_name(id, lbl, zh)
            };
            SharedString::from(base)
        })
        .collect();
    let prov_hints: Vec<SharedString> = PROVIDERS
        .iter()
        .map(|&(id, _, _, _, _, _)| {
            if st.keys.get(id).and_then(Value::as_bool).unwrap_or(false) {
                SharedString::from(t(lang, "settings.translation.keySavedShort"))
            } else {
                SharedString::default()
            }
        })
        .collect();
    ui.set_provider_options(ModelRc::from(Rc::new(VecModel::from(prov_items))));
    ui.set_provider_hints(ModelRc::from(Rc::new(VecModel::from(prov_hints))));
    ui.set_tr_format_lbl(t(lang, "settings.translation.format").into());
    ui.set_tr_format_desc(t(lang, "settings.translation.formatDesc").into());
    ui.set_format_options(ModelRc::from(Rc::new(VecModel::from(vec![
        SharedString::from(t(lang, "settings.translation.formats.openai")),
        "Claude".into(),
        "Gemini".into(),
    ]))));
    ui.set_tr_endpoint_lbl(t(lang, "settings.translation.endpoint").into());
    ui.set_tr_auth_lbl(t(lang, "settings.translation.auth").into());
    let dpid = config::get_s(&st.draft, "provider", "openai");
    let dpreset = PROVIDERS.iter().find(|p| p.0 == dpid).copied().unwrap_or(PROVIDERS[0]);
    let allowed_auths = auth_options_for(dpid);
    let auth_items: Vec<SharedString> = allowed_auths
        .iter()
        .map(|a| SharedString::from(t(lang, auth_label_key(a))))
        .collect();
    ui.set_auth_options(ModelRc::from(Rc::new(VecModel::from(auth_items))));
    ui.set_show_auth_select(allowed_auths.len() > 1);
    let dauth = effective_auth(&st.draft, dpid);
    ui.set_current_auth(dauth.into());
    ui.set_show_auth_name(dauth == "header" || dauth == "query");
    ui.set_needs_key(dauth != "none");
    ui.set_tr_authname_lbl(
        t(
            lang,
            if dauth == "query" {
                "settings.translation.paramName"
            } else {
                "settings.translation.headerName"
            },
        )
        .into(),
    );
    ui.set_tr_key_lbl(
        t(
            lang,
            if dpreset.5 {
                "settings.translation.planKey"
            } else if dpid == "claude" && dauth == "bearer" {
                "settings.translation.authToken"
            } else {
                "settings.translation.apiKey"
            },
        )
        .into(),
    );
    let key_saved = st.keys.get(dpid).and_then(Value::as_bool).unwrap_or(false);
    ui.set_key_placeholder(if key_saved { "••••••••••••" } else { "" }.into());
    ui.set_tr_key_desc(
        t(
            lang,
            if key_saved && config::get_s(&st.draft, "apiKey", "").is_empty() {
                "settings.translation.keySaved"
            } else {
                "settings.translation.apiKeyDesc"
            },
        )
        .into(),
    );
    ui.set_tr_model_lbl(t(lang, "settings.translation.model").into());
    ui.set_model_placeholder(dpreset.4.into());
    ui.set_can_load_models(!st.standalone);
    ui.set_loading_models(st.loading_models);
    ui.set_tr_load_models_lbl(
        t(
            lang,
            if st.loading_models {
                "settings.translation.loadingModels"
            } else {
                "settings.translation.loadModels"
            },
        )
        .into(),
    );
    ui.set_tr_timeout_lbl(t(lang, "settings.translation.timeout").into());
    ui.set_tr_seconds_lbl(t(lang, "settings.translation.seconds").into());
    ui.set_tr_json_lbl(t(lang, "settings.translation.jsonMode").into());
    ui.set_tr_json_desc(t(lang, "settings.translation.jsonModeDesc").into());
    ui.set_testing(st.testing);
    ui.set_tr_test_lbl(
        t(
            lang,
            if st.testing {
                "settings.translation.testing"
            } else {
                "settings.translation.test"
            },
        )
        .into(),
    );
    ui.set_tr_localdict_lbl(t(lang, "settings.translation.localDict").into());
    ui.set_tr_localdict_desc(t(lang, "settings.translation.localDictDesc").into());

    // Appearance
    ui.set_ap_theme_lbl(t(lang, "settings.appearance.theme").into());
    ui.set_theme_options(ModelRc::from(Rc::new(VecModel::from(vec![
        SharedString::from(t(lang, "settings.appearance.themeSystem")),
        SharedString::from(t(lang, "settings.appearance.themeLight")),
        SharedString::from(t(lang, "settings.appearance.themeDark")),
    ]))));
    ui.set_ap_size_lbl(t(lang, "settings.appearance.textSize").into());
    ui.set_ap_density_lbl(t(lang, "settings.appearance.density").into());
    ui.set_ap_density_desc(t(lang, "settings.appearance.densityDesc").into());
    ui.set_density_options(ModelRc::from(Rc::new(VecModel::from(vec![
        SharedString::from(t(lang, "settings.appearance.dens.comfortable")),
        SharedString::from(t(lang, "settings.appearance.dens.compact")),
    ]))));
    ui.set_ap_opacity_lbl(t(lang, "settings.appearance.opacity").into());
    ui.set_ap_offset_lbl(t(lang, "settings.appearance.offset").into());
    ui.set_ap_offset_desc(t(lang, "settings.appearance.offsetDesc").into());
    ui.set_ap_clickable_lbl(t(lang, "settings.appearance.clickable").into());
    ui.set_ap_clickable_desc(t(lang, "settings.appearance.clickableDesc").into());
    ui.set_ap_lead_lbl(t(lang, "settings.appearance.lead").into());
    ui.set_ap_lead_desc(t(lang, "settings.appearance.leadDesc").into());
    ui.set_lead_options(ModelRc::from(Rc::new(VecModel::from(vec![
        SharedString::from(t(lang, "settings.appearance.leadMode.auto")),
        SharedString::from(t(lang, "settings.appearance.leadMode.request")),
        SharedString::from(t(lang, "settings.appearance.leadMode.off")),
    ]))));
    ui.set_ap_orig_lbl(t(lang, "settings.appearance.showOriginal").into());
    ui.set_ap_orig_desc(t(lang, "settings.appearance.showOriginalDesc").into());
    ui.set_orig_options(ModelRc::from(Rc::new(VecModel::from(vec![
        SharedString::from(t(lang, "settings.appearance.orig.hover")),
        SharedString::from(t(lang, "settings.appearance.orig.always")),
        SharedString::from(t(lang, "settings.appearance.orig.never")),
    ]))));

    // Privacy
    ui.set_pr_local_lbl(t(lang, "settings.privacy.localOnly").into());
    ui.set_pr_local_desc(t(lang, "settings.privacy.localOnlyDesc").into());
    ui.set_pr_deny_title(t(lang, "settings.privacy.denylist").into());
    ui.set_pr_deny_desc(t(lang, "settings.privacy.denylistDesc").into());
    ui.set_pr_add_lbl(t(lang, "settings.privacy.add").into());
    ui.set_pr_store_title(t(lang, "settings.privacy.storage").into());
    ui.set_pr_key_lbl(t(lang, "settings.privacy.storeKey").into());
    ui.set_pr_key_val(t(lang, "settings.privacy.storeKeyVal").into());
    ui.set_pr_cache_lbl(t(lang, "settings.privacy.cache").into());
    let cache_text = if st.cache_cleared {
        t(lang, "settings.privacy.cleared")
    } else if let Some(cnt) = st.cache_count {
        let sz = format_bytes(st.cache_bytes);
        t_vars(lang, "settings.privacy.cacheInfo", &[("count", &cnt.to_string()), ("size", &sz)])
    } else {
        "…".into()
    };
    ui.set_pr_cache_info(cache_text.into());
    ui.set_cache_can_clear(!st.cache_cleared && st.cache_count != Some(0));
    ui.set_pr_clear_lbl(t(lang, "settings.privacy.clear").into());
    ui.set_pr_logs_lbl(t(lang, "settings.privacy.logs").into());
    ui.set_pr_logs_desc(t(lang, "settings.privacy.logsDesc").into());
    ui.set_pr_open_logs_lbl(t(lang, "settings.privacy.openLogs").into());

    // About
    ui.set_ab_version(t_vars(lang, "settings.about.version", &[("v", &st.version)]).into());
    ui.set_ab_updates(t(lang, "settings.about.updates").into());
    ui.set_ab_report(t(lang, "settings.about.report").into());
    ui.set_ab_notices(t(lang, "settings.about.notices").into());
    ui.set_ab_dict_lbl(t(lang, "settings.about.dict").into());
    ui.set_ab_quit_lbl(t(lang, "settings.about.quit").into());
    ui.set_ab_quit_desc(t(lang, "settings.about.quitDesc").into());
}

fn load_draft_into_ui(ui: &SettingsApp, st: &mut AppState) {
    let d = &st.draft;
    ui.set_is_dark(match config::get_s(d, "theme", "system") {
        "dark" => true,
        "light" => false,
        _ => st.dark,
    });
    ui.set_paused(st.paused);
    ui.set_target_idx(idx_of(TARGETS, config::get_s(d, "target", "en")));
    ui.set_uilang_idx(idx_of(UI_LANGS, config::get_s(d, "uiLang", "system")));
    ui.set_count_idx((config::get_f(d, "count", 5.0).round() as i32 - 3).clamp(0, 6));
    ui.set_autostart(config::get_b(d, "autostart", true));
    let ime = config::get_s(d, "ime", "auto");
    ui.set_ime_wetype(ime == "auto" || ime == "wetype");
    ui.set_ime_mspy(ime == "auto" || ime == "mspinyin");

    let sc = d.get("shortcuts").and_then(Value::as_object);
    let sp = sc.and_then(|m| m.get("pause")).and_then(Value::as_str).unwrap_or("Ctrl+Alt+P");
    let ss = sc.and_then(|m| m.get("settings")).and_then(Value::as_str).unwrap_or("Ctrl+Alt+O");
    let stg = sc.and_then(|m| m.get("toggleBar")).and_then(Value::as_str).unwrap_or("Alt+0");
    let ssel = sc.and_then(|m| m.get("selectionTranslate")).and_then(Value::as_str).unwrap_or("Alt+Q");
    let sinp = sc.and_then(|m| m.get("inputTranslate")).and_then(Value::as_str).unwrap_or("Alt+W");
    let sor = sc.and_then(|m| m.get("ocrRecognize")).and_then(Value::as_str).unwrap_or("Alt+S");
    let sot = sc.and_then(|m| m.get("ocrTranslate")).and_then(Value::as_str).unwrap_or("Alt+D");
    let spv = sc.and_then(|m| m.get("panelPreview")).and_then(Value::as_str).unwrap_or("Alt+`");
    let spr = sc.and_then(|m| m.get("panelPrev")).and_then(Value::as_str).unwrap_or("Alt+Up");
    let spn = sc.and_then(|m| m.get("panelNext")).and_then(Value::as_str).unwrap_or("Alt+Down");
    let ssu = sc.and_then(|m| m.get("panelScrollUp")).and_then(Value::as_str).unwrap_or("Alt+PageUp");
    let ssd = sc.and_then(|m| m.get("panelScrollDown")).and_then(Value::as_str).unwrap_or("Alt+PageDown");
    ui.set_sc_pause(sp.into());
    ui.set_sc_pause_keys(key_model(sp));
    ui.set_sc_settings(ss.into());
    ui.set_sc_settings_keys(key_model(ss));
    ui.set_sc_toggle(stg.into());
    ui.set_sc_toggle_keys(key_model(stg));
    ui.set_sc_sel(ssel.into());
    ui.set_sc_sel_keys(key_model(ssel));
    ui.set_sc_inp(sinp.into());
    ui.set_sc_inp_keys(key_model(sinp));
    ui.set_sc_ocr_rec(sor.into());
    ui.set_sc_ocr_rec_keys(key_model(sor));
    ui.set_sc_ocr_tr(sot.into());
    ui.set_sc_ocr_tr_keys(key_model(sot));
    ui.set_sc_panel_preview(spv.into());
    ui.set_sc_panel_preview_keys(key_model(spv));
    ui.set_sc_panel_prev(spr.into());
    ui.set_sc_panel_prev_keys(key_model(spr));
    ui.set_sc_panel_next(spn.into());
    ui.set_sc_panel_next_keys(key_model(spn));
    ui.set_sc_panel_su(ssu.into());
    ui.set_sc_panel_su_keys(key_model(ssu));
    ui.set_sc_panel_sd(ssd.into());
    ui.set_sc_panel_sd_keys(key_model(ssd));
    ui.set_panel_insert_mod_idx(idx_of(INSERT_MODS, config::get_s(d, "panelInsertMod", "Alt")));
    ui.set_panel_copy_mod_idx(idx_of(COPY_MODS, config::get_s(d, "panelCopyMod", "Alt+Shift")));
    ui.set_popup_pinned(config::get_b(d, "popupPinned", true));

    ui.set_clipboard_monitor(config::get_b(d, "clipboardMonitor", false));
    ui.set_auto_copy_idx(idx_of(&["off", "source", "target", "both"], config::get_s(d, "autoCopy", "off")));
    ui.set_tray_click_idx(idx_of(
        &["settings", "inputTranslate", "ocrRecognize", "ocrTranslate", "vocab", "none"],
        config::get_s(d, "trayClickAction", "settings"),
    ));
    ui.set_google_mirror(config::get_s(d, "googleMirror", "https://translate.google.com").into());
    ui.set_ai_auto_translate(config::get_b(d, "aiAutoTranslate", false));
    ui.set_ocr_merge_lines(config::get_b(d, "ocrMergeLines", false));
    ui.set_selection_merge_lines(config::get_b(d, "selectionMergeLines", false));
    ui.set_ai_override_on(config::get_b(d, "aiOverrideEnabled", false));
    let ov = d.get("aiOverride").and_then(Value::as_object);
    ui.set_ai_ov_endpoint(ov.and_then(|m| m.get("endpoint")).and_then(Value::as_str).unwrap_or("").into());
    ui.set_ai_ov_model(ov.and_then(|m| m.get("model")).and_then(Value::as_str).unwrap_or("").into());
    ui.set_ai_ov_key(config::get_s(d, "aiOverrideKey", "").into());
    sync_popup_engines_model(ui, d);

    let pid = config::get_s(d, "provider", "openai");
    let pidx = PROVIDERS.iter().position(|p| p.0 == pid).unwrap_or(0);
    st.current_provider_idx = pidx;
    ui.set_provider_idx(pidx as i32);
    let (_, _, p_proto, p_ep, p_mod, _) = PROVIDERS[pidx];
    let scfg = d.get("services").and_then(|s| s.get(pid)).and_then(Value::as_object);
    let ep = scfg.and_then(|m| m.get("endpoint")).and_then(Value::as_str).unwrap_or(p_ep);
    let mdl = scfg.and_then(|m| m.get("model")).and_then(Value::as_str).unwrap_or(p_mod);
    ui.set_endpoint(ep.into());
    ui.set_model(mdl.into());
    ui.set_format_idx(idx_of(FORMATS, scfg.and_then(|m| m.get("protocol")).and_then(Value::as_str).unwrap_or(p_proto)));
    let allowed_auths = auth_options_for(pid);
    let cur_auth = effective_auth(d, pid);
    ui.set_auth_idx(idx_of(allowed_auths, cur_auth));
    ui.set_auth_name(scfg.and_then(|m| m.get("authName")).and_then(Value::as_str).unwrap_or("").into());
    if st.models_provider == pid && !st.models.is_empty() {
        let pick = st.models.iter().position(|m| m == mdl).map(|i| i as i32).unwrap_or(-1);
        ui.set_model_pick_idx(pick);
    } else {
        ui.set_model_pick_idx(-1);
    }
    ui.set_api_key(config::get_s(d, "apiKey", "").into());
    ui.set_timeout_text((config::get_f(d, "timeout", 8.0).round() as i32).to_string().into());
    ui.set_json_mode(config::get_b(d, "jsonMode", true));
    ui.set_local_dict(config::get_b(d, "localDict", true));

    ui.set_theme_idx(idx_of(THEMES, config::get_s(d, "theme", "system")));
    ui.set_text_size(config::get_f(d, "textSize", 13.0).round() as i32);
    ui.set_density_idx(idx_of(DENSITIES, config::get_s(d, "density", "comfortable")));
    ui.set_opacity_pct((config::get_f(d, "opacity", 1.0) * 100.0).round() as i32);
    let ox = config::get_f(d, "offsetX", 0.0).round() as i32;
    let oy = config::get_f(d, "offsetY", 4.0).round() as i32;
    ui.set_offset_x(ox);
    ui.set_offset_y(oy);
    ui.set_offset_x_text(ox.to_string().into());
    ui.set_offset_y_text(oy.to_string().into());
    ui.set_clickable(config::get_b(d, "clickable", false));
    ui.set_lead_idx(idx_of(LEADS, config::get_s(d, "leadMode", "auto")));
    ui.set_orig_idx(idx_of(ORIGS, config::get_s(d, "showOriginal", "always")));
    ui.set_local_only(config::get_b(d, "localOnly", false));

    let deny: Vec<DenyItem> = d
        .get("denylist")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| DenyItem { name: s.into() })
                .collect()
        })
        .unwrap_or_default();
    ui.set_denylist(ModelRc::from(Rc::new(VecModel::from(deny))));
    apply_labels(ui, st);
}

fn parse_clamped_i32(s: &str, min: i32, max: i32, fallback: i32) -> i32 {
    let cleaned: String = s.chars().filter(|c| c.is_ascii_digit() || *c == '-').collect();
    cleaned.parse::<i32>().map(|v| v.clamp(min, max)).unwrap_or(fallback)
}

fn pull_ui_into_draft(ui: &SettingsApp, st: &mut AppState) {
    let prev_pidx = st.current_provider_idx.min(PROVIDERS.len() - 1);
    let prev_pid = PROVIDERS[prev_pidx].0;
    let (_, _, p_proto, p_ep, p_mod, _) = PROVIDERS[prev_pidx];
    let prev_allowed_auths = auth_options_for(prev_pid);

    let d = &mut st.draft;
    d.insert("target".into(), json!(TARGETS[ui.get_target_idx().clamp(0, 6) as usize]));
    d.insert("uiLang".into(), json!(UI_LANGS[ui.get_uilang_idx().clamp(0, 4) as usize]));
    d.insert("count".into(), json!((ui.get_count_idx().clamp(0, 6) + 3)));
    d.insert("autostart".into(), json!(ui.get_autostart()));
    let ime = match (ui.get_ime_wetype(), ui.get_ime_mspy()) {
        (true, true) => "auto",
        (true, false) => "wetype",
        (false, true) => "mspinyin",
        _ => "auto",
    };
    d.insert("ime".into(), json!(ime));
    let mut sc = Map::new();
    sc.insert("pause".into(), json!(ui.get_sc_pause().trim()));
    sc.insert("settings".into(), json!(ui.get_sc_settings().trim()));
    sc.insert("toggleBar".into(), json!(ui.get_sc_toggle().trim()));
    sc.insert("selectionTranslate".into(), json!(ui.get_sc_sel().trim()));
    sc.insert("inputTranslate".into(), json!(ui.get_sc_inp().trim()));
    sc.insert("ocrRecognize".into(), json!(ui.get_sc_ocr_rec().trim()));
    sc.insert("ocrTranslate".into(), json!(ui.get_sc_ocr_tr().trim()));
    sc.insert("panelPreview".into(), json!(ui.get_sc_panel_preview().trim()));
    sc.insert("panelPrev".into(), json!(ui.get_sc_panel_prev().trim()));
    sc.insert("panelNext".into(), json!(ui.get_sc_panel_next().trim()));
    sc.insert("panelScrollUp".into(), json!(ui.get_sc_panel_su().trim()));
    sc.insert("panelScrollDown".into(), json!(ui.get_sc_panel_sd().trim()));
    d.insert("shortcuts".into(), Value::Object(sc));
    d.insert("panelInsertMod".into(), json!(INSERT_MODS[ui.get_panel_insert_mod_idx().clamp(0, 3) as usize]));
    d.insert("panelCopyMod".into(), json!(COPY_MODS[ui.get_panel_copy_mod_idx().clamp(0, 3) as usize]));
    d.insert("popupPinned".into(), json!(ui.get_popup_pinned()));
    d.insert("clipboardMonitor".into(), json!(ui.get_clipboard_monitor()));
    let acs = ["off", "source", "target", "both"];
    d.insert("autoCopy".into(), json!(acs[ui.get_auto_copy_idx().clamp(0, 3) as usize]));
    let tcs = ["settings", "inputTranslate", "ocrRecognize", "ocrTranslate", "vocab", "none"];
    d.insert("trayClickAction".into(), json!(tcs[ui.get_tray_click_idx().clamp(0, 5) as usize]));
    d.insert("googleMirror".into(), json!(ui.get_google_mirror().trim()));
    d.insert("aiAutoTranslate".into(), json!(ui.get_ai_auto_translate()));
    d.insert("ocrMergeLines".into(), json!(ui.get_ocr_merge_lines()));
    d.insert("selectionMergeLines".into(), json!(ui.get_selection_merge_lines()));
    let ov_on = ui.get_ai_override_on();
    d.insert("aiOverrideEnabled".into(), json!(ov_on));
    let ov_ep = ui.get_ai_ov_endpoint().trim().to_string();
    let ov_model = ui.get_ai_ov_model().trim().to_string();
    let ov_key = ui.get_ai_ov_key().to_string();
    if ov_on || !ov_ep.is_empty() || !ov_model.is_empty() || d.get("aiOverride").and_then(Value::as_object).map(|m| !m.is_empty()).unwrap_or(false) {
        let mut ov = Map::new();
        ov.insert("provider".into(), json!("custom"));
        ov.insert("protocol".into(), json!("openai"));
        ov.insert("auth".into(), json!("bearer"));
        ov.insert("endpoint".into(), json!(ov_ep));
        ov.insert("model".into(), json!(ov_model));
        d.insert("aiOverride".into(), Value::Object(ov));
    }
    if !ov_key.is_empty() || d.contains_key("aiOverrideKey") {
        d.insert("aiOverrideKey".into(), json!(ov_key));
    }

    let ep_val = ui.get_endpoint().trim().to_string();
    let model_val = ui.get_model().trim().to_string();
    let proto_val = FORMATS[ui.get_format_idx().clamp(0, 2) as usize];
    let auth_idx = (ui.get_auth_idx().max(0) as usize).min(prev_allowed_auths.len() - 1);
    let auth_val = prev_allowed_auths[auth_idx];
    let auth_name_val = ui.get_auth_name().trim().to_string();

    let mut services = d
        .get("services")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut entry = services
        .get(prev_pid)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let ep_changed = entry.contains_key("endpoint") || ep_val != p_ep;
    let model_changed = entry.contains_key("model") || model_val != p_mod;
    let proto_changed = prev_pid == "custom" && (entry.contains_key("protocol") || proto_val != p_proto);
    let auth_changed = entry.contains_key("auth") || auth_val != prev_allowed_auths[0];
    let aname_changed = entry.contains_key("authName") || !auth_name_val.is_empty();
    if ep_changed {
        entry.insert("endpoint".into(), json!(ep_val));
    }
    if model_changed {
        entry.insert("model".into(), json!(model_val));
    }
    if proto_changed {
        entry.insert("protocol".into(), json!(proto_val));
    }
    if auth_changed {
        entry.insert("auth".into(), json!(auth_val));
    }
    if aname_changed {
        entry.insert("authName".into(), json!(auth_name_val));
    }
    if !entry.is_empty() {
        services.insert(prev_pid.into(), Value::Object(entry));
    }
    d.insert("services".into(), Value::Object(services));

    d.insert("apiKey".into(), json!(ui.get_api_key().as_str()));
    let digits: String = ui.get_timeout_text().chars().filter(|c| c.is_ascii_digit()).collect();
    let t_sec = digits.parse::<i32>().unwrap_or(0).clamp(0, 120);
    d.insert("timeout".into(), json!(if t_sec > 0 { t_sec } else { 8 }));
    d.insert("jsonMode".into(), json!(ui.get_json_mode()));
    d.insert("localDict".into(), json!(ui.get_local_dict()));
    d.insert("theme".into(), json!(THEMES[ui.get_theme_idx().clamp(0, 2) as usize]));
    d.insert("textSize".into(), json!(ui.get_text_size()));
    d.insert("density".into(), json!(DENSITIES[ui.get_density_idx().clamp(0, 1) as usize]));
    d.insert("opacity".into(), json!(ui.get_opacity_pct() as f64 / 100.0));
    let ox = parse_clamped_i32(ui.get_offset_x_text().as_str(), -40, 40, 0);
    let oy = parse_clamped_i32(ui.get_offset_y_text().as_str(), -40, 40, 4);
    ui.set_offset_x(ox);
    ui.set_offset_y(oy);
    d.insert("offsetX".into(), json!(ox));
    d.insert("offsetY".into(), json!(oy));
    d.insert("clickable".into(), json!(ui.get_clickable()));
    d.insert("leadMode".into(), json!(LEADS[ui.get_lead_idx().clamp(0, 2) as usize]));
    d.insert("showOriginal".into(), json!(ORIGS[ui.get_orig_idx().clamp(0, 2) as usize]));
    d.insert("localOnly".into(), json!(ui.get_local_only()));

    ui.set_is_dark(match config::get_s(d, "theme", "system") {
        "dark" => true,
        "light" => false,
        _ => st.dark,
    });
}

fn current_service_payload(st: &AppState) -> (Value, String) {
    let pid = config::get_s(&st.draft, "provider", "openai");
    let mut svc = effective_service_obj(&st.draft, pid);
    svc.insert("provider".into(), json!(pid));
    svc.insert("jsonMode".into(), json!(config::get_b(&st.draft, "jsonMode", true)));
    let key = config::get_s(&st.draft, "apiKey", "").trim().to_string();
    (Value::Object(svc), key)
}

enum KeyCaptureResult {
    Pending,
    Cancel,
    Clear,
    Invalid,
    Accel(String),
}

fn slint_key_to_accel(raw: &str, ctrl: bool, alt: bool, shift: bool) -> KeyCaptureResult {
    use slint::platform::Key;
    if raw.is_empty() {
        return KeyCaptureResult::Pending;
    }
    let ch = raw.chars().next().unwrap();
    let is_mod = [
        Key::Shift,
        Key::Control,
        Key::Alt,
        Key::AltGr,
        Key::Meta,
        Key::ShiftR,
        Key::ControlR,
        Key::MetaR,
    ]
    .iter()
    .any(|k| char::from(*k) == ch);
    if is_mod {
        return KeyCaptureResult::Pending;
    }
    let plain = !ctrl && !alt && !shift;
    if ch == char::from(Key::Escape) && plain {
        return KeyCaptureResult::Cancel;
    }
    if (ch == char::from(Key::Backspace) || ch == char::from(Key::Delete)) && plain {
        return KeyCaptureResult::Clear;
    }
    let key_name: String = if ch == char::from(Key::UpArrow) {
        "Up".into()
    } else if ch == char::from(Key::DownArrow) {
        "Down".into()
    } else if ch == char::from(Key::LeftArrow) {
        "Left".into()
    } else if ch == char::from(Key::RightArrow) {
        "Right".into()
    } else if ch == char::from(Key::PageUp) {
        "PageUp".into()
    } else if ch == char::from(Key::PageDown) {
        "PageDown".into()
    } else if ch == char::from(Key::Space) {
        "Space".into()
    } else if let Some(fn_idx) = [
        Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6,
        Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
        Key::F13, Key::F14, Key::F15, Key::F16, Key::F17, Key::F18,
        Key::F19, Key::F20, Key::F21, Key::F22, Key::F23, Key::F24,
    ]
    .iter()
    .position(|k| char::from(*k) == ch)
    {
        format!("F{}", fn_idx + 1)
    } else if ch == '`' || ch == '~' {
        "`".into()
    } else if ('\x01'..='\x1a').contains(&ch) {
        ((ch as u8 - 1 + b'A') as char).to_string()
    } else if let Some(d) = match ch {
        '!' => Some('1'),
        '@' => Some('2'),
        '#' => Some('3'),
        '$' => Some('4'),
        '%' => Some('5'),
        '^' => Some('6'),
        '&' => Some('7'),
        '*' => Some('8'),
        '(' => Some('9'),
        ')' => Some('0'),
        _ => None,
    } {
        d.to_string()
    } else if ch.is_ascii_alphanumeric() {
        ch.to_ascii_uppercase().to_string()
    } else {
        return KeyCaptureResult::Invalid;
    };
    let mut parts = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    parts.push(&key_name);
    KeyCaptureResult::Accel(parts.join("+"))
}

fn commit_shortcut(ui: &SettingsApp, st: &mut AppState, id: &str, accel: &str) {
    let mut sc = st
        .draft
        .get("shortcuts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    sc.insert(id.into(), json!(accel));
    st.draft.insert("shortcuts".into(), Value::Object(sc));
    stop_recording(ui, st);
    ui.set_sc_err("".into());
    ui.set_sc_err_id("".into());
    ui.set_just_saved(false);
    if !st.standalone {
        send_host(json!({"type": "draftSettings", "draft": st.draft}));
    }
    load_draft_into_ui(ui, st);
}

fn schedule_clear_just_saved(ui: &SettingsApp, st: Arc<Mutex<AppState>>) {
    let seq = {
        let mut g = st.lock();
        g.save_toast_seq += 1;
        g.save_toast_seq
    };
    let w = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(1600), move || {
        let Some(ui) = w.upgrade() else { return };
        let g = st.lock();
        if g.save_toast_seq == seq && ui.get_just_saved() {
            ui.set_just_saved(false);
            apply_labels(&ui, &g);
        }
    });
}

pub fn run() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().collect();
    let standalone = args.iter().any(|a| a == "--standalone");
    let start_page = args
        .iter()
        .find_map(|a| a.strip_prefix("--page="))
        .map(|p| match p {
            "general" => 1,
            "shortcuts" => 2,
            "popup" => 3,
            "appearance" => 4,
            "ai" | "translation" => 5,
            "engines" => 6,
            "privacy" => 7,
            "about" => 8,
            _ => 0,
        })
        .unwrap_or(0);

    let ui = SettingsApp::new()?;
    ui.set_active_page(start_page);

    let mut initial_saved = if standalone {
        let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
        config::load(&std::path::PathBuf::from(appdata).join("Translate")).settings
    } else {
        config::defaults()
    };
    if standalone {
        if let Some(l) = args.iter().find_map(|a| a.strip_prefix("--lang=")) {
            initial_saved.insert("uiLang".into(), json!(l));
        }
    }

    let initial_provider = config::get_s(&initial_saved, "provider", "openai");
    let initial_pidx = PROVIDERS.iter().position(|p| p.0 == initial_provider).unwrap_or(0);

    let state = Arc::new(Mutex::new(AppState {
        saved: initial_saved.clone(),
        draft: initial_saved,
        version: env!("CARGO_PKG_VERSION").into(),
        paused: false,
        dark: false,
        keys: Map::new(),
        ime_states: Map::new(),
        hotkeys_unavailable: vec![],
        models: vec![],
        models_provider: String::new(),
        loading_models: false,
        testing: false,
        test_req_id: 0,
        models_req_id: 0,
        save_toast_seq: 0,
        cache_count: None,
        cache_bytes: 0,
        cache_cleared: false,
        standalone,
        next_id: 1,
        recording_id: None,
        pending_shortcut: None,
        current_provider_idx: initial_pidx,
    }));

    load_draft_into_ui(&ui, &mut state.lock());

    // Apply Windows 11 rounded corners, native 8-direction resize, maximize/restore, and saved size
    {
        let w = ui.as_weak();
        let ud = win_chrome::parse_user_data_arg();
        slint::Timer::single_shot(std::time::Duration::from_millis(20), move || {
            win_chrome::install_chrome_ex(win_chrome::ChromeOpts {
                key: "settings",
                btn_w_dp: 132.0,
                min_w_dp: 680,
                min_h_dp: 460,
                user_data: ud,
                on_max_changed: Some(Box::new(move |zoomed| {
                    let w2 = w.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = w2.upgrade() {
                            ui.set_is_maximized(zoomed);
                        }
                    });
                })),
            });
        });
    }

    // Frameless window controls
    ui.on_minimize_window(|| {
        win_chrome::minimize();
    });
    ui.on_toggle_maximize(|| {
        win_chrome::toggle_maximize();
    });
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_close_window(move || {
            if let Some(ui) = w.upgrade() {
                stop_recording(&ui, &mut st.lock());
                let _ = ui.hide();
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_page_changed(move |_page| {
            if let Some(ui) = w.upgrade() {
                let mut g = st.lock();
                stop_recording(&ui, &mut g);
                ui.set_sc_err("".into());
                ui.set_sc_err_id("".into());
            }
        });
    }

    // Wire popup engine toggle/reorder & open vocab
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_toggle_popup_engine(move |idx| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            let ordered = popup_engines_ordered(&g.draft);
            if let Some((id, enabled)) = ordered.get(idx as usize).cloned() {
                let mut active: Vec<String> = ordered
                    .iter()
                    .filter(|(_, on)| *on)
                    .map(|(k, _)| k.clone())
                    .collect();
                if enabled {
                    if active.len() > 1 {
                        active.retain(|x| x != &id);
                    }
                } else if !active.iter().any(|x| x == &id) {
                    active.push(id);
                }
                g.draft.insert("popupEngines".into(), json!(active));
                ui.set_just_saved(false);
                sync_popup_engines_model(&ui, &g.draft);
                apply_labels(&ui, &g);
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_move_popup_engine(move |idx, delta| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            let ordered = popup_engines_ordered(&g.draft);
            let mut active: Vec<String> = ordered
                .iter()
                .filter(|(_, on)| *on)
                .map(|(k, _)| k.clone())
                .collect();
            let i = idx as usize;
            let ni = idx + delta;
            if i < active.len() && ni >= 0 && (ni as usize) < active.len() {
                active.swap(i, ni as usize);
                g.draft.insert("popupEngines".into(), json!(active));
                ui.set_just_saved(false);
                sync_popup_engines_model(&ui, &g.draft);
                apply_labels(&ui, &g);
            }
        });
    }
    ui.on_open_vocab(|| {
        win_chrome::allow_any_foreground();
        send_host(json!({"type": "openVocab"}));
    });
    ui.on_open_popup(|| {
        win_chrome::allow_any_foreground();
        send_host(json!({"type": "openPopup"}));
    });
    ui.on_trigger_ocr(|| {
        win_chrome::allow_any_foreground();
        send_host(json!({"type": "triggerOcr", "translate": false}));
    });
    ui.on_trigger_ocr_translate(|| {
        win_chrome::allow_any_foreground();
        send_host(json!({"type": "triggerOcr", "translate": true}));
    });

    // Wire form callbacks
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_changed(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            pull_ui_into_draft(&ui, &mut g);
            ui.set_just_saved(false);
            apply_labels(&ui, &g);
            if !g.standalone {
                send_host(json!({"type": "draftSettings", "draft": g.draft}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_timeout_edited(move |raw| {
            let Some(ui) = w.upgrade() else { return };
            let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
            if digits.as_str() != raw.as_str() {
                ui.set_timeout_text(digits.clone().into());
            }
            let mut g = st.lock();
            pull_ui_into_draft(&ui, &mut g);
            ui.set_just_saved(false);
            apply_labels(&ui, &g);
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_offset_edited(move |axis, raw| {
            let Some(ui) = w.upgrade() else { return };
            let cleaned: String = raw
                .chars()
                .enumerate()
                .filter(|&(i, c)| c.is_ascii_digit() || (i == 0 && c == '-'))
                .map(|(_, c)| c)
                .collect();
            if cleaned.as_str() != raw.as_str() {
                if axis == "x" {
                    ui.set_offset_x_text(cleaned.into());
                } else {
                    ui.set_offset_y_text(cleaned.into());
                }
            }
            let mut g = st.lock();
            pull_ui_into_draft(&ui, &mut g);
            ui.set_just_saved(false);
            apply_labels(&ui, &g);
            if !g.standalone {
                send_host(json!({"type": "draftSettings", "draft": g.draft}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_offset_step(move |axis, delta| {
            let Some(ui) = w.upgrade() else { return };
            let next = if axis == "x" {
                let v = (parse_clamped_i32(ui.get_offset_x_text().as_str(), -40, 40, 0) + delta).clamp(-40, 40);
                ui.set_offset_x_text(v.to_string().into());
                v
            } else {
                let v = (parse_clamped_i32(ui.get_offset_y_text().as_str(), -40, 40, 4) + delta).clamp(-40, 40);
                ui.set_offset_y_text(v.to_string().into());
                v
            };
            let _ = next;
            let mut g = st.lock();
            pull_ui_into_draft(&ui, &mut g);
            ui.set_just_saved(false);
            apply_labels(&ui, &g);
            if !g.standalone {
                send_host(json!({"type": "draftSettings", "draft": g.draft}));
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_deny_text_edited(move |raw| {
            if let Some(ui) = w.upgrade() {
                ui.set_new_deny_can_add(!raw.trim().is_empty());
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_provider_changed(move |idx| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            pull_ui_into_draft(&ui, &mut g);
            let idx = idx.clamp(0, (PROVIDERS.len() - 1) as i32) as usize;
            let pid = PROVIDERS[idx].0;
            g.current_provider_idx = idx;
            g.draft.insert("provider".into(), json!(pid));
            g.draft.insert("apiKey".into(), json!(""));
            g.models.clear();
            g.models_provider.clear();
            g.loading_models = false;
            g.testing = false;
            g.test_req_id = 0;
            g.models_req_id = 0;
            ui.set_model_list(ModelRc::from(Rc::new(VecModel::from(Vec::<SharedString>::new()))));
            ui.set_model_pick_idx(-1);
            ui.set_tr_test_msg("".into());
            ui.set_tr_test_detail("".into());
            ui.set_tr_test_ok(false);
            ui.set_tr_test_err(false);
            ui.set_endpoint_invalid(false);
            ui.set_key_invalid(false);
            ui.set_just_saved(false);
            load_draft_into_ui(&ui, &mut g);
            if !g.standalone {
                send_host(json!({"type": "draftSettings", "draft": g.draft}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_model_picked(move |idx| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            if idx >= 0 && (idx as usize) < g.models.len() {
                let m = g.models[idx as usize].clone();
                ui.set_model(m.into());
                pull_ui_into_draft(&ui, &mut g);
                ui.set_just_saved(false);
                apply_labels(&ui, &g);
                if !g.standalone {
                    send_host(json!({"type": "draftSettings", "draft": g.draft}));
                }
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_save_clicked(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            stop_recording(&ui, &mut g);
            pull_ui_into_draft(&ui, &mut g);
            let sc = g.draft.get("shortcuts").and_then(Value::as_object).cloned().unwrap_or_default();
            let lang = resolve_lang(config::get_s(&g.draft, "uiLang", "system"));
            for id in [
                "pause",
                "settings",
                "toggleBar",
                "selectionTranslate",
                "inputTranslate",
                "ocrRecognize",
                "ocrTranslate",
                "panelPreview",
                "panelPrev",
                "panelNext",
                "panelScrollUp",
                "panelScrollDown",
            ] {
                let val = sc.get(id).and_then(Value::as_str).unwrap_or("");
                if let Some((kind, other)) = validate_shortcut(val, id, &sc) {
                    ui.set_sc_err_id(id.into());
                    ui.set_sc_err(format_shortcut_err(lang, kind, val, other).into());
                    ui.set_active_page(2);
                    return;
                }
            }
            ui.set_sc_err("".into());
            ui.set_sc_err_id("".into());
            let to_save = g.draft.clone();
            g.saved = to_save.clone();
            g.saved.insert("apiKey".into(), json!(""));
            g.saved.insert("aiOverrideKey".into(), json!(""));
            g.draft.insert("apiKey".into(), json!(""));
            g.draft.insert("aiOverrideKey".into(), json!(""));
            if g.standalone {
                let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
                config::save(&std::path::PathBuf::from(appdata).join("Translate"), &g.saved);
                ui.set_api_key("".into());
                ui.set_just_saved(true);
                apply_labels(&ui, &g);
                drop(g);
                schedule_clear_just_saved(&ui, st.clone());
            } else {
                let id = g.next_id;
                g.next_id += 1;
                send_host(json!({"type": "saveSettings", "id": id, "saved": to_save}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_cancel_clicked(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            stop_recording(&ui, &mut g);
            ui.set_sc_err("".into());
            ui.set_sc_err_id("".into());
            ui.set_endpoint_invalid(false);
            ui.set_key_invalid(false);
            ui.set_just_saved(false);
            g.draft = g.saved.clone();
            load_draft_into_ui(&ui, &mut g);
            if !g.standalone {
                send_host(json!({"type": "draftSettings", "draft": g.draft}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_reset_shortcut(move |id| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            if g.recording_id.as_deref() == Some(id.as_str()) {
                stop_recording(&ui, &mut g);
            }
            let def = match id.as_str() {
                "pause" => "Ctrl+Alt+P",
                "settings" => "Ctrl+Alt+O",
                "selectionTranslate" => "Alt+Q",
                "inputTranslate" => "Alt+W",
                "ocrRecognize" => "Alt+S",
                "ocrTranslate" => "Alt+D",
                "panelPreview" => "Alt+`",
                "panelPrev" => "Alt+Up",
                "panelNext" => "Alt+Down",
                "panelScrollUp" => "Alt+PageUp",
                "panelScrollDown" => "Alt+PageDown",
                _ => "Alt+0",
            };
            let mut sc = g.draft.get("shortcuts").and_then(Value::as_object).cloned().unwrap_or_default();
            sc.insert(id.to_string(), json!(def));
            g.draft.insert("shortcuts".into(), Value::Object(sc));
            if ui.get_sc_err_id() == id {
                ui.set_sc_err("".into());
                ui.set_sc_err_id("".into());
            }
            ui.set_just_saved(false);
            load_draft_into_ui(&ui, &mut g);
            if !g.standalone {
                send_host(json!({"type": "draftSettings", "draft": g.draft}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_shortcut_toggle_record(move |id| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            let id_s = id.to_string();
            let was_same = g.recording_id.as_deref() == Some(id_s.as_str());
            if was_same {
                stop_recording(&ui, &mut g);
                ui.set_sc_err("".into());
                ui.set_sc_err_id("".into());
            } else {
                let had_rec = g.recording_id.is_some();
                g.recording_id = Some(id_s.clone());
                g.pending_shortcut = None;
                ui.set_sc_recording_id(id_s.into());
                ui.set_sc_err("".into());
                ui.set_sc_err_id("".into());
                if !had_rec && !g.standalone {
                    send_host(json!({"type": "recordShortcut", "on": true}));
                }
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_shortcut_blur(move |id| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            if g.recording_id.as_deref() == Some(id.as_str()) && g.pending_shortcut.is_none() {
                stop_recording(&ui, &mut g);
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_shortcut_key(move |id, raw, ctrl, alt, shift, _meta| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            let id_s = id.to_string();
            if g.recording_id.as_deref() != Some(id_s.as_str()) {
                return;
            }
            let lang = resolve_lang(config::get_s(&g.draft, "uiLang", "system"));
            match slint_key_to_accel(&raw, ctrl, alt, shift) {
                KeyCaptureResult::Pending => {}
                KeyCaptureResult::Cancel => {
                    stop_recording(&ui, &mut g);
                    ui.set_sc_err("".into());
                    ui.set_sc_err_id("".into());
                }
                KeyCaptureResult::Clear => {
                    commit_shortcut(&ui, &mut g, &id_s, "");
                }
                KeyCaptureResult::Invalid => {
                    ui.set_sc_err_id(id_s.into());
                    ui.set_sc_err(t(lang, "settings.general.err.key").into());
                }
                KeyCaptureResult::Accel(accel) => {
                    let sc = g.draft.get("shortcuts").and_then(Value::as_object).cloned().unwrap_or_default();
                    if let Some((kind, other)) = validate_shortcut(&accel, &id_s, &sc) {
                        ui.set_sc_err_id(id_s.into());
                        ui.set_sc_err(format_shortcut_err(lang, kind, &accel, other).into());
                        return;
                    }
                    if g.standalone {
                        commit_shortcut(&ui, &mut g, &id_s, &accel);
                    } else {
                        g.pending_shortcut = Some((id_s.clone(), accel.clone()));
                        let req_id = g.next_id;
                        g.next_id += 1;
                        send_host(json!({"type": "shortcutAvailable", "id": req_id, "forId": id_s, "accel": accel}));
                    }
                }
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_toggle_paused(move |p| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            g.paused = p;
            apply_labels(&ui, &g);
            if !g.standalone {
                send_host(json!({"type": "setPaused", "paused": p}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_test_connection(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            if g.testing {
                return;
            }
            pull_ui_into_draft(&ui, &mut g);
            let lang = resolve_lang(config::get_s(&g.draft, "uiLang", "system"));
            let (svc, key) = current_service_payload(&g);
            let pid = config::get_s(&g.draft, "provider", "openai");
            let auth = effective_auth(&g.draft, pid);
            let stored = g.keys.get(pid).and_then(Value::as_bool).unwrap_or(false);
            let ep = svc.get("endpoint").and_then(Value::as_str).unwrap_or("");
            ui.set_endpoint_invalid(false);
            ui.set_key_invalid(false);
            ui.set_tr_test_detail("".into());
            if auth != "none" && key.is_empty() && !stored {
                ui.set_tr_test_ok(false);
                ui.set_tr_test_err(true);
                ui.set_key_invalid(true);
                ui.set_tr_test_msg(t(lang, "settings.translation.err.noKey").into());
                return;
            }
            if !(ep.starts_with("http://") || ep.starts_with("https://")) {
                ui.set_tr_test_ok(false);
                ui.set_tr_test_err(true);
                ui.set_endpoint_invalid(true);
                ui.set_tr_test_msg(t(lang, "settings.translation.err.badUrl").into());
                return;
            }
            ui.set_tr_test_ok(false);
            ui.set_tr_test_err(false);
            ui.set_tr_test_msg("".into());
            if !g.standalone {
                let id = g.next_id;
                g.next_id += 1;
                g.testing = true;
                g.test_req_id = id;
                apply_labels(&ui, &g);
                send_host(json!({"type": "svcTest", "id": id, "service": svc, "key": key}));
            } else {
                ui.set_tr_test_ok(true);
                let m = ui.get_model().to_string();
                ui.set_tr_test_msg(t_vars(lang, "settings.translation.ok", &[("model", &m), ("ms", "0")]).into());
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_load_models(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            if g.standalone || g.loading_models {
                return;
            }
            pull_ui_into_draft(&ui, &mut g);
            let id = g.next_id;
            g.next_id += 1;
            g.loading_models = true;
            g.models_req_id = id;
            g.models_provider = config::get_s(&g.draft, "provider", "openai").to_string();
            apply_labels(&ui, &g);
            let (svc, key) = current_service_payload(&g);
            send_host(json!({"type": "svcModels", "id": id, "service": svc, "key": key}));
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_add_deny(move |raw| {
            let name = raw.trim().to_string();
            if name.is_empty() {
                return;
            }
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            let mut list = g.draft.get("denylist").and_then(Value::as_array).cloned().unwrap_or_default();
            if !list.iter().any(|v| v.as_str() == Some(&name)) {
                list.push(json!(name));
            }
            g.draft.insert("denylist".into(), Value::Array(list));
            ui.set_just_saved(false);
            load_draft_into_ui(&ui, &mut g);
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_remove_deny(move |idx| {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            let mut list = g.draft.get("denylist").and_then(Value::as_array).cloned().unwrap_or_default();
            if idx >= 0 && (idx as usize) < list.len() {
                list.remove(idx as usize);
            }
            g.draft.insert("denylist".into(), Value::Array(list));
            ui.set_just_saved(false);
            load_draft_into_ui(&ui, &mut g);
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_clear_cache(move || {
            let Some(ui) = w.upgrade() else { return };
            let mut g = st.lock();
            if g.cache_cleared || g.cache_count == Some(0) {
                return;
            }
            g.cache_cleared = true;
            g.cache_count = Some(0);
            g.cache_bytes = 0;
            apply_labels(&ui, &g);
            if !g.standalone {
                let id = g.next_id;
                g.next_id += 1;
                send_host(json!({"type": "cacheClear", "id": id}));
            }
        });
    }
    {
        let st = state.clone();
        ui.on_open_logs(move || {
            if !st.lock().standalone {
                send_host(json!({"type": "openLogs"}));
            }
        });
    }
    {
        let st = state.clone();
        ui.on_open_link(move |id| {
            if !st.lock().standalone {
                send_host(json!({"type": "openLink", "id": id.as_str()}));
            }
        });
    }
    {
        let st = state.clone();
        let w = ui.as_weak();
        ui.on_quit_app(move || {
            if !st.lock().standalone {
                send_host(json!({"type": "quit"}));
            }
            if let Some(ui) = w.upgrade() {
                let _ = ui.hide();
            }
        });
    }

    // IPC reader thread (when launched by Translate.exe)
    if !standalone {
        send_host(json!({"type": "getSettings", "id": 0}));
        send_host(json!({"type": "svcKeys", "id": 0}));
        send_host(json!({"type": "cacheStats", "id": 0}));
        let st = state.clone();
        let w = ui.as_weak();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in BufReader::new(stdin.lock()).lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let st2 = st.clone();
                let w2 = w.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w2.upgrade() else { return };
                    let mut g = st2.lock();
                    match v.get("type").and_then(Value::as_str).unwrap_or("") {
                        "settings" => {
                            if let Some(s) = v.get("saved").and_then(Value::as_object) {
                                g.saved = s.clone();
                                g.draft = s.clone();
                            }
                            g.dark = v.get("dark").and_then(Value::as_bool).unwrap_or(false);
                            g.paused = v.get("paused").and_then(Value::as_bool).unwrap_or(false);
                            g.version = v.get("version").and_then(Value::as_str).unwrap_or("0.3.0").into();
                            if let Some(im) = v.get("imeStates").and_then(Value::as_object) {
                                g.ime_states = im.clone();
                            }
                            if let Some(hu) = v.get("hotkeysUnavailable").and_then(Value::as_array) {
                                g.hotkeys_unavailable = hu.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                            }
                            load_draft_into_ui(&ui, &mut g);
                        }
                        "saved" => {
                            ui.set_api_key("".into());
                            ui.set_ai_ov_key("".into());
                            ui.set_just_saved(true);
                            apply_labels(&ui, &g);
                            send_host(json!({"type": "svcKeys", "id": 0}));
                            drop(g);
                            schedule_clear_just_saved(&ui, st2.clone());
                        }
                        "status" => {
                            g.paused = v.get("paused").and_then(Value::as_bool).unwrap_or(g.paused);
                            g.dark = v.get("dark").and_then(Value::as_bool).unwrap_or(g.dark);
                            if let Some(im) = v.get("imeStates").and_then(Value::as_object) {
                                g.ime_states = im.clone();
                            }
                            if let Some(hu) = v.get("hotkeysUnavailable").and_then(Value::as_array) {
                                g.hotkeys_unavailable = hu.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                            }
                            ui.set_paused(g.paused);
                            ui.set_is_dark(match config::get_s(&g.draft, "theme", "system") {
                                "dark" => true,
                                "light" => false,
                                _ => g.dark,
                            });
                            apply_labels(&ui, &g);
                        }
                        "svcKeys" => {
                            if let Some(k) = v.get("keys").and_then(Value::as_object) {
                                g.keys = k.clone();
                            }
                            apply_labels(&ui, &g);
                        }
                        "svcTest" => {
                            let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
                            if g.test_req_id != 0 && id != g.test_req_id {
                                return;
                            }
                            g.testing = false;
                            let lang = resolve_lang(config::get_s(&g.draft, "uiLang", "system"));
                            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            ui.set_tr_test_ok(ok);
                            ui.set_tr_test_err(!ok);
                            ui.set_endpoint_invalid(false);
                            ui.set_key_invalid(false);
                            if ok {
                                let ms = v.get("ms").and_then(Value::as_u64).unwrap_or(0).to_string();
                                let m = ui.get_model().to_string();
                                ui.set_tr_test_msg(t_vars(lang, "settings.translation.ok", &[("model", &m), ("ms", &ms)]).into());
                                ui.set_tr_test_detail("".into());
                            } else {
                                let err = v.get("error").and_then(Value::as_str).unwrap_or("http");
                                let status = v.get("status").and_then(Value::as_u64);
                                let detail = v.get("detail").and_then(Value::as_str).unwrap_or("");
                                if err == "badUrl" {
                                    ui.set_endpoint_invalid(true);
                                } else if err == "auth" || err == "noKey" {
                                    ui.set_key_invalid(true);
                                }
                                let (msg, detail_line) = format_test_error(lang, err, status, detail);
                                ui.set_tr_test_msg(msg.into());
                                ui.set_tr_test_detail(detail_line.into());
                            }
                            apply_labels(&ui, &g);
                        }
                        "svcModels" => {
                            let id = v.get("id").and_then(Value::as_u64).unwrap_or(0);
                            if g.models_req_id != 0 && id != g.models_req_id {
                                return;
                            }
                            g.loading_models = false;
                            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            let arr = v.get("models").and_then(Value::as_array);
                            if ok && arr.map(|a| !a.is_empty()).unwrap_or(false) {
                                let cur_model = ui.get_model().to_string();
                                g.models = arr.unwrap().iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
                                let pick = g.models.iter().position(|m| m == &cur_model).map(|i| i as i32).unwrap_or(-1);
                                let items: Vec<SharedString> = g.models.iter().map(|s| SharedString::from(s.as_str())).collect();
                                ui.set_model_list(ModelRc::from(Rc::new(VecModel::from(items))));
                                ui.set_model_pick_idx(pick);
                            } else {
                                let lang = resolve_lang(config::get_s(&g.draft, "uiLang", "system"));
                                let err = v.get("error").and_then(Value::as_str).unwrap_or("http");
                                let status = v.get("status").and_then(Value::as_u64);
                                let detail = v.get("detail").and_then(Value::as_str).unwrap_or("");
                                let (msg, detail_line) = format_test_error(lang, err, status, detail);
                                ui.set_tr_test_ok(false);
                                ui.set_tr_test_err(true);
                                ui.set_tr_test_msg(msg.into());
                                ui.set_tr_test_detail(detail_line.into());
                            }
                            apply_labels(&ui, &g);
                        }
                        "cacheStats" => {
                            let count = v.get("count").and_then(Value::as_u64).unwrap_or(0);
                            let bytes = v.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                            g.cache_count = Some(count);
                            g.cache_bytes = bytes;
                            if count > 0 {
                                g.cache_cleared = false;
                            }
                            apply_labels(&ui, &g);
                        }
                        "shortcutAvailable" => {
                            let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
                            let for_id = v.get("forId").and_then(Value::as_str).unwrap_or("").to_string();
                            let accel = v.get("accel").and_then(Value::as_str).unwrap_or("").to_string();
                            let matches_pending = g
                                .pending_shortcut
                                .as_ref()
                                .map(|(pid, pa)| pid == &for_id && pa == &accel)
                                .unwrap_or(false);
                            if matches_pending {
                                if ok {
                                    commit_shortcut(&ui, &mut g, &for_id, &accel);
                                } else {
                                    g.pending_shortcut = None;
                                    let lang = resolve_lang(config::get_s(&g.draft, "uiLang", "system"));
                                    ui.set_sc_err_id(for_id.into());
                                    ui.set_sc_err(format_shortcut_err(lang, "taken", &accel, None).into());
                                }
                            }
                        }
                        "focus" => {
                            if let Some(p) = v.get("page").and_then(Value::as_str) {
                                stop_recording(&ui, &mut g);
                                ui.set_active_page(match p {
                                    "general" => 1,
                                    "shortcuts" => 2,
                                    "popup" => 3,
                                    "appearance" => 4,
                                    "ai" | "translation" => 5,
                                    "engines" => 6,
                                    "privacy" => 7,
                                    "about" => 8,
                                    _ => 0,
                                });
                            }
                            ui.window().show().ok();
                            win_chrome::focus();
                        }
                        "close" => {
                            let _ = ui.hide();
                        }
                        _ => {}
                    }
                });
            }
        });
    }

    ui.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_count_ignores_defaults_and_float_int() {
        let mut saved = config::defaults();
        saved.insert("timeout".into(), json!(8.0));
        let mut draft = saved.clone();
        draft.insert("timeout".into(), json!(8));
        draft.insert("apiKey".into(), json!(""));
        assert_eq!(dirty_count(&saved, &draft), 0);

        let mut services = Map::new();
        services.insert(
            "deepseek".into(),
            json!({
                "endpoint": "https://api.deepseek.com",
                "model": "deepseek-v4-flash",
                "protocol": "openai",
                "auth": "bearer",
                "authName": ""
            }),
        );
        draft.insert("services".into(), Value::Object(services));
        assert_eq!(dirty_count(&saved, &draft), 0);

        draft.insert("target".into(), json!("ja"));
        assert_eq!(dirty_count(&saved, &draft), 1);

        draft.insert("target".into(), json!("en"));
        assert_eq!(dirty_count(&saved, &draft), 0);
    }

    #[test]
    fn auth_options_match_original_model() {
        assert_eq!(auth_options_for("deepseek"), &["bearer"]);
        assert_eq!(auth_options_for("minimax"), &["bearer"]);
        assert_eq!(auth_options_for("glm"), &["bearer"]);
        assert_eq!(auth_options_for("siliconflow"), &["bearer"]);
        assert_eq!(auth_options_for("ollama"), &["none"]);
        assert_eq!(
            auth_options_for("custom"),
            &["bearer", "x-api-key", "header", "query", "none"]
        );

        let mut m = Map::new();
        m.insert("services".into(), json!({"ollama": {"auth": "bearer"}}));
        assert_eq!(effective_auth(&m, "ollama"), "none");
    }

    #[test]
    fn shortcut_validation_and_messages() {
        let mut sc = Map::new();
        sc.insert("pause".into(), json!("Ctrl+Alt+P"));
        sc.insert("settings".into(), json!("Ctrl+Alt+O"));
        sc.insert("toggleBar".into(), json!("Alt+0"));

        assert_eq!(validate_shortcut("Ctrl+P", "pause", &sc), Some(("modifier", None)));
        assert_eq!(validate_shortcut("Alt+Tab", "pause", &sc), Some(("system", None)));
        assert_eq!(validate_shortcut("Alt+1", "pause", &sc), Some(("panel", None)));
        assert_eq!(validate_shortcut("Alt+Shift+9", "pause", &sc), Some(("panel", None)));
        assert_eq!(validate_shortcut("Alt+`", "panelPreview", &sc), None);
        assert_eq!(
            validate_shortcut("Ctrl+Alt+O", "pause", &sc),
            Some(("duplicate", Some("settings")))
        );
        assert_eq!(validate_shortcut("", "pause", &sc), None);
        assert_eq!(validate_shortcut("Ctrl+Alt+K", "pause", &sc), None);

        let dup = format_shortcut_err("en", "duplicate", "Ctrl+Alt+O", Some("settings"));
        assert!(dup.contains("Ctrl + Alt + O"));
        assert!(dup.contains("Open settings"));
    }

    #[test]
    fn key_capture_normalizes_ctrl_and_shift() {
        assert!(matches!(
            slint_key_to_accel("p", true, true, false),
            KeyCaptureResult::Accel(ref a) if a == "Ctrl+Alt+P"
        ));
        assert!(matches!(
            slint_key_to_accel("\x01", true, true, false),
            KeyCaptureResult::Accel(ref a) if a == "Ctrl+Alt+A"
        ));
        assert!(matches!(
            slint_key_to_accel(&char::from(slint::platform::Key::Shift).to_string(), false, false, true),
            KeyCaptureResult::Pending
        ));
        assert!(matches!(
            slint_key_to_accel("!", false, true, true),
            KeyCaptureResult::Accel(ref a) if a == "Alt+Shift+1"
        ));
        assert!(matches!(
            slint_key_to_accel("~", false, true, true),
            KeyCaptureResult::Accel(ref a) if a == "Alt+Shift+`"
        ));
        assert!(matches!(
            slint_key_to_accel(&char::from(slint::platform::Key::Escape).to_string(), false, false, false),
            KeyCaptureResult::Cancel
        ));
        assert!(matches!(
            slint_key_to_accel(&char::from(slint::platform::Key::Backspace).to_string(), false, false, false),
            KeyCaptureResult::Clear
        ));
    }

    #[test]
    fn test_error_falls_back_and_formats_service_said() {
        let (msg, detail) = format_test_error("en", "unknown_weird", Some(502), "bad gateway");
        assert_eq!(msg, t("en", "settings.translation.err.http"));
        assert!(detail.contains("HTTP 502 · bad gateway"));

        let (msg_zh, detail_zh) = format_test_error("zh-CN", "auth", Some(401), "invalid api key");
        assert!(msg_zh.contains("401"));
        assert!(detail_zh.contains("HTTP 401 · invalid api key"));
    }
}
