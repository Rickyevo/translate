//! Production Direct2D + DirectWrite renderer & non-activating Win32 layered windows for
//! the Candidate Panel, LeadPreview, right-click RowMenu, and transient Toast notice.
//!
//! Zero WebView2, zero browser process, zero extra runtime libraries.
//! Clicks never steal focus from the app being typed in (`WS_EX_NOACTIVATE` + `MA_NOACTIVATE`).

use parking_lot::Mutex;
use std::ffi::c_void;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use translate_shared::i18n::{resolve_lang, t, target_code};
use translate_shared::layout::{self, Kind, PanelInput, PreviewInput, Rect};
use translate_shared::theme::{palette, Rgba};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1RenderTarget, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory5, IDWriteTextLayout, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS,
    DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    PostMessageW, RegisterClassW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    HWND_TOPMOST, MA_NOACTIVATE, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_HIDE, ULW_ALPHA, WM_APP, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_numerics::Vector2;

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_APP_UPDATE: u32 = WM_APP + 10;

#[derive(Clone, Debug, Default)]
pub struct DisplayItem {
    pub n: usize,
    pub text: String,
    pub state: String, // loading | done | failed | noEntry
    pub translation: Option<String>,
    pub prev: Option<String>,
    pub source: Option<String>,
    pub reason: Option<String>,
}

impl DisplayItem {
    pub fn insertable(&self) -> bool {
        self.state == "done" && self.translation.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
    }
}

#[derive(Clone, Debug, Default)]
pub struct PanelRenderState {
    pub visible: bool,
    pub paused: bool,
    pub dark: bool,
    pub ui_lang: String,
    pub target: String,
    pub text_size: f32,
    pub compact: bool,
    pub opacity: f32,
    pub show_original: String, // always | hover | never
    pub lead_mode: String,     // auto | request | off
    pub clickable: bool,
    pub offset_x: f64,
    pub offset_y: f64,
    pub pause_shortcut: String,
    pub banner: Option<String>,
    pub gen: u64,
    pub composition: u64,
    pub items: Vec<DisplayItem>,
    pub bar: Option<Rect>,
    pub canvas: Option<Rect>,
    pub caret: Option<Rect>,
    pub alt_held: bool,
    pub flash_n: Option<usize>,
    pub preview_requested: bool,
    pub preview_collapsed: bool,
    pub preview_kb_n: Option<usize>,
    pub preview_scroll_delta: i32,
    pub notice_text: Option<String>,
}

#[derive(Clone, Debug)]
pub enum UiAction {
    Insert { gen: u64, n: usize },
    Copy { gen: u64, n: usize },
    Retry { gen: u64, n: usize },
    CollapsePreview,
}

#[derive(Clone, Default)]
struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    id: HitId,
}

impl HitRect {
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum HitId {
    #[default]
    None,
    Row(usize),
    PreviewClose,
    PreviewInsert(usize),
    PreviewCopy(usize),
    PreviewRetry(usize),
    MenuInsert(usize),
    MenuCopy(usize),
    MenuRetry(usize),
}

struct Rendered {
    px: Vec<u8>,
    w: u32,
    h: u32,
    hits: Vec<HitRect>,
}

fn c(col: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: col.r,
        g: col.g,
        b: col.b,
        a: col.a,
    }
}

fn pick_font(target: &str, cjk: bool) -> (&'static str, &'static str) {
    if cjk {
        ("Microsoft YaHei UI", "zh-cn")
    } else {
        match target {
            "ja" => ("Yu Gothic UI", "ja-jp"),
            "ko" => ("Malgun Gothic", "ko-kr"),
            _ => ("Segoe UI", "en-us"),
        }
    }
}

struct D2dEngine {
    wic: IWICImagingFactory,
    d2d: ID2D1Factory,
    dw: IDWriteFactory5,
}

impl D2dEngine {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(D2dEngine { wic, d2d, dw })
        }
    }

    fn make_layout(
        &self,
        text: &str,
        font: &str,
        locale: &str,
        size: f32,
        weight: u32,
        max_w: f32,
        max_h: f32,
        wrap: bool,
        ellipsis: bool,
        tnum: bool,
    ) -> windows::core::Result<IDWriteTextLayout> {
        let fam = HSTRING::from(font);
        let loc = HSTRING::from(locale);
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let fmt = self.dw.CreateTextFormat(
                PCWSTR(fam.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT(weight as i32),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                PCWSTR(loc.as_ptr()),
            )?;
            fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            })?;
            let layout = self.dw.CreateTextLayout(&wide, &fmt, max_w.max(1.0), max_h.max(1.0))?;
            if ellipsis {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&fmt) {
                    let _ = layout.SetTrimming(&trim, Some(&sign));
                }
            }
            if tnum && !wide.is_empty() {
                if let Ok(typo) = self.dw.CreateTypography() {
                    let _ = typo.AddFontFeature(DWRITE_FONT_FEATURE {
                        nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                        parameter: 1,
                    });
                    let _ = layout.SetTypography(
                        &typo,
                        DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: wide.len() as u32,
                        },
                    );
                }
            }
            Ok(layout)
        }
    }

    fn measure_text_w(&self, text: &str, font: &str, locale: &str, size: f32, weight: u32) -> f32 {
        let Ok(l) = self.make_layout(text, font, locale, size, weight, 2000.0, 100.0, false, false, false) else {
            return 0.0;
        };
        let mut m = DWRITE_TEXT_METRICS::default();
        if unsafe { l.GetMetrics(&mut m) }.is_ok() {
            m.widthIncludingTrailingWhitespace.ceil()
        } else {
            0.0
        }
    }

    fn draw_icon_alert(&self, rt: &ID2D1RenderTarget, cx: f32, cy: f32, r: f32, col: Rgba) {
        if let Ok(b) = unsafe { rt.CreateSolidColorBrush(&c(col), None) } {
            unsafe {
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy },
                        radiusX: r,
                        radiusY: r,
                    },
                    &b,
                    1.3,
                    None,
                );
                rt.DrawLine(
                    Vector2 { X: cx, Y: cy - r * 0.45 },
                    Vector2 { X: cx, Y: cy + r * 0.1 },
                    &b,
                    1.3,
                    None,
                );
                rt.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: Vector2 { X: cx, Y: cy + r * 0.45 },
                        radiusX: 0.9,
                        radiusY: 0.9,
                    },
                    &b,
                );
            }
        }
    }

    fn draw_icon_close(&self, rt: &ID2D1RenderTarget, cx: f32, cy: f32, r: f32, col: Rgba) {
        if let Ok(b) = unsafe { rt.CreateSolidColorBrush(&c(col), None) } {
            unsafe {
                rt.DrawLine(
                    Vector2 { X: cx - r, Y: cy - r },
                    Vector2 { X: cx + r, Y: cy + r },
                    &b,
                    1.4,
                    None,
                );
                rt.DrawLine(
                    Vector2 { X: cx + r, Y: cy - r },
                    Vector2 { X: cx - r, Y: cy + r },
                    &b,
                    1.4,
                    None,
                );
            }
        }
    }

    fn draw_icon_pause(&self, rt: &ID2D1RenderTarget, cx: f32, cy: f32, r: f32, col: Rgba) {
        if let Ok(b) = unsafe { rt.CreateSolidColorBrush(&c(col), None) } {
            unsafe {
                rt.FillRectangle(
                    &D2D_RECT_F {
                        left: cx - r * 0.65,
                        top: cy - r * 0.85,
                        right: cx - r * 0.18,
                        bottom: cy + r * 0.85,
                    },
                    &b,
                );
                rt.FillRectangle(
                    &D2D_RECT_F {
                        left: cx + r * 0.18,
                        top: cy - r * 0.85,
                        right: cx + r * 0.65,
                        bottom: cy + r * 0.85,
                    },
                    &b,
                );
            }
        }
    }

    fn render_panel(
        &self,
        st: &PanelRenderState,
        scale: f32,
        hover_row: Option<usize>,
        ctx_row: Option<usize>,
        grown_w_dip: &mut f32,
    ) -> windows::core::Result<(Rendered, bool)> {
        let pal = palette(st.dark);
        let lang = resolve_lang(&st.ui_lang);
        let fs = st.text_size.clamp(11.0, 20.0);
        let row_h = (fs * if st.compact { 1.85 } else { 2.15 }).round();
        let chip = if st.compact { 15.0 } else { 16.0 };
        let min_w = (fs * 16.6).round();
        let max_w = (fs * 24.6).round();
        let (tr_font, tr_loc) = pick_font(&st.target, false);
        let (ui_font, ui_loc) = pick_font(lang, lang == "zh-CN");
        let zh_font = "Microsoft YaHei UI";

        let bg_col = pal.bar_bg.with_alpha(st.opacity.clamp(0.9, 1.0));
        let mut hits = Vec::new();

        // Paused card
        if st.paused || st.banner.as_deref() == Some("paused") {
            let msg = t(lang, "bar.status.pausedLong");
            let msg_w = self.measure_text_w(&msg, ui_font, ui_loc, 13.0, 400);
            let keys: Vec<&str> = st.pause_shortcut.split('+').filter(|s| !s.is_empty()).collect();
            let keys_w: f32 = keys
                .iter()
                .map(|k| self.measure_text_w(k, "Segoe UI", "en-us", 11.0, 500) + 10.0)
                .sum::<f32>()
                + (keys.len().saturating_sub(1) as f32) * 3.0;
            let w_dip = (10.0 + 18.0 + msg_w + 14.0 + keys_w + 10.0).max(min_w).ceil();
            let h_dip = (row_h + 8.0 + 2.0).ceil();
            let w_px = (w_dip * scale).ceil() as u32;
            let h_px = (h_dip * scale).ceil() as u32;
            let px = self.draw_surface(w_px, h_px, scale, |rt| {
                let rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 0.5,
                        top: 0.5,
                        right: w_dip - 0.5,
                        bottom: h_dip - 0.5,
                    },
                    radiusX: 12.0,
                    radiusY: 12.0,
                };
                let br_bg = unsafe { rt.CreateSolidColorBrush(&c(bg_col), None)? };
                let br_bd = unsafe { rt.CreateSolidColorBrush(&c(pal.bar_border), None)? };
                let br_fg2 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg2), None)? };
                let br_fg3 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg3), None)? };
                let br_sunk = unsafe { rt.CreateSolidColorBrush(&c(pal.sunken), None)? };
                let br_ls = unsafe { rt.CreateSolidColorBrush(&c(pal.line), None)? };
                unsafe {
                    rt.FillRoundedRectangle(&rr, &br_bg);
                    rt.DrawRoundedRectangle(&rr, &br_bd, 1.0, None);
                }
                self.draw_icon_pause(rt, 17.0, h_dip / 2.0, 5.5, pal.fg3);
                let l_msg = self.make_layout(&msg, ui_font, ui_loc, 13.0, 400, msg_w + 4.0, h_dip, false, false, false)?;
                unsafe {
                    l_msg.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(Vector2 { X: 30.0, Y: 0.0 }, &l_msg, &br_fg2, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
                let mut kx = w_dip - 10.0 - keys_w;
                for k in keys {
                    let kw = self.measure_text_w(k, "Segoe UI", "en-us", 11.0, 500) + 10.0;
                    let krr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: kx,
                            top: (h_dip - 19.0) / 2.0,
                            right: kx + kw,
                            bottom: (h_dip + 19.0) / 2.0,
                        },
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    unsafe {
                        rt.FillRoundedRectangle(&krr, &br_sunk);
                        rt.DrawRoundedRectangle(&krr, &br_ls, 1.0, None);
                    }
                    let lk = self.make_layout(k, "Segoe UI", "en-us", 11.0, 500, kw, 19.0, false, false, false)?;
                    unsafe {
                        lk.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                        lk.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                        rt.DrawTextLayout(
                            Vector2 { X: kx, Y: (h_dip - 19.0) / 2.0 },
                            &lk,
                            &br_fg3,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                    }
                    kx += kw + 3.0;
                }
                Ok(())
            })?;
            return Ok((Rendered { px, w: w_px, h: h_px, hits }, false));
        }

        // Measure desired width (grow-only within one composition)
        let mut desired = min_w;
        for it in &st.items {
            let main_w = match it.state.as_str() {
                "done" => {
                    let tr = it.translation.as_deref().unwrap_or("");
                    self.measure_text_w(tr, tr_font, tr_loc, fs, pal.bar_weight)
                }
                "failed" => 16.0 + self.measure_text_w(&t(lang, "bar.failed"), ui_font, ui_loc, 12.0, 400),
                "noEntry" => self.measure_text_w(&t(lang, "bar.noEntry"), ui_font, ui_loc, 12.0, 400),
                _ => {
                    if let Some(prev) = it.prev.as_deref() {
                        self.measure_text_w(prev, tr_font, tr_loc, fs, pal.bar_weight)
                    } else {
                        ((it.text.chars().count().clamp(3, 12)) as f32) * fs * 0.55
                    }
                }
            };
            let show_orig = st.show_original == "always"
                || (st.show_original == "hover" && (hover_row == Some(it.n) || ctx_row == Some(it.n)));
            let orig_w = if show_orig {
                12.0 + self.measure_text_w(&it.text, zh_font, "zh-cn", 12.0, 400).min(max_w * 0.28)
            } else {
                0.0
            };
            let row_need = 4.0 + 6.0 + chip + 8.0 + main_w + 12.0 + orig_w + 8.0 + 4.0;
            if row_need > desired {
                desired = row_need;
            }
        }
        let w_dip = desired.clamp(min_w.max(*grown_w_dip), max_w).ceil();
        if w_dip > *grown_w_dip {
            *grown_w_dip = w_dip;
        }
        let n = st.items.len() as f32;
        let rows_area_h = if n > 0.0 {
            8.0 + n * row_h + (n - 1.0)
        } else {
            8.0
        };
        let footer_h = 24.0;
        let h_dip = (rows_area_h + 1.0 + footer_h + 2.0).ceil();

        let mut lead_truncated = false;
        if let Some(first) = st.items.first() {
            if first.state == "done" {
                let tr = first.translation.as_deref().unwrap_or("");
                let mw = self.measure_text_w(tr, tr_font, tr_loc, fs, pal.bar_weight);
                let orig_reserve = if st.show_original == "always" {
                    (12.0 + self.measure_text_w(&first.text, zh_font, "zh-cn", 12.0, 400)).min(w_dip * 0.28 + 12.0)
                } else {
                    0.0
                };
                let avail = w_dip - (4.0 + 6.0 + chip + 8.0 + 12.0 + orig_reserve + 8.0 + 4.0);
                lead_truncated = mw > avail + 1.0;
            }
        }

        let w_px = (w_dip * scale).ceil() as u32;
        let h_px = (h_dip * scale).ceil() as u32;
        let lead_more = lead_truncated && st.lead_mode != "off";

        let px = self.draw_surface(w_px, h_px, scale, |rt| {
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.5,
                    top: 0.5,
                    right: w_dip - 0.5,
                    bottom: h_dip - 0.5,
                },
                radiusX: 12.0,
                radiusY: 12.0,
            };
            let br_bg = unsafe { rt.CreateSolidColorBrush(&c(bg_col), None)? };
            let br_bd = unsafe { rt.CreateSolidColorBrush(&c(pal.bar_border), None)? };
            let br_line_soft = unsafe { rt.CreateSolidColorBrush(&c(pal.line_soft), None)? };
            let br_hover = unsafe { rt.CreateSolidColorBrush(&c(pal.hover), None)? };
            let br_flash = unsafe { rt.CreateSolidColorBrush(&c(pal.accent_soft), None)? };
            let br_accent = unsafe { rt.CreateSolidColorBrush(&c(pal.accent), None)? };
            let br_accent_tx = unsafe { rt.CreateSolidColorBrush(&c(pal.accent_text), None)? };
            let br_on_accent = unsafe { rt.CreateSolidColorBrush(&c(pal.on_accent), None)? };
            let br_sunk = unsafe { rt.CreateSolidColorBrush(&c(pal.sunken), None)? };
            let br_raised = unsafe { rt.CreateSolidColorBrush(&c(pal.raised), None)? };
            let br_ls = unsafe { rt.CreateSolidColorBrush(&c(pal.line_strong), None)? };
            let br_fg = unsafe { rt.CreateSolidColorBrush(&c(pal.fg), None)? };
            let br_fg2 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg2), None)? };
            let br_fg3 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg3), None)? };
            let br_fg4 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg4), None)? };
            let br_fg_dim = unsafe { rt.CreateSolidColorBrush(&c(pal.fg.with_alpha(0.45)), None)? };
            let br_skel = unsafe { rt.CreateSolidColorBrush(&c(pal.skel), None)? };
            let br_danger_tx = unsafe { rt.CreateSolidColorBrush(&c(pal.danger_text), None)? };
            let br_success = unsafe { rt.CreateSolidColorBrush(&c(pal.success), None)? };

            unsafe {
                rt.FillRoundedRectangle(&rr, &br_bg);
                rt.DrawRoundedRectangle(&rr, &br_bd, 1.0, None);
            }

            let quiet = matches!(st.banner.as_deref(), Some("failed") | Some("auth"));
            let mut ry = 5.0f32;
            for it in &st.items {
                let hovered = hover_row == Some(it.n) || ctx_row == Some(it.n);
                let flashing = st.flash_n == Some(it.n);
                hits.push(HitRect {
                    x: 4.0,
                    y: ry,
                    w: w_dip - 8.0,
                    h: row_h,
                    id: HitId::Row(it.n),
                });
                let row_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: 4.0,
                        top: ry,
                        right: w_dip - 4.0,
                        bottom: ry + row_h,
                    },
                    radiusX: 6.0,
                    radiusY: 6.0,
                };
                if flashing {
                    unsafe { rt.FillRoundedRectangle(&row_rr, &br_flash); }
                } else if hovered {
                    unsafe { rt.FillRoundedRectangle(&row_rr, &br_hover); }
                }

                // Key chip
                let cx = 10.0;
                let cy = ry + (row_h - chip) / 2.0;
                let chip_rr = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: cx,
                        top: cy,
                        right: cx + chip,
                        bottom: cy + chip,
                    },
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                unsafe {
                    if st.alt_held || flashing {
                        rt.FillRoundedRectangle(&chip_rr, &br_accent);
                    } else if hovered {
                        rt.FillRoundedRectangle(&chip_rr, &br_raised);
                        rt.DrawRoundedRectangle(&chip_rr, &br_ls, 1.0, None);
                    } else {
                        rt.FillRoundedRectangle(&chip_rr, &br_sunk);
                        rt.DrawRoundedRectangle(&chip_rr, &br_line_soft, 1.0, None);
                    }
                }
                let chip_l = self.make_layout(&it.n.to_string(), "Segoe UI", "en-us", 11.0, 600, chip, chip, false, false, true)?;
                unsafe {
                    chip_l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    chip_l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(
                        Vector2 { X: cx, Y: cy },
                        &chip_l,
                        if st.alt_held || flashing { &br_on_accent } else if hovered { &br_fg } else { &br_fg3 },
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }

                // Right-side original candidate + optional lead-more badge
                let mut right_edge = w_dip - 12.0;
                let show_orig = st.show_original == "always"
                    || (st.show_original == "hover" && hovered);
                if show_orig && !it.text.is_empty() {
                    let max_ow = (w_dip * 0.28).floor();
                    let measured_ow = self.measure_text_w(&it.text, zh_font, "zh-cn", 12.0, 400);
                    let ow = measured_ow.min(max_ow);
                    let ox = right_edge - ow;
                    let ol = self.make_layout(&it.text, zh_font, "zh-cn", 12.0, 400, ow + 1.0, row_h, false, true, false)?;
                    unsafe {
                        ol.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                        rt.DrawTextLayout(
                            Vector2 { X: ox, Y: ry },
                            &ol,
                            if hovered { &br_fg2 } else { &br_fg3 },
                            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                        );
                    }
                    right_edge = ox - 12.0;
                }
                if it.n == 1 && lead_more {
                    let bw = 18.0;
                    let bh = 16.0;
                    let bx = right_edge - bw;
                    let by = ry + (row_h - bh) / 2.0;
                    let brr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: bx,
                            top: by,
                            right: bx + bw,
                            bottom: by + bh,
                        },
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    unsafe { rt.DrawRoundedRectangle(&brr, &br_line_soft, 1.0, None); }
                    let bl = self.make_layout("⋯", "Segoe UI", "en-us", 11.0, 500, bw, bh, false, false, false)?;
                    unsafe {
                        bl.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                        bl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                        rt.DrawTextLayout(Vector2 { X: bx, Y: by }, &bl, &br_fg3, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    }
                    right_edge = bx - 6.0;
                }

                // Translation slot
                let tx = cx + chip + 8.0;
                let tw = (right_edge - tx).max(16.0);
                match it.state.as_str() {
                    "loading" => {
                        if let Some(prev) = it.prev.as_deref() {
                            let pl = self.make_layout(prev, tr_font, tr_loc, fs, pal.bar_weight, tw, row_h, false, true, false)?;
                            unsafe {
                                pl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                                rt.DrawTextLayout(
                                    Vector2 { X: tx, Y: ry },
                                    &pl,
                                    &br_fg_dim,
                                    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                                );
                            }
                        } else {
                            let sw = ((it.text.chars().count().clamp(5, 12)) as f32 * fs * 0.6).min(tw);
                            let srr = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F {
                                    left: tx,
                                    top: ry + (row_h - 7.0) / 2.0,
                                    right: tx + sw,
                                    bottom: ry + (row_h + 7.0) / 2.0,
                                },
                                radiusX: 3.5,
                                radiusY: 3.5,
                            };
                            unsafe { rt.FillRoundedRectangle(&srr, &br_skel); }
                        }
                    }
                    "failed" => {
                        self.draw_icon_alert(rt, tx + 6.0, ry + row_h / 2.0, 5.2, pal.danger);
                        let fl = self.make_layout(&t(lang, "bar.failed"), ui_font, ui_loc, 12.0, 400, tw - 16.0, row_h, false, true, false)?;
                        unsafe {
                            fl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                            rt.DrawTextLayout(
                                Vector2 { X: tx + 16.0, Y: ry },
                                &fl,
                                if quiet { &br_fg3 } else { &br_danger_tx },
                                D2D1_DRAW_TEXT_OPTIONS_NONE,
                            );
                        }
                    }
                    "noEntry" => {
                        let nl = self.make_layout(&t(lang, "bar.noEntry"), ui_font, ui_loc, 12.0, 400, tw, row_h, false, true, false)?;
                        unsafe {
                            nl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                            rt.DrawTextLayout(Vector2 { X: tx, Y: ry }, &nl, &br_fg4, D2D1_DRAW_TEXT_OPTIONS_NONE);
                        }
                    }
                    _ => {
                        let tr = it.translation.as_deref().unwrap_or("");
                        let tl = self.make_layout(tr, tr_font, tr_loc, fs, pal.bar_weight, tw, row_h, false, true, false)?;
                        unsafe {
                            tl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                            rt.DrawTextLayout(
                                Vector2 { X: tx, Y: ry },
                                &tl,
                                if flashing { &br_accent_tx } else { &br_fg },
                                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                            );
                        }
                    }
                }
                ry += row_h + 1.0;
            }

            // Footer divider + content
            let fy = rows_area_h + 1.0;
            unsafe {
                rt.DrawLine(
                    Vector2 { X: 1.0, Y: fy + 0.5 },
                    Vector2 { X: w_dip - 1.0, Y: fy + 0.5 },
                    &br_line_soft,
                    1.0,
                    None,
                );
            }
            if let Some(banner) = st.banner.as_deref() {
                let (key, is_danger, dot_col) = match banner {
                    "offline" => ("bar.status.offlineLong", false, pal.warning),
                    "localOnly" => ("bar.status.localOnlyLong", false, pal.fg3),
                    "failed" => ("bar.status.failedLong", false, pal.warning),
                    "auth" => ("bar.status.authLong", true, pal.danger),
                    "noService" => ("bar.status.noServiceLong", false, pal.fg3),
                    "simulated" => ("bar.status.simulatedLong", false, pal.warning),
                    _ => ("bar.status.ready", false, pal.success),
                };
                if let Ok(br_dot) = unsafe { rt.CreateSolidColorBrush(&c(dot_col), None) } {
                    unsafe {
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 { X: 13.0, Y: fy + footer_h / 2.0 },
                                radiusX: 3.0,
                                radiusY: 3.0,
                            },
                            &br_dot,
                        );
                    }
                }
                let bl = self.make_layout(&t(lang, key), ui_font, ui_loc, 12.0, 400, w_dip - 32.0, footer_h, false, true, false)?;
                unsafe {
                    bl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(
                        Vector2 { X: 21.0, Y: fy },
                        &bl,
                        if is_danger { &br_danger_tx } else { &br_fg3 },
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
            } else {
                unsafe {
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: 13.0, Y: fy + footer_h / 2.0 },
                            radiusX: 3.0,
                            radiusY: 3.0,
                        },
                        &br_success,
                    );
                }
                let pair = format!("中 → {}", target_code(&st.target));
                let pl = self.make_layout(&pair, zh_font, "zh-cn", 12.0, 400, w_dip - 28.0, footer_h, false, false, false)?;
                unsafe {
                    pl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(Vector2 { X: 21.0, Y: fy }, &pl, &br_fg3, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
            }
            Ok(())
        })?;

        Ok((Rendered { px, w: w_px, h: h_px, hits }, lead_truncated))
    }

    fn render_preview(
        &self,
        st: &PanelRenderState,
        item: &DisplayItem,
        scale: f32,
        w_dip: f32,
        fixed_h_dip: Option<f32>,
        scroll_y: f32,
    ) -> windows::core::Result<(Rendered, f32, f32)> {
        let pal = palette(st.dark);
        let lang = resolve_lang(&st.ui_lang);
        let fs = (st.text_size + 1.0).clamp(12.0, 22.0);
        let lh = (fs * 1.45).round();
        let (tr_font, tr_loc) = pick_font(&st.target, false);
        let (ui_font, ui_loc) = pick_font(lang, lang == "zh-CN");
        let zh_font = "Microsoft YaHei UI";
        let failed = item.state == "failed" || item.state == "noEntry";
        let loading = item.state == "loading";
        let body_text = if failed {
            let reason_key = format!(
                "bar.reason.{}",
                item.reason.as_deref().unwrap_or("network")
            );
            t(lang, &reason_key)
        } else if loading {
            item.prev.clone().unwrap_or_default()
        } else {
            item.translation.clone().unwrap_or_default()
        };

        let text_x = 12.0 + 16.0 + 8.0;
        let text_w = (w_dip - text_x - 32.0).max(80.0);
        let body_layout = self.make_layout(
            if body_text.is_empty() { " " } else { &body_text },
            if failed { ui_font } else { tr_font },
            if failed { ui_loc } else { tr_loc },
            if failed { 12.0 } else { fs },
            if failed { 400 } else { pal.bar_weight },
            text_w,
            1000.0,
            true,
            false,
            false,
        )?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { body_layout.GetMetrics(&mut metrics)?; }
        let line_count = metrics.lineCount.max(1) as f32;
        let content_h = if failed {
            22.0 + metrics.height.ceil()
        } else {
            (line_count * lh).max(metrics.height.ceil())
        };
        let natural_body_h = content_h.min(6.0 * lh).ceil() + 4.0;
        let natural_total_h = (10.0 + natural_body_h + 30.0 + 2.0).ceil();
        let h_dip = fixed_h_dip.unwrap_or(natural_total_h).max(76.0).ceil();
        let body_view_h = (h_dip - 42.0).max(20.0);
        let max_scroll = (content_h - body_view_h).max(0.0);
        let clamped_scroll = scroll_y.clamp(0.0, max_scroll);

        let w_px = (w_dip * scale).ceil() as u32;
        let h_px = (h_dip * scale).ceil() as u32;
        let mut hits = Vec::new();
        let bg_col = pal.bar_bg.with_alpha(st.opacity.clamp(0.95, 1.0));

        let px = self.draw_surface(w_px, h_px, scale, |rt| {
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 0.5,
                    top: 0.5,
                    right: w_dip - 0.5,
                    bottom: h_dip - 0.5,
                },
                radiusX: 12.0,
                radiusY: 12.0,
            };
            let br_bg = unsafe { rt.CreateSolidColorBrush(&c(bg_col), None)? };
            let br_bd = unsafe { rt.CreateSolidColorBrush(&c(pal.bar_border), None)? };
            let br_chip_bg = unsafe {
                rt.CreateSolidColorBrush(
                    &c(if failed { pal.danger_soft } else { pal.accent_soft }),
                    None,
                )?
            };
            let br_chip_fg = unsafe {
                rt.CreateSolidColorBrush(
                    &c(if failed { pal.danger_text } else { pal.accent_text }),
                    None,
                )?
            };
            let br_fg = unsafe { rt.CreateSolidColorBrush(&c(if loading { pal.fg.with_alpha(0.45) } else { pal.fg }), None)? };
            let br_fg2 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg2), None)? };
            let br_fg3 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg3), None)? };
            let br_fg4 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg4), None)? };
            let br_ls = unsafe { rt.CreateSolidColorBrush(&c(pal.line_soft), None)? };
            unsafe {
                rt.FillRoundedRectangle(&rr, &br_bg);
                rt.DrawRoundedRectangle(&rr, &br_bd, 1.0, None);
            }

            // Chip
            let chip_rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 12.0, top: 12.0, right: 28.0, bottom: 28.0 },
                radiusX: 4.0,
                radiusY: 4.0,
            };
            unsafe { rt.FillRoundedRectangle(&chip_rr, &br_chip_bg); }
            let cl = self.make_layout(&item.n.to_string(), "Segoe UI", "en-us", 11.0, 600, 16.0, 16.0, false, false, true)?;
            unsafe {
                cl.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                cl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                rt.DrawTextLayout(Vector2 { X: 12.0, Y: 12.0 }, &cl, &br_chip_fg, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }

            // Close button
            hits.push(HitRect { x: w_dip - 26.0, y: 8.0, w: 20.0, h: 20.0, id: HitId::PreviewClose });
            self.draw_icon_close(rt, w_dip - 16.0, 18.0, 4.0, pal.fg4);

            // Clipped body text
            unsafe {
                rt.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: text_x,
                        top: 10.0,
                        right: text_x + text_w,
                        bottom: 10.0 + body_view_h,
                    },
                    windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
            }
            if failed {
                let title_k = if item.state == "failed" { "bar.failed" } else { "bar.noEntry" };
                let tl = self.make_layout(&t(lang, title_k), ui_font, ui_loc, 13.0, 600, text_w, 20.0, false, false, false)?;
                unsafe {
                    rt.DrawTextLayout(Vector2 { X: text_x, Y: 10.0 - clamped_scroll }, &tl, &br_fg, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    rt.DrawTextLayout(Vector2 { X: text_x, Y: 32.0 - clamped_scroll }, &body_layout, &br_fg2, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
            } else if !loading || item.prev.is_some() {
                unsafe {
                    rt.DrawTextLayout(
                        Vector2 { X: text_x, Y: 10.0 - clamped_scroll },
                        &body_layout,
                        &br_fg,
                        D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                    );
                }
            }
            unsafe { rt.PopAxisAlignedClip(); }

            // Footer bar
            let fy = h_dip - 30.0;
            unsafe {
                rt.DrawLine(
                    Vector2 { X: 12.0, Y: fy },
                    Vector2 { X: w_dip - 12.0, Y: fy },
                    &br_ls,
                    1.0,
                    None,
                );
            }
            let ok = item.insertable();
            let mut ax = w_dip - 8.0;
            if item.state == "failed" {
                let lbl = t(lang, "bar.ctx.retry");
                let aw = self.measure_text_w(&lbl, ui_font, ui_loc, 12.0, 500) + 14.0;
                ax -= aw;
                hits.push(HitRect { x: ax, y: fy + 4.0, w: aw, h: 22.0, id: HitId::PreviewRetry(item.n) });
                let al = self.make_layout(&lbl, ui_font, ui_loc, 12.0, 500, aw, 22.0, false, false, false)?;
                unsafe {
                    al.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    al.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(Vector2 { X: ax, Y: fy + 4.0 }, &al, &br_fg2, D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
            } else {
                let copy_lbl = t(lang, "bar.ctx.copy");
                let cw = self.measure_text_w(&copy_lbl, ui_font, ui_loc, 12.0, 500) + 14.0;
                ax -= cw;
                hits.push(HitRect { x: ax, y: fy + 4.0, w: cw, h: 22.0, id: HitId::PreviewCopy(item.n) });
                let cpl = self.make_layout(&copy_lbl, ui_font, ui_loc, 12.0, 500, cw, 22.0, false, false, false)?;
                unsafe {
                    cpl.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    cpl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(
                        Vector2 { X: ax, Y: fy + 4.0 },
                        &cpl,
                        if ok { &br_fg2 } else { &br_fg4 },
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
                ax -= 4.0;
                let ins_lbl = format!("{} Alt+{}", t(lang, "bar.ctx.insert"), item.n);
                let iw = self.measure_text_w(&ins_lbl, ui_font, ui_loc, 12.0, 500) + 14.0;
                ax -= iw;
                hits.push(HitRect { x: ax, y: fy + 4.0, w: iw, h: 22.0, id: HitId::PreviewInsert(item.n) });
                let il = self.make_layout(&ins_lbl, ui_font, ui_loc, 12.0, 500, iw, 22.0, false, false, false)?;
                unsafe {
                    il.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    il.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(
                        Vector2 { X: ax, Y: fy + 4.0 },
                        &il,
                        if ok { &br_fg2 } else { &br_fg4 },
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
            }
            let orig_w = (ax - text_x - 8.0).max(20.0);
            let ol = self.make_layout(&item.text, zh_font, "zh-cn", 12.0, 400, orig_w, 28.0, false, true, false)?;
            unsafe {
                ol.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                rt.DrawTextLayout(Vector2 { X: text_x, Y: fy + 1.0 }, &ol, &br_fg3, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            }
            Ok(())
        })?;

        Ok((Rendered { px, w: w_px, h: h_px, hits }, natural_total_h, max_scroll))
    }

    fn render_menu(
        &self,
        st: &PanelRenderState,
        item: &DisplayItem,
        scale: f32,
        hover_id: HitId,
    ) -> windows::core::Result<Rendered> {
        let pal = palette(st.dark);
        let lang = resolve_lang(&st.ui_lang);
        let (ui_font, ui_loc) = pick_font(lang, lang == "zh-CN");
        let ok = item.insertable();
        let mut entries: Vec<(HitId, String, String, bool)> = vec![
            (HitId::MenuInsert(item.n), t(lang, "bar.ctx.insert"), format!("Alt+{}", item.n), ok),
            (HitId::MenuCopy(item.n), t(lang, "bar.ctx.copy"), format!("Alt+Shift+{}", item.n), ok),
        ];
        if item.state == "failed" {
            entries.push((HitId::MenuRetry(item.n), t(lang, "bar.ctx.retry"), String::new(), true));
        }
        let w_dip = 192.0f32;
        let h_dip = 8.0 + (entries.len() as f32) * 28.0;
        let w_px = (w_dip * scale).ceil() as u32;
        let h_px = (h_dip * scale).ceil() as u32;
        let mut hits = Vec::new();
        let px = self.draw_surface(w_px, h_px, scale, |rt| {
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w_dip - 0.5, bottom: h_dip - 0.5 },
                radiusX: 10.0,
                radiusY: 10.0,
            };
            let br_bg = unsafe { rt.CreateSolidColorBrush(&c(pal.raised), None)? };
            let br_bd = unsafe { rt.CreateSolidColorBrush(&c(pal.bar_border), None)? };
            let br_hover = unsafe { rt.CreateSolidColorBrush(&c(pal.hover), None)? };
            let br_fg = unsafe { rt.CreateSolidColorBrush(&c(pal.fg), None)? };
            let br_fg3 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg3), None)? };
            let br_fg4 = unsafe { rt.CreateSolidColorBrush(&c(pal.fg4), None)? };
            unsafe {
                rt.FillRoundedRectangle(&rr, &br_bg);
                rt.DrawRoundedRectangle(&rr, &br_bd, 1.0, None);
            }
            for (idx, (id, label, hint, enabled)) in entries.iter().enumerate() {
                let y = 4.0 + (idx as f32) * 28.0;
                hits.push(HitRect { x: 4.0, y, w: w_dip - 8.0, h: 28.0, id: *id });
                if hover_id == *id && *enabled {
                    let hrr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: 4.0, top: y, right: w_dip - 4.0, bottom: y + 28.0 },
                        radiusX: 6.0,
                        radiusY: 6.0,
                    };
                    unsafe { rt.FillRoundedRectangle(&hrr, &br_hover); }
                }
                let ll = self.make_layout(label, ui_font, ui_loc, 13.0, 400, 110.0, 28.0, false, false, false)?;
                unsafe {
                    ll.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    rt.DrawTextLayout(
                        Vector2 { X: 12.0, Y: y },
                        &ll,
                        if *enabled { &br_fg } else { &br_fg4 },
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
                if !hint.is_empty() {
                    let hl = self.make_layout(hint, "Segoe UI", "en-us", 11.5, 400, 80.0, 28.0, false, false, true)?;
                    unsafe {
                        hl.SetTextAlignment(windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_TRAILING)?;
                        hl.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                        rt.DrawTextLayout(
                            Vector2 { X: w_dip - 92.0, Y: y },
                            &hl,
                            if *enabled { &br_fg3 } else { &br_fg4 },
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                    }
                }
            }
            Ok(())
        })?;
        Ok(Rendered { px, w: w_px, h: h_px, hits })
    }

    fn render_toast(&self, text: &str, dark: bool, ui_lang: &str, scale: f32) -> windows::core::Result<Rendered> {
        let pal = palette(dark);
        let lang = resolve_lang(ui_lang);
        let (ui_font, ui_loc) = pick_font(lang, lang == "zh-CN");
        let tw = self.measure_text_w(text, ui_font, ui_loc, 12.5, 500).min(360.0);
        let w_dip = (tw + 24.0).ceil();
        let h_dip = 30.0f32;
        let w_px = (w_dip * scale).ceil() as u32;
        let h_px = (h_dip * scale).ceil() as u32;
        let px = self.draw_surface(w_px, h_px, scale, |rt| {
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: 0.5, top: 0.5, right: w_dip - 0.5, bottom: h_dip - 0.5 },
                radiusX: 8.0,
                radiusY: 8.0,
            };
            let br_bg = unsafe { rt.CreateSolidColorBrush(&c(pal.raised), None)? };
            let br_bd = unsafe { rt.CreateSolidColorBrush(&c(pal.bar_border), None)? };
            let br_fg = unsafe { rt.CreateSolidColorBrush(&c(pal.fg), None)? };
            unsafe {
                rt.FillRoundedRectangle(&rr, &br_bg);
                rt.DrawRoundedRectangle(&rr, &br_bd, 1.0, None);
            }
            let l = self.make_layout(text, ui_font, ui_loc, 12.5, 500, tw + 4.0, h_dip, false, true, false)?;
            unsafe {
                l.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                rt.DrawTextLayout(Vector2 { X: 12.0, Y: 0.0 }, &l, &br_fg, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            }
            Ok(())
        })?;
        Ok(Rendered { px, w: w_px, h: h_px, hits: vec![] })
    }

    fn draw_surface<F>(&self, w_px: u32, h_px: u32, scale: f32, draw: F) -> windows::core::Result<Vec<u8>>
    where
        F: FnOnce(&ID2D1RenderTarget) -> windows::core::Result<()>,
    {
        unsafe {
            let bmp = self.wic.CreateBitmap(w_px.max(1), h_px.max(1), &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnDemand)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0 * scale,
                dpiY: 96.0 * scale,
                ..Default::default()
            };
            let rt: ID2D1RenderTarget = self.d2d.CreateWicBitmapRenderTarget(&bmp, &props)?;
            rt.SetTextAntialiasMode(
                windows::Win32::Graphics::Direct2D::D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
            );
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            draw(&rt)?;
            rt.EndDraw(None, None)?;
            let mut px = vec![0u8; (w_px.max(1) as usize) * (h_px.max(1) as usize) * 4];
            bmp.CopyPixels(std::ptr::null(), w_px.max(1) * 4, &mut px)?;
            Ok(px)
        }
    }
}

fn present_layered(hwnd: HWND, x: i32, y: i32, r: &Rendered) {
    let w = r.w as i32;
    let h = r.h as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        if let Ok(dib) = CreateDIBSection(Some(mem), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            if !bits.is_null() {
                std::ptr::copy_nonoverlapping(r.px.as_ptr(), bits as *mut u8, r.px.len());
                let old: HGDIOBJ = SelectObject(mem, HGDIOBJ(dib.0));
                let blend = BLENDFUNCTION {
                    BlendOp: 0,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: 1,
                };
                let ulw = UpdateLayeredWindow(
                    hwnd,
                    Some(screen),
                    Some(&POINT { x, y }),
                    Some(&SIZE { cx: w, cy: h }),
                    Some(mem),
                    Some(&POINT { x: 0, y: 0 }),
                    Default::default(),
                    Some(&blend),
                    ULW_ALPHA,
                );
                if let Err(e) = ulw {
                    crate::log::error(format!("UpdateLayeredWindow failed ({w}x{h} at {x},{y}): {e}"));
                }
                SelectObject(mem, old);
            }
            let _ = DeleteObject(HGDIOBJ(dib.0));
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        let swp = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
        );
        if let Err(e) = swp {
            crate::log::error(format!("SetWindowPos failed: {e}"));
        }
    }
}

pub fn save_bgra_png(path: &str, px: &[u8], w: u32, h: u32) {
    let mut rgba = vec![0u8; px.len()];
    for (o, i) in rgba.chunks_mut(4).zip(px.chunks(4)) {
        let a = i[3] as f32;
        let un = |v: u8| {
            if a == 0.0 {
                0
            } else {
                ((v as f32) * 255.0 / a).round().min(255.0) as u8
            }
        };
        o.copy_from_slice(&[un(i[2]), un(i[1]), un(i[0]), i[3]]);
    }
    if let Ok(f) = std::fs::File::create(path) {
        let mut e = png::Encoder::new(std::io::BufWriter::new(f), w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        if let Ok(mut wtr) = e.write_header() {
            let _ = wtr.write_image_data(&rgba);
        }
    }
}

/// Renders demo screenshots (light + dark Panel + LeadPreview + RowMenu) for visual verification.
pub fn render_demo_pngs(out_dir: &std::path::Path) -> Result<(), String> {
    let _ = std::fs::create_dir_all(out_dir);
    let eng = D2dEngine::new().map_err(|e| e.to_string())?;
    for (name, dark, lang, target) in [
        ("panel-light.png", false, "zh-CN", "en"),
        ("panel-dark.png", true, "zh-CN", "en"),
    ] {
        let st = PanelRenderState {
            visible: true,
            dark,
            ui_lang: lang.into(),
            target: target.into(),
            text_size: 13.0,
            opacity: 1.0,
            show_original: "always".into(),
            lead_mode: "auto".into(),
            items: vec![
                DisplayItem {
                    n: 1,
                    text: "我们明天下午三点在会议室讨论这个问题请大家提前准备好上周的数据".into(),
                    state: "done".into(),
                    translation: Some("We'll discuss this in the meeting room at 3 p.m. tomorrow — please have last week's figures ready beforehand.".into()),
                    ..Default::default()
                },
                DisplayItem { n: 2, text: "我们明天".into(), state: "done".into(), translation: Some("We, tomorrow".into()), ..Default::default() },
                DisplayItem { n: 3, text: "我们".into(), state: "done".into(), translation: Some("we".into()), ..Default::default() },
                DisplayItem { n: 4, text: "试剑".into(), state: "loading".into(), ..Default::default() },
                DisplayItem { n: 5, text: "失败示例".into(), state: "failed".into(), reason: Some("network".into()), ..Default::default() },
            ],
            ..Default::default()
        };
        let mut grown = 0.0;
        let (p, trunc) = eng.render_panel(&st, 2.0, Some(2), None, &mut grown).map_err(|e| e.to_string())?;
        save_bgra_png(&out_dir.join(name).to_string_lossy(), &p.px, p.w, p.h);
        let (pv, _, _) = eng.render_preview(&st, &st.items[0], 2.0, 380.0, None, 0.0).map_err(|e| e.to_string())?;
        let pv_name = name.replace("panel-", "preview-");
        save_bgra_png(&out_dir.join(pv_name).to_string_lossy(), &pv.px, pv.w, pv.h);
        let mn = eng.render_menu(&st, &st.items[4], 2.0, HitId::MenuRetry(5)).map_err(|e| e.to_string())?;
        let mn_name = name.replace("panel-", "menu-");
        save_bgra_png(&out_dir.join(mn_name).to_string_lossy(), &mn.px, mn.w, mn.h);
        let _ = trunc;
    }
    Ok(())
}

// --- Interactive UI Thread ---

struct UiState {
    shared: Arc<Mutex<PanelRenderState>>,
    actions: Sender<UiAction>,
    eng: D2dEngine,
    panel_hwnd: HWND,
    preview_hwnd: HWND,
    menu_hwnd: HWND,
    toast_hwnd: HWND,
    last_comp: u64,
    grown_w: f32,
    hover_row: Option<usize>,
    ctx_row: Option<usize>,
    menu_hover: HitId,
    panel_hits: Vec<HitRect>,
    preview_hits: Vec<HitRect>,
    menu_hits: Vec<HitRect>,
    panel_scale: f32,
    preview_scale: f32,
    menu_scale: f32,
    preview_scroll: f32,
    preview_max_scroll: f32,
    panel_rect: Rect,
}

thread_local! {
    static UI: std::cell::RefCell<Option<UiState>> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn ui_wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_APP_UPDATE => {
            redraw_all();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lp.0 as i16) as f32;
            let y = ((lp.0 >> 16) as i16) as f32;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: h,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            handle_hover(h, x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            handle_leave(h);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lp.0 as i16) as f32;
            let y = ((lp.0 >> 16) as i16) as f32;
            handle_click(h, x, y);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lp.0 as i16) as f32;
            let y = ((lp.0 >> 16) as i16) as f32;
            handle_rclick(h, x, y);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) as i16) as f32;
            handle_wheel(h, delta);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

fn find_hit(hits: &[HitRect], scale: f32, px: f32, py: f32) -> HitId {
    let dx = px / scale.max(1.0);
    let dy = py / scale.max(1.0);
    hits.iter()
        .find(|r| r.contains(dx, dy))
        .map(|r| r.id)
        .unwrap_or(HitId::None)
}

fn handle_hover(h: HWND, px: f32, py: f32) {
    let need_redraw = UI.with(|cell| {
        let mut opt = cell.borrow_mut();
        let Some(u) = opt.as_mut() else { return false };
        if h == u.panel_hwnd {
            let next = match find_hit(&u.panel_hits, u.panel_scale, px, py) {
                HitId::Row(n) => Some(n),
                _ => None,
            };
            if next != u.hover_row {
                u.hover_row = next;
                return true;
            }
        } else if h == u.menu_hwnd {
            let next = find_hit(&u.menu_hits, u.menu_scale, px, py);
            if next != u.menu_hover {
                u.menu_hover = next;
                return true;
            }
        }
        false
    });
    if need_redraw {
        redraw_all();
    }
}

fn handle_leave(h: HWND) {
    let need_redraw = UI.with(|cell| {
        let mut opt = cell.borrow_mut();
        let Some(u) = opt.as_mut() else { return false };
        if h == u.panel_hwnd && u.hover_row.is_some() {
            u.hover_row = None;
            return true;
        }
        if h == u.menu_hwnd && u.menu_hover != HitId::None {
            u.menu_hover = HitId::None;
            return true;
        }
        false
    });
    if need_redraw {
        redraw_all();
    }
}

fn handle_wheel(h: HWND, delta: f32) {
    let need_redraw = UI.with(|cell| {
        let mut opt = cell.borrow_mut();
        let Some(u) = opt.as_mut() else { return false };
        if h == u.preview_hwnd && u.preview_max_scroll > 0.0 {
            let next = (u.preview_scroll - delta * 0.4).clamp(0.0, u.preview_max_scroll);
            if (next - u.preview_scroll).abs() > 0.5 {
                u.preview_scroll = next;
                return true;
            }
        }
        false
    });
    if need_redraw {
        redraw_all();
    }
}

fn handle_click(h: HWND, px: f32, py: f32) {
    let mut act: Option<UiAction> = None;
    let mut hide_menu = false;
    UI.with(|cell| {
        let mut opt = cell.borrow_mut();
        let Some(u) = opt.as_mut() else { return };
        let st = u.shared.lock().clone();
        if h == u.panel_hwnd {
            hide_menu = u.ctx_row.take().is_some();
            if let HitId::Row(n) = find_hit(&u.panel_hits, u.panel_scale, px, py) {
                if let Some(it) = st.items.iter().find(|i| i.n == n) {
                    act = Some(if it.state == "failed" {
                        UiAction::Retry { gen: st.gen, n }
                    } else {
                        UiAction::Insert { gen: st.gen, n }
                    });
                }
            }
        } else if h == u.preview_hwnd {
            match find_hit(&u.preview_hits, u.preview_scale, px, py) {
                HitId::PreviewClose => act = Some(UiAction::CollapsePreview),
                HitId::PreviewInsert(n) => act = Some(UiAction::Insert { gen: st.gen, n }),
                HitId::PreviewCopy(n) => act = Some(UiAction::Copy { gen: st.gen, n }),
                HitId::PreviewRetry(n) => act = Some(UiAction::Retry { gen: st.gen, n }),
                _ => {}
            }
        } else if h == u.menu_hwnd {
            hide_menu = true;
            u.ctx_row = None;
            match find_hit(&u.menu_hits, u.menu_scale, px, py) {
                HitId::MenuInsert(n) => act = Some(UiAction::Insert { gen: st.gen, n }),
                HitId::MenuCopy(n) => act = Some(UiAction::Copy { gen: st.gen, n }),
                HitId::MenuRetry(n) => act = Some(UiAction::Retry { gen: st.gen, n }),
                _ => {}
            }
        }
        if hide_menu {
            unsafe { let _ = ShowWindow(u.menu_hwnd, SW_HIDE); }
        }
        if let Some(a) = act {
            let _ = u.actions.send(a);
        }
    });
    if hide_menu {
        redraw_all();
    }
}

fn handle_rclick(h: HWND, px: f32, py: f32) {
    let mut show_menu = false;
    UI.with(|cell| {
        let mut opt = cell.borrow_mut();
        let Some(u) = opt.as_mut() else { return };
        if h == u.panel_hwnd {
            if let HitId::Row(n) = find_hit(&u.panel_hits, u.panel_scale, px, py) {
                u.ctx_row = Some(n);
                u.menu_hover = HitId::None;
                show_menu = true;
                let st = u.shared.lock().clone();
                if let Some(item) = st.items.iter().find(|i| i.n == n) {
                    if let Ok(r) = u.eng.render_menu(&st, item, u.panel_scale, HitId::None) {
                        u.menu_scale = u.panel_scale;
                        u.menu_hits = r.hits.clone();
                        let mx = (u.panel_rect.x as i32) + (px as i32);
                        let my = (u.panel_rect.y as i32) + (py as i32);
                        present_layered(u.menu_hwnd, mx, my, &r);
                    }
                }
            }
        }
    });
    if show_menu {
        redraw_all();
    }
}

fn redraw_all() {
    UI.with(|cell| {
        let mut opt = cell.borrow_mut();
        let Some(u) = opt.as_mut() else { return };
        let mut st = u.shared.lock().clone();
        if st.preview_scroll_delta != 0 {
            u.preview_scroll = (u.preview_scroll + (st.preview_scroll_delta as f32) * 56.0)
                .clamp(0.0, u.preview_max_scroll);
            u.shared.lock().preview_scroll_delta = 0;
            st.preview_scroll_delta = 0;
        }
        if st.composition != u.last_comp {
            u.last_comp = st.composition;
            u.grown_w = 0.0;
            u.hover_row = None;
            u.ctx_row = None;
            u.preview_scroll = 0.0;
            unsafe { let _ = ShowWindow(u.menu_hwnd, SW_HIDE); }
        }
        if !st.visible || (st.items.is_empty() && !st.paused && st.banner.as_deref() != Some("paused")) {
            unsafe {
                let _ = ShowWindow(u.panel_hwnd, SW_HIDE);
                let _ = ShowWindow(u.preview_hwnd, SW_HIDE);
                let _ = ShowWindow(u.menu_hwnd, SW_HIDE);
            }
            if let Some(ref nt) = st.notice_text {
                let mon = crate::win::monitor_at_cursor();
                if let Ok(tr) = u.eng.render_toast(nt, st.dark, &st.ui_lang, mon.scale as f32) {
                    let tx = (mon.work.x + (mon.work.w - tr.w as f64) / 2.0) as i32;
                    let ty = (mon.work.b() - tr.h as f64 - 48.0 * mon.scale) as i32;
                    present_layered(u.toast_hwnd, tx, ty, &tr);
                }
            } else {
                unsafe { let _ = ShowWindow(u.toast_hwnd, SW_HIDE); }
            }
            return;
        }
        let Some(bar) = st.bar else { return };
        let mon = crate::win::monitor_for(&bar);
        let k = mon.scale as f32;
        u.panel_scale = k;
        let (rendered, lead_truncated) =
            match u.eng.render_panel(&st, k, u.hover_row, u.ctx_row, &mut u.grown_w) {
                Ok(x) => x,
                Err(e) => {
                    crate::log::error(format!("render_panel failed: {e}"));
                    return;
                }
            };
        let p = layout::place_panel(&PanelInput {
            work: mon.work,
            bar,
            canvas: st.canvas,
            caret: st.caret,
            clickable: st.clickable,
            w: rendered.w as f64,
            h: rendered.h as f64,
            offset_x: (st.offset_x * mon.scale).round(),
            offset_y: (st.offset_y * mon.scale).round(),
            scale: mon.scale,
        });
        u.panel_hits = rendered.hits.clone();
        u.panel_rect = Rect::new(p.x, p.y, rendered.w as f64, rendered.h as f64);
        present_layered(u.panel_hwnd, p.x as i32, p.y as i32, &rendered);

        // Toast notice
        if let Some(ref nt) = st.notice_text {
            if let Ok(tr) = u.eng.render_toast(nt, st.dark, &st.ui_lang, k) {
                let tx = (p.x + (rendered.w as f64 - tr.w as f64) / 2.0) as i32;
                let ty = (p.y - tr.h as f64 - 6.0 * mon.scale) as i32;
                present_layered(u.toast_hwnd, tx, ty.max(mon.work.y as i32 + 4), &tr);
            }
        } else {
            unsafe { let _ = ShowWindow(u.toast_hwnd, SW_HIDE); }
        }

        // LeadPreview
        let target_n = u.hover_row.or(st.preview_kb_n).unwrap_or(1);
        let preview_item = st.items.iter().find(|i| i.n == target_n);
        let hover_eligible = u.hover_row.is_some()
            && preview_item
                .map(|it| it.state == "failed" || it.state == "noEntry" || (it.n == 1 && lead_truncated))
                .unwrap_or(false);
        let wanted = !st.paused
            && st.lead_mode != "off"
            && preview_item.is_some()
            && ((st.lead_mode == "auto" && lead_truncated && !st.preview_collapsed)
                || st.preview_requested
                || st.preview_kb_n.is_some()
                || hover_eligible);
        if wanted {
            let item = preview_item.unwrap();
            let pw_dip = 380.0f32;
            if let Ok((_, need_h_dip, _)) = u.eng.render_preview(&st, item, k, pw_dip, None, 0.0) {
                let mut avoid = vec![bar, p.band];
                if st.clickable {
                    if let Some(cv) = st.canvas {
                        avoid.push(cv);
                    }
                }
                let line_h = ((st.text_size + 1.0) * 1.45).round() as f64;
                let pl = layout::place_preview(&PreviewInput {
                    work: mon.work,
                    panel: u.panel_rect,
                    avoid,
                    stack: p.dir,
                    width: (pw_dip as f64) * mon.scale,
                    need_h: (need_h_dip as f64) * mon.scale,
                    min_h: (30.0 + 2.0 * line_h + 16.0) * mon.scale,
                    requested: st.preview_requested || st.preview_kb_n.is_some(),
                    margin: (8.0 * mon.scale).round(),
                    gap: (6.0 * mon.scale).round(),
                });
                if pl.kind != Kind::None {
                    let final_w_dip = (pl.rect.w / mon.scale).round() as f32;
                    let final_h_dip = (pl.rect.h / mon.scale).round() as f32;
                    if let Ok((pr, _, max_s)) = u.eng.render_preview(
                        &st,
                        item,
                        k,
                        final_w_dip,
                        Some(final_h_dip),
                        u.preview_scroll,
                    ) {
                        u.preview_scale = k;
                        u.preview_hits = pr.hits.clone();
                        u.preview_max_scroll = max_s;
                        present_layered(u.preview_hwnd, pl.rect.x as i32, pl.rect.y as i32, &pr);
                    }
                } else {
                    unsafe { let _ = ShowWindow(u.preview_hwnd, SW_HIDE); }
                }
            }
        } else {
            unsafe {
                let _ = ShowWindow(u.preview_hwnd, SW_HIDE);
            }
        }
    });
}

pub struct PanelHandle {
    shared: Arc<Mutex<PanelRenderState>>,
    tid: u32,
    anchor_hwnd: isize,
}

impl PanelHandle {
    pub fn spawn(actions: Sender<UiAction>) -> Self {
        let shared = Arc::new(Mutex::new(PanelRenderState::default()));
        let sh_bg = shared.clone();
        let (tx_ready, rx_ready) = std::sync::mpsc::channel::<(u32, isize)>();
        std::thread::Builder::new()
            .name("panel-d2d".into())
            .spawn(move || unsafe {
                let tid = windows::Win32::System::Threading::GetCurrentThreadId();
                let inst = GetModuleHandleW(None).unwrap_or_default();
                let cls_name = crate::win::wide("TranslatePanelD2D");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(ui_wndproc),
                    hInstance: inst.into(),
                    lpszClassName: PCWSTR(cls_name.as_ptr()),
                    ..Default::default()
                };
                RegisterClassW(&wc);
                let mk = || {
                    CreateWindowExW(
                        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                        PCWSTR(cls_name.as_ptr()),
                        PCWSTR::null(),
                        WS_POPUP,
                        0,
                        0,
                        10,
                        10,
                        None,
                        None,
                        Some(inst.into()),
                        None,
                    )
                    .unwrap_or_default()
                };
                let panel_hwnd = mk();
                let preview_hwnd = mk();
                let menu_hwnd = mk();
                let toast_hwnd = mk();
                let eng = D2dEngine::new().expect("init Direct2D/DirectWrite");
                UI.with(|cell| {
                    *cell.borrow_mut() = Some(UiState {
                        shared: sh_bg,
                        actions,
                        eng,
                        panel_hwnd,
                        preview_hwnd,
                        menu_hwnd,
                        toast_hwnd,
                        last_comp: 0,
                        grown_w: 0.0,
                        hover_row: None,
                        ctx_row: None,
                        menu_hover: HitId::None,
                        panel_hits: vec![],
                        preview_hits: vec![],
                        menu_hits: vec![],
                        panel_scale: 1.0,
                        preview_scale: 1.0,
                        menu_scale: 1.0,
                        preview_scroll: 0.0,
                        preview_max_scroll: 0.0,
                        panel_rect: Rect::default(),
                    });
                });
                let _ = tx_ready.send((tid, panel_hwnd.0 as isize));
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                UI.with(|cell| {
                    if let Some(u) = cell.borrow_mut().take() {
                        let _ = DestroyWindow(u.toast_hwnd);
                        let _ = DestroyWindow(u.menu_hwnd);
                        let _ = DestroyWindow(u.preview_hwnd);
                        let _ = DestroyWindow(u.panel_hwnd);
                    }
                });
            })
            .expect("spawn panel-d2d");
        let (tid, anchor_hwnd) = rx_ready.recv().expect("panel thread ready");
        PanelHandle {
            shared,
            tid,
            anchor_hwnd,
        }
    }

    pub fn update<F: FnOnce(&mut PanelRenderState)>(&self, f: F) {
        {
            let mut g = self.shared.lock();
            f(&mut g);
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.anchor_hwnd as _)),
                WM_APP_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub fn stop(&self) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                self.tid,
                WM_QUIT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}
