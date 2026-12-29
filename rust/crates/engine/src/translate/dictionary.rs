//! Local Chinese -> English dictionary (CC-CEDICT).
//! `cedict.tsv` is sorted by UTF-8 bytes (`headword<TAB>gloss` per line).
//! Binary-searches the memory-mapped file so opening is instant and memory is shared/evictable.

use memmap2::Mmap;
use std::fs::File;
use std::path::{Path, PathBuf};

pub fn default_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TRANSLATE_CEDICT_PATH") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent();
    for _ in 0..8 {
        let Some(d) = dir else { break };
        for rel in [
            "data/cedict.tsv",
            "resources/backend/translate_backend/data/cedict.tsv",
            "backend/translate_backend/data/cedict.tsv",
        ] {
            let cand = d.join(rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
        dir = d.parent();
    }
    None
}

pub struct Dictionary {
    path: Option<PathBuf>,
    mmap: Option<Mmap>,
}

impl Dictionary {
    pub fn new() -> Self {
        Dictionary {
            path: default_path(),
            mmap: None,
        }
    }

    pub fn from_path(path: impl AsRef<Path>) -> Self {
        Dictionary {
            path: Some(path.as_ref().to_path_buf()),
            mmap: None,
        }
    }

    fn map(&mut self) -> Option<&Mmap> {
        if self.mmap.is_none() {
            let path = self.path.as_ref()?;
            let file = File::open(path).ok()?;
            // SAFETY: read-only static dictionary file.
            self.mmap = unsafe { Mmap::map(&file).ok() };
        }
        self.mmap.as_ref()
    }

    fn find(&mut self, word: &str) -> Option<&[u8]> {
        let mm = self.map()?;
        let data: &[u8] = mm.as_ref();
        let mut key = Vec::with_capacity(word.len() + 1);
        key.extend_from_slice(word.as_bytes());
        key.push(b'\t');

        let mut lo = 0usize;
        let mut hi = data.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let start = data[..mid]
                .iter()
                .rposition(|&b| b == b'\n')
                .map(|p| p + 1)
                .unwrap_or(0);
            let end = data[start..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|p| start + p)
                .unwrap_or(data.len());
            let line = &data[start..end];
            // Strip optional trailing '\r'
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let tab_pos = line.iter().position(|&b| b == b'\t');
            let head_end = tab_pos.map(|p| p + 1).unwrap_or(line.len());
            let head = &line[..head_end];
            if head == key.as_slice() {
                return Some(&line[key.len()..]);
            }
            if head < key.as_slice() {
                lo = end.saturating_add(1).min(data.len());
                if lo == end {
                    break;
                }
            } else {
                hi = start;
            }
        }
        None
    }

    pub fn lookup(&mut self, word: &str) -> Option<String> {
        let g = self.find(word)?;
        if g.is_empty() {
            return None;
        }
        std::str::from_utf8(g).ok().map(str::to_string)
    }

    pub fn is_headword(&mut self, word: &str) -> bool {
        self.find(word).is_some()
    }

    pub fn close(&mut self) {
        self.mmap = None;
    }
}
