//! WeType session-channel messages -> typed events, plus stream Framer.

use super::pb::{self, PbValue};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WetypeEvent {
    List(Vec<String>),
    Composition(String),
    Commit,
    Other(u64),
}

pub struct Framer {
    pub buf: Vec<u8>,
    pub dropped: u64,
}

impl Framer {
    pub const MAX: usize = 1 << 22;

    pub fn new() -> Self {
        Framer {
            buf: Vec::new(),
            dropped: 0,
        }
    }

    pub fn feed(&mut self, mut data: &[u8]) -> Vec<Vec<u8>> {
        if self.buf.len() + data.len() > Self::MAX + 16 {
            self.buf.clear();
            self.dropped += 1;
            if data.len() > Self::MAX {
                data = &data[data.len() - Self::MAX..];
            }
        }
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            if self.buf.len() < 4 {
                break;
            }
            if self.buf[0] != 0x08 || self.buf[1] != 0x01 || self.buf[2] != 0x12 {
                let nxt = self.buf[1..]
                    .windows(3)
                    .position(|w| w == [0x08, 0x01, 0x12])
                    .map(|p| p + 1);
                self.dropped += 1;
                match nxt {
                    None => {
                        let keep = if self.buf.ends_with(&[0x08, 0x01]) {
                            2
                        } else if self.buf.ends_with(&[0x08]) {
                            1
                        } else {
                            0
                        };
                        if keep == 0 {
                            self.buf.clear();
                        } else {
                            let start = self.buf.len() - keep;
                            self.buf.drain(..start);
                        }
                        break;
                    }
                    Some(idx) => {
                        self.buf.drain(..idx);
                        continue;
                    }
                }
            }
            let lim = self.buf.len().min(16);
            let Some((n, off)) = pb::varint(&self.buf[..lim], 3) else {
                break;
            };
            if n == 0 || n > Self::MAX as u64 {
                self.buf.drain(..3);
                self.dropped += 1;
                continue;
            }
            let total = off + n as usize;
            if self.buf.len() < total {
                break;
            }
            out.push(self.buf[..total].to_vec());
            self.buf.drain(..total);
        }
        out
    }
}

pub fn decode(msg: &[u8]) -> Option<WetypeEvent> {
    let ev = pb::sub(msg, &[2, 2])?;
    let kind = pb::fields(ev).into_iter().find_map(|(f, wt, v)| {
        if f == 1 && wt == 0 {
            if let PbValue::Varint(k) = v {
                return Some(k);
            }
        }
        None
    })?;
    match kind {
        2 => {
            let lst = pb::sub(ev, &[2]).unwrap_or(&[]);
            let mut texts = Vec::new();
            for (f, wt, v) in pb::fields(lst) {
                if f == 1 && wt == 2 {
                    if let PbValue::Bytes(item) = v {
                        if let Some(t) = pb::sub(item, &[1]) {
                            if let Ok(s) = std::str::from_utf8(t) {
                                texts.push(s.to_string());
                            }
                        }
                    }
                }
            }
            Some(WetypeEvent::List(texts))
        }
        3 => {
            let mut parts = String::new();
            if let Some(segs) = pb::sub(ev, &[3]) {
                for (f, wt, v) in pb::fields(segs) {
                    if f == 1 && wt == 2 {
                        if let PbValue::Bytes(seg) = v {
                            let sk = pb::fields(seg).into_iter().find_map(|(f2, w2, v2)| {
                                if f2 == 1 && w2 == 0 {
                                    if let PbValue::Varint(k) = v2 {
                                        return Some(k);
                                    }
                                }
                                None
                            });
                            match sk {
                                Some(1) => {
                                    if let Some(st) = pb::sub(seg, &[7]) {
                                        parts.push_str(&String::from_utf8_lossy(st));
                                    }
                                }
                                Some(6) => parts.push('\''),
                                _ => {}
                            }
                        }
                    }
                }
            }
            Some(WetypeEvent::Composition(parts.trim_matches('\'').to_string()))
        }
        1 => Some(WetypeEvent::Commit),
        k => Some(WetypeEvent::Other(k)),
    }
}
