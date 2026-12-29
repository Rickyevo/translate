//! Free keyless translation engines with WinHTTP system proxy support:
//! - Bing Translate: updated auth-free Edge endpoint (`edge.microsoft.com/translate/translatetext`)
//! - Bing Dict: `cn.bing.com/dict/search` HTML parser with automatic `dict.youdao.com/jsonapi_s` fallback
//! - Google Translate: `translate.google.com/translate_a/single` with automatic backup fallback (`google.com.hk`, `client=at`, `clients5`)
//! - Tencent TransMart: `transmart.qq.com/api/imt`
//! - Yandex Translate: `translate.yandex.net/api/v1/tr.json/translate?srv=android`

use super::errors::HttpError;
use super::http;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use regex::Regex;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Instant;
use uuid::Uuid;

const EDGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36 Edg/134.0.0.0";

static RE_TAGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]+>").unwrap());
static RE_PR_US: Lazy<Regex> = Lazy::new(|| Regex::new(r#"class="hd_prUS[^"]*"[^>]*>([^<]+)"#).unwrap());
static RE_PR_UK: Lazy<Regex> = Lazy::new(|| Regex::new(r#"class="hd_pr\s[^"]*"[^>]*>([^<]+)"#).unwrap());
static RE_DEF_LI: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"<li>\s*<span class="pos[^"]*"[^>]*>(.*?)</span>\s*<span class="def[^"]*"[^>]*>(.*?)</span>\s*</li>"#).unwrap());

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DictDef {
    pub pos: String,
    pub meaning: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FreeResult {
    pub engine: String,
    pub ok: bool,
    pub text: String,
    pub phonetics: Vec<String>,
    pub defs: Vec<DictDef>,
    pub inflections: String,
    pub examples: Vec<String>,
    pub ms: u64,
    pub error: String,
    pub skipped: bool,
}

impl FreeResult {
    fn err(engine: &str, ms: u64, msg: impl Into<String>) -> Self {
        Self {
            engine: engine.into(),
            ok: false,
            ms,
            error: msg.into(),
            ..Default::default()
        }
    }

    fn skip(engine: &str, msg: impl Into<String>) -> Self {
        Self {
            engine: engine.into(),
            ok: true,
            skipped: true,
            error: msg.into(),
            ..Default::default()
        }
    }
}

pub fn detect_lang(text: &str) -> &'static str {
    let mut cjk = 0usize;
    let mut hira_kata = 0usize;
    let mut hangul = 0usize;
    let mut cyrillic = 0usize;
    let mut latin = 0usize;
    for ch in text.chars() {
        match ch {
            '\u{3040}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' => hira_kata += 1,
            '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' => hangul += 1,
            '\u{0400}'..='\u{04FF}' => cyrillic += 1,
            '\u{4E00}'..='\u{9FFF}' => cjk += 1,
            'a'..='z' | 'A'..='Z' => latin += 1,
            _ => {}
        }
    }
    if hira_kata > 0 {
        "ja"
    } else if hangul > 0 {
        "ko"
    } else if cyrillic > latin && cyrillic > cjk {
        "ru"
    } else if cjk > 0 && cjk * 2 >= latin {
        "zh-CN"
    } else {
        "en"
    }
}

pub fn resolve_target(detected: &str, preferred_target: &str) -> &'static str {
    match preferred_target {
        "auto" | "" => {
            if detected == "zh-CN" { "en" } else { "zh-CN" }
        }
        "zh-CN" | "zh" => {
            if detected == "zh-CN" { "en" } else { "zh-CN" }
        }
        "en" => {
            if detected == "en" { "zh-CN" } else { "en" }
        }
        "ja" => "ja",
        "ko" => "ko",
        "fr" => "fr",
        "de" => "de",
        "es" => "es",
        "ru" => "ru",
        _ => {
            if detected == "zh-CN" { "en" } else { "zh-CN" }
        }
    }
}

pub fn translate_engine(
    engine: &str,
    text: &str,
    from: &str,
    to: &str,
    google_mirror: &str,
    google_use_fallback: bool,
    timeout_s: f64,
    zh: bool,
) -> FreeResult {
    let text = text.trim();
    if text.is_empty() {
        return FreeResult::skip(engine, "");
    }
    let from = if from == "auto" || from.is_empty() {
        detect_lang(text)
    } else {
        from
    };
    let to = if to == "auto" || to.is_empty() {
        resolve_target(from, "zh-CN")
    } else {
        to
    };
    let t0 = Instant::now();
    let res = match engine {
        "google" => google_translate(text, from, to, google_mirror, google_use_fallback, timeout_s),
        "bing" => bing_translate(text, from, to, timeout_s),
        "bing_dict" => bing_dict_translate(text, timeout_s, zh),
        "transmart" => transmart_translate(text, from, to, timeout_s),
        "yandex" => yandex_translate(text, from, to, timeout_s),
        _ => Err(HttpError::new("unsupported")),
    };
    let ms = t0.elapsed().as_millis() as u64;
    match res {
        Ok(mut r) => {
            r.engine = engine.into();
            r.ms = ms;
            r
        }
        Err(e) => {
            let msg = if e.status == 429 && engine == "google" {
                if zh {
                    "HTTP 429 · 主源与备用源均已重试失败".into()
                } else {
                    "HTTP 429 · Primary and backup sources failed".into()
                }
            } else if e.status == 429 {
                if zh {
                    "HTTP 429 · 请求过于频繁，请稍后重试".into()
                } else {
                    "HTTP 429 · Too many requests, please retry later".into()
                }
            } else if e.status > 0 && !e.detail.is_empty() {
                format!("HTTP {} · {}", e.status, e.detail)
            } else if e.status > 0 {
                format!("HTTP {} ({})", e.status, e.kind)
            } else if e.kind == "network" {
                if zh {
                    "网络连接失败（请检查代理或网络连通性）".into()
                } else {
                    "Network connection failed (check proxy or connectivity)".into()
                }
            } else if e.kind == "timeout" {
                if zh { "请求超时".into() } else { "Request timed out".into() }
            } else {
                e.kind.clone()
            };
            FreeResult::err(engine, ms, msg)
        }
    }
}

fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn google_code(code: &str) -> &str {
    match code {
        "zh" | "zh-CN" | "zh-Hans" => "zh-CN",
        "zh-TW" | "zh-Hant" => "zh-TW",
        other => other,
    }
}

fn bing_code(code: &str) -> &str {
    match code {
        "zh" | "zh-CN" | "zh-Hans" => "zh-Hans",
        "zh-TW" | "zh-Hant" => "zh-Hant",
        other => other,
    }
}

fn yandex_code(code: &str) -> &str {
    match code {
        "zh-CN" | "zh-Hans" | "zh" => "zh",
        other => other,
    }
}

fn transmart_code(code: &str) -> &str {
    match code {
        "zh-CN" | "zh-Hans" | "zh" => "zh",
        other => other,
    }
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&#160;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn strip_tags(s: &str) -> String {
    decode_entities(&RE_TAGS.replace_all(s, "")).trim().to_string()
}

pub fn parse_google_response(v: &Value) -> FreeResult {
    let mut r = FreeResult {
        engine: "google".into(),
        ok: true,
        ..Default::default()
    };
    if let Some(segs) = v.get(0).and_then(Value::as_array) {
        let mut text = String::new();
        for seg in segs {
            if let Some(part) = seg.get(0).and_then(Value::as_str) {
                text.push_str(part);
            } else if let Some(ph) = seg.get(3).and_then(Value::as_str) {
                let p = ph.trim();
                if !p.is_empty() {
                    r.phonetics.push(format!("[{p}]"));
                }
            }
        }
        r.text = text.trim().to_string();
    }
    if let Some(dict_arr) = v.get(1).and_then(Value::as_array) {
        for group in dict_arr.iter().take(6) {
            let pos = group.get(0).and_then(Value::as_str).unwrap_or("").trim().to_string();
            let meanings: Vec<String> = group
                .get(2)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(5)
                        .filter_map(|x| x.get(0).and_then(Value::as_str).map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if !meanings.is_empty() {
                r.defs.push(DictDef {
                    pos,
                    meaning: meanings.join("；"),
                });
            }
        }
    }
    if let Some(ex_groups) = v.get(13).and_then(|x| x.get(0)).and_then(Value::as_array) {
        for g in ex_groups.iter().take(2) {
            if let Some(s) = g.get(0).and_then(Value::as_str) {
                let clean = s.replace("<b>", "").replace("</b>", "");
                r.examples.push(clean);
            }
        }
    }
    r
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GoogleRouteKind {
    Single,
    Clients5,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GoogleRoute {
    url: String,
    kind: GoogleRouteKind,
}

fn normalize_google_base(mirror: &str) -> String {
    let mut base = mirror.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        base = "https://translate.google.com".into();
    } else if !base.starts_with("http://") && !base.starts_with("https://") {
        base = format!("https://{base}");
    }
    base
}

fn build_google_routes(
    text: &str,
    from: &str,
    to: &str,
    mirror: &str,
    use_fallback: bool,
) -> Vec<GoogleRoute> {
    let base = normalize_google_base(mirror);
    let sl = enc(google_code(from));
    let tl = enc(google_code(to));
    let q = enc(text);
    let single_url = |host: &str, client: &str| {
        format!(
            "{host}/translate_a/single?client={client}&dt=t&dt=bd&dt=rm&dt=ex&ie=UTF-8&oe=UTF-8&sl={sl}&tl={tl}&hl={tl}&q={q}"
        )
    };
    let primary = GoogleRoute {
        url: single_url(&base, "gtx"),
        kind: GoogleRouteKind::Single,
    };
    let hk_gtx = GoogleRoute {
        url: single_url("https://translate.google.com.hk", "gtx"),
        kind: GoogleRouteKind::Single,
    };
    let google_at = GoogleRoute {
        url: single_url("https://translate.google.com", "at"),
        kind: GoogleRouteKind::Single,
    };
    let clients5 = GoogleRoute {
        url: format!("https://clients5.google.com/translate_a/t?client=dict-chrome-ex&sl={sl}&tl={tl}&q={q}"),
        kind: GoogleRouteKind::Clients5,
    };
    let ordered = if use_fallback {
        vec![hk_gtx, google_at, clients5, primary]
    } else {
        vec![primary, hk_gtx, google_at, clients5]
    };
    let mut deduped = Vec::with_capacity(ordered.len());
    for route in ordered {
        if !deduped.iter().any(|r: &GoogleRoute| r.url == route.url) {
            deduped.push(route);
        }
    }
    deduped
}

pub fn parse_clients5_response(v: &Value) -> Result<FreeResult, HttpError> {
    let arr = v.as_array().ok_or_else(|| HttpError::new("parse"))?;
    let mut parts = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            if !s.is_empty() {
                parts.push(s.to_string());
            }
        } else if let Some(sub) = item.as_array() {
            if let Some(s) = sub.first().and_then(Value::as_str) {
                if !s.is_empty() {
                    parts.push(s.to_string());
                }
            }
        }
    }
    let text = parts.join("").trim().to_string();
    if text.is_empty() {
        return Err(HttpError::new("parse"));
    }
    Ok(FreeResult {
        engine: "google".into(),
        ok: true,
        text,
        ..Default::default()
    })
}

fn is_retryable_google_error(e: &HttpError) -> bool {
    e.status == 429
        || e.status == 403
        || e.status >= 500
        || matches!(e.kind.as_str(), "timeout" | "network" | "parse" | "empty")
}

fn google_translate(
    text: &str,
    from: &str,
    to: &str,
    mirror: &str,
    use_fallback: bool,
    timeout_s: f64,
) -> Result<FreeResult, HttpError> {
    let routes = build_google_routes(text, from, to, mirror, use_fallback);
    let mut headers = HashMap::new();
    headers.insert("Accept".into(), "application/json".into());
    let mut last_err = HttpError::new("network");
    for (idx, route) in routes.iter().enumerate() {
        let attempt_timeout = if idx + 1 < routes.len() {
            timeout_s.min(4.5)
        } else {
            timeout_s
        };
        let attempt = (|| -> Result<FreeResult, HttpError> {
            let (status, raw) = http::request_raw(
                "GET",
                &route.url,
                &headers,
                None,
                None,
                attempt_timeout,
                Some(EDGE_UA),
            )?;
            if status >= 400 {
                return Err(HttpError::with_status(
                    if status == 429 { "rate" } else { "http" },
                    status,
                    String::new(),
                ));
            }
            let v: Value = serde_json::from_slice(&raw).map_err(|_| HttpError::new("parse"))?;
            let parsed = match route.kind {
                GoogleRouteKind::Single => parse_google_response(&v),
                GoogleRouteKind::Clients5 => parse_clients5_response(&v)?,
            };
            if parsed.text.trim().is_empty() && parsed.defs.is_empty() {
                return Err(HttpError::new("empty"));
            }
            Ok(parsed)
        })();
        match attempt {
            Ok(res) => return Ok(res),
            Err(e) => {
                let retry = is_retryable_google_error(&e);
                last_err = e;
                if !retry {
                    break;
                }
            }
        }
    }
    Err(last_err)
}

pub fn parse_edge_direct_response(v: &Value) -> Result<FreeResult, HttpError> {
    let out = v
        .get(0)
        .and_then(|x| x.get("translations"))
        .and_then(|x| x.get(0))
        .and_then(|x| x.get("text"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .ok_or_else(|| HttpError::new("parse"))?;
    Ok(FreeResult {
        engine: "bing".into(),
        ok: true,
        text: out,
        ..Default::default()
    })
}

/// Uses Microsoft Edge's updated direct auth-free endpoint (replaces deprecated `/translate/auth` 404).
fn bing_translate(
    text: &str,
    from: &str,
    to: &str,
    timeout_s: f64,
) -> Result<FreeResult, HttpError> {
    let to_code = bing_code(to);
    let url = if from == "auto" || from.is_empty() {
        format!("https://edge.microsoft.com/translate/translatetext?to={}", enc(to_code))
    } else {
        format!(
            "https://edge.microsoft.com/translate/translatetext?from={}&to={}",
            enc(bing_code(from)),
            enc(to_code)
        )
    };
    let payload = serde_json::to_vec(&json!([text])).unwrap_or_default();
    let mut headers = HashMap::new();
    headers.insert("Accept".into(), "application/json".into());
    let (status, raw) = http::request_raw(
        "POST",
        &url,
        &headers,
        Some(&payload),
        Some("application/json"),
        timeout_s,
        Some(EDGE_UA),
    )?;
    if status >= 400 {
        return Err(HttpError::with_status(
            if status == 429 { "rate" } else { "http" },
            status,
            http::extract_detail(&raw),
        ));
    }
    let v: Value = serde_json::from_slice(&raw).map_err(|_| HttpError::new("parse"))?;
    parse_edge_direct_response(&v)
}

pub fn parse_bing_dict_html(html: &str) -> Result<FreeResult, HttpError> {
    let start = html.find(r#"class="qdef""#).ok_or_else(|| HttpError::new("notFound"))?;
    let slice = &html[start..html.len().min(start + 12_000)];
    let mut r = FreeResult {
        engine: "bing_dict".into(),
        ok: true,
        ..Default::default()
    };
    if let Some(c) = RE_PR_UK.captures(slice) {
        let p = decode_entities(c[1].trim()).replace("英国", "UK");
        if !p.is_empty() {
            r.phonetics.push(p);
        }
    }
    if let Some(c) = RE_PR_US.captures(slice) {
        let p = decode_entities(c[1].trim()).replace("美", "US");
        if !p.is_empty() {
            r.phonetics.push(p);
        }
    }
    for cap in RE_DEF_LI.captures_iter(slice).take(8) {
        let pos = strip_tags(&cap[1]);
        let meaning = strip_tags(&cap[2]);
        if !meaning.is_empty() {
            r.defs.push(DictDef { pos, meaning });
        }
    }
    r.text = r
        .defs
        .iter()
        .map(|d| {
            if d.pos.is_empty() {
                d.meaning.clone()
            } else {
                format!("{} {}", d.pos, d.meaning)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if r.defs.is_empty() {
        return Err(HttpError::new("notFound"));
    }
    Ok(r)
}

pub fn parse_youdao_jsonapi(v: &Value) -> Result<FreeResult, HttpError> {
    let word = v
        .get("ec")
        .and_then(|x| x.get("word"))
        .and_then(Value::as_object)
        .ok_or_else(|| HttpError::new("notFound"))?;
    let mut r = FreeResult {
        engine: "bing_dict".into(),
        ok: true,
        ..Default::default()
    };
    if let Some(uk) = word.get("ukphone").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        r.phonetics.push(format!("UK [{uk}]"));
    }
    if let Some(us) = word.get("usphone").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        r.phonetics.push(format!("US [{us}]"));
    }
    if let Some(trs) = word.get("trs").and_then(Value::as_array) {
        for item in trs.iter().take(6) {
            let pos = item.get("pos").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let tran = item.get("tran").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if !tran.is_empty() {
                r.defs.push(DictDef { pos, meaning: tran });
            }
        }
    }
    r.text = r
        .defs
        .iter()
        .map(|d| {
            if d.pos.is_empty() {
                d.meaning.clone()
            } else {
                format!("{} {}", d.pos, d.meaning)
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if r.defs.is_empty() {
        return Err(HttpError::new("notFound"));
    }
    Ok(r)
}

fn bing_dict_translate(text: &str, timeout_s: f64, zh: bool) -> Result<FreeResult, HttpError> {
    let words = text.split_whitespace().count();
    let chars = text.chars().count();
    if words > 3 || chars > 48 || text.contains(['.', '!', '?', '。', '！', '？', '\n']) {
        return Ok(FreeResult::skip(
            "bing_dict",
            if zh {
                "词典模式仅支持单词或短语"
            } else {
                "Dictionary mode supports words or short phrases only"
            },
        ));
    }
    let url = format!("https://cn.bing.com/dict/search?q={}", enc(text));
    let mut headers = HashMap::new();
    headers.insert("Accept-Language".into(), "zh-CN,zh;q=0.9,en;q=0.8".into());
    if let Ok((status, raw)) =
        http::request_raw("GET", &url, &headers, None, None, timeout_s, Some(EDGE_UA))
    {
        if status < 400 {
            let html = String::from_utf8_lossy(&raw);
            if let Ok(parsed) = parse_bing_dict_html(&html) {
                return Ok(parsed);
            }
        }
    }
    // Automatic fallback to free keyless Youdao dictionary JSON API
    let yurl = format!(
        "https://dict.youdao.com/jsonapi_s?doctype=json&jsonversion=4&q={}",
        enc(text)
    );
    let yheaders = HashMap::new();
    let (status, raw) =
        http::request_raw("GET", &yurl, &yheaders, None, None, timeout_s, Some(EDGE_UA))?;
    if status >= 400 {
        return Err(HttpError::with_status("http", status, String::new()));
    }
    let v: Value = serde_json::from_slice(&raw).map_err(|_| HttpError::new("parse"))?;
    parse_youdao_jsonapi(&v)
}

pub fn parse_transmart_response(v: &Value) -> Result<FreeResult, HttpError> {
    let lines = v
        .get("auto_translation")
        .and_then(Value::as_array)
        .ok_or_else(|| HttpError::new("parse"))?;
    let out = lines
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    if out.is_empty() {
        return Err(HttpError::new("parse"));
    }
    Ok(FreeResult {
        engine: "transmart".into(),
        ok: true,
        text: out,
        ..Default::default()
    })
}

fn transmart_translate(
    text: &str,
    from: &str,
    to: &str,
    timeout_s: f64,
) -> Result<FreeResult, HttpError> {
    let payload = serde_json::to_vec(&json!({
        "header": { "fn": "auto_translation" },
        "type": "plain",
        "source": {
            "lang": transmart_code(from),
            "text_list": [text]
        },
        "target": {
            "lang": transmart_code(to)
        }
    }))
    .unwrap_or_default();
    let mut headers = HashMap::new();
    headers.insert("Accept".into(), "application/json".into());
    headers.insert("Origin".into(), "https://transmart.qq.com".into());
    headers.insert("Referer".into(), "https://transmart.qq.com/".into());
    let (status, raw) = http::request_raw(
        "POST",
        "https://transmart.qq.com/api/imt",
        &headers,
        Some(&payload),
        Some("application/json"),
        timeout_s,
        Some(EDGE_UA),
    )?;
    if status >= 400 {
        return Err(HttpError::with_status("http", status, http::extract_detail(&raw)));
    }
    let v: Value = serde_json::from_slice(&raw).map_err(|_| HttpError::new("parse"))?;
    parse_transmart_response(&v)
}

pub fn parse_yandex_response(v: &Value) -> Result<FreeResult, HttpError> {
    let out = v
        .get("text")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .ok_or_else(|| HttpError::new("parse"))?;
    Ok(FreeResult {
        engine: "yandex".into(),
        ok: true,
        text: out,
        ..Default::default()
    })
}

fn yandex_translate(
    text: &str,
    from: &str,
    to: &str,
    timeout_s: f64,
) -> Result<FreeResult, HttpError> {
    let id = format!("{}-0-0", Uuid::new_v4().simple());
    let url = format!("https://translate.yandex.net/api/v1/tr.json/translate?id={id}&srv=android");
    let body = format!(
        "source_lang={}&target_lang={}&text={}",
        enc(yandex_code(from)),
        enc(yandex_code(to)),
        enc(text)
    );
    let headers = HashMap::new();
    let (status, raw) = http::request_raw(
        "POST",
        &url,
        &headers,
        Some(body.as_bytes()),
        Some("application/x-www-form-urlencoded"),
        timeout_s,
        Some("ru.yandex.translate/21.15.4.21402814 (Android 13)"),
    )?;
    if status >= 400 {
        return Err(HttpError::with_status(
            if status == 429 { "rate" } else { "http" },
            status,
            http::extract_detail(&raw),
        ));
    }
    let v: Value = serde_json::from_slice(&raw).map_err(|_| HttpError::new("parse"))?;
    parse_yandex_response(&v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_detection_and_target_flip() {
        assert_eq!(detect_lang("empirical evidence"), "en");
        assert_eq!(detect_lang("实证依据"), "zh-CN");
        assert_eq!(detect_lang("これはテストです"), "ja");
        assert_eq!(detect_lang("테스트입니다"), "ko");
        assert_eq!(detect_lang("Привет мир"), "ru");

        assert_eq!(resolve_target("en", "en"), "zh-CN");
        assert_eq!(resolve_target("zh-CN", "zh-CN"), "en");
        assert_eq!(resolve_target("en", "ja"), "ja");
    }

    #[test]
    fn parses_edge_bing_dict_youdao_and_google() {
        let ev = json!([{"detectedLanguage":{"language":"en","score":1.0},"translations":[{"text":"实证证据","to":"zh-Hans"}]}]);
        assert_eq!(parse_edge_direct_response(&ev).unwrap().text, "实证证据");

        let html = r#"<div class="qdef"><div class="hd_prUS b_primtxt">美&#160;[emˈpɪrɪk(ə)l] </div><div class="hd_pr b_primtxt">英国&#160;[ɪmˈpɪrɪk(ə)l] </div><ul><li><span class="pos">adj.</span><span class="def b_regtxt"><a href="/x">凭经验的</a></span></li><li><span class="pos web">网络</span><span class="def b_regtxt"><a href="/y">经验主义的</a><span>；</span><a href="/z">实证的</a></span></li></ul></div>"#;
        let br = parse_bing_dict_html(html).unwrap();
        assert_eq!(br.phonetics, vec!["UK [ɪmˈpɪrɪk(ə)l]", "US [emˈpɪrɪk(ə)l]"]);
        assert_eq!(br.defs.len(), 2);
        assert_eq!(br.defs[0].pos, "adj.");
        assert_eq!(br.defs[1].meaning, "经验主义的；实证的");

        let yv = json!({"ec":{"word":{"ukphone":"ɪmˈpɪrɪkl","usphone":"ɪmˈpɪrɪkl","trs":[{"pos":"adj.","tran":"经验主义的"}]}}});
        let yr = parse_youdao_jsonapi(&yv).unwrap();
        assert_eq!(yr.defs[0].meaning, "经验主义的");

        let gv = json!([
            [["实证", "empirical", null, null], [null, null, null, "imˈpirikəl"]],
            [["adjective", ["实证的", "经验的"], [["实证的", []], ["经验的", []]]]],
            null, null, null, null, null, null, null, null, null, null, null,
            [[["<b>empirical</b> evidence"]]]
        ]);
        let gr = parse_google_response(&gv);
        assert_eq!(gr.text, "实证");
        assert_eq!(gr.phonetics, vec!["[imˈpirikəl]"]);
        assert_eq!(gr.examples, vec!["empirical evidence"]);
    }

    #[test]
    fn parses_clients5_and_google_route_order() {
        let c5_flat = json!(["经验轨迹预测"]);
        assert_eq!(parse_clients5_response(&c5_flat).unwrap().text, "经验轨迹预测");
        let c5_nested = json!([["经验轨迹预测", "en"]]);
        assert_eq!(parse_clients5_response(&c5_nested).unwrap().text, "经验轨迹预测");
        assert!(parse_clients5_response(&json!([])).is_err());

        let normal = build_google_routes("hi", "en", "zh-CN", "https://translate.google.com", false);
        assert_eq!(normal.len(), 4);
        assert!(normal[0].url.starts_with("https://translate.google.com/translate_a/single?client=gtx"));
        assert!(normal[1].url.starts_with("https://translate.google.com.hk/translate_a/single?client=gtx"));
        assert!(normal[2].url.starts_with("https://translate.google.com/translate_a/single?client=at"));
        assert!(normal[3].url.starts_with("https://clients5.google.com/translate_a/t?"));

        let backup_first = build_google_routes("hi", "en", "zh-CN", "https://translate.google.com", true);
        assert_eq!(backup_first.len(), 4);
        assert!(backup_first[0].url.starts_with("https://translate.google.com.hk/translate_a/single?client=gtx"));
        assert!(backup_first[3].url.starts_with("https://translate.google.com/translate_a/single?client=gtx"));

        let dedup = build_google_routes("hi", "en", "zh-CN", "https://translate.google.com.hk/", false);
        assert_eq!(dedup.len(), 3);
        assert!(dedup[0].url.starts_with("https://translate.google.com.hk/translate_a/single?client=gtx"));
        assert!(dedup[1].url.starts_with("https://translate.google.com/translate_a/single?client=at"));
        assert!(dedup[2].url.starts_with("https://clients5.google.com/translate_a/t?"));
    }
}
