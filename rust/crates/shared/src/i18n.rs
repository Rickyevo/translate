//! Embedded 4-language i18n (`en`, `zh-CN`, `ja`, `ko`), using the exact JSON locales from prototype/src/i18n/locales/.

use once_cell::sync::Lazy;
use serde_json::Value;

static EN: Lazy<Value> = Lazy::new(|| {
    serde_json::from_str(include_str!("../../../../prototype/src/i18n/locales/en.json")).unwrap()
});
static ZH: Lazy<Value> = Lazy::new(|| {
    serde_json::from_str(include_str!("../../../../prototype/src/i18n/locales/zh-CN.json")).unwrap()
});
static JA: Lazy<Value> = Lazy::new(|| {
    serde_json::from_str(include_str!("../../../../prototype/src/i18n/locales/ja.json")).unwrap()
});
static KO: Lazy<Value> = Lazy::new(|| {
    serde_json::from_str(include_str!("../../../../prototype/src/i18n/locales/ko.json")).unwrap()
});

pub fn system_lang() -> &'static str {
    let lang_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    let primary = lang_id & 0x3FF;
    match primary {
        0x04 => "zh-CN", // LANG_CHINESE
        0x11 => "ja",    // LANG_JAPANESE
        0x12 => "ko",    // LANG_KOREAN
        _ => "en",
    }
}

pub fn resolve_lang(pref: &str) -> &'static str {
    match pref {
        "zh-CN" | "zh" => "zh-CN",
        "ja" => "ja",
        "ko" => "ko",
        "en" => "en",
        _ => system_lang(),
    }
}

pub fn native_name(lang: &str) -> &'static str {
    match lang {
        "zh-CN" => "简体中文",
        "ja" => "日本語",
        "ko" => "한국어",
        _ => "English",
    }
}

fn lookup<'a>(root: &'a Value, key: &str) -> Option<&'a str> {
    let mut cur = root;
    for part in key.split('.') {
        cur = cur.get(part)?;
    }
    cur.as_str()
}

pub fn t(lang: &str, key: &str) -> String {
    let resolved = resolve_lang(lang);
    let primary = match resolved {
        "zh-CN" => &*ZH,
        "ja" => &*JA,
        "ko" => &*KO,
        _ => &*EN,
    };
    lookup(primary, key)
        .or_else(|| lookup(&EN, key))
        .unwrap_or(key)
        .to_string()
}

pub fn t_vars(lang: &str, key: &str, vars: &[(&str, &str)]) -> String {
    let mut s = t(lang, key);
    for (k, v) in vars {
        s = s.replace(&format!("{{{{{k}}}}}"), v);
    }
    s
}

pub fn target_code(target: &str) -> &'static str {
    match target {
        "ja" => "JA",
        "ko" => "KO",
        "fr" => "FR",
        "de" => "DE",
        "es" => "ES",
        "ru" => "RU",
        _ => "EN",
    }
}
