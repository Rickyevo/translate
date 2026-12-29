//! Synthetic WeType session-channel encoder (inverse of protocol::decode), for replay/tests.

use serde_json::Value;

fn varint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while n > 127 {
        out.push(((n & 127) | 128) as u8);
        n >>= 7;
    }
    out.push(n as u8);
    out
}

fn value(field: u64, n: u64) -> Vec<u8> {
    let mut out = varint(field << 3);
    out.extend(varint(n));
    out
}

fn sub(field: u64, data: &[u8]) -> Vec<u8> {
    let mut out = varint((field << 3) | 2);
    out.extend(varint(data.len() as u64));
    out.extend_from_slice(data);
    out
}

pub fn event(kind: u64, body: &[u8]) -> Vec<u8> {
    let mut inner = value(1, kind);
    inner.extend_from_slice(body);
    let mut session = value(1, 123);
    session.extend(sub(2, &inner));
    let mut out = value(1, 1);
    out.extend(sub(2, &session));
    out
}

pub fn composition(pinyin: &str) -> Vec<u8> {
    if pinyin.is_empty() {
        return event(3, &[]);
    }
    let mut segs = Vec::new();
    for (i, part) in pinyin.split('\'').enumerate() {
        if i > 0 {
            segs.extend(sub(1, &value(1, 6)));
        }
        let mut s = value(1, 1);
        s.extend(sub(7, part.as_bytes()));
        segs.extend(sub(1, &s));
    }
    event(3, &sub(3, &segs))
}

pub fn candidates(words: &[String]) -> Vec<u8> {
    let mut lst = Vec::new();
    for w in words {
        lst.extend(sub(1, &sub(1, w.as_bytes())));
    }
    event(2, &sub(2, &lst))
}

pub fn commit() -> Vec<u8> {
    event(1, &sub(4, b"committed"))
}

pub fn build(steps: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in steps {
        let Some(k) = s.get("k").and_then(Value::as_str) else {
            continue;
        };
        match k {
            "comp" => out.extend(composition(
                s.get("pinyin").and_then(Value::as_str).unwrap_or(""),
            )),
            "list" => {
                let words: Vec<String> = s
                    .get("words")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                out.extend(candidates(&words));
            }
            "commit" => out.extend(commit()),
            "other" => out.extend(event(
                s.get("kind").and_then(Value::as_u64).unwrap_or(12),
                &[],
            )),
            "junk" => {
                if let Some(arr) = s.get("data").and_then(Value::as_array) {
                    for v in arr {
                        if let Some(b) = v.as_u64() {
                            out.push(b as u8);
                        }
                    }
                } else {
                    out.extend_from_slice(&[0x00, 0xFF, 0x13]);
                }
            }
            _ => {}
        }
    }
    out
}
