//! Minimal protobuf wire-format reader (no schema) for WeType session-channel messages.

#[derive(Debug, Clone)]
pub enum PbValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
    Fixed64(u64),
}

pub fn varint(b: &[u8], mut i: usize) -> Option<(u64, usize)> {
    let mut r: u64 = 0;
    let mut s: u32 = 0;
    loop {
        if i >= b.len() || s > 63 {
            return None;
        }
        let x = b[i];
        i += 1;
        r |= ((x & 0x7F) as u64) << s;
        if x & 0x80 == 0 {
            return Some((r, i));
        }
        s += 7;
    }
}

pub fn fields(b: &[u8]) -> Vec<(u64, u8, PbValue<'_>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some((tag, next)) = varint(b, i) else {
            break;
        };
        i = next;
        let fn_num = tag >> 3;
        let wt = (tag & 7) as u8;
        if fn_num == 0 {
            break;
        }
        match wt {
            0 => {
                let Some((v, next)) = varint(b, i) else {
                    break;
                };
                i = next;
                out.push((fn_num, 0, PbValue::Varint(v)));
            }
            2 => {
                let Some((n, next)) = varint(b, i) else {
                    break;
                };
                i = next;
                let Ok(len) = usize::try_from(n) else {
                    break;
                };
                let Some(end) = i.checked_add(len) else {
                    break;
                };
                if end > b.len() {
                    break;
                }
                out.push((fn_num, 2, PbValue::Bytes(&b[i..end])));
                i = end;
            }
            5 => {
                if i + 4 > b.len() {
                    break;
                }
                let v = u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                out.push((fn_num, 5, PbValue::Fixed32(v)));
                i += 4;
            }
            1 => {
                if i + 8 > b.len() {
                    break;
                }
                let v = u64::from_le_bytes([
                    b[i],
                    b[i + 1],
                    b[i + 2],
                    b[i + 3],
                    b[i + 4],
                    b[i + 5],
                    b[i + 6],
                    b[i + 7],
                ]);
                out.push((fn_num, 1, PbValue::Fixed64(v)));
                i += 8;
            }
            _ => break,
        }
    }
    out
}

pub fn sub<'a>(b: &'a [u8], path: &[u64]) -> Option<&'a [u8]> {
    let mut cur = b;
    for &fn_num in path {
        cur = fields(cur).into_iter().find_map(|(f, wt, v)| {
            if f == fn_num && wt == 2 {
                if let PbValue::Bytes(bytes) = v {
                    return Some(bytes);
                }
            }
            None
        })?;
    }
    Some(cur)
}
