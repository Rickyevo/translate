//! Settings (config.json) in %APPDATA%\Translate — 100% compatible with existing builds.

use serde_json::{json, Map, Value};
use std::fs;
use std::path::Path;

pub const DEFAULTS: &str = include_str!("../../../../app/src-tauri/defaults.json");

pub const ALL_POPUP_ENGINES: &[&str] = &[
    "bing_dict",
    "google",
    "bing",
    "transmart",
    "yandex",
    "ai",
];

pub const DEFAULT_POPUP_ENGINES: &[&str] = &[
    "bing_dict",
    "google",
    "bing",
    "transmart",
    "ai",
];

pub fn defaults() -> Map<String, Value> {
    let mut m = serde_json::from_str::<Value>(DEFAULTS)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    // Merged popup / OCR / clipboard / vocab defaults (kept here so app/src-tauri/defaults.json stays untouched)
    let mut sc = m
        .remove("shortcuts")
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    sc.entry("selectionTranslate").or_insert_with(|| json!("Alt+Q"));
    sc.entry("inputTranslate").or_insert_with(|| json!("Alt+W"));
    sc.entry("ocrRecognize").or_insert_with(|| json!("Alt+S"));
    sc.entry("ocrTranslate").or_insert_with(|| json!("Alt+D"));
    sc.entry("panelPreview").or_insert_with(|| json!("Alt+`"));
    sc.entry("panelPrev").or_insert_with(|| json!("Alt+Up"));
    sc.entry("panelNext").or_insert_with(|| json!("Alt+Down"));
    sc.entry("panelScrollUp").or_insert_with(|| json!("Alt+PageUp"));
    sc.entry("panelScrollDown").or_insert_with(|| json!("Alt+PageDown"));
    m.insert("shortcuts".into(), Value::Object(sc));
    m.entry("panelInsertMod").or_insert_with(|| json!("Alt"));
    m.entry("panelCopyMod").or_insert_with(|| json!("Alt+Shift"));

    m.entry("popupEngines")
        .or_insert_with(|| json!(DEFAULT_POPUP_ENGINES));
    m.entry("aiAutoTranslate")
        .or_insert_with(|| json!(false));
    m.entry("ocrMergeLines")
        .or_insert_with(|| json!(false));
    m.entry("selectionMergeLines")
        .or_insert_with(|| json!(false));
    m.entry("googleMirror")
        .or_insert_with(|| json!("https://translate.google.com"));
    m.entry("googleUseFallback")
        .or_insert_with(|| json!(false));
    m.entry("clipboardMonitor").or_insert_with(|| json!(false));
    m.entry("autoCopy").or_insert_with(|| json!("off"));
    m.entry("trayClickAction")
        .or_insert_with(|| json!("settings"));
    m.entry("popupPinned").or_insert_with(|| json!(true));
    m.entry("aiOverrideEnabled").or_insert_with(|| json!(false));
    m.entry("aiOverride").or_insert_with(|| json!({}));
    m
}

pub struct Loaded {
    pub settings: Map<String, Value>,
    pub legacy_key: Option<(String, String)>,
}

pub fn load(dir: &Path) -> Loaded {
    let mut s = defaults();
    let mut legacy_key = None;
    if let Some(mut raw) = fs::read_to_string(dir.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
    {
        if let Some(k) = raw
            .get("apiKey")
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
        {
            let provider = raw
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("openai")
                .to_string();
            legacy_key = Some((provider, k.to_string()));
        }
        raw.remove("endpoint");
        raw.remove("model");
        if let Some(o) = raw.get("opacity").and_then(Value::as_f64) {
            let o = if (o - 0.97).abs() < 1e-9 {
                1.0
            } else {
                o.clamp(0.9, 1.0)
            };
            raw.insert("opacity".into(), json!(o));
        }
        let shortcuts = merge(
            s.get("shortcuts").cloned().unwrap_or_else(|| json!({})),
            raw.remove("shortcuts").unwrap_or_else(|| json!({})),
        );
        for (k, v) in raw {
            s.insert(k, v);
        }
        s.insert("shortcuts".into(), shortcuts);
        if !s.get("services").map(Value::is_object).unwrap_or(false) {
            s.insert("services".into(), json!({}));
        }
        if !s.get("aiOverride").map(Value::is_object).unwrap_or(false) {
            s.insert("aiOverride".into(), json!({}));
        }
    }
    s.insert("apiKey".into(), json!(""));
    Loaded {
        settings: s,
        legacy_key,
    }
}

fn merge(base: Value, over: Value) -> Value {
    match (base, over) {
        (Value::Object(mut b), Value::Object(o)) => {
            for (k, v) in o {
                b.insert(k, v);
            }
            Value::Object(b)
        }
        (b, _) => b,
    }
}

pub fn save(dir: &Path, s: &Map<String, Value>) {
    let mut s = s.clone();
    s.remove("apiKey");
    s.remove("aiOverrideKey");
    let _ = fs::create_dir_all(dir);
    if let Ok(text) = serde_json::to_string_pretty(&s) {
        let _ = fs::write(dir.join("config.json"), text);
    }
}

pub fn get_f(s: &Map<String, Value>, k: &str, d: f64) -> f64 {
    s.get(k).and_then(Value::as_f64).unwrap_or(d)
}

pub fn get_s<'a>(s: &'a Map<String, Value>, k: &str, d: &'a str) -> &'a str {
    s.get(k).and_then(Value::as_str).unwrap_or(d)
}

pub fn get_b(s: &Map<String, Value>, k: &str, d: bool) -> bool {
    s.get(k).and_then(Value::as_bool).unwrap_or(d)
}

pub fn get_popup_engines(s: &Map<String, Value>) -> Vec<String> {
    if let Some(arr) = s.get("popupEngines").and_then(Value::as_array) {
        let mut out = Vec::new();
        for v in arr {
            if let Some(id) = v.as_str() {
                if ALL_POPUP_ENGINES.contains(&id) && !out.iter().any(|x| x == id) {
                    out.push(id.to_string());
                }
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    DEFAULT_POPUP_ENGINES.iter().map(|s| s.to_string()).collect()
}
