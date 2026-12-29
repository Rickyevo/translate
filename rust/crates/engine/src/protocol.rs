//! JSON Lines over stdio. One JSON object per line, UTF-8.
//! stdout carries protocol messages only; diagnostics go to stderr.

use once_cell::sync::{Lazy, OnceCell};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::Arc;

pub const PROTOCOL_VERSION: u32 = 1;
const MAX_LINE: usize = 1 << 20;

static OUT_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));
static OUT_SINK: OnceCell<Arc<dyn Fn(Value) + Send + Sync>> = OnceCell::new();

pub fn set_sink(sink: Arc<dyn Fn(Value) + Send + Sync>) {
    let _ = OUT_SINK.set(sink);
}

pub fn send(msg_type: &str, mut fields: Map<String, Value>) {
    fields.insert("v".to_string(), json!(PROTOCOL_VERSION));
    fields.insert("type".to_string(), json!(msg_type));
    let obj = Value::Object(fields);
    if let Some(sink) = OUT_SINK.get() {
        sink(obj);
        return;
    }
    let Ok(mut line) = serde_json::to_string(&obj) else {
        return;
    };
    line.push('\n');
    let _g = OUT_LOCK.lock();
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    let _ = handle.write_all(line.as_bytes());
    let _ = handle.flush();
}

pub fn reply(req: &Map<String, Value>, msg_type: &str, mut fields: Map<String, Value>) {
    if let Some(id) = req.get("id") {
        fields.insert("id".to_string(), id.clone());
    }
    send(msg_type, fields);
}

pub fn send_error(code: &str, message: &str, detail: Option<&str>) {
    let mut f = Map::new();
    f.insert("code".into(), json!(code));
    f.insert("message".into(), json!(message));
    if let Some(d) = detail {
        f.insert("detail".into(), json!(d));
    }
    send("error", f);
}

/// Reads newline-delimited JSON objects from stdin, calling `on_msg` for each valid object.
/// Malformed lines emit `error{code:"bad_message"}` and do not end the session.
pub fn read_messages<F>(mut on_msg: F)
where
    F: FnMut(Map<String, Value>),
{
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut buf = Vec::with_capacity(1024);
    loop {
        buf.clear();
        let mut limited = (&mut reader).take((MAX_LINE + 1) as u64);
        match limited.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        if buf.len() > MAX_LINE && !buf.ends_with(b"\n") {
            let mut rest = Vec::new();
            if reader.read_until(b'\n', &mut rest).unwrap_or(0) == 0 {
                break;
            }
            send_error(
                "bad_message",
                "Unreadable message from host",
                Some("line too long"),
            );
            continue;
        }
        let Ok(text) = std::str::from_utf8(&buf) else {
            send_error(
                "bad_message",
                "Unreadable message from host",
                Some("invalid utf-8"),
            );
            continue;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Object(map)) if map.contains_key("type") => {
                on_msg(map);
            }
            Ok(_) => {
                send_error(
                    "bad_message",
                    "Unreadable message from host",
                    Some("message must be an object with a 'type'"),
                );
            }
            Err(e) => {
                let detail: String = e.to_string().chars().take(200).collect();
                send_error("bad_message", "Unreadable message from host", Some(&detail));
            }
        }
    }
}
