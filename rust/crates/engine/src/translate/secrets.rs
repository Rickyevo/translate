//! API keys and tokens in Windows Credential Manager (`Translate:service:<provider>`).
//! `TRANSLATE_SECRETS=memory` keeps keys in process memory for tests.

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashMap;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
    CRED_TYPE_GENERIC,
};

const PREFIX: &str = "Translate:service:";

static MEMORY: Lazy<Option<Mutex<HashMap<String, String>>>> = Lazy::new(|| {
    if std::env::var("TRANSLATE_SECRETS")
        .map(|v| v == "memory")
        .unwrap_or(false)
    {
        Some(Mutex::new(HashMap::new()))
    } else {
        None
    }
});

fn target_wide(provider: &str) -> Vec<u16> {
    format!("{PREFIX}{provider}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

pub fn set_key(provider: &str, key: &str) -> bool {
    let key = key.trim();
    if let Some(mem) = MEMORY.as_ref() {
        let mut g = mem.lock();
        if key.is_empty() {
            g.remove(provider);
        } else {
            g.insert(provider.to_string(), key.to_string());
        }
        return true;
    }
    let target = target_wide(provider);
    if key.is_empty() {
        let ok = unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) };
        return ok.is_ok()
            || ok.err().map(|e| e.code() == ERROR_NOT_FOUND.to_hresult()).unwrap_or(false);
    }
    let mut blob: Vec<u8> = key
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let mut user: Vec<u16> = "Translate".encode_utf16().chain(std::iter::once(0)).collect();
    let mut target_mut = target;
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target_mut.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    unsafe { CredWriteW(&cred, 0).is_ok() }
}

pub fn get_key(provider: &str) -> String {
    if let Some(mem) = MEMORY.as_ref() {
        return mem.lock().get(provider).cloned().unwrap_or_default();
    }
    let target = target_wide(provider);
    let mut pcred: *mut CREDENTIALW = std::ptr::null_mut();
    let ok = unsafe { CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut pcred) };
    if ok.is_err() || pcred.is_null() {
        return String::new();
    }
    let result = unsafe {
        let c = &*pcred;
        if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
            String::new()
        } else {
            let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
    };
    unsafe { CredFree(pcred as _) };
    result
}

pub fn has_key(provider: &str) -> bool {
    !get_key(provider).is_empty()
}
