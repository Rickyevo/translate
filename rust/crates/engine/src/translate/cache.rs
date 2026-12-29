//! Hybrid translation cache.
//! Memory (session only): LRU, 2,000 entries.
//! Disk (persists): 1-4 Han chars that are CC-CEDICT headwords with short single-line translations,
//! encrypted with Windows DPAPI (same entropy as Python so cache files are 100% compatible).

use indexmap::IndexMap;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use std::fs;
use std::path::PathBuf;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

pub const MEMORY_MAX: usize = 2000;
pub const DISK_MAX: usize = 20000;
const ENTROPY: &[u8] = b"Translate translation cache v1";

static HAN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[\u{3400}-\u{4DBF}\u{4E00}-\u{9FFF}\u{F900}-\u{FAFF}]{1,4}$").unwrap());

pub fn protect(data: &[u8]) -> Result<Vec<u8>, ()> {
    let mut in_buf = data.to_vec();
    let mut ent_buf = ENTROPY.to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: in_buf.len() as u32,
        pbData: in_buf.as_mut_ptr(),
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ent_buf.len() as u32,
        pbData: ent_buf.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok.is_err() || output.pbData.is_null() {
        return Err(());
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let res = slice.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData as _)));
    }
    Ok(res)
}

pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, ()> {
    let mut in_buf = data.to_vec();
    let mut ent_buf = ENTROPY.to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: in_buf.len() as u32,
        pbData: in_buf.as_mut_ptr(),
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: ent_buf.len() as u32,
        pbData: ent_buf.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok.is_err() || output.pbData.is_null() {
        return Err(());
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    let res = slice.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData as _)));
    }
    Ok(res)
}

pub fn persistable<F>(text: &str, translation: &str, is_headword: F) -> bool
where
    F: FnOnce(&str) -> bool,
{
    let tlen = translation.chars().count();
    HAN_RE.is_match(text) && tlen > 0 && tlen <= 60 && !translation.contains('\n') && is_headword(text)
}

struct DiskState {
    map: IndexMap<String, String>,
    dirty: bool,
}

pub struct Cache {
    mem: IndexMap<String, String>,
    disk: Mutex<DiskState>,
    path: Option<PathBuf>,
}

impl Cache {
    pub fn new() -> Self {
        Cache {
            mem: IndexMap::new(),
            disk: Mutex::new(DiskState {
                map: IndexMap::new(),
                dirty: false,
            }),
            path: None,
        }
    }

    fn key(target: &str, text: &str) -> String {
        let mut s = String::with_capacity(target.len() + 1 + text.len());
        s.push_str(target);
        s.push('\x1f');
        s.push_str(text);
        s
    }

    fn move_to_back(map: &mut IndexMap<String, String>, key: &str) -> Option<String> {
        let idx = map.get_index_of(key)?;
        let last = map.len() - 1;
        if idx != last {
            map.move_index(idx, last);
        }
        map.get_index(last).map(|(_, v)| v.clone())
    }

    pub fn get(&self, target: &str, text: &str) -> Option<String> {
        let k = Self::key(target, text);
        // Check mem first (non-mut get needs &mut for LRU; use get_mut wrapper below if needed)
        if let Some(v) = self.mem.get(&k) {
            return Some(v.clone());
        }
        self.disk.lock().map.get(&k).cloned()
    }

    pub fn get_lru(&mut self, target: &str, text: &str) -> Option<String> {
        let k = Self::key(target, text);
        if let Some(v) = Self::move_to_back(&mut self.mem, &k) {
            return Some(v);
        }
        let mut d = self.disk.lock();
        Self::move_to_back(&mut d.map, &k)
    }

    pub fn put<F>(&mut self, target: &str, text: &str, translation: &str, is_headword: F)
    where
        F: FnOnce(&str) -> bool,
    {
        let k = Self::key(target, text);
        if let Some(idx) = self.mem.get_index_of(&k) {
            self.mem[idx] = translation.to_string();
            let last = self.mem.len() - 1;
            if idx != last {
                self.mem.move_index(idx, last);
            }
        } else {
            self.mem.insert(k.clone(), translation.to_string());
        }
        while self.mem.len() > MEMORY_MAX {
            self.mem.shift_remove_index(0);
        }
        if self.path.is_some() && persistable(text, translation, is_headword) {
            let mut d = self.disk.lock();
            if let Some(idx) = d.map.get_index_of(&k) {
                d.map[idx] = translation.to_string();
                let last = d.map.len() - 1;
                if idx != last {
                    d.map.move_index(idx, last);
                }
            } else {
                d.map.insert(k, translation.to_string());
            }
            while d.map.len() > DISK_MAX {
                d.map.shift_remove_index(0);
            }
            d.dirty = true;
        }
    }

    pub fn open(&mut self, directory: &str) {
        let path = PathBuf::from(directory).join("cache").join("translations.bin");
        if self.path.as_ref() == Some(&path) {
            return;
        }
        self.path = Some(path.clone());
        let Ok(raw) = fs::read(&path) else {
            return;
        };
        let Ok(plain) = unprotect(&raw) else {
            self.disk.lock().map.clear();
            return;
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&plain) else {
            self.disk.lock().map.clear();
            return;
        };
        let Some(obj) = val.as_object() else {
            self.disk.lock().map.clear();
            return;
        };
        let mut d = self.disk.lock();
        d.map.clear();
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                d.map.insert(k.clone(), s.to_string());
            }
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = self.path.as_ref() else {
            return Ok(());
        };
        let payload = {
            let mut d = self.disk.lock();
            if !d.dirty {
                return Ok(());
            }
            d.dirty = false;
            serde_json::to_vec(&d.map).map_err(|_| "serialize".to_string())?
        };
        let encrypted = protect(&payload).map_err(|_| "dpapi".to_string())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| "mkdir".to_string())?;
        }
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, encrypted).map_err(|_| "write".to_string())?;
        fs::rename(&tmp, path).map_err(|_| "rename".to_string())?;
        Ok(())
    }

    pub fn dirty(&self) -> bool {
        self.disk.lock().dirty
    }

    pub fn stats(&self) -> (usize, u64, usize) {
        let bytes = self
            .path
            .as_ref()
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        let count = self.disk.lock().map.len();
        (count, bytes, self.mem.len())
    }

    pub fn clear(&mut self) {
        self.mem.clear();
        {
            let mut d = self.disk.lock();
            d.map.clear();
            d.dirty = false;
        }
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}
