//! Selection text capture (Ctrl+C with clipboard save/restore),
//! zero-polling clipboard monitor (AddClipboardFormatListener),
//! and flicker-free double-buffered Win32 GDI fullscreen region selector.

use crate::win::wide;
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, GetDC, GetStockObject,
    InvalidateRect, ReleaseDC, RoundRect, SelectObject, SetBkMode, SetTextColor, TextOutW,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, NULL_BRUSH, PAINTSTRUCT,
    PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SendInput, SetCapture, SetFocus, INPUT, INPUT_0,
    INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics,
    LoadCursorW, PostQuitMessage, RegisterClassW, SetCursor, SetForegroundWindow, ShowWindow,
    TranslateMessage, IDC_CROSS, MSG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_SHOW, WM_CANCELMODE, WM_CLIPBOARDUPDATE, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR,
    WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const CF_UNICODETEXT: u32 = 13;

static IGNORE_SEQ: AtomicU32 = AtomicU32::new(0);
static MONITOR_ON: AtomicBool = AtomicBool::new(false);
static CLIP_LAST_TEXT: OnceCell<Mutex<String>> = OnceCell::new();

pub fn get_clipboard_text() -> Option<String> {
    unsafe {
        for _ in 0..8 {
            if OpenClipboard(None).is_ok() {
                let mut out = None;
                if let Ok(h) = GetClipboardData(CF_UNICODETEXT) {
                    let hmem = windows::Win32::Foundation::HGLOBAL(h.0);
                    let ptr = GlobalLock(hmem) as *const u16;
                    if !ptr.is_null() {
                        let mut len = 0usize;
                        while *ptr.add(len) != 0 && len < (1 << 20) {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(ptr, len);
                        out = Some(String::from_utf16_lossy(slice));
                        let _ = GlobalUnlock(hmem);
                    }
                }
                let _ = CloseClipboard();
                return out;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
    }
    None
}

pub fn set_clipboard_own(text: &str) -> bool {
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
                    if ok {
                        IGNORE_SEQ.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
                    }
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

fn send_key(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk),
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                ..Default::default()
            },
        },
    }
}

fn release_modifiers() {
    let held: &[u16] = &[
        VK_LMENU.0,
        VK_RMENU.0,
        VK_MENU.0,
        VK_LCONTROL.0,
        VK_RCONTROL.0,
        VK_CONTROL.0,
        VK_LSHIFT.0,
        VK_RSHIFT.0,
        VK_SHIFT.0,
        VK_LWIN.0,
        VK_RWIN.0,
    ];
    let mut inputs = Vec::new();
    for &vk in held {
        if unsafe { GetAsyncKeyState(vk as i32) } < 0 {
            inputs.push(send_key(vk, true));
        }
    }
    if !inputs.is_empty() {
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// Capture the currently selected text via synthetic Ctrl+C, restoring previous clipboard text.
pub fn capture_selection_text() -> Option<String> {
    let old_text = get_clipboard_text();
    let seq_before = unsafe { GetClipboardSequenceNumber() };

    release_modifiers();
    let inputs = [
        send_key(VK_CONTROL.0, false),
        send_key(b'C' as u16, false),
        send_key(b'C' as u16, true),
        send_key(VK_CONTROL.0, true),
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }

    let mut changed = false;
    for _ in 0..28 {
        std::thread::sleep(std::time::Duration::from_millis(12));
        if unsafe { GetClipboardSequenceNumber() } != seq_before {
            changed = true;
            break;
        }
    }
    if !changed {
        return None;
    }

    let captured = get_clipboard_text().map(|s| s.trim().to_string());
    if let Some(prev) = old_text {
        set_clipboard_own(&prev);
    } else {
        IGNORE_SEQ.store(unsafe { GetClipboardSequenceNumber() }, Ordering::SeqCst);
    }
    captured.filter(|s| !s.is_empty())
}

// -------- Clipboard monitor (zero polling) --------

static CLIP_TX: OnceCell<Sender<String>> = OnceCell::new();

unsafe extern "system" fn clip_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        if MONITOR_ON.load(Ordering::Acquire) {
            let seq = GetClipboardSequenceNumber();
            if seq != IGNORE_SEQ.load(Ordering::Acquire) {
                if let Some(text) = get_clipboard_text() {
                    let trimmed = text.trim().to_string();
                    if !trimmed.is_empty() && trimmed.chars().count() <= 4000 {
                        let last = CLIP_LAST_TEXT.get_or_init(|| Mutex::new(String::new()));
                        let mut g = last.lock();
                        if *g != trimmed {
                            *g = trimmed.clone();
                            if let Some(tx) = CLIP_TX.get() {
                                let _ = tx.send(trimmed);
                            }
                        }
                    }
                }
            }
        }
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        let _ = RemoveClipboardFormatListener(hwnd);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

pub fn start_clipboard_monitor(tx: Sender<String>, initial_on: bool) {
    MONITOR_ON.store(initial_on, Ordering::Release);
    let _ = CLIP_TX.set(tx);
    std::thread::Builder::new()
        .name("clip-monitor".into())
        .spawn(|| unsafe {
            let cls = wide("TranslateClipMonitor");
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(clip_wndproc),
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
            let _ = AddClipboardFormatListener(hwnd);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
}

pub fn set_clipboard_monitor(on: bool) {
    MONITOR_ON.store(on, Ordering::Release);
    if !on {
        if let Some(l) = CLIP_LAST_TEXT.get() {
            l.lock().clear();
        }
    }
}

// -------- Double-buffered Frozen-Desktop Region Selector (zero flicker) --------

struct ShotState {
    vw: i32,
    vh: i32,
    zh: bool,
    hdc_orig: isize,
    hdc_dim: isize,
    hdc_buf: isize,
    hfont: isize,
    dragging: bool,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    chosen: Option<RECT>,
}

static SHOT_STATE: Mutex<Option<ShotState>> = Mutex::new(None);

unsafe fn draw_pill_text(hdc: HDC, x: i32, y: i32, text: &str, hfont: isize) {
    let w = wide(text);
    let len = w.len().saturating_sub(1);
    if len == 0 {
        return;
    }
    let old_font = SelectObject(hdc, windows::Win32::Graphics::Gdi::HGDIOBJ(hfont as *mut c_void));
    let mut sz = windows::Win32::Foundation::SIZE::default();
    let _ = windows::Win32::Graphics::Gdi::GetTextExtentPoint32W(hdc, &w[..len], &mut sz);
    let pad_x = 10;
    let pad_y = 5;
    let br = CreateSolidBrush(COLORREF(0x0024201B));
    let pen = CreatePen(PS_SOLID, 1, COLORREF(0x006D8900));
    let old_br = SelectObject(hdc, br.into());
    let old_pen = SelectObject(hdc, pen.into());
    let _ = RoundRect(hdc, x, y, x + sz.cx + pad_x * 2, y + sz.cy + pad_y * 2, 8, 8);
    SelectObject(hdc, old_br);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(br.into());
    let _ = DeleteObject(pen.into());
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, COLORREF(0x00FFFFFF));
    let _ = TextOutW(hdc, x + pad_x, y + pad_y, &w[..len]);
    SelectObject(hdc, old_font);
}

unsafe extern "system" fn shot_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            if let Ok(cur) = LoadCursorW(None, IDC_CROSS) {
                SetCursor(Some(cur));
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                let _ = ReleaseCapture();
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP | WM_CANCELMODE => {
            let _ = ReleaseCapture();
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(st) = SHOT_STATE.lock().as_mut() {
                st.dragging = true;
                st.x0 = x;
                st.y0 = y;
                st.x1 = x;
                st.y1 = y;
            }
            SetCapture(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut dirty = false;
            if let Some(st) = SHOT_STATE.lock().as_mut() {
                if st.dragging {
                    st.x1 = x.clamp(0, st.vw);
                    st.y1 = y.clamp(0, st.vh);
                    dirty = true;
                }
            }
            if dirty {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let mut finish = false;
            if let Some(st) = SHOT_STATE.lock().as_mut() {
                if st.dragging {
                    st.dragging = false;
                    let left = st.x0.min(st.x1).clamp(0, st.vw);
                    let right = st.x0.max(st.x1).clamp(0, st.vw);
                    let top = st.y0.min(st.y1).clamp(0, st.vh);
                    let bottom = st.y0.max(st.y1).clamp(0, st.vh);
                    if right - left >= 8 && bottom - top >= 8 {
                        st.chosen = Some(RECT { left, top, right, bottom });
                    }
                    finish = true;
                }
            }
            let _ = ReleaseCapture();
            if finish {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc: HDC = BeginPaint(hwnd, &mut ps);
            if let Some(st) = SHOT_STATE.lock().as_ref() {
                let hdc_orig = HDC(st.hdc_orig as *mut c_void);
                let hdc_dim = HDC(st.hdc_dim as *mut c_void);
                let hdc_buf = HDC(st.hdc_buf as *mut c_void);

                // 1. Full pre-dimmed desktop snapshot into offscreen buffer (zero flicker)
                let _ = BitBlt(hdc_buf, 0, 0, st.vw, st.vh, Some(hdc_dim), 0, 0, SRCCOPY);

                if st.dragging {
                    let left = st.x0.min(st.x1).clamp(0, st.vw);
                    let right = st.x0.max(st.x1).clamp(0, st.vw);
                    let top = st.y0.min(st.y1).clamp(0, st.vh);
                    let bottom = st.y0.max(st.y1).clamp(0, st.vh);
                    let sw = right - left;
                    let sh = bottom - top;
                    if sw > 0 && sh > 0 {
                        // 2. Restore crisp un-dimmed original image inside selection box
                        let _ = BitBlt(hdc_buf, left, top, sw, sh, Some(hdc_orig), left, top, SRCCOPY);
                        // 3. Draw crisp 2px accent border with NULL_BRUSH (never fills white!)
                        let pen = CreatePen(PS_SOLID, 2, COLORREF(0x006D8900));
                        let null_br = GetStockObject(NULL_BRUSH);
                        let old_pen = SelectObject(hdc_buf, pen.into());
                        let old_br = SelectObject(hdc_buf, null_br);
                        let _ = windows::Win32::Graphics::Gdi::Rectangle(hdc_buf, left, top, right, bottom);
                        SelectObject(hdc_buf, old_br);
                        SelectObject(hdc_buf, old_pen);
                        let _ = DeleteObject(pen.into());

                        let label = format!("{sw} × {sh}");
                        let ly = if top >= 34 { top - 30 } else { (bottom + 8).min(st.vh - 30) };
                        draw_pill_text(hdc_buf, left.min(st.vw - 120).max(6), ly.max(6), &label, st.hfont);
                    }
                } else {
                    let hint = if st.zh {
                        "拖动框选要识别的区域 · Esc / 右键取消"
                    } else {
                        "Drag to select a region · Esc / Right-click to cancel"
                    };
                    draw_pill_text(hdc_buf, 28, 28, hint, st.hfont);
                }

                // 4. Single flicker-free present to screen
                let _ = BitBlt(hdc, 0, 0, st.vw, st.vh, Some(hdc_buf), 0, 0, SRCCOPY);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn make_top_down_dib(hdc_ref: HDC, w: i32, h: i32) -> Option<(HDC, HBITMAP, *mut u8, usize)> {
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
    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbmp = CreateDIBSection(Some(hdc_ref), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    if bits.is_null() {
        let _ = DeleteObject(hbmp.into());
        return None;
    }
    let hdc = CreateCompatibleDC(Some(hdc_ref));
    let _ = SelectObject(hdc, hbmp.into());
    Some((hdc, hbmp, bits as *mut u8, (w as usize) * (h as usize) * 4))
}

/// Captures virtual desktop into a top-down DIBSection first, shows a crisp
/// flicker-free frozen overlay for dragging, then slices out top-down BGRA bytes.
pub fn select_region_bgra(zh: bool) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return None;
        }

        let hdc_scr = GetDC(None);
        let Some((hdc_orig, hbmp_orig, orig_ptr, len)) = make_top_down_dib(hdc_scr, vw, vh) else {
            ReleaseDC(None, hdc_scr);
            return None;
        };
        let Some((hdc_dim, hbmp_dim, dim_ptr, _)) = make_top_down_dib(hdc_scr, vw, vh) else {
            let _ = DeleteObject(hbmp_orig.into());
            let _ = DeleteDC(hdc_orig);
            ReleaseDC(None, hdc_scr);
            return None;
        };
        let Some((hdc_buf, hbmp_buf, _, _)) = make_top_down_dib(hdc_scr, vw, vh) else {
            let _ = DeleteObject(hbmp_dim.into());
            let _ = DeleteDC(hdc_dim);
            let _ = DeleteObject(hbmp_orig.into());
            let _ = DeleteDC(hdc_orig);
            ReleaseDC(None, hdc_scr);
            return None;
        };

        // Snapshot full desktop BEFORE creating the overlay window
        let _ = BitBlt(hdc_orig, 0, 0, vw, vh, Some(hdc_scr), vx, vy, SRCCOPY);
        ReleaseDC(None, hdc_scr);

        // Precompute dimmed copy & force opaque alpha in original pixels
        let orig_slice = std::slice::from_raw_parts_mut(orig_ptr, len);
        let dim_slice = std::slice::from_raw_parts_mut(dim_ptr, len);
        for (src, dst) in orig_slice.chunks_exact_mut(4).zip(dim_slice.chunks_exact_mut(4)) {
            src[3] = 255;
            dst[0] = ((src[0] as u16 * 135) >> 8) as u8;
            dst[1] = ((src[1] as u16 * 135) >> 8) as u8;
            dst[2] = ((src[2] as u16 * 135) >> 8) as u8;
            dst[3] = 255;
        }

        let face = wide("Microsoft YaHei UI");
        let hfont = CreateFontW(
            15,
            0,
            0,
            0,
            500,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(1),
            windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_QUALITY(5),
            0,
            PCWSTR(face.as_ptr()),
        );

        *SHOT_STATE.lock() = Some(ShotState {
            vw,
            vh,
            zh,
            hdc_orig: hdc_orig.0 as isize,
            hdc_dim: hdc_dim.0 as isize,
            hdc_buf: hdc_buf.0 as isize,
            hfont: hfont.0 as isize,
            dragging: false,
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
            chosen: None,
        });

        let cls = wide("TranslateShotOverlay");
        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(shot_wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(std::ptr::null_mut()),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(cls.as_ptr()),
            PCWSTR(cls.as_ptr()),
            WS_POPUP,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            Some(inst),
            None,
        )
        .ok();
        if let Some(h) = hwnd {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
            let _ = SetFocus(Some(h));
            let _ = InvalidateRect(Some(h), None, false);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let chosen = SHOT_STATE.lock().take().and_then(|s| s.chosen);
        let result = chosen.map(|rc| {
            let cw = (rc.right - rc.left).max(1) as usize;
            let ch = (rc.bottom - rc.top).max(1) as usize;
            let stride = (vw as usize) * 4;
            let mut out = vec![0u8; cw * ch * 4];
            let orig_ro = std::slice::from_raw_parts(orig_ptr, len);
            for row in 0..ch {
                let src_off = (rc.top as usize + row) * stride + (rc.left as usize) * 4;
                let dst_off = row * cw * 4;
                out[dst_off..dst_off + cw * 4].copy_from_slice(&orig_ro[src_off..src_off + cw * 4]);
            }
            (cw as u32, ch as u32, out)
        });

        let _ = DeleteObject(hfont.into());
        let _ = DeleteObject(hbmp_buf.into());
        let _ = DeleteDC(hdc_buf);
        let _ = DeleteObject(hbmp_dim.into());
        let _ = DeleteDC(hdc_dim);
        let _ = DeleteObject(hbmp_orig.into());
        let _ = DeleteDC(hdc_orig);
        result
    }
}
