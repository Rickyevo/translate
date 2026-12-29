//! Translation services: presets, request shapes for the 4 wire formats, response parsing.

use super::errors::HttpError;
use super::http;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;
use uuid::Uuid;

pub const PRESET_IDS: &[&str] = &[
    "deepseek",
    "minimax",
    "glm",
    "siliconflow",
    "qwen",
    "kimi",
    "openrouter",
    "opencode-go",
    "ollama",
    "custom",
];

#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub provider: String,
    pub protocol: String, // openai | responses | anthropic | gemini
    pub endpoint: String,
    pub model: String,
    pub auth: String, // bearer | x-api-key | x-goog-api-key | header | query | none
    pub auth_name: String,
    pub json_mode: bool,
}

fn preset_defaults(pid: &str) -> ServiceConfig {
    match pid {
        "deepseek" => ServiceConfig {
            provider: "deepseek".into(),
            protocol: "openai".into(),
            endpoint: "https://api.deepseek.com".into(),
            model: "deepseek-v4-flash".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "minimax" => ServiceConfig {
            provider: "minimax".into(),
            protocol: "openai".into(),
            endpoint: "https://api.minimaxi.com/v1".into(),
            model: "MiniMax-M3.1-Flash".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "glm" => ServiceConfig {
            provider: "glm".into(),
            protocol: "openai".into(),
            endpoint: "https://open.bigmodel.cn/api/paas/v4".into(),
            model: "glm-5.3-flash".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "siliconflow" => ServiceConfig {
            provider: "siliconflow".into(),
            protocol: "openai".into(),
            endpoint: "https://api.siliconflow.cn/v1".into(),
            model: "zai-org/GLM-5.3-Flash".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "qwen" => ServiceConfig {
            provider: "qwen".into(),
            protocol: "openai".into(),
            endpoint: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            model: "qwen3.8-flash".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "kimi" => ServiceConfig {
            provider: "kimi".into(),
            protocol: "openai".into(),
            endpoint: "https://api.moonshot.cn/v1".into(),
            model: "kimi-k3".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "openrouter" => ServiceConfig {
            provider: "openrouter".into(),
            protocol: "openai".into(),
            endpoint: "https://openrouter.ai/api/v1".into(),
            model: "deepseek/deepseek-chat".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "ollama" => ServiceConfig {
            provider: "ollama".into(),
            protocol: "openai".into(),
            endpoint: "http://127.0.0.1:11434/v1".into(),
            model: "qwen2.5:7b".into(),
            auth: "none".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        // Legacy IDs kept for wire compatibility with old config.json files
        "openai" => ServiceConfig {
            provider: "openai".into(),
            protocol: "openai".into(),
            endpoint: "https://api.openai.com/v1".into(),
            model: "gpt-6-luna".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "claude" => ServiceConfig {
            provider: "claude".into(),
            protocol: "anthropic".into(),
            endpoint: "https://api.anthropic.com".into(),
            model: "claude-opus-5-5".into(),
            auth: "x-api-key".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "gemini" => ServiceConfig {
            provider: "gemini".into(),
            protocol: "gemini".into(),
            endpoint: "https://generativelanguage.googleapis.com/v1beta".into(),
            model: "gemini-flash-latest".into(),
            auth: "x-goog-api-key".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "grok" => ServiceConfig {
            provider: "grok".into(),
            protocol: "openai".into(),
            endpoint: "https://api.x.ai/v1".into(),
            model: "grok-4.20".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        "opencode-go" => ServiceConfig {
            provider: "opencode-go".into(),
            protocol: "openai".into(),
            endpoint: "https://opencode.ai/zen/go/v1".into(),
            model: "deepseek-v4-flash".into(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
        _ => ServiceConfig {
            provider: pid.into(),
            protocol: "openai".into(),
            endpoint: String::new(),
            model: String::new(),
            auth: "bearer".into(),
            auth_name: String::new(),
            json_mode: true,
        },
    }
}

fn lang_name(code: &str) -> &str {
    match code {
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "fr" => "French",
        "de" => "German",
        "es" => "Spanish",
        "ru" => "Russian",
        other => other,
    }
}

const SYSTEM_PREFIX: &str = "You translate Chinese input-method candidates into ";
const SYSTEM_SUFFIX: &str = ". Each candidate is a word or phrase the user may insert into a text field instead of the Chinese. Reply with only a JSON object that maps each id to its translation: natural and concise, as the user would type it, no explanations, no quotes, no alternatives. Transliterate names. Keep numbers and punctuation as they are.";

static OPENCODE_MESSAGES: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(claude-|minimax-|qwen)").unwrap());
static OPENCODE_RESPONSES: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(gpt-|grok-|muse-)").unwrap());
static OPENCODE_SESSION: Lazy<Mutex<String>> =
    Lazy::new(|| Mutex::new(format!("translate-{}", Uuid::new_v4().simple())));

static FAST_DEEPSEEK_KIMI: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(deepseek|kimi)").unwrap());
static FAST_OPENAI_EFFORT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(glm|mimo|gpt-[5-9]|o\d)").unwrap());
static FAST_RESP_EFFORT: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(gpt-|muse-|o\d)").unwrap());
static FAST_ANTH_THINK: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(qwen|minimax)").unwrap());
static FAST_GEMINI_THINK: Lazy<Regex> = Lazy::new(|| Regex::new(r"^gemini").unwrap());

static CLAUDE_EFFORT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^claude-(opus|sonnet|haiku|fable|mythos)-(5|4-[6-9])").unwrap());
static CLAUDE_FALLBACK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^claude-(opus-5-5|opus-5|fable-5-1|sonnet-5-5)$").unwrap());
static URL_SCHEME_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^https?://").unwrap());

static NO_FAST: Lazy<Mutex<HashSet<(String, String)>>> = Lazy::new(|| Mutex::new(HashSet::new()));

// Safe characters matching Python urllib.parse.quote(model, safe='-._')
pub(crate) const MODEL_SAFE_ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'!')
    .add(b'"')
    .add(b'#')
    .add(b'$')
    .add(b'%')
    .add(b'&')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b'+')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

pub fn new_session() {
    *OPENCODE_SESSION.lock() = format!("translate-{}", Uuid::new_v4().simple());
}

fn current_session() -> String {
    OPENCODE_SESSION.lock().clone()
}

pub fn resolve(service: &Map<String, Value>) -> ServiceConfig {
    let pid = service
        .get("provider")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("openai");
    let preset = preset_defaults(pid);
    let mut cfg = preset.clone();
    if let Some(s) = service.get("protocol").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        cfg.protocol = s.to_string();
    }
    if let Some(s) = service.get("endpoint").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        cfg.endpoint = s.to_string();
    }
    if let Some(s) = service.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        cfg.model = s.to_string();
    }
    if let Some(s) = service.get("auth").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        cfg.auth = s.to_string();
    }
    if let Some(s) = service.get("authName").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        cfg.auth_name = s.to_string();
    }
    if pid != "custom" {
        cfg.protocol = preset.protocol;
    }
    if pid == "opencode-go" {
        cfg.protocol = if OPENCODE_MESSAGES.is_match(&cfg.model) {
            "anthropic".to_string()
        } else if OPENCODE_RESPONSES.is_match(&cfg.model) {
            "responses".to_string()
        } else {
            "openai".to_string()
        };
    }
    cfg.provider = pid.to_string();
    cfg
}

pub fn needs_key(svc: &ServiceConfig) -> bool {
    svc.auth != "none"
}

pub(crate) fn is_opencode(svc: &ServiceConfig) -> bool {
    svc.endpoint.contains("opencode.ai")
}

fn fast_params(svc: &ServiceConfig) -> Option<Value> {
    if NO_FAST
        .lock()
        .contains(&(svc.endpoint.clone(), svc.model.clone()))
    {
        return None;
    }
    match svc.protocol.as_str() {
        "openai" => {
            if FAST_DEEPSEEK_KIMI.is_match(&svc.model) {
                Some(json!({"thinking": {"type": "disabled"}}))
            } else if FAST_OPENAI_EFFORT.is_match(&svc.model) {
                Some(json!({"reasoning_effort": "none"}))
            } else {
                None
            }
        }
        "responses" => {
            if FAST_RESP_EFFORT.is_match(&svc.model) {
                Some(json!({"reasoning": {"effort": "none"}}))
            } else {
                None
            }
        }
        "anthropic" => {
            if FAST_ANTH_THINK.is_match(&svc.model) {
                Some(json!({"thinking": {"type": "disabled"}}))
            } else {
                None
            }
        }
        "gemini" => {
            if FAST_GEMINI_THINK.is_match(&svc.model) {
                Some(json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": "minimal"}}}))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn merge_json(body: &mut Map<String, Value>, extra: Value) {
    let Value::Object(map) = extra else { return };
    for (k, v) in map {
        match (body.get_mut(&k), v) {
            (Some(Value::Object(dst)), Value::Object(src)) => {
                merge_json(dst, Value::Object(src));
            }
            (_, val) => {
                body.insert(k, val);
            }
        }
    }
}

pub(crate) fn apply_auth(svc: &ServiceConfig, key: &str, headers: &mut HashMap<String, String>, mut url: String) -> String {
    if is_opencode(svc) {
        headers.insert("x-opencode-session".into(), current_session());
        if svc.protocol == "anthropic" {
            headers.insert("x-api-key".into(), key.to_string());
        }
    }
    match svc.auth.as_str() {
        "bearer" => {
            headers.insert("Authorization".into(), format!("Bearer {key}"));
            if svc.protocol == "anthropic" && !is_opencode(svc) {
                let existing = headers.get("anthropic-beta").cloned().unwrap_or_default();
                let next = if existing.is_empty() {
                    "oauth-2025-04-20".to_string()
                } else {
                    format!("{existing},oauth-2025-04-20")
                };
                headers.insert("anthropic-beta".into(), next);
            }
        }
        "x-api-key" => {
            headers.insert("x-api-key".into(), key.to_string());
        }
        "x-goog-api-key" => {
            headers.insert("x-goog-api-key".into(), key.to_string());
        }
        "header" => {
            let name = if svc.auth_name.is_empty() {
                "Authorization"
            } else {
                &svc.auth_name
            };
            headers.insert(name.into(), key.to_string());
        }
        "query" => {
            let name = if svc.auth_name.is_empty() {
                "key"
            } else {
                &svc.auth_name
            };
            let enc_k = utf8_percent_encode(name, MODEL_SAFE_ENCODE);
            let enc_v = utf8_percent_encode(key, MODEL_SAFE_ENCODE);
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push_str(&format!("{sep}{enc_k}={enc_v}"));
        }
        _ => {}
    }
    url
}

pub fn build(
    svc: &ServiceConfig,
    key: &str,
    texts: &BTreeMap<usize, String>,
    target: &str,
    fast: bool,
) -> (String, HashMap<String, String>, Value) {
    let system = format!("{SYSTEM_PREFIX}{}{SYSTEM_SUFFIX}", lang_name(target));
    let mut user_obj = Map::new();
    for (n, t) in texts {
        user_obj.insert(n.to_string(), Value::String(t.clone()));
    }
    let user = serde_json::to_string(&Value::Object(user_obj)).unwrap_or_else(|_| "{}".into());
    let ep = svc.endpoint.trim_end_matches('/');
    let mut headers = HashMap::new();
    let (url, mut body) = match svc.protocol.as_str() {
        "anthropic" => {
            let url = if ep.ends_with("/v1") {
                format!("{ep}/messages")
            } else {
                format!("{ep}/v1/messages")
            };
            headers.insert("anthropic-version".into(), "2023-06-01".into());
            let mut b = json!({
                "model": svc.model,
                "max_tokens": 4096,
                "system": system,
                "messages": [{"role": "user", "content": user}],
            });
            if CLAUDE_EFFORT.is_match(&svc.model) {
                b["output_config"] = json!({"effort": "low"});
            }
            if CLAUDE_FALLBACK.is_match(&svc.model) && ep.contains("api.anthropic.com") {
                b["fallbacks"] = json!("default");
                headers.insert("anthropic-beta".into(), "server-side-fallback-2026-07-01".into());
            }
            (url, b)
        }
        "responses" => {
            let url = format!("{ep}/responses");
            let mut b = json!({
                "model": svc.model,
                "instructions": system,
                "input": format!("Candidates (reply with the JSON object): {user}"),
            });
            if svc.json_mode {
                b["text"] = json!({"format": {"type": "json_object"}});
            }
            (url, b)
        }
        "gemini" => {
            let model_enc = utf8_percent_encode(&svc.model, MODEL_SAFE_ENCODE);
            let url = format!("{ep}/models/{model_enc}:generateContent");
            let b = json!({
                "systemInstruction": {"parts": [{"text": system}]},
                "contents": [{"role": "user", "parts": [{"text": user}]}],
                "generationConfig": {"responseMimeType": "application/json"},
            });
            (url, b)
        }
        _ => {
            let url = format!("{ep}/chat/completions");
            let mut b = json!({
                "model": svc.model,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
            });
            if svc.json_mode {
                b["response_format"] = json!({"type": "json_object"});
            }
            (url, b)
        }
    };
    if fast {
        if let Some(extra) = fast_params(svc) {
            if let Value::Object(map) = &mut body {
                merge_json(map, extra);
            }
        }
    }
    let url = apply_auth(svc, key, &mut headers, url);
    (url, headers, body)
}

pub fn text_of(svc: &ServiceConfig, resp: &Value) -> Result<String, HttpError> {
    match svc.protocol.as_str() {
        "anthropic" => {
            if resp.get("stop_reason").and_then(Value::as_str) == Some("refusal") {
                return Err(HttpError::new("refused"));
            }
            let arr = resp
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| HttpError::new("parse"))?;
            let mut out = String::new();
            for b in arr {
                if b.get("type").and_then(Value::as_str) == Some("text") {
                    if let Some(t) = b.get("text").and_then(Value::as_str) {
                        out.push_str(t);
                    }
                }
            }
            Ok(out)
        }
        "gemini" => {
            let parts = resp
                .get("candidates")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|c| c.get("content"))
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
                .ok_or_else(|| HttpError::new("parse"))?;
            let mut out = String::new();
            for x in parts {
                if x.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                    continue;
                }
                if let Some(t) = x.get("text").and_then(Value::as_str) {
                    out.push_str(t);
                }
            }
            Ok(out)
        }
        "responses" => {
            if let Some(t) = resp.get("output_text").and_then(Value::as_str) {
                if !t.is_empty() {
                    return Ok(t.to_string());
                }
            }
            let arr = resp
                .get("output")
                .and_then(Value::as_array)
                .ok_or_else(|| HttpError::new("parse"))?;
            let mut out = String::new();
            for o in arr {
                if o.get("type").and_then(Value::as_str) != Some("message") {
                    continue;
                }
                if let Some(contents) = o.get("content").and_then(Value::as_array) {
                    for c in contents {
                        if c.get("type").and_then(Value::as_str) == Some("output_text") {
                            if let Some(t) = c.get("text").and_then(Value::as_str) {
                                out.push_str(t);
                            }
                        }
                    }
                }
            }
            Ok(out)
        }
        _ => resp
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| HttpError::new("parse")),
    }
}

pub fn parse_map(text: &str) -> Result<BTreeMap<usize, String>, HttpError> {
    let i = text.find('{').ok_or_else(|| HttpError::new("parse"))?;
    let j = text.rfind('}').ok_or_else(|| HttpError::new("parse"))?;
    if j <= i {
        return Err(HttpError::new("parse"));
    }
    let val: Value = serde_json::from_str(&text[i..=j]).map_err(|_| HttpError::new("parse"))?;
    let obj = val.as_object().ok_or_else(|| HttpError::new("parse"))?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        if !k.is_empty() && k.chars().all(|c| c.is_ascii_digit()) {
            if let (Ok(n), Some(s)) = (k.parse::<usize>(), v.as_str()) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.insert(n, trimmed.to_string());
                }
            }
        }
    }
    Ok(out)
}

pub fn translate(
    svc: &ServiceConfig,
    key: &str,
    texts: &BTreeMap<usize, String>,
    target: &str,
    timeout: f64,
    hedge: bool,
) -> Result<BTreeMap<usize, String>, HttpError> {
    let (url, mut headers, body) = build(svc, key, texts, target, true);
    if hedge && headers.contains_key("x-opencode-session") {
        headers.insert(
            "x-opencode-session".into(),
            format!("translate-{}", Uuid::new_v4().simple()),
        );
    }
    let resp = match http::request("POST", &url, &headers, Some(&body), timeout, hedge) {
        Ok(r) => r,
        Err(e) if e.kind == "http" && e.status == 400 && fast_params(svc).is_some() => {
            NO_FAST
                .lock()
                .insert((svc.endpoint.clone(), svc.model.clone()));
            let (url2, headers2, body2) = build(svc, key, texts, target, false);
            http::request("POST", &url2, &headers2, Some(&body2), timeout, false)?
        }
        Err(e) => return Err(e),
    };
    let text = text_of(svc, &resp)?;
    parse_map(&text)
}

pub fn warm(svc: &ServiceConfig) -> bool {
    !svc.endpoint.is_empty() && http::warm(&svc.endpoint)
}

pub fn test(svc: &ServiceConfig, key: &str, target: &str, timeout: f64) -> Map<String, Value> {
    let mut m = Map::new();
    if needs_key(svc) && key.is_empty() {
        m.insert("ok".into(), json!(false));
        m.insert("error".into(), json!("noKey"));
        return m;
    }
    if !URL_SCHEME_RE.is_match(&svc.endpoint) {
        m.insert("ok".into(), json!(false));
        m.insert("error".into(), json!("badUrl"));
        return m;
    }
    if svc.model.is_empty() {
        m.insert("ok".into(), json!(false));
        m.insert("error".into(), json!("noModel"));
        return m;
    }
    let mut sample = BTreeMap::new();
    sample.insert(1, "测试".to_string());
    let t0 = Instant::now();
    match translate(svc, key, &sample, target, timeout, false) {
        Ok(out) => {
            if !out.contains_key(&1) {
                m.insert("ok".into(), json!(false));
                m.insert("error".into(), json!("parse"));
            } else {
                m.insert("ok".into(), json!(true));
                m.insert("ms".into(), json!(t0.elapsed().as_millis() as u64));
            }
        }
        Err(e) => {
            m.insert("ok".into(), json!(false));
            m.insert("error".into(), json!(e.kind));
            m.insert("status".into(), json!(e.status));
            m.insert("detail".into(), json!(e.detail));
        }
    }
    m
}

pub fn models(svc: &ServiceConfig, key: &str, timeout: f64) -> Result<Vec<String>, HttpError> {
    let ep = svc.endpoint.trim_end_matches('/');
    let mut headers = HashMap::new();
    let url = match svc.protocol.as_str() {
        "anthropic" => {
            headers.insert("anthropic-version".into(), "2023-06-01".into());
            if ep.ends_with("/v1") {
                format!("{ep}/models?limit=100")
            } else {
                format!("{ep}/v1/models?limit=100")
            }
        }
        "gemini" => format!("{ep}/models?pageSize=200"),
        _ => format!("{ep}/models"),
    };
    let url = apply_auth(svc, key, &mut headers, url);
    let resp = http::request("GET", &url, &headers, None, timeout, false)?;
    let mut ids = BTreeSet::new();
    if svc.protocol == "gemini" {
        if let Some(arr) = resp.get("models").and_then(Value::as_array) {
            for m in arr {
                let ok = m
                    .get("supportedGenerationMethods")
                    .and_then(Value::as_array)
                    .map(|methods| {
                        methods
                            .iter()
                            .any(|x| x.as_str() == Some("generateContent"))
                    })
                    .unwrap_or(false);
                if ok {
                    if let Some(name) = m.get("name").and_then(Value::as_str) {
                        let clean = name.strip_prefix("models/").unwrap_or(name);
                        if !clean.is_empty() {
                            ids.insert(clean.to_string());
                        }
                    }
                }
            }
        }
    } else if let Some(arr) = resp.get("data").and_then(Value::as_array) {
        for m in arr {
            if let Some(id) = m.get("id").and_then(Value::as_str) {
                if !id.is_empty() {
                    ids.insert(id.to_string());
                }
            }
        }
    }
    Ok(ids.into_iter().collect())
}
