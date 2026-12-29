//! On-demand pure-Rust Windows OCR result editor (`Translate.exe --ocr`).

use crate::win_chrome;
use parking_lot::Mutex;
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;

slint::slint! {
    import { ScrollView } from "std-widgets.slint";

    export component OcrApp inherits Window {
        title: is-zh ? "截图识别" : "Screenshot OCR";
        icon: @image-url("../assets/app-mark-48.svg");
        no-frame: true;
        default-font-family: "Microsoft YaHei UI";
        preferred-width: 560px;
        preferred-height: 360px;
        min-width: 420px;
        min-height: 220px;
        background: c-app;

        in-out property <bool> is-dark: false;
        in-out property <bool> is-zh: false;
        in-out property <bool> is-maximized: false;
        property <color> c-app: is-dark ? #121416 : #f5f7f9;
        property <color> c-surface: is-dark ? #191c1f : #ffffff;
        property <color> c-sunken: is-dark ? #0d1012 : #f0f3f5;
        property <color> c-hover: is-dark ? #f0f6fc0e : #262f380d;
        property <color> c-line-soft: is-dark ? #f0f6fc0f : #262f3812;
        property <color> c-line: is-dark ? #f0f6fc18 : #262f381c;
        property <color> c-fg: is-dark ? #eaedf0 : #1b2025;
        property <color> c-fg2: is-dark ? #b0b5b9 : #50565c;
        property <color> c-fg3: is-dark ? #808488 : #767b80;
        property <color> c-accent: is-dark ? #3fae90 : #00896d;
        property <color> c-accent-soft: is-dark ? #3fae9028 : #00896d1a;
        property <color> c-accent-hover: is-dark ? #51bea0 : #007a5f;
        property <color> c-on-accent: is-dark ? #061a14 : #fcfcfc;
        property <color> c-warn-soft: is-dark ? #eba94128 : #df911a24;
        property <color> c-warn-text: is-dark ? #edbf71 : #8d5406;

        in-out property <string> ocr-text: "";
        in-out property <string> meta: "Windows.Media.Ocr";
        in-out property <string> toast-text: "";
        in-out property <bool> merge-lines: false;

        callback minimize-window();
        callback toggle-maximize();
        callback close-window();
        callback recapture();
        callback toggle-merge();
        callback star-text(string);
        callback copy-text(string);
        callback send-to-translate(string);

        FocusScope {
            key-pressed(ev) => {
                if ev.text == Key.Escape {
                    close-window();
                    return accept;
                }
                reject
            }
            Rectangle {
                width: 100%; height: 100%; background: c-app;
                VerticalLayout {
                    Rectangle {
                        height: 32px;
                        HorizontalLayout {
                            Rectangle {
                                horizontal-stretch: 1;
                                HorizontalLayout {
                                    padding-left: 12px; spacing: 8px; alignment: start;
                                    Image { source: @image-url("../assets/app-mark-16.svg"); width: 16px; height: 16px; y: 8px; }
                                    Text { text: is-zh ? "截图识字 · 可编辑（Alt+D 直接截图翻译）" : "Screenshot OCR · Editable (Alt+D translates)"; font-size: 12px; color: c-fg3; vertical-alignment: center; overflow: elide; }
                                }
                            }
                            Rectangle {
                                width: 36px; height: 32px;
                                background: min-ta.has-hover ? c-hover : transparent;
                                Image { source: @image-url("../assets/icons/minus.svg"); width: 13px; height: 13px; x: 11.5px; y: 9.5px; colorize: c-fg3; }
                                min-ta := TouchArea { mouse-cursor: pointer; clicked => { minimize-window(); } }
                            }
                            Rectangle {
                                width: 36px; height: 32px;
                                background: max-ta.has-hover ? c-hover : transparent;
                                Image {
                                    source: is-maximized
                                        ? @image-url("../assets/icons/restore.svg")
                                        : @image-url("../assets/icons/maximize.svg");
                                    width: 12px; height: 12px; x: 12px; y: 10px; colorize: c-fg3;
                                }
                                max-ta := TouchArea { mouse-cursor: pointer; clicked => { toggle-maximize(); } }
                            }
                            Rectangle {
                                width: 36px; height: 32px;
                                background: cls-ta.has-hover ? #db2c2b : transparent;
                                Image { source: @image-url("../assets/icons/x-win.svg"); width: 13px; height: 13px; x: 11.5px; y: 9.5px; colorize: cls-ta.has-hover ? #ffffff : c-fg3; }
                                cls-ta := TouchArea { mouse-cursor: pointer; clicked => { close-window(); } }
                            }
                        }
                    }

                    VerticalLayout {
                        vertical-stretch: 1; padding: 12px; spacing: 10px;
                        Rectangle {
                            vertical-stretch: 1; border-radius: 10px; background: c-surface;
                            border-width: 1px; border-color: c-line-soft;
                            VerticalLayout {
                                padding: 10px; spacing: 6px;
                                HorizontalLayout {
                                    alignment: space-between; spacing: 8px;
                                    Text { text: is-zh ? "识别结果（可直接编辑）" : "Recognized text (editable)"; font-size: 12px; font-weight: 500; color: c-fg2; }
                                    Text {
                                        text: toast-text != "" ? toast-text : meta;
                                        font-size: 11px;
                                        font-weight: toast-text != "" ? 500 : 400;
                                        color: toast-text != "" ? c-accent : c-fg3;
                                        overflow: elide; horizontal-stretch: 1; horizontal-alignment: right;
                                    }
                                }
                                Rectangle {
                                    vertical-stretch: 1; border-radius: 6px; background: c-sunken;
                                    clip: true;
                                    ocr-sv := ScrollView {
                                        width: 100%; height: 100%;
                                        horizontal-scrollbar-policy: always-off;
                                        VerticalLayout {
                                            width: ocr-sv.visible-width;
                                            padding: 8px;
                                            alignment: start;
                                            Rectangle {
                                                height: max(64px, ocr-sizer.preferred-height + 8px);
                                                clip: true;
                                                ocr-sizer := Text {
                                                    x: 0px; y: 0px; width: parent.width;
                                                    text: root.ocr-text + (root.ocr-text == "" ? "" : " ");
                                                    font-size: 13px; wrap: word-wrap; visible: false;
                                                }
                                                ocr-ti := TextInput {
                                                    x: 0px; y: 0px; width: parent.width; height: parent.height;
                                                    text <=> root.ocr-text;
                                                    font-size: 13px; color: c-fg; wrap: word-wrap; single-line: false;
                                                    selection-background-color: c-accent;
                                                    selection-foreground-color: c-on-accent;
                                                }
                                            }
                                        }
                                    }
                                    if ocr-text == "" && !ocr-ti.has-focus: Text {
                                        x: 8px; y: 8px; width: parent.width - 16px;
                                        text: is-zh ? "识别到的文字会显示在这里，可直接编辑后再复制或送入翻译弹窗…" : "Recognized text appears here. Edit freely before copying or translating…";
                                        font-size: 12px; color: c-fg3; wrap: word-wrap;
                                    }
                                }
                            }
                        }

                        HorizontalLayout {
                            alignment: space-between; spacing: 8px;
                            HorizontalLayout {
                                spacing: 6px;
                                Rectangle {
                                    height: 28px; border-radius: 6px; background: c-surface; border-width: 1px; border-color: c-line;
                                    HorizontalLayout { padding-left: 10px; padding-right: 10px; Text { text: is-zh ? "重新截图" : "Recapture"; font-size: 12px; color: c-fg; vertical-alignment: center; } }
                                    TouchArea { mouse-cursor: pointer; clicked => { recapture(); } }
                                }
                                Rectangle {
                                    height: 28px; border-radius: 6px; background: c-warn-soft;
                                    HorizontalLayout { padding-left: 10px; padding-right: 10px; Text { text: is-zh ? "收藏" : "Star"; font-size: 12px; color: c-warn-text; vertical-alignment: center; } }
                                    TouchArea { mouse-cursor: pointer; clicked => { star-text(ocr-text); } }
                                }
                                Rectangle {
                                    height: 28px; border-radius: 6px;
                                    background: merge-lines ? c-accent-soft : c-surface;
                                    border-width: 1px;
                                    border-color: merge-lines ? c-accent : c-line;
                                    HorizontalLayout {
                                        padding-left: 9px; padding-right: 9px;
                                        Text {
                                            text: is-zh ? "合并换行" : "Merge lines";
                                            font-size: 12px;
                                            font-weight: merge-lines ? 500 : 400;
                                            color: merge-lines ? c-accent : c-fg2;
                                            vertical-alignment: center;
                                        }
                                    }
                                    TouchArea { mouse-cursor: pointer; clicked => { toggle-merge(); } }
                                }
                            }
                            HorizontalLayout {
                                spacing: 6px;
                                Rectangle {
                                    height: 28px; border-radius: 6px; background: c-surface; border-width: 1px; border-color: c-line;
                                    HorizontalLayout { padding-left: 10px; padding-right: 10px; Text { text: is-zh ? "复制文字" : "Copy text"; font-size: 12px; color: c-fg; vertical-alignment: center; } }
                                    TouchArea { mouse-cursor: pointer; clicked => { copy-text(ocr-text); } }
                                }
                                Rectangle {
                                    height: 28px; border-radius: 6px; background: tr-ta.has-hover ? c-accent-hover : c-accent;
                                    HorizontalLayout { padding-left: 12px; padding-right: 12px; Text { text: is-zh ? "送入翻译弹窗" : "Translate"; font-size: 12px; font-weight: 500; color: c-on-accent; vertical-alignment: center; } }
                                    tr-ta := TouchArea { mouse-cursor: pointer; clicked => { send-to-translate(ocr-text); } }
                                }
                            }
                        }
                    }
                }
                Rectangle { width: 100%; height: 100%; border-width: is-maximized ? 0px : 1px; border-color: c-line; background: transparent; }
            }
        }
    }
}

fn send_host(v: Value) {
    if let Ok(mut s) = serde_json::to_string(&v) {
        s.push('\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(s.as_bytes()).and_then(|_| out.flush());
    }
}

fn flash(ui: &OcrApp, msg: &str) {
    ui.set_toast_text(msg.into());
    let w = ui.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(1600), move || {
        if let Some(ui) = w.upgrade() {
            ui.set_toast_text("".into());
        }
    });
}

pub fn run() -> Result<(), slint::PlatformError> {
    let init_zh = std::env::args()
        .find_map(|a| a.strip_prefix("--lang=").map(str::to_string))
        .map(|l| l == "zh-CN" || l == "zh")
        .unwrap_or_else(|| translate_shared::i18n::system_lang() == "zh-CN");
    let ui = OcrApp::new()?;
    let translate_after = Arc::new(Mutex::new(false));
    let ocr_cache = Arc::new(Mutex::new((String::new(), String::new()))); // (last_raw, last_merged)
    ui.set_is_zh(init_zh);
    {
        let w = ui.as_weak();
        let ud = win_chrome::parse_user_data_arg();
        slint::Timer::single_shot(std::time::Duration::from_millis(25), move || {
            let w_fit = w.clone();
            win_chrome::install_chrome_ex(win_chrome::ChromeOpts {
                key: "ocr",
                btn_w_dp: 108.0,
                min_w_dp: 420,
                min_h_dp: 220,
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
            win_chrome::set_topmost(true);
            if let Some(ui) = w_fit.upgrade() {
                let txt = ui.get_ocr_text().to_string();
                let ml = ui.get_merge_lines();
                if !txt.trim().is_empty() {
                    win_chrome::fit_ocr_window_to_text(&txt, ml, true);
                }
            }
        });
    }

    ui.on_minimize_window(|| win_chrome::minimize());
    ui.on_toggle_maximize(|| win_chrome::toggle_maximize());
    {
        let w = ui.as_weak();
        ui.on_close_window(move || {
            if let Some(ui) = w.upgrade() {
                let _ = ui.hide();
            }
        });
    }
    {
        let ta = translate_after.clone();
        ui.on_recapture(move || {
            let want_tr = *ta.lock();
            send_host(json!({"type": "recapture", "translate": want_tr}));
        });
    }
    {
        let w = ui.as_weak();
        let cache = ocr_cache.clone();
        ui.on_toggle_merge(move || {
            let Some(ui) = w.upgrade() else { return };
            let next = !ui.get_merge_lines();
            ui.set_merge_lines(next);
            let cur = ui.get_ocr_text().to_string();
            let mut g = cache.lock();
            if next {
                if cur == g.0 && !g.1.is_empty() {
                    ui.set_ocr_text(g.1.as_str().into());
                } else {
                    let merged = translate_shared::ocr_text::merge_ocr_lines(&cur);
                    ui.set_ocr_text(merged.into());
                }
            } else if cur == g.1 && !g.0.is_empty() {
                ui.set_ocr_text(g.0.as_str().into());
            } else if g.0.is_empty() {
                g.0 = cur;
            }
            let updated = ui.get_ocr_text().to_string();
            win_chrome::fit_ocr_window_to_text(&updated, next, false);
            send_host(json!({"type": "setMergeLines", "merge": next}));
        });
    }
    {
        let w = ui.as_weak();
        ui.on_star_text(move |txt| {
            let Some(ui) = w.upgrade() else { return };
            let zh = ui.get_is_zh();
            send_host(json!({"type": "vocabUpsert", "source": txt.as_str(), "starred": true, "sourceTag": if zh { "截图 OCR" } else { "Screenshot OCR" }}));
            flash(&ui, if zh { "已加入收藏" } else { "Added to stars" });
        });
    }
    {
        let w = ui.as_weak();
        ui.on_copy_text(move |txt| {
            send_host(json!({"type": "copy", "text": txt.as_str()}));
            if let Some(ui) = w.upgrade() {
                let zh = ui.get_is_zh();
                flash(&ui, if zh { "已复制" } else { "Copied" });
            }
        });
    }
    ui.on_send_to_translate(|txt| {
        send_host(json!({"type": "translate", "text": txt.as_str()}));
    });

    send_host(json!({"type": "ready"}));
    {
        let w = ui.as_weak();
        let ta = translate_after.clone();
        let cache = ocr_cache.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(std::io::stdin().lock()).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
                let w2 = w.clone();
                let ta2 = ta.clone();
                let cache2 = cache.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = w2.upgrade() else { return };
                    match v.get("type").and_then(Value::as_str).unwrap_or("") {
                        "init" | "focus" => {
                            if let Some(d) = v.get("dark").and_then(Value::as_bool) { ui.set_is_dark(d); }
                            if let Some(l) = v.get("lang").and_then(Value::as_str) { ui.set_is_zh(l == "zh-CN" || l == "zh"); }
                            ui.set_toast_text("".into());
                            if let Some(m) = v.get("mergeLines").and_then(Value::as_bool) { ui.set_merge_lines(m); }
                            if let Some(raw) = v.get("rawText").and_then(Value::as_str) {
                                let merged = translate_shared::ocr_text::merge_ocr_lines(raw);
                                *cache2.lock() = (raw.to_string(), merged);
                            }
                            if let Some(t) = v.get("text").and_then(Value::as_str) { ui.set_ocr_text(t.into()); }
                            if let Some(m) = v.get("meta").and_then(Value::as_str) { ui.set_meta(m.into()); }
                            if let Some(tr) = v.get("translateAfter").and_then(Value::as_bool) { *ta2.lock() = tr; }
                            let fit_txt = ui.get_ocr_text().to_string();
                            let fit_ml = ui.get_merge_lines();
                            win_chrome::fit_ocr_window_to_text(&fit_txt, fit_ml, true);
                            win_chrome::focus();
                        }
                        "setLang" => {
                            if let Some(l) = v.get("lang").and_then(Value::as_str) {
                                ui.set_is_zh(l == "zh-CN" || l == "zh");
                                ui.set_toast_text("".into());
                            }
                        }
                        "close" => { let _ = ui.hide(); }
                        _ => {}
                    }
                });
            }
        });
    }

    ui.run()
}
