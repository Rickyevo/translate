//! Unified offline dictionary engine with 0 bytes idle RAM:
//! 1. Full lossless open-source ECDICT (770,611 EN->ZH+EN entries) block-compressed with Windows
//!    built-in `Cabinet.dll` LZMS (`data/ecdict.lzms`, ~22 MB on disk, ~23 KB index, <1 ms/block).
//! 2. Bundled CC-CEDICT (`data/cedict.tsv`, 112k+ ZH->EN entries) for Chinese queries.
//!
//! Zero new Cargo crates, zero extra DLLs.

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const COMPRESS_ALGORITHM_LZMS: u32 = 5;
const BLOCK_CACHE_CAP: usize = 6;
const TAG_BITS: &[(u8, &str)] = &[
    (1, "zk"),
    (2, "gk"),
    (4, "cet4"),
    (8, "cet6"),
    (16, "ky"),
    (32, "toefl"),
    (64, "ielts"),
    (128, "gre"),
];

#[link(name = "cabinet")]
extern "system" {
    fn CreateDecompressor(
        algorithm: u32,
        allocation_routines: *const c_void,
        decompressor_handle: *mut *mut c_void,
    ) -> i32;
    fn Decompress(
        decompressor_handle: *mut c_void,
        compressed_data: *const c_void,
        compressed_data_size: usize,
        uncompressed_buffer: *mut c_void,
        uncompressed_buffer_size: usize,
        uncompressed_data_size: *mut usize,
    ) -> i32;
    fn CloseDecompressor(decompressor_handle: *mut c_void) -> i32;
}

/// Legacy lightweight hit type (kept for compatibility).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictHit {
    pub headword: String,
    pub gloss: String,
}

/// Full structured dictionary entry shared by Vocab UI, Popup auto-enrichment, and SQLite.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RichDictEntry {
    pub word: String,
    pub phonetic: String,
    pub translation: String,
    pub definition: String,
    pub pos: String,
    pub collins: i32,
    pub oxford: bool,
    pub tags: String,
    pub bnc: i32,
    pub frq: i32,
    pub exchange: String,
    pub source_tag: String,
    pub is_zh: bool,
}

impl RichDictEntry {
    /// Short one-line summary for compact result lists.
    pub fn summary_line(&self) -> String {
        self.translation
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("；")
    }
}

pub fn default_cedict_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TRANSLATE_CEDICT_PATH") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    find_data_file(&[
        "data/cedict.lzms",
        "release/Translate-0.2.4-rust-win-x64/data/cedict.lzms",
        "data/cedict.tsv",
        "release/Translate-0.2.4-rust-win-x64/data/cedict.tsv",
        "resources/backend/translate_backend/data/cedict.tsv",
        "backend/translate_backend/data/cedict.tsv",
    ])
}

pub fn default_ecdict_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TRANSLATE_ECDICT_PATH") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    find_data_file(&[
        "data/ecdict.lzms",
        "release/Translate-0.2.4-rust-win-x64/data/ecdict.lzms",
    ])
}

fn find_data_file(rels: &[&str]) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent();
    for _ in 0..8 {
        let Some(d) = dir else { break };
        for rel in rels {
            let cand = d.join(rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
        dir = d.parent();
    }
    None
}

pub fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{3400}'..='\u{9FFF}').contains(&c))
}

fn read_u16_le(b: &[u8], off: &mut usize) -> Option<u16> {
    if *off + 2 > b.len() {
        return None;
    }
    let v = u16::from_le_bytes([b[*off], b[*off + 1]]);
    *off += 2;
    Some(v)
}

fn read_u32_le(b: &[u8], off: &mut usize) -> Option<u32> {
    if *off + 4 > b.len() {
        return None;
    }
    let v = u32::from_le_bytes([b[*off], b[*off + 1], b[*off + 2], b[*off + 3]]);
    *off += 4;
    Some(v)
}

fn read_u64_le(b: &[u8], off: &mut usize) -> Option<u64> {
    if *off + 8 > b.len() {
        return None;
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&b[*off..*off + 8]);
    *off += 8;
    Some(u64::from_le_bytes(arr))
}

fn read_varint(b: &[u8], off: &mut usize) -> Option<u32> {
    let mut val = 0u32;
    let mut shift = 0u32;
    loop {
        if *off >= b.len() || shift > 28 {
            return None;
        }
        let byte = b[*off];
        *off += 1;
        val |= ((byte & 0x7F) as u32) << shift;
        if (byte & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
}

fn decode_cjk2b(b: &[u8]) -> Option<String> {
    let mut out = Vec::with_capacity(b.len() * 3 / 2);
    let mut i = 0usize;
    let mut enc = [0u8; 4];
    while i < b.len() {
        let x = b[i];
        if x < 0x80 {
            out.push(x);
            i += 1;
        } else if x == 0xFE {
            if i + 2 > b.len() {
                return None;
            }
            let l = b[i + 1] as usize;
            if i + 2 + l > b.len() {
                return None;
            }
            out.extend_from_slice(&b[i + 2..i + 2 + l]);
            i += 2 + l;
        } else {
            if i + 2 > b.len() {
                return None;
            }
            let cp = 0x4E00u32 + (((x - 0x80) as u32) << 8) + b[i + 1] as u32;
            let ch = char::from_u32(cp)?;
            out.extend_from_slice(ch.encode_utf8(&mut enc).as_bytes());
            i += 2;
        }
    }
    String::from_utf8(out).ok()
}

fn decompress_lzms_once(cslice: &[u8], raw_len: usize) -> Option<Vec<u8>> {
    let mut decomp: *mut c_void = std::ptr::null_mut();
    if unsafe { CreateDecompressor(COMPRESS_ALGORITHM_LZMS, std::ptr::null(), &mut decomp) } == 0
        || decomp.is_null()
    {
        return None;
    }
    let mut rbuf = vec![0u8; raw_len + 64];
    let mut out_sz: usize = 0;
    let ok = unsafe {
        Decompress(
            decomp,
            cslice.as_ptr() as *const c_void,
            cslice.len(),
            rbuf.as_mut_ptr() as *mut c_void,
            rbuf.len(),
            &mut out_sz,
        )
    };
    unsafe {
        let _ = CloseDecompressor(decomp);
    }
    if ok == 0 {
        return None;
    }
    rbuf.truncate(out_sz);
    Some(rbuf)
}

fn load_cedict_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() >= 16 && &bytes[0..4] == b"CEDZ" {
        let mut off = 4usize;
        let ver = read_u32_le(&bytes, &mut off)?;
        let algo = read_u32_le(&bytes, &mut off)?;
        let raw_len = read_u32_le(&bytes, &mut off)? as usize;
        if ver != 1 || algo != COMPRESS_ALGORITHM_LZMS {
            return None;
        }
        let raw = decompress_lzms_once(&bytes[16..], raw_len)?;
        return String::from_utf8(raw).ok();
    }
    String::from_utf8(bytes).ok()
}

fn decode_block_v2(raw: &[u8]) -> Option<Vec<RichDictEntry>> {
    let mut off = 0usize;
    let n = read_u16_le(raw, &mut off)? as usize;
    let mut secs: [&[u8]; 8] = [&[]; 8];
    for s in &mut secs {
        let slen = read_u32_le(raw, &mut off)? as usize;
        if off + slen > raw.len() {
            return None;
        }
        *s = &raw[off..off + slen];
        off += slen;
    }
    let [w_b, ph_b, tr_b, df_b, ps_b, ex_b, meta_b, et_b] = secs;

    // 1. Front-coded words
    let mut words = Vec::with_capacity(n);
    let mut prev: Vec<u8> = Vec::with_capacity(32);
    let mut woff = 0usize;
    for _ in 0..n {
        if woff >= w_b.len() {
            return None;
        }
        let plen = w_b[woff] as usize;
        woff += 1;
        let slen = read_varint(w_b, &mut woff)? as usize;
        if plen > prev.len() || woff + slen > w_b.len() {
            return None;
        }
        prev.truncate(plen);
        prev.extend_from_slice(&w_b[woff..woff + slen]);
        woff += slen;
        words.push(std::str::from_utf8(&prev).ok()?.to_string());
    }

    // 2..6. Homogeneous column strings
    let ph_s = std::str::from_utf8(ph_b).ok()?;
    let tr_s = decode_cjk2b(tr_b)?;
    let df_s = std::str::from_utf8(df_b).ok()?;
    let ps_s = std::str::from_utf8(ps_b).ok()?;
    let ex_s = std::str::from_utf8(ex_b).ok()?;
    let et_s = if et_b.is_empty() { "" } else { std::str::from_utf8(et_b).ok()? };

    let mut ph_it = ph_s.split('\n');
    let mut tr_it = tr_s.split('\n');
    let mut df_it = df_s.split('\n');
    let mut ps_it = ps_s.split('\n');
    let mut ex_it = ex_s.split('\n');
    let mut et_it = et_s.split('\n');
    let mut moff = 0usize;

    let mut out = Vec::with_capacity(n);
    for word in words {
        if moff + 2 > meta_b.len() {
            return None;
        }
        let co = meta_b[moff];
        let tmask = meta_b[moff + 1];
        moff += 2;
        let bnc = read_varint(meta_b, &mut moff)? as i32;
        let frq = read_varint(meta_b, &mut moff)? as i32;
        let collins = (co & 0x7F) as i32;
        let oxford = (co & 0x80) != 0;

        let mut tags = String::new();
        for &(bit, name) in TAG_BITS {
            if (tmask & bit) != 0 {
                if !tags.is_empty() {
                    tags.push(' ');
                }
                tags.push_str(name);
            }
        }
        if !et_b.is_empty() {
            if let Some(extra) = et_it.next() {
                let extra = extra.trim();
                if !extra.is_empty() {
                    if !tags.is_empty() {
                        tags.push(' ');
                    }
                    tags.push_str(extra);
                }
            }
        }

        out.push(RichDictEntry {
            word,
            phonetic: ph_it.next().unwrap_or("").to_string(),
            translation: unescape_nl(tr_it.next().unwrap_or("")),
            definition: unescape_nl(df_it.next().unwrap_or("")),
            pos: ps_it.next().unwrap_or("").to_string(),
            collins,
            oxford,
            tags,
            bnc,
            frq,
            exchange: ex_it.next().unwrap_or("").to_string(),
            source_tag: "ECDICT".into(),
            is_zh: false,
        });
    }
    Some(out)
}

fn unescape_nl(s: &str) -> String {
    if s.contains("\\n") {
        s.replace("\\n", "\n")
    } else {
        s.to_string()
    }
}

fn parse_ecdict_line(line: &str) -> Option<RichDictEntry> {
    let mut cols = line.split('\t');
    let word = cols.next()?.trim();
    if word.is_empty() {
        return None;
    }
    let phonetic = cols.next().unwrap_or("").trim().to_string();
    let translation = unescape_nl(cols.next().unwrap_or("").trim());
    let definition = unescape_nl(cols.next().unwrap_or("").trim());
    let pos = cols.next().unwrap_or("").trim().to_string();
    let collins = cols.next().unwrap_or("").trim().parse::<i32>().unwrap_or(0);
    let oxford = cols.next().unwrap_or("").trim() == "1";
    let tags = cols.next().unwrap_or("").trim().to_string();
    let bnc = cols.next().unwrap_or("").trim().parse::<i32>().unwrap_or(0);
    let frq = cols.next().unwrap_or("").trim().parse::<i32>().unwrap_or(0);
    let exchange = cols.next().unwrap_or("").trim().to_string();
    Some(RichDictEntry {
        word: word.to_string(),
        phonetic,
        translation,
        definition,
        pos,
        collins,
        oxford,
        tags,
        bnc,
        frq,
        exchange,
        source_tag: "ECDICT".into(),
        is_zh: false,
    })
}

/// Extract lemma target (`0:<lemma>`) from ECDICT `exchange` field.
pub fn extract_lemma(exchange: &str) -> Option<&str> {
    for part in exchange.split('/') {
        if let Some(rest) = part.strip_prefix("0:") {
            let l = rest.trim();
            if !l.is_empty() {
                return Some(l);
            }
        }
    }
    None
}

/// Parse ECDICT `exchange` field into readable `(label, word)` chips.
pub fn parse_exchange(exchange: &str, zh: bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in exchange.split('/') {
        let Some((code, val)) = part.split_once(':') else {
            continue;
        };
        let v = val.trim();
        if v.is_empty() || code == "1" {
            continue;
        }
        let lbl = if zh {
            match code {
                "p" => "过去式",
                "d" => "过去分词",
                "i" => "现在分词",
                "3" => "三单",
                "s" => "复数",
                "r" => "比较级",
                "t" => "最高级",
                "0" => "原形",
                _ => continue,
            }
        } else {
            match code {
                "p" => "past",
                "d" => "pp.",
                "i" => "ing",
                "3" => "3sg",
                "s" => "pl.",
                "r" => "comp.",
                "t" => "sup.",
                "0" => "lemma",
                _ => continue,
            }
        };
        if seen.insert((lbl, v.to_string())) {
            out.push((lbl.to_string(), v.to_string()));
        }
    }
    out
}

/// Format ECDICT exam tags + Oxford 3000 flag into readable badge labels.
pub fn format_tags(tags: &str, oxford: bool, zh: bool) -> Vec<String> {
    let mut out = Vec::new();
    for tok in tags.split_whitespace() {
        let lbl = match tok.to_ascii_lowercase().as_str() {
            "zk" => if zh { "中考" } else { "ZK" },
            "gk" => if zh { "高考" } else { "GK" },
            "cet4" => "CET4",
            "cet6" => "CET6",
            "ky" => if zh { "考研" } else { "KY" },
            "toefl" => "TOEFL",
            "ielts" => "IELTS",
            "gre" => "GRE",
            _ => continue,
        };
        if !out.iter().any(|x| x == lbl) {
            out.push(lbl.to_string());
        }
    }
    if oxford {
        let ox = if zh { "牛津3000" } else { "Oxford 3000" };
        if !out.iter().any(|x| x == ox) {
            out.push(ox.to_string());
        }
    }
    out
}

/// Split multi-line translation text into `(pos_badge, meaning)` pairs.
pub fn split_pos_lines(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // Check leading POS pattern like "n.", "adj.", "vt.", "vi.", "adv.", "prep.", "a."
        if let Some(dot) = line.find('.') {
            if (1..=6).contains(&dot) && line[..dot].chars().all(|c| c.is_ascii_alphabetic()) {
                let pos = &line[..=dot];
                let rest = line[dot + 1..].trim();
                if !rest.is_empty() {
                    out.push((pos.to_string(), rest.to_string()));
                    continue;
                }
            }
        }
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                let pos = &line[..=end];
                let rest = line[end + 1..].trim();
                if !rest.is_empty() {
                    out.push((pos.to_string(), rest.to_string()));
                    continue;
                }
            }
        }
        out.push((String::new(), line.to_string()));
    }
    out
}

struct BlockMeta {
    first_key: String,
    offset: u64,
    comp_len: u32,
    raw_len: u32,
}

struct HotEntry {
    word: String,
    block_idx: u16,
    flags: u8,
    freq: u32,
}

impl HotEntry {
    fn rank_key(&self) -> (i32, i32, u32, usize) {
        let col = (self.flags & 0x07) as i32;
        let ox = if (self.flags & 0x08) != 0 { 1 } else { 0 };
        let has_tag = if (self.flags & 0x10) != 0 { 0 } else { 1 };
        (-col - ox, has_tag, self.freq, self.word.len())
    }
}

struct LoadedEcdict {
    file: File,
    decomp: *mut c_void,
    version: u32,
    total_entries: u32,
    blocks: Vec<BlockMeta>,
    hot: Vec<HotEntry>,
    cache: Vec<(usize, Arc<[RichDictEntry]>)>,
    cache_hits: u64,
    cache_misses: u64,
}

unsafe impl Send for LoadedEcdict {}

impl Drop for LoadedEcdict {
    fn drop(&mut self) {
        if !self.decomp.is_null() {
            unsafe {
                let _ = CloseDecompressor(self.decomp);
            }
            self.decomp = std::ptr::null_mut();
        }
    }
}

fn load_hot_index(path: &Path, decomp: *mut c_void, block_count: usize) -> Vec<HotEntry> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    if bytes.len() < 24 || &bytes[0..4] != b"ECDH" {
        return Vec::new();
    }
    let mut off = 4usize;
    let (Some(ver), Some(algo), Some(count), Some(raw_len), Some(comp_len)) = (
        read_u32_le(&bytes, &mut off),
        read_u32_le(&bytes, &mut off),
        read_u32_le(&bytes, &mut off),
        read_u32_le(&bytes, &mut off),
        read_u32_le(&bytes, &mut off),
    ) else {
        return Vec::new();
    };
    if (ver != 1 && ver != 2) || algo != COMPRESS_ALGORITHM_LZMS || bytes.len() < 24 + comp_len as usize {
        return Vec::new();
    }
    let cslice = &bytes[24..24 + comp_len as usize];
    let mut rbuf = vec![0u8; raw_len as usize + 64];
    let mut out_sz: usize = 0;
    let ok = unsafe {
        Decompress(
            decomp,
            cslice.as_ptr() as *const c_void,
            cslice.len(),
            rbuf.as_mut_ptr() as *mut c_void,
            rbuf.len(),
            &mut out_sz,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    rbuf.truncate(out_sz);

    let mut out = Vec::with_capacity(count as usize);
    let mut roff = 0usize;
    let mut prev: Vec<u8> = Vec::with_capacity(32);
    for _ in 0..count {
        if ver == 2 {
            if roff + 9 > rbuf.len() {
                break;
            }
            let plen = rbuf[roff] as usize;
            let slen = rbuf[roff + 1] as usize;
            roff += 2;
            let Some(block_idx) = read_u16_le(&rbuf, &mut roff) else {
                break;
            };
            let flags = rbuf[roff];
            roff += 1;
            let Some(freq) = read_u32_le(&rbuf, &mut roff) else {
                break;
            };
            if plen > prev.len() || roff + slen > rbuf.len() || block_idx as usize >= block_count {
                break;
            }
            prev.truncate(plen);
            prev.extend_from_slice(&rbuf[roff..roff + slen]);
            roff += slen;
            let Ok(w) = std::str::from_utf8(&prev) else {
                break;
            };
            out.push(HotEntry {
                word: w.to_string(),
                block_idx,
                flags,
                freq,
            });
        } else {
            if roff + 8 > rbuf.len() {
                break;
            }
            let wlen = rbuf[roff] as usize;
            roff += 1;
            let Some(block_idx) = read_u16_le(&rbuf, &mut roff) else {
                break;
            };
            let flags = rbuf[roff];
            roff += 1;
            let Some(freq) = read_u32_le(&rbuf, &mut roff) else {
                break;
            };
            if roff + wlen > rbuf.len() || block_idx as usize >= block_count {
                break;
            }
            let Ok(w) = std::str::from_utf8(&rbuf[roff..roff + wlen]) else {
                break;
            };
            roff += wlen;
            out.push(HotEntry {
                word: w.to_string(),
                block_idx,
                flags,
                freq,
            });
        }
    }
    out
}

impl LoadedEcdict {
    fn open(path: &Path) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        let mut hdr = [0u8; 28];
        file.read_exact(&mut hdr).ok()?;
        if &hdr[0..4] != b"ECDC" {
            return None;
        }
        let mut off = 4usize;
        let version = read_u32_le(&hdr, &mut off)?;
        let algo = read_u32_le(&hdr, &mut off)?;
        let total_entries = read_u32_le(&hdr, &mut off)?;
        let block_count = read_u32_le(&hdr, &mut off)?;
        let index_len = read_u64_le(&hdr, &mut off)? as usize;
        if (version != 1 && version != 2) || algo != COMPRESS_ALGORITHM_LZMS || block_count == 0 {
            return None;
        }
        let mut idx_buf = vec![0u8; index_len];
        file.read_exact(&mut idx_buf).ok()?;
        let mut ioff = 0usize;
        let mut blocks = Vec::with_capacity(block_count as usize);
        for _ in 0..block_count {
            let fk_len = read_u16_le(&idx_buf, &mut ioff)? as usize;
            let boff = read_u64_le(&idx_buf, &mut ioff)?;
            let clen = read_u32_le(&idx_buf, &mut ioff)?;
            let rlen = read_u32_le(&idx_buf, &mut ioff)?;
            if ioff + fk_len > idx_buf.len() {
                return None;
            }
            let first_key = std::str::from_utf8(&idx_buf[ioff..ioff + fk_len]).ok()?.to_string();
            ioff += fk_len;
            blocks.push(BlockMeta {
                first_key,
                offset: boff,
                comp_len: clen,
                raw_len: rlen,
            });
        }

        let mut decomp: *mut c_void = std::ptr::null_mut();
        let ok = unsafe { CreateDecompressor(algo, std::ptr::null(), &mut decomp) };
        if ok == 0 || decomp.is_null() {
            return None;
        }

        let hot_path = path.with_file_name("ecdict.hot");
        let hot = load_hot_index(&hot_path, decomp, blocks.len());

        Some(Self {
            file,
            decomp,
            version,
            total_entries,
            blocks,
            hot,
            cache: Vec::with_capacity(BLOCK_CACHE_CAP),
            cache_hits: 0,
            cache_misses: 0,
        })
    }

    fn decode_block(&mut self, idx: usize) -> Option<Arc<[RichDictEntry]>> {
        if let Some(pos) = self.cache.iter().position(|(i, _)| *i == idx) {
            let entry = self.cache.remove(pos);
            let cloned = Arc::clone(&entry.1);
            self.cache.push(entry);
            self.cache_hits += 1;
            return Some(cloned);
        }
        let meta = self.blocks.get(idx)?;
        self.file.seek(SeekFrom::Start(meta.offset)).ok()?;
        let mut cbuf = vec![0u8; meta.comp_len as usize];
        self.file.read_exact(&mut cbuf).ok()?;
        let mut rbuf = vec![0u8; meta.raw_len as usize + 64];
        let mut out_sz: usize = 0;
        let ok = unsafe {
            Decompress(
                self.decomp,
                cbuf.as_ptr() as *const c_void,
                cbuf.len(),
                rbuf.as_mut_ptr() as *mut c_void,
                rbuf.len(),
                &mut out_sz,
            )
        };
        if ok == 0 {
            return None;
        }
        rbuf.truncate(out_sz);
        let parsed = if self.version == 2 {
            decode_block_v2(&rbuf)?
        } else {
            let text = String::from_utf8(rbuf).ok()?;
            text.lines().filter_map(parse_ecdict_line).collect()
        };
        let arc: Arc<[RichDictEntry]> = parsed.into();
        self.cache_misses += 1;
        if self.cache.len() >= BLOCK_CACHE_CAP {
            self.cache.remove(0);
        }
        self.cache.push((idx, Arc::clone(&arc)));
        Some(arc)
    }

    fn lookup_in_block(&mut self, block_idx: usize, key_low: &str) -> Option<RichDictEntry> {
        let entries = self.decode_block(block_idx)?;
        let mut best: Option<&RichDictEntry> = None;
        for e in entries.iter() {
            if e.word.eq_ignore_ascii_case(key_low) {
                let better = match best {
                    None => true,
                    Some(cur) => {
                        (e.word == key_low && cur.word != key_low)
                            || (!e.translation.is_empty() && cur.translation.is_empty())
                            || (e.collins > cur.collins)
                    }
                };
                if better {
                    best = Some(e);
                }
            }
        }
        best.cloned()
    }

    fn find_block_for(&self, key_low: &str) -> usize {
        let pos = self.blocks.partition_point(|b| b.first_key.as_str() <= key_low);
        pos.saturating_sub(1)
    }

    fn lookup_exact(&mut self, query: &str) -> Option<RichDictEntry> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        let q_low = q.to_ascii_lowercase();
        let b0 = self.find_block_for(&q_low);
        let mut best: Option<RichDictEntry> = None;
        for bi in b0..=(b0 + 1).min(self.blocks.len().saturating_sub(1)) {
            let Some(entries) = self.decode_block(bi) else {
                continue;
            };
            for e in entries.iter() {
                if e.word.eq_ignore_ascii_case(&q_low) {
                    let better = match &best {
                        None => true,
                        Some(cur) => {
                            (e.word == q_low && cur.word != q_low)
                                || (!e.translation.is_empty() && cur.translation.is_empty())
                                || (e.collins > cur.collins)
                        }
                    };
                    if better {
                        best = Some(e.clone());
                    }
                }
            }
        }
        best
    }

    fn search(&mut self, query: &str, limit: usize) -> Vec<RichDictEntry> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return vec![];
        }
        let q_low = q.to_ascii_lowercase();
        let b0 = self.find_block_for(&q_low);
        let mut candidates: Vec<(u8, u8, i32, i32, usize, RichDictEntry)> = Vec::new();
        let mut seen = HashSet::new();
        let mut lemma_hint: Option<String> = None;

        let push_entry = |e: RichDictEntry,
                          q_low: &str,
                          seen: &mut HashSet<String>,
                          lemma_hint: &mut Option<String>,
                          candidates: &mut Vec<(u8, u8, i32, i32, usize, RichDictEntry)>| {
            let wlow = e.word.to_ascii_lowercase();
            let is_exact = wlow == q_low;
            if !is_exact && !wlow.starts_with(q_low) {
                return;
            }
            if !seen.insert(wlow) {
                return;
            }
            if is_exact && lemma_hint.is_none() {
                if let Some(l) = extract_lemma(&e.exchange) {
                    if !l.eq_ignore_ascii_case(q_low) {
                        *lemma_hint = Some(l.to_string());
                    }
                }
            }
            let tier = if is_exact {
                0
            } else if !e.word.contains(' ') && !e.word.contains('-') {
                2
            } else {
                3
            };
            let has_zh = if !e.translation.is_empty() { 0 } else { 1 };
            let freq = if e.bnc > 0 {
                e.bnc
            } else if e.frq > 0 {
                e.frq
            } else {
                999_999
            };
            let collins_inv = -e.collins - if e.oxford { 1 } else { 0 };
            let wlen = e.word.len();
            candidates.push((tier, has_zh, collins_inv, freq, wlen, e));
        };

        // 1. Hot high-frequency prefix index: finds core Collins/Oxford/common words across ALL 753 blocks!
        let mut hot_targets: Vec<(String, u16)> = Vec::new();
        if !self.hot.is_empty() && q_low.is_ascii() {
            let start = self.hot.partition_point(|h| h.word.as_str() < q_low.as_str());
            let mut matched: Vec<&HotEntry> = Vec::new();
            for h in &self.hot[start..] {
                if !h.word.starts_with(&q_low) {
                    break;
                }
                matched.push(h);
            }
            matched.sort_by_key(|h| (if h.word == q_low { 0u8 } else { 1u8 }, h.rank_key()));
            let cap = limit.max(12).min(20);
            for h in matched.into_iter().take(cap) {
                hot_targets.push((h.word.clone(), h.block_idx));
            }
        }
        let hot_enough = hot_targets.len() >= limit.min(12);
        for (w, bidx) in hot_targets {
            if let Some(e) = self.lookup_in_block(bidx as usize, &w) {
                push_entry(e, &q_low, &mut seen, &mut lemma_hint, &mut candidates);
            }
        }

        // 2. Adjacent-block scan covers exact matches, rare words, and multi-word phrases.
        let max_b = if hot_enough {
            (b0 + 1).min(self.blocks.len().saturating_sub(1))
        } else {
            (b0 + 2).min(self.blocks.len().saturating_sub(1))
        };
        for bi in b0..=max_b {
            if bi > b0 && !self.blocks[bi].first_key.starts_with(&q_low) {
                break;
            }
            let Some(entries) = self.decode_block(bi) else {
                continue;
            };
            for e in entries.iter() {
                if e.word.eq_ignore_ascii_case(&q_low)
                    || e.word.to_ascii_lowercase().starts_with(&q_low)
                {
                    push_entry(e.clone(), &q_low, &mut seen, &mut lemma_hint, &mut candidates);
                }
            }
        }

        // If user searched an inflected form (e.g. "universities"), fetch & rank its base lemma!
        if let Some(ref lemma) = lemma_hint {
            let l_low = lemma.to_ascii_lowercase();
            if !seen.contains(&l_low) {
                if let Some(le) = self.lookup_exact(lemma) {
                    let has_zh = if !le.translation.is_empty() { 0 } else { 1 };
                    let freq = if le.bnc > 0 { le.bnc } else if le.frq > 0 { le.frq } else { 999_999 };
                    let collins_inv = -le.collins - if le.oxford { 1 } else { 0 };
                    let wlen = le.word.len();
                    // Place lemma right behind exact match (or ahead if exact has empty translation)
                    candidates.push((1, has_zh, collins_inv, freq, wlen, le));
                }
            }
        }

        candidates.sort_by_key(|c| (c.0, c.1, c.2, c.3, c.4));
        candidates.into_iter().take(limit).map(|c| c.5).collect()
    }
}

pub const DAILY_WORDS: &[&str] = &[
    "empirical",
    "pragmatic",
    "ubiquitous",
    "mitigate",
    "paradigm",
    "resilient",
    "coherent",
    "nuance",
    "synthesize",
    "benchmark",
    "allocate",
    "feasible",
    "ambiguous",
    "redundant",
    "concise",
    "rigorous",
    "hypothesis",
    "correlation",
    "criterion",
    "inference",
    "arbitrary",
    "explicit",
    "intrinsic",
    "university",
];

pub struct LocalDict {
    cedict_path: Option<PathBuf>,
    cedict_entries: Option<Vec<(String, String, String)>>,
    ecdict_path: Option<PathBuf>,
    ecdict: Option<LoadedEcdict>,
    ecdict_tried: bool,
}

impl Default for LocalDict {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalDict {
    pub fn new() -> Self {
        Self {
            cedict_path: default_cedict_path(),
            cedict_entries: None,
            ecdict_path: default_ecdict_path(),
            ecdict: None,
            ecdict_tried: false,
        }
    }

    pub fn from_path(cedict_path: impl AsRef<Path>) -> Self {
        Self {
            cedict_path: Some(cedict_path.as_ref().to_path_buf()),
            cedict_entries: None,
            ecdict_path: default_ecdict_path(),
            ecdict: None,
            ecdict_tried: false,
        }
    }

    pub fn with_ecdict(ecdict_path: impl AsRef<Path>, cedict_path: Option<PathBuf>) -> Self {
        Self {
            cedict_path,
            cedict_entries: None,
            ecdict_path: Some(ecdict_path.as_ref().to_path_buf()),
            ecdict: None,
            ecdict_tried: false,
        }
    }

    pub fn available(&self) -> bool {
        self.ecdict_path.as_ref().map(|p| p.is_file()).unwrap_or(false)
            || self.cedict_path.as_ref().map(|p| p.is_file()).unwrap_or(false)
    }

    pub fn has_ecdict(&self) -> bool {
        self.ecdict_path.as_ref().map(|p| p.is_file()).unwrap_or(false)
    }

    fn ensure_ecdict(&mut self) -> Option<&mut LoadedEcdict> {
        if !self.ecdict_tried {
            self.ecdict_tried = true;
            if let Some(ref p) = self.ecdict_path {
                self.ecdict = LoadedEcdict::open(p);
            }
        }
        self.ecdict.as_mut()
    }

    fn ensure_cedict(&mut self) -> Option<&[(String, String, String)]> {
        if self.cedict_entries.is_none() {
            let p = self.cedict_path.as_ref()?;
            let raw = load_cedict_text(p)?;
            let mut list = Vec::with_capacity(120_000);
            for line in raw.lines() {
                let line = line.trim_end_matches('\r');
                let Some((head, gloss)) = line.split_once('\t') else {
                    continue;
                };
                let g = gloss.trim();
                if head.is_empty() || g.is_empty() {
                    continue;
                }
                list.push((head.to_string(), g.to_string(), g.to_ascii_lowercase()));
            }
            self.cedict_entries = Some(list);
        }
        self.cedict_entries.as_deref()
    }

    pub fn total_count(&mut self) -> usize {
        let ec = self.ensure_ecdict().map(|e| e.total_entries as usize).unwrap_or(0);
        if ec > 0 {
            ec
        } else {
            self.ensure_cedict().map(|s| s.len()).unwrap_or(0)
        }
    }

    pub fn len(&mut self) -> usize {
        self.total_count()
    }

    pub fn is_empty(&mut self) -> bool {
        self.len() == 0
    }

    /// Exact match lookup used to auto-enrich Popup/OCR saves before writing to SQLite.
    pub fn lookup_exact(&mut self, query: &str) -> Option<RichDictEntry> {
        let q = query.trim().trim_matches(|c: char| matches!(c, ',' | '.' | '!' | '?' | ';' | ':' | '"' | '\''));
        if q.is_empty() {
            return None;
        }
        if contains_cjk(q) {
            let entries = self.ensure_cedict()?;
            let mut glosses = Vec::new();
            for (head, gloss, _) in entries {
                if head == q {
                    glosses.push(gloss.clone());
                }
            }
            if glosses.is_empty() {
                return None;
            }
            return Some(RichDictEntry {
                word: q.to_string(),
                translation: glosses.join("；"),
                source_tag: "CC-CEDICT".into(),
                is_zh: true,
                ..Default::default()
            });
        }
        if let Some(ec) = self.ensure_ecdict() {
            if let Some(hit) = ec.lookup_exact(q) {
                return Some(hit);
            }
        }
        None
    }

    /// Unified ranked rich search:
    /// - Chinese queries use bundled CC-CEDICT (grouped by headword: 1 word = 1 entry!).
    /// - English/ASCII queries use full 770k ECDICT LZMS (exact > lemma > frequent core word > phrases).
    pub fn search_rich(&mut self, query: &str, limit: usize) -> Vec<RichDictEntry> {
        let q = query.trim();
        if q.is_empty() || limit == 0 {
            return vec![];
        }
        if contains_cjk(q) {
            let Some(entries) = self.ensure_cedict() else {
                return vec![];
            };
            // Group by Chinese headword so a single word with multiple senses is ONE entry!
            let mut exact: Vec<(String, Vec<String>)> = Vec::new();
            let mut prefix: Vec<(String, Vec<String>)> = Vec::new();
            let mut sub: Vec<(String, Vec<String>)> = Vec::new();
            let push_grouped = |bucket: &mut Vec<(String, Vec<String>)>, head: &str, gloss: &str, cap: usize| {
                if let Some((_, list)) = bucket.iter_mut().find(|(h, _)| h == head) {
                    if !list.iter().any(|x| x == gloss) {
                        list.push(gloss.to_string());
                    }
                } else if bucket.len() < cap {
                    bucket.push((head.to_string(), vec![gloss.to_string()]));
                }
            };
            for (head, gloss, _) in entries {
                if head == q {
                    push_grouped(&mut exact, head, gloss, limit);
                } else if head.starts_with(q) {
                    push_grouped(&mut prefix, head, gloss, limit);
                } else if head.contains(q) {
                    push_grouped(&mut sub, head, gloss, limit);
                }
            }
            let mut out = Vec::new();
            for (h, g) in exact.into_iter().chain(prefix).chain(sub) {
                if out.len() >= limit {
                    break;
                }
                out.push(RichDictEntry {
                    word: h,
                    translation: g.join("；"),
                    source_tag: "CC-CEDICT".into(),
                    is_zh: true,
                    ..Default::default()
                });
            }
            return out;
        }

        if let Some(ec) = self.ensure_ecdict() {
            let hits = ec.search(q, limit);
            if !hits.is_empty() {
                return hits;
            }
        }
        // Fallback to CC-CEDICT reverse lookup only if ECDICT misses
        self.search_cedict_legacy(q, limit)
            .into_iter()
            .map(|h| RichDictEntry {
                word: h.headword,
                translation: h.gloss,
                source_tag: "CC-CEDICT".into(),
                is_zh: true,
                ..Default::default()
            })
            .collect()
    }

    pub fn daily_word(&mut self) -> Option<RichDictEntry> {
        let day = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| (d.as_secs() / 86_400) as usize)
            .unwrap_or(0);
        let word = DAILY_WORDS[day % DAILY_WORDS.len()];
        self.lookup_exact(word).or_else(|| self.lookup_exact("empirical"))
    }

    fn search_cedict_legacy(&mut self, query: &str, limit: usize) -> Vec<DictHit> {
        let Some(entries) = self.ensure_cedict() else {
            return vec![];
        };
        let q_low = query.to_ascii_lowercase();
        let mut out = Vec::new();
        for (head, gloss, glow) in entries {
            if glow == &q_low {
                out.push(DictHit {
                    headword: head.clone(),
                    gloss: gloss.clone(),
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    pub fn search(&mut self, query: &str, limit: usize) -> Vec<DictHit> {
        self.search_rich(query, limit)
            .into_iter()
            .map(|r| {
                let gloss = r.summary_line();
                DictHit {
                    headword: r.word,
                    gloss,
                }
            })
            .collect()
    }

    pub fn sample(&mut self, limit: usize) -> Vec<DictHit> {
        DAILY_WORDS
            .iter()
            .take(limit)
            .filter_map(|w| self.lookup_exact(w))
            .map(|r| {
                let gloss = r.summary_line();
                DictHit {
                    headword: r.word,
                    gloss,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_real_ecdict_lzms_and_cedict() {
        let Some(dir) = std::env::var_os("TRANSLATE_DICT_DIR").map(PathBuf::from) else {
            return;
        };
        let ec = dir.join("ecdict.lzms");
        let ce = dir.join("cedict.lzms");
        if !ec.is_file() || !ce.is_file() {
            return;
        }
        let mut d = LocalDict::with_ecdict(&ec, Some(ce));
        assert_eq!(d.total_count(), 770_611, "unexpected count {}", d.total_count());

        let uni = d.search_rich("university", 8);
        assert!(!uni.is_empty());
        assert_eq!(uni[0].word.to_ascii_lowercase(), "university");
        assert!(uni[0].translation.contains("大学"), "uni tr={:?}", uni[0].translation);
        assert!(uni[0].collins >= 4);
        assert!(uni[0].oxford);
        assert!(uni[0].tags.contains("cet4"), "uni tags={:?}", uni[0].tags);
        assert!(uni[0].definition.contains("higher learning"));
        assert!(uni[0].bnc > 0);
        assert!(uni[0].exchange.contains("universities"));

        let plur = d.search_rich("universities", 5);
        assert!(plur.iter().any(|h| h.word.eq_ignore_ascii_case("university")));

        let zh = d.search_rich("实证", 8);
        assert!(!zh.is_empty());
        assert_eq!(zh[0].word, "实证");
        assert!(zh[0].is_zh);
    }

    #[test]
    fn hot_index_and_lru_cache_serve_short_prefixes_and_reuse_blocks() {
        let Some(dir) = std::env::var_os("TRANSLATE_DICT_DIR").map(PathBuf::from) else {
            return;
        };
        let ec = dir.join("ecdict.lzms");
        let ce = dir.join("cedict.lzms");
        if !ec.is_file() || !dir.join("ecdict.hot").is_file() {
            return;
        }
        let mut d = LocalDict::with_ecdict(&ec, Some(ce));
        let t0 = std::time::Instant::now();
        let res_in = d.search_rich("in", 12);
        let dt_in = t0.elapsed();
        let words_in: Vec<String> = res_in.iter().map(|r| r.word.to_ascii_lowercase()).collect();
        println!("v2 'in' ({dt_in:?}): {words_in:?}");
        assert_eq!(words_in[0], "in");
        assert!(words_in.iter().any(|w| w == "include" || w == "information" || w == "interest"));

        let res_i = d.search_rich("i", 12);
        let words_i: Vec<String> = res_i.iter().map(|r| r.word.to_ascii_lowercase()).collect();
        println!("v2 'i': {words_i:?}");
        assert!(words_i.iter().any(|w| w == "in" || w == "is" || w == "it" || w == "important"));

        let ec_state = d.ecdict.as_ref().unwrap();
        assert!(ec_state.hot.len() > 25_000, "hot index too small: {}", ec_state.hot.len());
        let misses_before = ec_state.cache_misses;
        let hits_before = ec_state.cache_hits;

        // Progressive typing must hit the parsed-block LRU cache heavily!
        for q in ["un", "uni", "univ", "unive", "univer", "univers", "university"] {
            let _ = d.search_rich(q, 8);
        }
        let ec_state = d.ecdict.as_ref().unwrap();
        let added_hits = ec_state.cache_hits - hits_before;
        let added_misses = ec_state.cache_misses - misses_before;
        println!(
            "v2 Progressive typing LRU: +{added_hits} hits, +{added_misses} misses (hot={})",
            ec_state.hot.len()
        );
        assert!(added_hits > added_misses, "expected LRU hits ({added_hits}) > misses ({added_misses})");

        // Verify ALL 189 blocks decode without error and total rows == 770,611!
        let mut total_rows = 0usize;
        let ec_mut = d.ecdict.as_mut().unwrap();
        let t_all = std::time::Instant::now();
        for bi in 0..ec_mut.blocks.len() {
            let blk = ec_mut.decode_block(bi).expect("v2 block decode failed");
            total_rows += blk.len();
        }
        println!("v2 full scan: {total_rows} entries in {:?} (0 errors)", t_all.elapsed());
        assert_eq!(total_rows, 770_611);
    }

    #[test]
    fn parses_tags_exchange_and_pos_lines() {
        let tags = format_tags("zk gk cet4 ielts", true, true);
        assert!(tags.contains(&"中考".to_string()));
        assert!(tags.contains(&"CET4".to_string()));
        assert!(tags.contains(&"牛津3000".to_string()));

        let ex = parse_exchange("s:universities/p:went/0:go", true);
        assert!(ex.iter().any(|(k, v)| k == "复数" && v == "universities"));
        assert!(ex.iter().any(|(k, v)| k == "原形" && v == "go"));

        let defs = split_pos_lines("n. 大学；高校\nadj. 学术的");
        assert_eq!(defs[0], ("n.".into(), "大学；高校".into()));
        assert_eq!(defs[1], ("adj.".into(), "学术的".into()));
    }
}
