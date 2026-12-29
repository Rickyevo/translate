//! Diagnostics on stderr, kept separate from the protocol channel (stdout).
//! Policy: candidate text, pinyin and translations are never logged, at any level.

use once_cell::sync::OnceCell;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

static DEBUG_ENABLED: AtomicBool = AtomicBool::new(false);
static LOG_SINK: OnceCell<Arc<dyn Fn(String) + Send + Sync>> = OnceCell::new();

pub fn set_sink(sink: Arc<dyn Fn(String) + Send + Sync>) {
    let _ = LOG_SINK.set(sink);
}

pub fn init() {
    let dbg = std::env::var("TRANSLATE_LOG")
        .map(|v| v.eq_ignore_ascii_case("debug"))
        .unwrap_or(false);
    DEBUG_ENABLED.store(dbg, Ordering::Relaxed);
}

pub fn debug_enabled() -> bool {
    DEBUG_ENABLED.load(Ordering::Relaxed)
}

fn emit(level: char, msg: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = now.as_secs() % 86_400;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    let ms = now.subsec_millis();
    let line = format!("{h:02}:{m:02}:{s:02}.{ms:03} {level} backend: {msg}");
    if let Some(sink) = LOG_SINK.get() {
        sink(line);
        return;
    }
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "{line}");
}

pub fn info(msg: impl AsRef<str>) {
    emit('I', msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    emit('E', msg.as_ref());
}

pub fn debug(msg: impl AsRef<str>) {
    if debug_enabled() {
        emit('D', msg.as_ref());
    }
}
