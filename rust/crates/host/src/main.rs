//! Pure-Rust Translate host (`Translate.exe`).
//! Single executable architecture:
//!   - Runs the translation engine in-process on a background thread (zero extra engine process)
//!   - Renders Candidate Panel, LeadPreview, RowMenu, and Toast natively with Direct2D + DirectWrite
//!   - Spawns `Translate.exe --settings` (Slint) on demand and destroys it on close (0 MB RAM while typing)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod capture;
mod log;
mod ocr;
mod on_demand;
mod panel_d2d;
mod settings_proc;
mod system;
mod tray;
mod win;

use backend::{Backend, BackendEvent};
use on_demand::{ToolEvent, ToolProc};
use panel_d2d::{DisplayItem, PanelHandle, UiAction};
use serde_json::{json, Map, Value};
use settings_proc::{SettingsEvent, SettingsProc};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use system::SysEvent;
use translate_engine::translate::{ai_tasks, free, secrets};
use translate_shared::config;
use translate_shared::i18n::{resolve_lang, t, t_vars};
use translate_shared::layout::Rect;
use translate_shared::dict::LocalDict;
use translate_shared::vocab::{db_path, infer_kind, VocabDb, VocabEntry};
use tray::{TrayAction, TrayState};

const STALE_MS: u64 = 600;
const NOTICE_MS: u64 = 1800;
const REPO_URL: &str = "https://github.com/Rickyevo/translate";

enum Ev {
    Backend(BackendEvent),
    Sys(SysEvent),
    Ui(UiAction),
    Settings(SettingsEvent),
    Tool(ToolEvent),
    Tray(TrayAction),
    Clipboard(String),
    SelectionCaptured(Option<String>),
    OcrDone { translate: bool, result: Result<(String, String, u32, u32, u64), String> },
    PopupToFront(Value),
    VocabToFront(Value),
}
impl From<BackendEvent> for Ev {
    fn from(e: BackendEvent) -> Self {
        Ev::Backend(e)
    }
}
impl From<SettingsEvent> for Ev {
    fn from(e: SettingsEvent) -> Self {
        Ev::Settings(e)
    }
}
impl From<ToolEvent> for Ev {
    fn from(e: ToolEvent) -> Self {
        Ev::Tool(e)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Timer {
    Stale(i64),
    ClearNotice,
    RestartBackend,
}

struct Options {
    user_data: PathBuf,
    exe: PathBuf,
    login_items: bool,
    test_source: String,
    test_mode: bool,
    translator_live: bool,
}

fn rect_of(v: &Value) -> Option<Rect> {
    Some(Rect::new(
        v.get("x")?.as_f64()?,
        v.get("y")?.as_f64()?,
        v.get("w")?.as_f64()?,
        v.get("h")?.as_f64()?,
    ))
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

type Done = Box<dyn FnOnce(&mut Host, Value) + Send>;

struct Host {
    tx: Sender<Ev>,
    o: Options,
    backend: Backend,
    settings_proc: SettingsProc,
    popup_proc: ToolProc,
    vocab_proc: ToolProc,
    ocr_proc: ToolProc,
    popup_ready: bool,
    ocr_ready: bool,
    pending_popup: Option<Value>,
    pending_ocr: Option<Value>,
    popup_req_seq: Arc<AtomicU64>,
    vocab_db: Option<VocabDb>,
    local_dict: LocalDict,
    restarting: bool,
    panel: PanelHandle,
    restarts: Vec<Instant>,
    stopping: bool,
    next_id: u64,
    pending: HashMap<u64, (Instant, Done)>,
    timers: Vec<(Instant, Timer)>,

    settings: Map<String, Value>,
    draft: Option<Map<String, Value>>,
    legacy_key: Option<(String, String)>,
    paused: bool,
    hidden: bool,
    list_gen: Option<i64>,
    items: Vec<DisplayItem>,
    composition: u64,
    bar: Option<Rect>,
    canvas: Option<Rect>,
    caret: Option<Rect>,
    preview_requested: bool,
    preview_collapsed: bool,
    preview_kb_n: Option<usize>,
    preview_scroll_delta: i32,
    notice_text: Option<String>,
    shortcuts_on: bool,
    recording_shortcut: bool,
    translation_mode: String,
    ime_states: Value,
    hotkeys_unavailable: Vec<String>,
    service_state: String,
}

impl Host {
    fn new(tx: Sender<Ev>, o: Options) -> Self {
        let loaded = config::load(&o.user_data);
        let backend = Backend::new(o.test_mode, o.test_source.clone(), o.translator_live);
        let settings_proc = SettingsProc::new(o.exe.clone());
        let popup_proc = ToolProc::new("popup", "--popup", o.exe.clone());
        let vocab_proc = ToolProc::new("vocab", "--vocab", o.exe.clone());
        let ocr_proc = ToolProc::new("ocr", "--ocr", o.exe.clone());
        let tx_ui = tx.clone();
        let (ui_tx, ui_rx) = mpsc::channel::<UiAction>();
        std::thread::spawn(move || {
            for a in ui_rx {
                if tx_ui.send(Ev::Ui(a)).is_err() {
                    break;
                }
            }
        });
        let panel = PanelHandle::spawn(ui_tx);
        Host {
            tx,
            o,
            backend,
            settings_proc,
            popup_proc,
            vocab_proc,
            ocr_proc,
            popup_ready: false,
            ocr_ready: false,
            pending_popup: None,
            pending_ocr: None,
            popup_req_seq: Arc::new(AtomicU64::new(0)),
            vocab_db: None,
            local_dict: LocalDict::new(),
            restarting: false,
            panel,
            restarts: vec![],
            stopping: false,
            next_id: 1,
            pending: HashMap::new(),
            timers: vec![],
            settings: loaded.settings,
            draft: None,
            legacy_key: loaded.legacy_key,
            paused: false,
            hidden: false,
            list_gen: None,
            items: vec![],
            composition: 0,
            bar: None,
            canvas: None,
            caret: None,
            preview_requested: false,
            preview_collapsed: false,
            preview_kb_n: None,
            preview_scroll_delta: 0,
            notice_text: None,
            shortcuts_on: false,
            recording_shortcut: false,
            translation_mode: "live".into(),
            ime_states: json!({}),
            hotkeys_unavailable: vec![],
            service_state: String::new(),
        }
    }

    fn eff(&self) -> Map<String, Value> {
        let mut s = self.settings.clone();
        if let Some(d) = &self.draft {
            for k in [
                "theme",
                "textSize",
                "density",
                "opacity",
                "offsetX",
                "offsetY",
                "showOriginal",
                "leadMode",
                "clickable",
                "uiLang",
            ] {
                if let Some(v) = d.get(k) {
                    s.insert(k.into(), v.clone());
                }
            }
        }
        s
    }

    fn dark(&self) -> bool {
        match config::get_s(&self.eff(), "theme", "system") {
            "dark" => true,
            "light" => false,
            _ => win::system_dark(),
        }
    }

    fn ui_lang(&self) -> String {
        config::get_s(&self.eff(), "uiLang", "system").to_string()
    }

    fn banner(&self) -> Option<String> {
        if self.paused {
            return Some("paused".into());
        }
        if self.translation_mode == "simulated" {
            return Some("simulated".into());
        }
        match self.service_state.as_str() {
            s @ ("localOnly" | "offline" | "auth" | "failed" | "noService") => Some(s.into()),
            _ => None,
        }
    }

    fn push_panel(&mut self) {
        let eff = self.eff();
        let dark = self.dark();
        let visible = !self.hidden && (self.list_gen.is_some() || false);
        let pause_sc = self.custom_shortcut("pause");
        let banner = self.banner();
        let items = self.items.clone();
        let gen = self.list_gen.unwrap_or(0) as u64;
        let composition = self.composition;
        let bar = self.bar;
        let canvas = self.canvas;
        let caret = self.caret;
        let preview_req = self.preview_requested;
        let preview_col = self.preview_collapsed;
        let preview_kb = self.preview_kb_n;
        let scroll_d = self.preview_scroll_delta;
        self.preview_scroll_delta = 0;
        let notice = self.notice_text.clone();
        let paused = self.paused;
        self.panel.update(move |st| {
            st.visible = visible;
            st.paused = paused;
            st.dark = dark;
            st.ui_lang = config::get_s(&eff, "uiLang", "system").into();
            st.target = config::get_s(&eff, "target", "en").into();
            st.text_size = config::get_f(&eff, "textSize", 13.0) as f32;
            st.compact = config::get_s(&eff, "density", "comfortable") == "compact";
            st.opacity = config::get_f(&eff, "opacity", 1.0) as f32;
            st.show_original = config::get_s(&eff, "showOriginal", "always").into();
            st.lead_mode = config::get_s(&eff, "leadMode", "auto").into();
            st.clickable = config::get_b(&eff, "clickable", false);
            st.offset_x = config::get_f(&eff, "offsetX", 0.0);
            st.offset_y = config::get_f(&eff, "offsetY", 4.0);
            st.pause_shortcut = pause_sc;
            st.banner = banner;
            st.gen = gen;
            st.composition = composition;
            st.items = items;
            st.bar = bar;
            st.canvas = canvas;
            st.caret = caret;
            st.preview_requested = preview_req;
            st.preview_collapsed = preview_col;
            st.preview_kb_n = preview_kb;
            st.preview_scroll_delta += scroll_d;
            st.notice_text = notice;
        });
    }

    fn show_notice(&mut self, key: &str, text_var: Option<&str>) {
        let lang = resolve_lang(&self.ui_lang());
        let msg = if let Some(tv) = text_var {
            t_vars(lang, key, &[("text", tv)])
        } else {
            t(lang, key)
        };
        self.notice_text = Some(msg);
        self.timer(NOTICE_MS, Timer::ClearNotice);
        self.push_panel();
    }

    fn timer(&mut self, after_ms: u64, t: Timer) {
        self.timers.retain(|x| x.1 != t);
        self.timers.push((Instant::now() + Duration::from_millis(after_ms), t));
    }

    fn fire_due(&mut self) {
        let now = Instant::now();
        let due: Vec<Timer> = self.timers.iter().filter(|t| t.0 <= now).map(|t| t.1).collect();
        self.timers.retain(|t| t.0 > now);
        for tm in due {
            match tm {
                Timer::Stale(g) => {
                    if self.list_gen == Some(g) {
                        for it in &mut self.items {
                            it.prev = None;
                        }
                        self.push_panel();
                    }
                }
                Timer::ClearNotice => {
                    self.notice_text = None;
                    self.push_panel();
                }
                Timer::RestartBackend => {
                    if !self.stopping {
                        self.start_backend();
                    }
                }
            }
        }
        let expired: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, p)| p.0 <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some((_, done)) = self.pending.remove(&id) {
                done(
                    self,
                    json!({"v": 1, "type": "error", "code": "timeout", "message": "Engine timeout"}),
                );
            }
        }
    }

    fn start_backend(&mut self) {
        match self.backend.start(self.tx.clone()) {
            Ok(()) => log::info(format!("engine started pid={}", self.backend.pid)),
            Err(e) => log::error(format!("engine spawn failed: {e}")),
        }
    }

    fn send(&self, t: &str, fields: Value) {
        self.backend.send(t, obj(fields));
    }

    fn request(&mut self, t: &str, fields: Value, timeout_ms: u64, done: Done) {
        let id = self.next_id;
        self.next_id += 1;
        let mut f = obj(fields);
        f.insert("id".into(), json!(id));
        self.pending
            .insert(id, (Instant::now() + Duration::from_millis(timeout_ms), done));
        self.backend.send(t, f);
    }

    fn backend_config(&self) -> Value {
        let s = &self.settings;
        json!({
            "target": s.get("target"),
            "count": s.get("count"),
            "denylist": s.get("denylist"),
            "localOnly": s.get("localOnly"),
            "localDict": s.get("localDict"),
            "provider": s.get("provider"),
            "services": s.get("services"),
            "timeout": s.get("timeout"),
            "jsonMode": s.get("jsonMode"),
            "ime": s.get("ime"),
            "dataDir": self.o.user_data.to_string_lossy(),
        })
    }

    fn sync_login_item(&self) {
        if !self.o.login_items {
            return;
        }
        let want = config::get_b(&self.settings, "autostart", true);
        if win::set_run_entry(want, &self.o.exe.to_string_lossy()) {
            log::info(format!("autostart: {}", if want { "on" } else { "off" }));
        }
    }

    fn custom_shortcut(&self, k: &str) -> String {
        let sc = self.settings.get("shortcuts").and_then(Value::as_object);
        let default = match k {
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
        sc.and_then(|m| m.get(k))
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    }

    fn update_hotkeys(&self) {
        if self.recording_shortcut {
            system::set_hotkeys(vec![]);
            return;
        }
        let mut names: Vec<String> = [
            "pause",
            "settings",
            "selectionTranslate",
            "inputTranslate",
            "ocrRecognize",
            "ocrTranslate",
        ]
        .iter()
        .map(|k| self.custom_shortcut(k))
        .filter(|n| !n.is_empty())
        .collect();
        if self.shortcuts_on {
            let imod = config::get_s(&self.settings, "panelInsertMod", "Alt");
            let cmod = config::get_s(&self.settings, "panelCopyMod", "Alt+Shift");
            for k in 1..=9 {
                if !imod.is_empty() {
                    names.push(format!("{imod}+{k}"));
                }
                if !cmod.is_empty() {
                    names.push(format!("{cmod}+{k}"));
                }
            }
            for key in [
                "panelPreview",
                "panelNext",
                "panelPrev",
                "panelScrollDown",
                "panelScrollUp",
                "toggleBar",
            ] {
                let sc = self.custom_shortcut(key);
                if !sc.is_empty() {
                    names.push(sc);
                }
            }
        }
        names.dedup();
        system::set_hotkeys(names);
    }

    fn sync_tray(&self) {
        tray::update(TrayState {
            paused: self.paused,
            clipboard_monitor: config::get_b(&self.settings, "clipboardMonitor", false),
            auto_copy: config::get_s(&self.settings, "autoCopy", "off").to_string(),
            lang: resolve_lang(&self.ui_lang()).to_string(),
        });
        capture::set_clipboard_monitor(config::get_b(&self.settings, "clipboardMonitor", false));
    }

    fn vocab(&mut self) -> Option<&VocabDb> {
        if self.vocab_db.is_none() {
            match VocabDb::open(&db_path(&self.o.user_data)) {
                Ok(db) => self.vocab_db = Some(db),
                Err(e) => log::error(format!("vocab db open failed: {e}")),
            }
        }
        self.vocab_db.as_ref()
    }

    fn open_vocab(&self) {
        let dark_flag = if self.dark() { "--dark" } else { "--light" };
        let lang = resolve_lang(&self.ui_lang());
        let ud_arg = format!("--user-data-dir={}", self.o.user_data.to_string_lossy());
        let lang_arg = format!("--lang={lang}");
        let args = [ud_arg, dark_flag.to_string(), lang_arg];
        let _ = self.vocab_proc.ensure_open_args(
            &args,
            Some(json!({"type": "refresh", "dark": self.dark(), "lang": lang})),
            self.tx.clone(),
        );
    }

    fn open_popup(&mut self, text: Option<&str>, auto_translate: bool) {
        self.open_popup_with_raw(text, None, auto_translate);
    }

    fn open_popup_with_raw(&mut self, text: Option<&str>, raw_text: Option<&str>, auto_translate: bool) {
        let lang = resolve_lang(&self.ui_lang());
        let init = json!({
            "type": if self.popup_proc.is_open() { "focus" } else { "init" },
            "dark": self.dark(),
            "lang": lang,
            "pinned": config::get_b(&self.settings, "popupPinned", true),
            "autoCopy": config::get_s(&self.settings, "autoCopy", "off"),
            "text": text.unwrap_or(""),
            "rawText": raw_text.or(text).unwrap_or(""),
        });
        if self.popup_proc.is_open() && self.popup_ready {
            self.popup_proc.send(init);
            if auto_translate {
                if let Some(t) = text.filter(|s| !s.trim().is_empty()) {
                    self.start_popup_translate(t, "auto");
                }
            }
        } else {
            self.pending_popup = Some(init);
            let args = [
                format!("--lang={lang}"),
                format!("--user-data-dir={}", self.o.user_data.to_string_lossy()),
            ];
            let _ = self
                .popup_proc
                .ensure_open_args(&args, None, self.tx.clone());
            if auto_translate {
                if let Some(t) = text.filter(|s| !s.trim().is_empty()) {
                    self.pending_popup.as_mut().unwrap()["autoTranslate"] = json!(true);
                    let _ = t;
                }
            }
        }
    }

    fn build_word_dict_fallback(
        &mut self,
        text: &str,
        detected: &str,
        target: &str,
        zh: bool,
    ) -> Option<WordDictFallback> {
        let trimmed = text.trim();
        if !is_single_word_lookup(trimmed) {
            return None;
        }
        let supported_pair = (detected == "en" && target == "zh-CN")
            || (detected == "zh-CN" && target == "en");
        if !supported_pair {
            return None;
        }
        let d = self.local_dict.lookup_exact(trimmed)?;
        let defs: Vec<Value> = translate_shared::dict::split_pos_lines(&d.translation)
            .into_iter()
            .take(6)
            .filter(|(_, m)| !m.trim().is_empty())
            .map(|(pos, meaning)| json!({ "pos": pos, "meaning": meaning }))
            .collect();
        if defs.is_empty() {
            return None;
        }
        let phonetics = if d.phonetic.trim().is_empty() {
            Vec::new()
        } else {
            let p = d.phonetic.trim();
            vec![if p.starts_with('/') || p.starts_with('[') {
                p.to_string()
            } else {
                format!("/{p}/")
            }]
        };
        let inflections = translate_shared::dict::parse_exchange(&d.exchange, zh)
            .into_iter()
            .take(6)
            .map(|(l, v)| format!("{l} {v}"))
            .collect::<Vec<_>>()
            .join(" · ");
        Some(WordDictFallback {
            phonetics,
            defs,
            inflections,
        })
    }

    fn trigger_selection_translate(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let txt = capture::capture_selection_text();
            let _ = tx.send(Ev::SelectionCaptured(txt));
        });
    }

    fn trigger_ocr(&self, translate_after: bool) {
        let tx = self.tx.clone();
        let zh = resolve_lang(&self.ui_lang()) == "zh-CN";
        std::thread::spawn(move || {
            let Some((w, h, bgra)) = capture::select_region_bgra(zh) else {
                return;
            };
            let res = ocr::recognize_bgra(w, h, &bgra, zh).map(|(t, tag, ms)| (t, tag, w, h, ms));
            let _ = tx.send(Ev::OcrDone {
                translate: translate_after,
                result: res,
            });
        });
    }

    fn start_popup_translate(&mut self, text: &str, target_pref: &str) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let zh = resolve_lang(&self.ui_lang()) == "zh-CN";
        let detected = free::detect_lang(&text);
        let target = free::resolve_target(detected, target_pref);
        let engines = config::get_popup_engines(&self.settings);
        let seq = self.popup_req_seq.fetch_add(1, Ordering::SeqCst) + 1;

        // Check vocab dual flags
        let (in_vocab, starred) = self
            .vocab()
            .and_then(|db| db.find_by_source(&text).ok().flatten())
            .map(|e| (e.in_vocab, e.starred))
            .unwrap_or((false, false));
        self.popup_proc.send(json!({
            "type": "sourceFlags",
            "inVocab": in_vocab,
            "starred": starred,
        }));
        self.popup_proc.send(json!({
            "type": "translateBegin",
            "detected": detected,
            "engines": engines,
        }));

        let auto_copy = config::get_s(&self.settings, "autoCopy", "off").to_string();
        if auto_copy == "source" {
            capture::set_clipboard_own(&text);
        }
        let copied_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mirror = config::get_s(&self.settings, "googleMirror", "https://translate.google.com").to_string();
        let google_fallback = config::get_b(&self.settings, "googleUseFallback", false);
        let timeout_s = config::get_f(&self.settings, "timeout", 8.0).clamp(3.0, 30.0);
        let ai_auto = config::get_b(&self.settings, "aiAutoTranslate", false);
        let settings_snap = self.settings.clone();
        let seq_arc = self.popup_req_seq.clone();
        let dict_fallback = self.build_word_dict_fallback(&text, detected, target, zh);

        for eng in engines {
            if eng == "ai" && !ai_auto {
                self.popup_proc.send(json!({
                    "type": "engineResult",
                    "engine": "ai",
                    "ok": true,
                    "deferred": true,
                    "skipped": false,
                    "ms": 0,
                    "text": "",
                }));
                continue;
            }
            let tx = self.tx.clone();
            let text_c = text.clone();
            let mirror_c = mirror.clone();
            let auto_copy_c = auto_copy.clone();
            let copied_c = copied_flag.clone();
            let seq_c = seq_arc.clone();
            let settings_c = settings_snap.clone();
            let dict_fb_c = dict_fallback.clone();
            std::thread::spawn(move || {
                let mut msg = if eng == "ai" {
                    let (svc, key) = ai_tasks::resolve_ai_service(&settings_c);
                    match ai_tasks::ai_translate(&svc, &key, &text_c, target, timeout_s) {
                        Ok((out, ms)) => json!({
                            "type": "engineResult",
                            "engine": "ai",
                            "ok": true,
                            "skipped": false,
                            "ms": ms,
                            "text": out,
                        }),
                        Err(e) => {
                            let err_msg = if zh {
                                format!(
                                    "AI 错误：{}",
                                    if e.kind == "noKey" { "尚未配置 API Key".into() } else { e.kind }
                                )
                            } else {
                                format!(
                                    "AI error: {}",
                                    if e.kind == "noKey" { "API key not configured".into() } else { e.kind }
                                )
                            };
                            json!({
                                "type": "engineResult",
                                "engine": "ai",
                                "ok": false,
                                "skipped": false,
                                "ms": 0,
                                "error": err_msg,
                            })
                        }
                    }
                } else {
                    let r = free::translate_engine(&eng, &text_c, detected, target, &mirror_c, google_fallback, timeout_s, zh);
                    let mut v = serde_json::to_value(&r).unwrap_or_else(|_| json!({}));
                    v["type"] = json!("engineResult");
                    v
                };
                if let Some(fb) = dict_fb_c.as_ref() {
                    enrich_engine_result_with_dict(&mut msg, fb);
                }
                if seq_c.load(Ordering::SeqCst) != seq {
                    return;
                }
                if (auto_copy_c == "target" || auto_copy_c == "both")
                    && eng != "bing_dict"
                    && msg.get("ok").and_then(Value::as_bool).unwrap_or(false)
                    && !msg.get("skipped").and_then(Value::as_bool).unwrap_or(false)
                {
                    if let Some(tr) = msg.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        if !copied_c.swap(true, Ordering::SeqCst) {
                            let clip = if auto_copy_c == "both" {
                                format!("{text_c}\n{tr}")
                            } else {
                                tr.to_string()
                            };
                            capture::set_clipboard_own(&clip);
                        }
                    }
                }
                let _ = tx.send(Ev::PopupToFront(msg));
            });
        }
    }

    fn set_shortcuts(&mut self, on: bool) {
        if on != self.shortcuts_on {
            self.shortcuts_on = on;
            self.update_hotkeys();
        }
    }

    fn push_settings_status(&self) {
        if self.settings_proc.is_open() {
            self.settings_proc.send(json!({
                "type": "status",
                "imeStates": self.ime_states,
                "hotkeysUnavailable": self.hotkeys_unavailable,
                "paused": self.paused,
                "dark": self.dark(),
            }));
        }
    }

    fn open_settings(&self, page: Option<&str>) {
        if let Err(e) = self.settings_proc.open(page, Some(&self.o.user_data), self.tx.clone()) {
            log::error(format!("settings launch failed: {e}"));
            win::message_box("Translate", &format!("Could not open Settings: {e}"), false);
        }
    }

    fn end_composition(&mut self) {
        self.list_gen = None;
        self.items.clear();
        self.composition += 1;
        self.preview_requested = false;
        self.preview_collapsed = false;
        self.preview_kb_n = None;
        self.set_shortcuts(false);
        self.push_panel();
    }

    fn set_paused(&mut self, p: bool) {
        self.paused = p;
        self.send(if p { "pause" } else { "resume" }, json!({}));
        if p {
            self.end_composition();
        }
        self.push_settings_status();
    }

    fn copy_item(&mut self, gen: u64, n: usize) {
        if self.list_gen != Some(gen as i64) {
            return;
        }
        let text = self
            .items
            .iter()
            .find(|i| i.n == n && i.insertable())
            .and_then(|i| i.translation.clone());
        match text {
            Some(txt) => {
                win::set_clipboard(&txt);
                let short: String = txt.chars().take(40).collect();
                self.show_notice("bar.notice.copiedText", Some(&short));
            }
            None => self.show_notice("bar.unavailable", None),
        }
    }

    fn on_backend(&mut self, e: BackendEvent) {
        match e {
            BackendEvent::Exited(epoch, code) => {
                if epoch != self.backend.epoch {
                    return;
                }
                self.ime_states = json!({});
                self.push_settings_status();
                log::info(format!("engine exited code={code:?}"));
                let pend: Vec<u64> = self.pending.keys().copied().collect();
                for id in pend {
                    if let Some((_, done)) = self.pending.remove(&id) {
                        done(
                            self,
                            json!({"v": 1, "type": "error", "code": "backend_exit"}),
                        );
                    }
                }
                if self.stopping {
                    return;
                }
                let now = Instant::now();
                self.restarts.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
                self.restarts.push(now);
                if self.restarts.len() > 5 {
                    log::error("engine keeps stopping");
                    return;
                }
                let delay = (250u64 << (self.restarts.len() - 1)).min(8000);
                self.timer(delay, Timer::RestartBackend);
            }
            BackendEvent::Message(epoch, m) => {
                if epoch != self.backend.epoch {
                    return;
                }
                if let Some(id) = m.get("id").and_then(Value::as_u64) {
                    if let Some((_, done)) = self.pending.remove(&id) {
                        done(self, m.clone());
                    }
                }
                self.on_engine_msg(m);
            }
        }
    }

    fn on_engine_msg(&mut self, m: Value) {
        match m.get("type").and_then(Value::as_str).unwrap_or("") {
            "ready" => {
                self.translation_mode = m
                    .get("translationMode")
                    .and_then(Value::as_str)
                    .unwrap_or("live")
                    .into();
                log::info(format!("engine ready mode={}", self.translation_mode));
                if self.list_gen.is_some() {
                    self.end_composition();
                }
                self.send("config.set", json!({"config": self.backend_config()}));
                if self.paused {
                    self.send("pause", json!({}));
                }
                if let Some((provider, key)) = self.legacy_key.take() {
                    self.request(
                        "secret.set",
                        json!({"provider": provider, "key": key}),
                        5000,
                        Box::new(|h, _| config::save(&h.o.user_data, &h.settings)),
                    );
                }
            }
            "status" => {
                if let Some(ime) = m.get("ime").and_then(Value::as_object) {
                    if let Some(all) = ime.get("all") {
                        if all != &self.ime_states {
                            let code = ime.get("code").and_then(Value::as_str).unwrap_or("");
                            log::info(format!("ime status={all} code={code}"));
                        }
                        self.ime_states = all.clone();
                        self.push_settings_status();
                    }
                }
                if let Some(st) = m.get("service").and_then(|s| s.get("state")).and_then(Value::as_str) {
                    if st != self.service_state {
                        log::info(format!("service {st}"));
                    }
                    self.service_state = st.into();
                    self.push_panel();
                }
            }
            "candidates" => {
                if self.paused {
                    return;
                }
                let gen = m.get("gen").and_then(Value::as_i64).unwrap_or(0);
                if self.list_gen.map(|c| gen < c).unwrap_or(false) {
                    return;
                }
                let is_new = self.list_gen != Some(gen);
                if is_new {
                    let prev_items = self.items.clone();
                    let mut any_prev = false;
                    let new_items: Vec<DisplayItem> = m
                        .get("items")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|v| {
                            let n = v.get("n").and_then(Value::as_u64).unwrap_or(0) as usize;
                            let state = v.get("state").and_then(Value::as_str).unwrap_or("loading").to_string();
                            let prev = if state == "loading" {
                                prev_items
                                    .get(n.saturating_sub(1))
                                    .and_then(|o| o.translation.clone().or_else(|| o.prev.clone()))
                            } else {
                                None
                            };
                            if prev.is_some() {
                                any_prev = true;
                            }
                            DisplayItem {
                                n,
                                text: v.get("text").and_then(Value::as_str).unwrap_or("").into(),
                                state,
                                translation: None,
                                prev,
                                source: None,
                                reason: None,
                            }
                        })
                        .collect();
                    if self.list_gen.is_none() {
                        self.composition += 1;
                        self.preview_requested = false;
                        self.preview_collapsed = false;
                        self.preview_kb_n = None;
                    }
                    self.list_gen = Some(gen);
                    self.items = new_items;
                    if any_prev {
                        self.timer(STALE_MS, Timer::Stale(gen));
                    }
                }
                if let Some(a) = m.get("anchor") {
                    self.bar = rect_of(a);
                    self.canvas = a.get("canvas").and_then(rect_of);
                    self.caret = a.get("caret").and_then(rect_of);
                }
                if is_new {
                    log::info(format!(
                        "candidates gen={gen} count={} bar={}",
                        self.items.len(),
                        self.bar.is_some()
                    ));
                }
                self.set_shortcuts(true);
                self.push_panel();
            }
            "translation" => {
                let gen = m.get("gen").and_then(Value::as_i64).unwrap_or(-1);
                if self.list_gen != Some(gen) {
                    return;
                }
                let n = m.get("n").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(it) = self.items.iter_mut().find(|i| i.n == n) {
                    let st = m.get("state").and_then(Value::as_str).unwrap_or("loading");
                    it.state = st.into();
                    it.translation = m.get("text").and_then(Value::as_str).map(str::to_string);
                    it.source = m.get("source").and_then(Value::as_str).map(str::to_string);
                    it.reason = m.get("reason").and_then(Value::as_str).map(str::to_string);
                    if st != "loading" {
                        it.prev = None;
                    }
                    self.push_panel();
                }
            }
            "composition.end" => {
                if self.list_gen == m.get("gen").and_then(Value::as_i64) {
                    self.end_composition();
                }
            }
            "insert.result" => {
                if !m.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                    let err = m.get("error").and_then(Value::as_str).unwrap_or("");
                    if err != "stale" {
                        let key = match err {
                            "unavailable" => "bar.unavailable",
                            "ime" => "bar.notice.imeBusy",
                            "modifiers" => "bar.notice.releaseKeys",
                            "denied" => "bar.notice.denied",
                            _ => "bar.notice.notInserted",
                        };
                        self.show_notice(key, None);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_hotkey(&mut self, name: &str) {
        if name == self.custom_shortcut("pause") {
            self.set_paused(!self.paused);
            return;
        }
        if name == self.custom_shortcut("settings") {
            self.open_settings(None);
            return;
        }
        if name == self.custom_shortcut("selectionTranslate") {
            self.trigger_selection_translate();
            return;
        }
        if name == self.custom_shortcut("inputTranslate") {
            self.open_popup(Some(""), false);
            return;
        }
        if name == self.custom_shortcut("ocrRecognize") {
            self.trigger_ocr(false);
            return;
        }
        if name == self.custom_shortcut("ocrTranslate") {
            self.trigger_ocr(true);
            return;
        }
        if name == self.custom_shortcut("toggleBar") {
            self.hidden = !self.hidden;
            self.push_panel();
            return;
        }
        let Some(gen) = self.list_gen else { return };
        let cmod_prefix = format!("{}+", config::get_s(&self.settings, "panelCopyMod", "Alt+Shift"));
        if !cmod_prefix.eq("+") {
            if let Some(d) = name.strip_prefix(&cmod_prefix) {
                if let Ok(n) = d.parse::<usize>() {
                    self.copy_item(gen as u64, n);
                    return;
                }
            }
        }
        if name == self.custom_shortcut("panelPreview") {
            if self.preview_requested {
                self.preview_requested = false;
                self.preview_collapsed = true;
            } else {
                self.preview_requested = true;
                self.preview_collapsed = false;
            }
            self.push_panel();
            return;
        }
        if name == self.custom_shortcut("panelNext") {
            let max_n = self.items.len().max(1);
            let cur = self.preview_kb_n.unwrap_or(1);
            self.preview_kb_n = Some((cur % max_n) + 1);
            self.push_panel();
            return;
        }
        if name == self.custom_shortcut("panelPrev") {
            let max_n = self.items.len().max(1);
            let cur = self.preview_kb_n.unwrap_or(1);
            self.preview_kb_n = Some(if cur <= 1 { max_n } else { cur - 1 });
            self.push_panel();
            return;
        }
        if name == self.custom_shortcut("panelScrollDown") {
            self.preview_scroll_delta += 1;
            self.push_panel();
            return;
        }
        if name == self.custom_shortcut("panelScrollUp") {
            self.preview_scroll_delta -= 1;
            self.push_panel();
            return;
        }
        let imod_prefix = format!("{}+", config::get_s(&self.settings, "panelInsertMod", "Alt"));
        if !imod_prefix.eq("+") {
            if let Some(Ok(n)) = name.strip_prefix(&imod_prefix).map(|d| d.parse::<usize>()) {
                self.send("insert", json!({"gen": gen, "n": n}));
            }
        }
    }

    fn on_settings_msg(&mut self, msg: Value) {
        let t = msg.get("type").and_then(Value::as_str).unwrap_or("");
        let req_id = msg.get("id").cloned();
        let reply = |h: &Host, mut body: Value| {
            if let Some(id) = req_id.clone() {
                if let Some(m) = body.as_object_mut() {
                    m.insert("id".into(), id);
                }
            }
            h.settings_proc.send(body);
        };
        match t {
            "getSettings" => {
                reply(
                    self,
                    json!({
                        "type": "settings",
                        "saved": self.settings,
                        "dark": self.dark(),
                        "paused": self.paused,
                        "version": env!("CARGO_PKG_VERSION"),
                        "imeStates": self.ime_states,
                        "hotkeysUnavailable": self.hotkeys_unavailable,
                    }),
                );
            }
            "draftSettings" => {
                self.draft = msg.get("draft").and_then(Value::as_object).cloned();
                self.push_panel();
            }
            "saveSettings" => {
                if let Some(s) = msg.get("saved").and_then(Value::as_object).cloned() {
                    let key = s
                        .get("apiKey")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    let ov_key = s
                        .get("aiOverrideKey")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string();
                    let provider = s.get("provider").cloned().unwrap_or(json!("openai"));
                    let mut clean = s;
                    clean.insert("apiKey".into(), json!(""));
                    clean.insert("aiOverrideKey".into(), json!(""));
                    self.settings = clean;
                    self.draft = None;
                    config::save(&self.o.user_data, &self.settings);
                    self.sync_login_item();
                    self.update_hotkeys();
                    self.sync_tray();
                    let lang = resolve_lang(&self.ui_lang());
                    let lang_msg = json!({"type": "setLang", "lang": lang});
                    if self.popup_proc.is_open() {
                        self.popup_proc.send(lang_msg.clone());
                    }
                    if self.vocab_proc.is_open() {
                        self.vocab_proc.send(lang_msg.clone());
                    }
                    if self.ocr_proc.is_open() {
                        self.ocr_proc.send(lang_msg);
                    }
                    if !ov_key.is_empty() {
                        secrets::set_key("ai_override", &ov_key);
                    }
                    if !key.is_empty() {
                        let req_id_copy = req_id.clone();
                        self.request(
                            "secret.set",
                            json!({"provider": provider, "key": key}),
                            10_000,
                            Box::new(move |h, _| {
                                h.send("config.set", json!({"config": h.backend_config()}));
                                let mut resp = json!({"type": "saved"});
                                if let Some(id) = req_id_copy {
                                    resp["id"] = id;
                                }
                                h.settings_proc.send(resp);
                            }),
                        );
                    } else {
                        self.send("config.set", json!({"config": self.backend_config()}));
                        reply(self, json!({"type": "saved"}));
                    }
                    self.push_panel();
                }
            }
            "setPaused" => {
                if let Some(p) = msg.get("paused").and_then(Value::as_bool) {
                    self.set_paused(p);
                }
            }
            "svcKeys" => {
                self.request(
                    "secret.status",
                    json!({}),
                    5000,
                    Box::new(move |h, r| {
                        let mut resp = json!({"type": "svcKeys", "keys": r.get("keys").cloned().unwrap_or(json!({}))});
                        if let Some(id) = req_id {
                            resp["id"] = id;
                        }
                        h.settings_proc.send(resp);
                    }),
                );
            }
            "svcTest" => {
                let svc = msg.get("service").cloned().unwrap_or(json!({}));
                let key = msg.get("key").cloned().unwrap_or(json!(""));
                self.request(
                    "service.test",
                    json!({"service": svc, "key": key}),
                    30_000,
                    Box::new(move |h, mut r| {
                        if let Some(o) = r.as_object_mut() {
                            o.insert("type".into(), json!("svcTest"));
                            if let Some(id) = req_id {
                                o.insert("id".into(), id);
                            }
                        }
                        h.settings_proc.send(r);
                    }),
                );
            }
            "svcModels" => {
                let svc = msg.get("service").cloned().unwrap_or(json!({}));
                let key = msg.get("key").cloned().unwrap_or(json!(""));
                self.request(
                    "service.models",
                    json!({"service": svc, "key": key}),
                    30_000,
                    Box::new(move |h, mut r| {
                        if let Some(o) = r.as_object_mut() {
                            o.insert("type".into(), json!("svcModels"));
                            if let Some(id) = req_id {
                                o.insert("id".into(), id);
                            }
                        }
                        h.settings_proc.send(r);
                    }),
                );
            }
            "cacheStats" => {
                self.request(
                    "cache.stats",
                    json!({}),
                    5000,
                    Box::new(move |h, mut r| {
                        if let Some(o) = r.as_object_mut() {
                            o.insert("type".into(), json!("cacheStats"));
                            if let Some(id) = req_id {
                                o.insert("id".into(), id);
                            }
                        }
                        h.settings_proc.send(r);
                    }),
                );
            }
            "cacheClear" => {
                self.request(
                    "cache.clear",
                    json!({}),
                    5000,
                    Box::new(move |h, mut r| {
                        if let Some(o) = r.as_object_mut() {
                            o.insert("type".into(), json!("cacheStats"));
                            if let Some(id) = req_id {
                                o.insert("id".into(), id);
                            }
                        }
                        h.settings_proc.send(r);
                    }),
                );
            }
            "openLogs" => {
                let logs = self.o.user_data.join("logs");
                let _ = std::fs::create_dir_all(&logs);
                win::open_path(&logs.to_string_lossy());
            }
            "openVocab" => {
                self.open_vocab();
            }
            "openPopup" => {
                self.open_popup(Some(""), false);
            }
            "triggerOcr" => {
                let want_tr = msg.get("translate").and_then(Value::as_bool).unwrap_or(false);
                self.trigger_ocr(want_tr);
            }
            "recordShortcut" => {
                self.recording_shortcut = msg.get("on").and_then(Value::as_bool).unwrap_or(false);
                self.update_hotkeys();
            }
            "shortcutAvailable" => {
                let acc = msg.get("accel").and_then(Value::as_str).unwrap_or("");
                let for_id = msg.get("forId").and_then(Value::as_str).unwrap_or("");
                reply(
                    self,
                    json!({"type": "shortcutAvailable", "ok": system::hotkey_available(acc), "accel": acc, "forId": for_id}),
                );
            }
            "openLink" => {
                let dir = self.o.exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();
                let notices = dir.join("THIRD_PARTY_NOTICES.txt");
                let cedict = dir.join("data").join("cedict.LICENSE");
                let license = dir.join("LICENSE.txt");
                match msg.get("id").and_then(Value::as_str).unwrap_or("") {
                    "home" => win::open_path(REPO_URL),
                    "issues" => win::open_path(&format!("{REPO_URL}/issues")),
                    "releases" => win::open_path(&format!("{REPO_URL}/releases")),
                    "notices" => {
                        if notices.is_file() {
                            win::open_path(&notices.to_string_lossy());
                        } else if cedict.is_file() {
                            win::open_path(&cedict.to_string_lossy());
                        } else {
                            win::open_path(REPO_URL);
                        }
                    }
                    "license" => {
                        if license.is_file() {
                            win::open_path(&license.to_string_lossy());
                        } else {
                            win::open_path(&format!("{REPO_URL}/blob/main/LICENSE"));
                        }
                    }
                    _ => win::open_path(REPO_URL),
                }
            }
            "quit" => {
                self.stopping = true;
            }
            _ => {}
        }
    }

    fn on_tool_msg(&mut self, tag: &str, msg: Value) {
        let typ = msg.get("type").and_then(Value::as_str).unwrap_or("");
        match (tag, typ) {
            ("popup", "ready") => {
                self.popup_ready = true;
                if let Some(mut init) = self.pending_popup.take() {
                    let auto_tr = init.get("autoTranslate").and_then(Value::as_bool).unwrap_or(false);
                    let text = init.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                    init["autoTranslate"] = json!(false);
                    self.popup_proc.send(init);
                    if auto_tr && !text.trim().is_empty() {
                        self.start_popup_translate(&text, "auto");
                    }
                }
            }
            ("popup", "setPinned") => {
                let p = msg.get("pinned").and_then(Value::as_bool).unwrap_or(true);
                self.settings.insert("popupPinned".into(), json!(p));
                config::save(&self.o.user_data, &self.settings);
            }
            ("ocr", "setMergeLines") => {
                let m = msg.get("merge").and_then(Value::as_bool).unwrap_or(true);
                self.settings.insert("ocrMergeLines".into(), json!(m));
                config::save(&self.o.user_data, &self.settings);
            }
            ("popup", "openVocab") => self.open_vocab(),
            ("popup", "translate") | ("ocr", "translate") => {
                let text = msg.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                let target = msg.get("target").and_then(Value::as_str).unwrap_or("auto").to_string();
                if tag == "ocr" {
                    self.open_popup(Some(&text), true);
                } else {
                    self.start_popup_translate(&text, &target);
                }
            }
            ("popup", "translateAi") => {
                let text = msg.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if text.is_empty() {
                    return;
                }
                let target_pref = msg.get("target").and_then(Value::as_str).unwrap_or("auto");
                let detected = free::detect_lang(&text);
                let target = free::resolve_target(detected, target_pref);
                let zh = resolve_lang(&self.ui_lang()) == "zh-CN";
                let timeout_s = config::get_f(&self.settings, "timeout", 8.0).clamp(3.0, 30.0);
                let settings_c = self.settings.clone();
                let seq = self.popup_req_seq.load(Ordering::SeqCst);
                let seq_arc = self.popup_req_seq.clone();
                let dict_fb_c = self.build_word_dict_fallback(&text, detected, target, zh);
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let (svc, key) = ai_tasks::resolve_ai_service(&settings_c);
                    let mut res = match ai_tasks::ai_translate(&svc, &key, &text, target, timeout_s) {
                        Ok((out, ms)) => json!({
                            "type": "engineResult",
                            "engine": "ai",
                            "ok": true,
                            "deferred": false,
                            "skipped": false,
                            "ms": ms,
                            "text": out,
                        }),
                        Err(e) => {
                            let err_msg = if zh {
                                format!(
                                    "AI 错误：{}",
                                    if e.kind == "noKey" { "尚未配置 API Key".into() } else { e.kind }
                                )
                            } else {
                                format!(
                                    "AI error: {}",
                                    if e.kind == "noKey" { "API key not configured".into() } else { e.kind }
                                )
                            };
                            json!({
                                "type": "engineResult",
                                "engine": "ai",
                                "ok": false,
                                "deferred": false,
                                "skipped": false,
                                "ms": 0,
                                "error": err_msg,
                            })
                        }
                    };
                    if let Some(fb) = dict_fb_c.as_ref() {
                        enrich_engine_result_with_dict(&mut res, fb);
                    }
                    if seq_arc.load(Ordering::SeqCst) == seq {
                        let _ = tx.send(Ev::PopupToFront(res));
                    }
                });
            }
            ("popup", "copy") | ("ocr", "copy") => {
                if let Some(t) = msg.get("text").and_then(Value::as_str) {
                    capture::set_clipboard_own(t);
                }
            }
            ("popup", "vocabUpsert") | ("ocr", "vocabUpsert") | ("popup", "vocabSetFlags") => {
                let src = msg.get("source").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if src.is_empty() {
                    return;
                }
                let tr_in = msg.get("translation").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let ph_in = msg.get("phonetic").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let ex_in = msg.get("examples").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let inf_in = msg.get("exchange").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let tag_in = msg.get("sourceTag").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let add_v = msg.get("inVocab").and_then(Value::as_bool);
                let add_s = msg.get("starred").and_then(Value::as_bool);

                // Match local offline dict FIRST (ECDICT 770k / CC-CEDICT), then merge Bing/Popup data!
                let dict_hit = self.local_dict.lookup_exact(&src);
                let kind = infer_kind(&src).to_string();
                let mut entry = VocabEntry {
                    kind,
                    source: src.clone(),
                    phonetic: ph_in.clone(),
                    translation: tr_in.clone(),
                    examples: ex_in.clone(),
                    exchange: inf_in.clone(),
                    source_tag: tag_in.clone(),
                    ..Default::default()
                };
                if let Some(d) = dict_hit {
                    if !d.word.is_empty() && d.word.eq_ignore_ascii_case(&src) {
                        entry.source = d.word;
                    }
                    if entry.phonetic.is_empty() && !d.phonetic.is_empty() {
                        entry.phonetic = format!("/{}/", d.phonetic.trim_matches('/'));
                    }
                    if !d.translation.is_empty() {
                        // Prefer richer multi-line dictionary definition; append extra Bing info only if dict empty
                        entry.translation = d.translation;
                    }
                    entry.english_def = d.definition;
                    entry.pos = d.pos;
                    if !d.exchange.is_empty() {
                        entry.exchange = d.exchange;
                    }
                    entry.tags = if d.oxford {
                        format!("{} oxford", d.tags).trim().to_string()
                    } else {
                        d.tags
                    };
                    entry.collins = d.collins as i64;
                    entry.bnc = d.bnc as i64;
                    if entry.source_tag.is_empty() {
                        entry.source_tag = d.source_tag;
                    }
                }
                if let Some(db) = self.vocab() {
                    let _ = db.upsert_rich(&entry, add_v, add_s);
                    if self.vocab_proc.is_open() {
                        self.vocab_proc.send(json!({"type": "refresh"}));
                    }
                }
            }
            ("popup", "literature") => {
                let text = msg.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                let style = msg.get("style").and_then(Value::as_str).unwrap_or("academic").to_string();
                let settings_c = self.settings.clone();
                let timeout_s = config::get_f(&self.settings, "timeout", 30.0);
                let zh = resolve_lang(&self.ui_lang()) == "zh-CN";
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let (svc, key) = ai_tasks::resolve_ai_service(&settings_c);
                    let res = ai_tasks::literature_translate(&svc, &key, &text, &style, timeout_s, zh);
                    let mut v = serde_json::to_value(&res).unwrap_or_else(|_| json!({}));
                    v["type"] = json!("literatureResult");
                    let _ = tx.send(Ev::PopupToFront(v));
                });
            }
            ("popup", "literatureFollowUp") => {
                let source = msg.get("source").and_then(Value::as_str).unwrap_or("").to_string();
                let translation = msg.get("translation").and_then(Value::as_str).unwrap_or("").to_string();
                let question = msg.get("question").and_then(Value::as_str).unwrap_or("").to_string();
                let history: Vec<ai_tasks::FollowUpTurn> = msg
                    .get("history")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let settings_c = self.settings.clone();
                let timeout_s = config::get_f(&self.settings, "timeout", 30.0);
                let zh = resolve_lang(&self.ui_lang()) == "zh-CN";
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let (svc, key) = ai_tasks::resolve_ai_service(&settings_c);
                    let res = ai_tasks::literature_followup(
                        &svc, &key, &source, &translation, &history, &question, timeout_s, zh,
                    );
                    let mut v = serde_json::to_value(&res).unwrap_or_else(|_| json!({}));
                    v["type"] = json!("literatureFollowUpResult");
                    let _ = tx.send(Ev::PopupToFront(v));
                });
            }
            ("popup", "practice") => {
                let zh_src = msg.get("sourceZh").and_then(Value::as_str).unwrap_or("").to_string();
                let en = msg.get("userEn").and_then(Value::as_str).unwrap_or("").to_string();
                let settings_c = self.settings.clone();
                let timeout_s = config::get_f(&self.settings, "timeout", 30.0);
                let ui_zh = resolve_lang(&self.ui_lang()) == "zh-CN";
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let (svc, key) = ai_tasks::resolve_ai_service(&settings_c);
                    let res = ai_tasks::practice_check(&svc, &key, &zh_src, &en, timeout_s, ui_zh);
                    let mut v = serde_json::to_value(&res).unwrap_or_else(|_| json!({}));
                    v["type"] = json!("practiceResult");
                    let _ = tx.send(Ev::PopupToFront(v));
                });
            }
            ("ocr", "ready") => {
                self.ocr_ready = true;
                if let Some(init) = self.pending_ocr.take() {
                    self.ocr_proc.send(init);
                }
            }
            ("ocr", "recapture") => {
                let want_tr = msg.get("translate").and_then(Value::as_bool).unwrap_or(false);
                self.trigger_ocr(want_tr);
            }
            ("vocab", "onlineLookup") => {
                let query = msg.get("query").and_then(Value::as_str).unwrap_or("").trim().to_string();
                let seq = msg.get("seq").and_then(Value::as_u64).unwrap_or(0);
                if query.is_empty() {
                    return;
                }
                let mirror = config::get_s(&self.settings, "googleMirror", "https://translate.google.com").to_string();
                let google_fallback = config::get_b(&self.settings, "googleUseFallback", false);
                let timeout_s = config::get_f(&self.settings, "timeout", 8.0).clamp(3.0, 20.0);
                let zh = resolve_lang(&self.ui_lang()) == "zh-CN";
                let tx = self.tx.clone();
                std::thread::spawn(move || {
                    let detected = free::detect_lang(&query);
                    let target = free::resolve_target(detected, "auto");
                    let is_zh_src = detected.starts_with("zh");

                    let q1 = query.clone();
                    let m1 = mirror.clone();
                    let h_dict = std::thread::spawn(move || {
                        free::translate_engine("bing_dict", &q1, detected, target, &m1, google_fallback, timeout_s, zh)
                    });
                    let q2 = query.clone();
                    let m2 = mirror.clone();
                    let h_tr = std::thread::spawn(move || {
                        let g = free::translate_engine("google", &q2, detected, target, &m2, google_fallback, timeout_s, zh);
                        if g.ok && !g.skipped && !g.text.trim().is_empty() {
                            g
                        } else {
                            let b = free::translate_engine("bing", &q2, detected, target, &m2, google_fallback, timeout_s, zh);
                            if b.ok && !b.skipped && !b.text.trim().is_empty() { b } else { g }
                        }
                    });

                    let mut hits: Vec<Value> = Vec::new();
                    let mut last_err = String::new();

                    if let Ok(dr) = h_dict.join() {
                        if dr.ok && !dr.skipped && (!dr.defs.is_empty() || !dr.text.trim().is_empty()) {
                            let tr_lines = if !dr.defs.is_empty() {
                                dr.defs
                                    .iter()
                                    .map(|d| {
                                        if d.pos.trim().is_empty() {
                                            d.meaning.trim().to_string()
                                        } else {
                                            format!("{} {}", d.pos.trim(), d.meaning.trim())
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            } else {
                                dr.text.trim().to_string()
                            };
                            hits.push(json!({
                                "word": query,
                                "phonetic": dr.phonetics.join("  "),
                                "translation": tr_lines,
                                "exchange": dr.inflections,
                                "examples": dr.examples.join("\n"),
                                "sourceTag": if zh { "Bing 词典" } else { "Bing Dict" },
                                "isZh": is_zh_src,
                            }));
                        } else if !dr.error.is_empty() && !dr.skipped {
                            last_err = dr.error;
                        }
                    }

                    if let Ok(tr) = h_tr.join() {
                        if tr.ok && !tr.skipped && !tr.text.trim().is_empty() {
                            let tag = match tr.engine.as_str() {
                                "bing" => "Bing",
                                _ => "Google",
                            };
                            hits.push(json!({
                                "word": query,
                                "phonetic": "",
                                "translation": tr.text.trim(),
                                "exchange": "",
                                "examples": "",
                                "sourceTag": tag,
                                "isZh": is_zh_src,
                            }));
                        } else if !tr.error.is_empty() && !tr.skipped {
                            last_err = tr.error;
                        }
                    }

                    let ok = !hits.is_empty();
                    let _ = tx.send(Ev::VocabToFront(json!({
                        "type": "onlineResult",
                        "seq": seq,
                        "query": query,
                        "ok": ok,
                        "hits": hits,
                        "error": if ok { String::new() } else if !last_err.is_empty() { last_err } else if zh { "未获取到在线释义".into() } else { "No online result found".into() },
                    })));
                });
            }
            _ => {}
        }
    }

    fn on_tray(&mut self, a: TrayAction) {
        match a {
            TrayAction::LeftClick => match config::get_s(&self.settings, "trayClickAction", "settings") {
                "inputTranslate" => self.open_popup(Some(""), false),
                "ocrRecognize" => self.trigger_ocr(false),
                "ocrTranslate" => self.trigger_ocr(true),
                "vocab" => self.open_vocab(),
                "none" => {}
                _ => self.open_settings(None),
            },
            TrayAction::InputTranslate => self.open_popup(Some(""), false),
            TrayAction::SelectionTranslate => self.trigger_selection_translate(),
            TrayAction::OcrRecognize => self.trigger_ocr(false),
            TrayAction::OcrTranslate => self.trigger_ocr(true),
            TrayAction::OpenVocab => self.open_vocab(),
            TrayAction::ToggleClipboardMonitor => {
                let next = !config::get_b(&self.settings, "clipboardMonitor", false);
                self.settings.insert("clipboardMonitor".into(), json!(next));
                config::save(&self.o.user_data, &self.settings);
                self.sync_tray();
            }
            TrayAction::SetAutoCopy(mode) => {
                self.settings.insert("autoCopy".into(), json!(mode));
                config::save(&self.o.user_data, &self.settings);
                self.sync_tray();
            }
            TrayAction::OpenSettings => self.open_settings(None),
            TrayAction::TogglePaused => {
                self.set_paused(!self.paused);
                self.sync_tray();
            }
            TrayAction::CheckUpdates => win::open_path(&format!("{REPO_URL}/releases")),
            TrayAction::OpenLogs => {
                let logs = self.o.user_data.join("logs");
                let _ = std::fs::create_dir_all(&logs);
                win::open_path(&logs.to_string_lossy());
            }
            TrayAction::Restart => {
                self.restarting = true;
                self.stopping = true;
            }
            TrayAction::Quit => {
                self.stopping = true;
            }
        }
    }

    fn run(mut self, rx: mpsc::Receiver<Ev>) {
        self.start_backend();
        self.update_hotkeys();
        self.sync_login_item();
        self.sync_tray();
        log::info(format!("started pure-rust host v{}", env!("CARGO_PKG_VERSION")));
        while !self.stopping {
            let now = Instant::now();
            let next = self
                .timers
                .iter()
                .map(|t| t.0)
                .chain(self.pending.values().map(|p| p.0))
                .min();
            let ev = match next {
                Some(t) if t <= now => None,
                Some(t) => match rx.recv_timeout(t - now) {
                    Ok(e) => Some(e),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(_) => break,
                },
                None => match rx.recv() {
                    Ok(e) => Some(e),
                    Err(_) => break,
                },
            };
            if let Some(e) = ev {
                match e {
                    Ev::Backend(be) => self.on_backend(be),
                    Ev::Sys(se) => match se {
                        SysEvent::Hotkey(name) => self.on_hotkey(&name),
                        SysEvent::HotkeysUnavailable(list) => {
                            self.hotkeys_unavailable = list;
                            self.push_settings_status();
                        }
                        SysEvent::OpenSettings => self.open_settings(None),
                        SysEvent::ThemeChanged => {
                            self.push_panel();
                            self.push_settings_status();
                        }
                    },
                    Ev::Ui(act) => match act {
                        UiAction::Insert { gen, n } => self.send("insert", json!({"gen": gen, "n": n})),
                        UiAction::Copy { gen, n } => self.copy_item(gen, n),
                        UiAction::Retry { gen, n } => self.send("retry", json!({"gen": gen, "n": n})),
                        UiAction::CollapsePreview => {
                            self.preview_requested = false;
                            self.preview_collapsed = true;
                            self.push_panel();
                        }
                    },
                    Ev::Settings(SettingsEvent::Message(m)) => self.on_settings_msg(m),
                    Ev::Settings(SettingsEvent::Exited) => {
                        self.draft = None;
                        self.recording_shortcut = false;
                        self.update_hotkeys();
                        self.push_panel();
                    }
                    Ev::Tool(ToolEvent::Message(tag, m)) => self.on_tool_msg(tag, m),
                    Ev::Tool(ToolEvent::Exited(tag)) => {
                        if tag == "popup" {
                            self.popup_ready = false;
                            self.pending_popup = None;
                        } else if tag == "ocr" {
                            self.ocr_ready = false;
                            self.pending_ocr = None;
                        }
                    }
                    Ev::Tray(a) => self.on_tray(a),
                    Ev::Clipboard(text) => {
                        if !self.paused && config::get_b(&self.settings, "clipboardMonitor", false) {
                            if config::get_b(&self.settings, "selectionMergeLines", false) {
                                let merged = translate_shared::ocr_text::merge_ocr_lines(&text);
                                self.open_popup_with_raw(Some(&merged), Some(&text), true);
                            } else {
                                self.open_popup_with_raw(Some(&text), Some(&text), true);
                            }
                        }
                    }
                    Ev::SelectionCaptured(maybe) => {
                        match maybe {
                            Some(txt) => {
                                if config::get_b(&self.settings, "selectionMergeLines", false) {
                                    let merged = translate_shared::ocr_text::merge_ocr_lines(&txt);
                                    self.open_popup_with_raw(Some(&merged), Some(&txt), true);
                                } else {
                                    self.open_popup_with_raw(Some(&txt), Some(&txt), true);
                                }
                            }
                            None => self.open_popup(Some(""), false),
                        }
                    }
                    Ev::OcrDone { translate, result } => match result {
                        Ok((raw, tag, w, h, ms)) => {
                            let lang = resolve_lang(&self.ui_lang());
                            let zh = lang == "zh-CN";
                            let merge_lines = config::get_b(&self.settings, "ocrMergeLines", false);
                            let text = if merge_lines {
                                translate_shared::ocr_text::merge_ocr_lines(&raw)
                            } else {
                                raw.clone()
                            };
                            if translate && !text.trim().is_empty() {
                                self.open_popup_with_raw(Some(&text), Some(&raw), true);
                            } else {
                                let shown = if text.trim().is_empty() {
                                    if zh {
                                        "未识别到文字，请尝试放大选区或确认文字清晰。"
                                    } else {
                                        "No text detected. Try selecting a larger or clearer area."
                                    }
                                    .to_string()
                                } else {
                                    text
                                };
                                let msg = json!({
                                    "type": if self.ocr_proc.is_open() { "focus" } else { "init" },
                                    "dark": self.dark(),
                                    "lang": lang,
                                    "text": shown,
                                    "rawText": raw,
                                    "mergeLines": merge_lines,
                                    "translateAfter": translate,
                                    "meta": format!("Windows.Media.Ocr ({tag}) · {w}×{h} · {ms} ms"),
                                });
                                if self.ocr_proc.is_open() && self.ocr_ready {
                                    self.ocr_proc.send(msg);
                                } else {
                                    self.pending_ocr = Some(msg);
                                    let args = [
                                        format!("--lang={lang}"),
                                        format!("--user-data-dir={}", self.o.user_data.to_string_lossy()),
                                    ];
                                    let _ = self
                                        .ocr_proc
                                        .ensure_open_args(&args, None, self.tx.clone());
                                }
                            }
                        }
                        Err(err) => {
                            win::message_box("Translate OCR", &err, false);
                        }
                    },
                    Ev::PopupToFront(msg) => {
                        if self.popup_proc.is_open() {
                            self.popup_proc.send(msg);
                        }
                    }
                    Ev::VocabToFront(msg) => {
                        if self.vocab_proc.is_open() {
                            self.vocab_proc.send(msg);
                        }
                    }
                }
            }
            self.fire_due();
        }
        tray::stop();
        self.popup_proc.close();
        self.vocab_proc.close();
        self.ocr_proc.close();
        self.settings_proc.close();
        self.backend.stop(1500);
        self.panel.stop();
        if self.restarting {
            let _ = std::process::Command::new(&self.o.exe).spawn();
        }
        log::info("exited cleanly");
    }
}

#[derive(Clone)]
struct WordDictFallback {
    phonetics: Vec<String>,
    defs: Vec<Value>,
    inflections: String,
}

fn is_single_word_lookup(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.chars().count() > 40 {
        return false;
    }
    if t.contains(['.', '!', '?', '。', '！', '？', '\n', ';', '；', ',', '，']) {
        return false;
    }
    t.split_whitespace().count() <= 2
}

fn enrich_engine_result_with_dict(msg: &mut Value, fb: &WordDictFallback) {
    if !msg.get("ok").and_then(Value::as_bool).unwrap_or(false)
        || msg.get("skipped").and_then(Value::as_bool).unwrap_or(false)
        || msg.get("deferred").and_then(Value::as_bool).unwrap_or(false)
    {
        return;
    }
    let has_defs = msg
        .get("defs")
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let has_phonetics = msg
        .get("phonetics")
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    let has_inflections = msg
        .get("inflections")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_defs {
        msg["defs"] = Value::Array(fb.defs.clone());
        msg["dictEnriched"] = json!(true);
    }
    if !has_phonetics && !fb.phonetics.is_empty() {
        msg["phonetics"] = json!(fb.phonetics);
    }
    if !has_inflections && !fb.inflections.is_empty() {
        msg["inflections"] = json!(fb.inflections);
    }
}

fn main() {
    win::enable_dpi_awareness();
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--settings") {
        if let Err(e) = translate_settings::run() {
            eprintln!("settings failed: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--popup") {
        if let Err(e) = translate_settings::popup::run() {
            eprintln!("popup failed: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--ocr") {
        if let Err(e) = translate_settings::ocr_ui::run() {
            eprintln!("ocr failed: {e}");
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--vocab") {
        let user_data = args
            .iter()
            .find_map(|a| a.strip_prefix("--user-data-dir="))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
                PathBuf::from(appdata).join("Translate")
            });
        let dark = args.iter().any(|a| a == "--dark");
        let zh = args
            .iter()
            .find_map(|a| a.strip_prefix("--lang="))
            .map(|l| l == "zh-CN" || l == "zh")
            .unwrap_or_else(|| resolve_lang("system") == "zh-CN");
        if let Err(e) = translate_settings::vocab_ui::run(user_data, dark, zh) {
            eprintln!("vocab failed: {e}");
            std::process::exit(1);
        }
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--demo-panel-png") {
        let dir = args.get(pos + 1).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        if let Err(e) = panel_d2d::render_demo_pngs(&dir) {
            eprintln!("demo failed: {e}");
            std::process::exit(1);
        }
        return;
    }

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Translate.exe"));
    let user_data = args
        .iter()
        .find_map(|a| a.strip_prefix("--user-data-dir="))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
            PathBuf::from(appdata).join("Translate")
        });

    let profile = user_data.to_string_lossy().to_string();
    if system::already_running(&profile) {
        return;
    }
    log::init(&user_data);

    let test_mode = args.iter().any(|a| a == "--test");
    let test_source = args
        .iter()
        .find_map(|a| a.strip_prefix("--source="))
        .unwrap_or("")
        .to_string();
    let translator_live = args.iter().any(|a| a == "--translator=live");
    let login_items = !test_mode && std::env::var_os("TRANSLATE_NO_LOGIN_ITEM").is_none();

    let (tx, rx) = mpsc::channel::<Ev>();
    let tx_sys = tx.clone();
    system::start(&profile, move |se| {
        let _ = tx_sys.send(Ev::Sys(se));
    });

    let (tray_tx, tray_rx) = mpsc::channel::<TrayAction>();
    let tx_tray_fwd = tx.clone();
    std::thread::spawn(move || {
        for a in tray_rx {
            if tx_tray_fwd.send(Ev::Tray(a)).is_err() {
                break;
            }
        }
    });
    let initial_cfg = config::load(&user_data).settings;
    tray::start(
        tray_tx,
        TrayState {
            paused: false,
            clipboard_monitor: config::get_b(&initial_cfg, "clipboardMonitor", false),
            auto_copy: config::get_s(&initial_cfg, "autoCopy", "off").to_string(),
            lang: resolve_lang(config::get_s(&initial_cfg, "uiLang", "system")).to_string(),
        },
    );

    let (clip_tx, clip_rx) = mpsc::channel::<String>();
    let tx_clip_fwd = tx.clone();
    std::thread::spawn(move || {
        for c in clip_rx {
            if tx_clip_fwd.send(Ev::Clipboard(c)).is_err() {
                break;
            }
        }
    });
    capture::start_clipboard_monitor(clip_tx, config::get_b(&initial_cfg, "clipboardMonitor", false));

    let host = Host::new(
        tx,
        Options {
            user_data,
            exe,
            login_items,
            test_source,
            test_mode,
            translator_live,
        },
    );
    host.run(rx);
}
