//! Offline built-in Windows OCR powered by `Windows.Media.Ocr.OcrEngine`.
//! Zero external executables, zero extra DLLs, zero idle RAM.
//! Preprocesses crops (ClearType-neutral grayscale, dark-mode auto-inversion, 2× bilinear upscale
//! for small/medium regions) and compares installed `en` vs `zh` recognizers so pure English text
//! routes cleanly to `en-US` instead of accumulating hallucinated CJK characters.

use std::time::Instant;
use translate_shared::ocr_text::join_ocr_lines;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

fn is_han(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}')
}

fn is_cjk_script(ch: char) -> bool {
    is_han(ch) || matches!(ch, '\u{3040}'..='\u{30FF}')
}

fn is_cjk(ch: char) -> bool {
    is_cjk_script(ch)
        || matches!(ch, '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FFEF}')
}

/// Characters that `zh-Hans-CN` OCR frequently hallucinates when reading Latin glyphs/symbols.
fn is_ocr_artifact_char(ch: char) -> bool {
    matches!(
        ch,
        '「' | '」'
            | '『'
            | '』'
            | '〔'
            | '〕'
            | '【'
            | '】'
            | '《'
            | '》'
            | '〈'
            | '〉'
            | '¥'
            | '￥'
            | 'ß'
            | '．'
            | '：'
            | '；'
            | '（'
            | '）'
            | '％'
            | '凵'
            | '彐'
            | '丨'
            | '丿'
            | '丶'
            | '乙'
            | '口'
            | '一'
            | '艹'
            | '氵'
            | '钅'
            | '犭'
            | '厂'
            | '尸'
            | '卜'
    )
}

/// Windows Chinese OCR inserts single spaces between adjacent CJK glyphs.
/// Strip spaces only when both neighbors are CJK/CJK-punctuation, keeping English word spaces intact.
fn clean_cjk_spaces(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == ' ' && i > 0 && i + 1 < chars.len() {
            let prev = chars[i - 1];
            let next = chars[i + 1];
            if is_cjk(prev) && is_cjk(next) {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// Convert to grayscale (removes ClearType RGB subpixel fringes), auto-invert dark backgrounds
/// so dark-mode IDE/terminal text becomes dark-on-light, and 2× bilinearly upscale small/medium
/// crops so Windows.Media.Ocr reads 12–20px UI/PDF fonts accurately.
fn prepare_bgra(width: u32, height: u32, bgra: &[u8], max_dim: u32) -> (u32, u32, Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    let px_count = w * h;
    let mut gray = vec![255u8; px_count];
    for i in 0..px_count {
        let p = i * 4;
        gray[i] = ((bgra[p + 2] as u32 * 299 + bgra[p + 1] as u32 * 587 + bgra[p] as u32 * 114)
            / 1000) as u8;
    }

    let step = (px_count / 2000).max(1);
    let mut sum = 0u64;
    let mut cnt = 0u64;
    for i in (0..px_count).step_by(step) {
        sum += gray[i] as u64;
        cnt += 1;
    }
    if cnt > 0 && (sum / cnt) < 115 {
        for l in &mut gray {
            *l = 255 - *l;
        }
    }

    let upscale = width <= 1600
        && height <= 900
        && (width < 1200 || height < 450)
        && width.saturating_mul(2) <= max_dim
        && height.saturating_mul(2) <= max_dim;

    if !upscale {
        let mut out = vec![255u8; px_count * 4];
        for i in 0..px_count {
            let l = gray[i];
            let p = i * 4;
            out[p] = l;
            out[p + 1] = l;
            out[p + 2] = l;
        }
        return (width, height, out);
    }

    let nw = w * 2;
    let nh = h * 2;
    let mut out = vec![255u8; nw * nh * 4];
    for y in 0..nh {
        let fy = ((y as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (h - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let wy = fy - y0 as f32;
        let wy0 = 1.0 - wy;
        for x in 0..nw {
            let fx = ((x as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (w - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let wx = fx - x0 as f32;
            let wx0 = 1.0 - wx;
            let v0 = gray[y0 * w + x0] as f32 * wx0 + gray[y0 * w + x1] as f32 * wx;
            let v1 = gray[y1 * w + x0] as f32 * wx0 + gray[y1 * w + x1] as f32 * wx;
            let l = (v0 * wy0 + v1 * wy).round().clamp(0.0, 255.0) as u8;
            let di = (y * nw + x) * 4;
            out[di] = l;
            out[di + 1] = l;
            out[di + 2] = l;
        }
    }
    (nw as u32, nh as u32, out)
}

fn run_engine(engine: &OcrEngine, bitmap: &SoftwareBitmap) -> Result<String, String> {
    let op = engine
        .RecognizeAsync(bitmap)
        .map_err(|e| format!("RecognizeAsync failed: {e}"))?;
    let result = op.join().map_err(|e| format!("OCR failed: {e}"))?;
    let lines = result.Lines().map_err(|e| format!("Lines failed: {e}"))?;
    let mut out = Vec::new();
    let count = lines.Size().unwrap_or(0);
    for i in 0..count {
        if let Ok(line) = lines.GetAt(i) {
            if let Ok(txt) = line.Text() {
                let s = clean_cjk_spaces(txt.to_string().trim());
                if !s.is_empty() {
                    out.push(s);
                }
            }
        }
    }
    Ok(join_ocr_lines(&out, false))
}

struct TextStats {
    cjk: usize,
    cjk_max_run: usize,
    cjk_runs_3: usize,
    latin: usize,
    lower: usize,
    alnum: usize,
    words: usize,
    max_word: usize,
    artifacts: usize,
    flanked_short_cjk: usize,
}

fn analyze(text: &str) -> TextStats {
    let chars: Vec<char> = text.chars().collect();
    let mut s = TextStats {
        cjk: 0,
        cjk_max_run: 0,
        cjk_runs_3: 0,
        latin: 0,
        lower: 0,
        alnum: 0,
        words: 0,
        max_word: 0,
        artifacts: 0,
        flanked_short_cjk: 0,
    };

    let mut cur_cjk = 0usize;
    let mut cur_word = 0usize;
    for (i, &ch) in chars.iter().enumerate() {
        if is_cjk_script(ch) {
            s.cjk += 1;
            cur_cjk += 1;
            if cur_cjk > s.cjk_max_run {
                s.cjk_max_run = cur_cjk;
            }
        } else {
            if cur_cjk >= 3 {
                s.cjk_runs_3 += 1;
            }
            cur_cjk = 0;
        }

        if ch.is_ascii_alphabetic() {
            s.latin += 1;
            s.alnum += 1;
            if ch.is_ascii_lowercase() {
                s.lower += 1;
            }
            cur_word += 1;
            if cur_word > s.max_word {
                s.max_word = cur_word;
            }
        } else {
            if ch.is_ascii_digit() {
                s.alnum += 1;
            }
            if cur_word >= 2 {
                s.words += 1;
            }
            cur_word = 0;
        }

        if is_ocr_artifact_char(ch) {
            let near_ascii_l = i > 0
                && (chars[i - 1].is_ascii_alphanumeric()
                    || (chars[i - 1] == ' ' && i >= 2 && chars[i - 2].is_ascii_alphanumeric()));
            let near_ascii_r = i + 1 < chars.len()
                && (chars[i + 1].is_ascii_alphanumeric()
                    || (chars[i + 1] == ' '
                        && i + 2 < chars.len()
                        && chars[i + 2].is_ascii_alphanumeric()));
            if near_ascii_l || near_ascii_r {
                s.artifacts += 1;
            }
        }
    }
    if cur_cjk >= 3 {
        s.cjk_runs_3 += 1;
    }
    if cur_word >= 2 {
        s.words += 1;
    }

    // Count isolated single CJK glyphs wedged between short ASCII fragments (e.g. "d 已 m", "t 儲 t").
    let mut i = 0;
    while i < chars.len() {
        if is_cjk_script(chars[i]) {
            let prev_is_cjk = i > 0 && is_cjk_script(chars[i - 1]);
            let next_is_cjk = i + 1 < chars.len() && is_cjk_script(chars[i + 1]);
            if !prev_is_cjk && !next_is_cjk {
                let mut l = i;
                while l > 0 && chars[l - 1] == ' ' {
                    l -= 1;
                }
                let mut r = i + 1;
                while r < chars.len() && chars[r] == ' ' {
                    r += 1;
                }
                if l > 0
                    && r < chars.len()
                    && chars[l - 1].is_ascii_alphanumeric()
                    && chars[r].is_ascii_alphanumeric()
                {
                    let mut wl = l;
                    while wl > 0 && chars[wl - 1].is_ascii_alphanumeric() {
                        wl -= 1;
                    }
                    let mut wr = r;
                    while wr < chars.len() && chars[wr].is_ascii_alphanumeric() {
                        wr += 1;
                    }
                    if (l - wl) <= 2 || (wr - r) <= 2 {
                        s.flanked_short_cjk += 1;
                    }
                }
            }
        }
        i += 1;
    }
    s
}

/// Choose between `zh-Hans-CN` and `en-US` OCR results:
/// - Pure English (even with heavy CJK hallucinations from `zh-Hans-CN`) picks `en-US`.
/// - Pure Chinese and real mixed CJK+English keep `zh-Hans-CN`.
fn pick_best_ocr(ztext: String, ztag: &str, etext: String, etag: &str) -> (String, String) {
    let zt = ztext.trim();
    let et = etext.trim();
    if zt.is_empty() {
        return (etext, etag.to_string());
    }
    if et.is_empty() {
        return (ztext, ztag.to_string());
    }

    let zs = analyze(zt);
    let es = analyze(et);
    let en_gain = es.latin.saturating_sub(zs.latin);

    // 1. No CJK characters from zh engine: prefer en-US unless it dropped most content.
    if zs.cjk == 0 && es.alnum * 2 >= zs.alnum {
        return (etext, etag.to_string());
    }

    // 2. Pure English misread as CJK by zh engine: en-US recovers >= as many ASCII letters
    //    as the CJK characters zh claimed existed (real mixed ZH+EN keeps zh because en_gain < z_cjk).
    let en_looks_real = es.latin >= 4 && (zs.latin > 0 || (es.max_word >= 4 && es.lower * 2 >= es.latin));
    if en_looks_real
        && (en_gain >= zs.cjk
            || (es.words >= 4 && zs.cjk_runs_3 == 0 && en_gain * 4 >= zs.cjk * 3))
    {
        return (etext, etag.to_string());
    }

    // 3. Code / dense English where zh engine emits fullwidth/radical artifacts instead of ASCII.
    if zs.cjk_runs_3 == 0 && es.words >= 2 && zs.artifacts >= 2 && zs.cjk * 3 <= es.latin {
        return (etext, etag.to_string());
    }

    // 4. One or two stray isolated CJK hallucinations inside an otherwise clean English line.
    if zs.cjk <= 2
        && zs.cjk_max_run == 1
        && es.latin >= 4
        && zs.latin >= zs.cjk * 3
        && (en_gain >= 1 || zs.artifacts >= 1 || zs.flanked_short_cjk >= 1)
    {
        return (etext, etag.to_string());
    }

    (ztext, ztag.to_string())
}

fn find_lang_engine(prefixes: &[&str]) -> Option<(String, OcrEngine)> {
    let langs = OcrEngine::AvailableRecognizerLanguages().ok()?;
    let n = langs.Size().ok()?;
    for pref in prefixes {
        for i in 0..n {
            let Ok(lang) = langs.GetAt(i) else { continue };
            let tag = lang.LanguageTag().map(|h| h.to_string()).unwrap_or_default();
            if tag.to_ascii_lowercase().starts_with(&pref.to_ascii_lowercase()) {
                if let Ok(eng) = OcrEngine::TryCreateFromLanguage(&lang) {
                    return Some((tag, eng));
                }
            }
        }
    }
    None
}

pub fn recognize_bgra(
    width: u32,
    height: u32,
    bgra: &[u8],
    prefer_zh: bool,
) -> Result<(String, String, u64), String> {
    let t0 = Instant::now();
    if width == 0 || height == 0 || bgra.len() < (width as usize) * (height as usize) * 4 {
        return Err(if prefer_zh {
            "截图数据无效".into()
        } else {
            "Invalid screenshot buffer".into()
        });
    }
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }

    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096);
    let (uw, uh, prep_buf) = prepare_bgra(width, height, bgra, max_dim);
    let writer = DataWriter::new().map_err(|e| format!("DataWriter failed: {e}"))?;
    writer
        .WriteBytes(&prep_buf)
        .map_err(|e| format!("WriteBytes failed: {e}"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| format!("DetachBuffer failed: {e}"))?;

    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        uw as i32,
        uh as i32,
    )
    .map_err(|e| format!("CreateCopyFromBuffer failed: {e}"))?;

    let zh_eng = find_lang_engine(&["zh-hans", "zh-cn", "zh"]);
    let en_eng = find_lang_engine(&["en-us", "en"]);

    let (text, tag) = match (zh_eng, en_eng) {
        (Some((ztag, z)), Some((etag, e))) => {
            let ztext = run_engine(&z, &bitmap)?;
            let etext = run_engine(&e, &bitmap)?;
            pick_best_ocr(ztext, &ztag, etext, &etag)
        }
        (Some((ztag, z)), None) => (run_engine(&z, &bitmap)?, ztag),
        (None, Some((etag, e))) => (run_engine(&e, &bitmap)?, etag),
        (None, None) => {
            if let Ok(eng) = OcrEngine::TryCreateFromUserProfileLanguages() {
                let tag = eng
                    .RecognizerLanguage()
                    .and_then(|l| l.LanguageTag())
                    .map(|h| h.to_string())
                    .unwrap_or_else(|_| "auto".into());
                (run_engine(&eng, &bitmap)?, tag)
            } else {
                let lang = Language::CreateLanguage(&windows::core::HSTRING::from("en-US"))
                    .map_err(|e| format!("Language error: {e}"))?;
                let eng = OcrEngine::TryCreateFromLanguage(&lang).map_err(|e| {
                    if prefer_zh {
                        format!("系统未安装可用 OCR 语言包：{e}")
                    } else {
                        format!("No Windows OCR language pack installed: {e}")
                    }
                })?;
                (run_engine(&eng, &bitmap)?, "en-US".into())
            }
        }
    };

    let ms = t0.elapsed().as_millis() as u64;
    Ok((text, tag, ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::wide;
    use std::ffi::c_void;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC,
        DeleteObject, FillRect, GetDC, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TextOutW,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, TRANSPARENT,
    };

    fn render_lines_bgra(w: i32, h: i32, face_name: &str, px: i32, dark_bg: bool, lines: &[&str]) -> Vec<u8> {
        unsafe {
            let hdc_scr = GetDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(Some(hdc_scr), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let hdc = CreateCompatibleDC(Some(hdc_scr));
            ReleaseDC(None, hdc_scr);
            let old_b = SelectObject(hdc, hbmp.into());
            let bg = CreateSolidBrush(COLORREF(if dark_bg { 0x001E1E1E } else { 0x00FFFFFF }));
            FillRect(hdc, &RECT { left: 0, top: 0, right: w, bottom: h }, bg);
            let _ = DeleteObject(bg.into());
            let face = wide(face_name);
            let font = CreateFontW(
                px,
                0,
                0,
                0,
                400,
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
            let old_f = SelectObject(hdc, font.into());
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(if dark_bg { 0x00EAEAEA } else { 0x00181818 }));
            let mut y = 16;
            for l in lines {
                let ws = wide(l);
                let _ = TextOutW(hdc, 18, y, &ws[..ws.len() - 1]);
                y += px + 8;
            }
            SelectObject(hdc, old_f);
            SelectObject(hdc, old_b);
            let mut bytes = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
            for p in bytes.chunks_exact_mut(4) {
                p[3] = 255;
            }
            let _ = DeleteObject(font.into());
            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(hdc);
            bytes
        }
    }

    #[test]
    fn recognizes_real_english_and_chinese_gdi_text() {
        let bytes = render_lines_bgra(
            640,
            160,
            "Microsoft YaHei UI",
            34,
            false,
            &["Hello World 2026 empirical", "实证测试：截图文字识别"],
        );
        let (txt, tag, ms) = recognize_bgra(640, 160, &bytes, true).expect("OCR failed");
        println!("MIXED ({tag}, {ms} ms): {txt}");
        assert!(txt.contains("Hello") && txt.contains("2026"), "missing EN in: {txt}");
        assert!(txt.contains("实证") || txt.contains("截图"), "missing ZH in: {txt}");
    }

    #[test]
    fn picks_english_engine_for_pure_english_without_cjk_noise() {
        let cases: &[(&str, &str, i32, bool, &[&str])] = &[
            ("segoe-12-en", "Segoe UI", 12, false, &[
                "The empirical evaluation demonstrates that lightweight",
                "models achieve competitive accuracy under strict memory",
                "constraints without sacrificing latency or reliability.",
            ]),
            ("segoe-14-en", "Segoe UI", 14, false, &[
                "The empirical evaluation demonstrates that lightweight",
                "models achieve competitive accuracy under strict memory",
                "constraints without sacrificing latency or reliability.",
            ]),
            ("times-16-pdf", "Times New Roman", 16, false, &[
                "We investigate whether adaptive quantization improves",
                "long-context reasoning in resource-limited environments.",
            ]),
            ("consolas-13-dark", "Consolas", 13, true, &[
                "fn recognize_bgra(width: u32, height: u32) -> Result<String>",
                "let has_cjk = ztext.chars().any(is_cjk);",
            ]),
            ("arial-15-en-dark", "Arial", 15, true, &[
                "Authentication failed: invalid API key or expired token.",
                "Please check your environment variables and retry again.",
            ]),
        ];
        for (name, font, px, dark, lines) in cases {
            let bytes = render_lines_bgra(680, 140, font, *px, *dark, lines);
            let (txt, tag, ms) = recognize_bgra(680, 140, &bytes, true).expect("OCR failed");
            let cjk_count = txt.chars().filter(|&c| is_cjk_script(c)).count();
            println!("{name} ({tag}, {ms} ms, cjk={cjk_count}): {txt:?}");
            assert_eq!(cjk_count, 0, "{name} leaked CJK chars: {txt:?}");
            assert!(tag.to_ascii_lowercase().starts_with("en"), "{name} picked {tag}: {txt:?}");
        }
    }

    #[test]
    fn keeps_chinese_engine_for_chinese_and_mixed_text() {
        let bytes = render_lines_bgra(
            680,
            140,
            "Microsoft YaHei UI",
            20,
            false,
            &[
                "这是一个纯中文测试段落，用来验证中文识别是否依然",
                "准确无误，不会因为英文引擎优先而被错误替换。",
            ],
        );
        let (txt, tag, ms) = recognize_bgra(680, 140, &bytes, true).expect("OCR failed");
        println!("PURE-ZH ({tag}, {ms} ms): {txt:?}");
        assert!(tag.to_ascii_lowercase().starts_with("zh"), "expected zh, got {tag}: {txt:?}");
        assert!(txt.contains("中文") && txt.contains("准确"), "unexpected ZH: {txt:?}");
    }

    #[test]
    fn pick_best_ocr_handles_hallucinations_and_mixed_edge_cases() {
        // Real hallucinated zh output on pure English paragraph
        let (_, tag) = pick_best_ocr(
            "The emplrlcal 已 V 引凵 t 《 0 n d 已 monst 儲 t 已 5 that llghtwelght".into(),
            "zh-Hans-CN",
            "The empirical evaluation demonstrates that lightweight".into(),
            "en-US",
        );
        assert_eq!(tag, "en-US");

        // Real zh garbage on small English paragraph
        let (_, tag) = pick_best_ocr(
            "T “ ' piric “ t en ' “ 地三 t 为 ht 、、为 ht".into(),
            "zh-Hans-CN",
            "The empirical evaluation demonstrates that lightweight".into(),
            "en-US",
        );
        assert_eq!(tag, "en-US");

        // Single stray radical in pure English
        let (_, tag) = pick_best_ocr("Hello World 口 2026".into(), "zh-Hans-CN", "Hello World O 2026".into(), "en-US");
        assert_eq!(tag, "en-US");

        // Code with fullwidth punctuation & stray 乙
        let (_, tag) = pick_best_ocr(
            "fn recognize—bgra(width ： LJ3 乙 height ： u32 ）".into(),
            "zh-Hans-CN",
            "fn recognize_bgra(width: u32, height: u32)".into(),
            "en-US",
        );
        assert_eq!(tag, "en-US");

        // Real mixed short UI labels keep zh
        for (zh, en) in [
            ("查看 Settings", "Settings"),
            ("按 Enter", "Enter"),
            ("Settings 和 Options", "Settings Options"),
            ("这个 empinca1 方法", "empirical"),
            ("将 A 和 B 合并", "A B"),
            ("点击 Settings 打开设置窗口，支持 Alt+D 截图翻译。", "Settings Alt+D"),
            ("设置", "iZ"),
        ] {
            let (_, tag) = pick_best_ocr(zh.into(), "zh-Hans-CN", en.into(), "en-US");
            assert_eq!(tag, "zh-Hans-CN", "should keep zh for {zh:?} vs {en:?}");
        }

        // Pure English word completely misread as Chinese
        let (_, tag) = pick_best_ocr("设厅".into(), "zh-Hans-CN", "Settings".into(), "en-US");
        assert_eq!(tag, "en-US");
    }

    #[test]
    fn cleans_only_cjk_spaces() {
        assert_eq!(clean_cjk_spaces("实 证 测 试 Hello World 2026"), "实证测试 Hello World 2026");
    }
}
