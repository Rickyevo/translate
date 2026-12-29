//! Minimal keep-alive HTTPS client powered by Windows WinHTTP.
//! Honors system/user proxy settings (including PAC/WPAD/CONNECT tunnels) and the Windows
//! certificate store with zero third-party TLS/crypto dependencies.

use super::errors::HttpError;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;
use url::Url;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_REFRESH, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_RETRY_AFTER, WINHTTP_QUERY_STATUS_CODE,
};

const ERROR_WINHTTP_TIMEOUT: u32 = 12002;

struct HInternet(*mut c_void);
unsafe impl Send for HInternet {}
unsafe impl Sync for HInternet {}
impl Drop for HInternet {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

static SHARED_SESSION: Lazy<Mutex<Option<Arc<HInternet>>>> = Lazy::new(|| Mutex::new(None));

fn open_session() -> Result<Arc<HInternet>, HttpError> {
    let ua = HSTRING::from("Translate/0.5");
    let h = unsafe {
        WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if h.is_null() {
        return Err(HttpError::new("network"));
    }
    Ok(Arc::new(HInternet(h)))
}

fn shared_session() -> Result<Arc<HInternet>, HttpError> {
    let mut g = SHARED_SESSION.lock();
    if let Some(s) = g.as_ref() {
        return Ok(s.clone());
    }
    let s = open_session()?;
    *g = Some(s.clone());
    Ok(s)
}

pub fn warm(url_str: &str) -> bool {
    let Ok(u) = Url::parse(url_str) else {
        return false;
    };
    if u.scheme() != "http" && u.scheme() != "https" {
        return false;
    }
    if u.host_str().is_none() {
        return false;
    }
    // Pre-initialize shared WinHTTP session so the first request skips session setup.
    // A full HEAD/CONNECT is intentionally avoided to stay non-invasive on provider APIs.
    shared_session().is_ok()
}

pub fn request(
    method: &str,
    url_str: &str,
    headers: &HashMap<String, String>,
    body: Option<&Value>,
    timeout_s: f64,
    fresh: bool,
) -> Result<Value, HttpError> {
    let u = Url::parse(url_str).map_err(|_| HttpError::new("badUrl"))?;
    let is_https = match u.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(HttpError::new("badUrl")),
    };
    let host = u.host_str().ok_or_else(|| HttpError::new("badUrl"))?;
    let port = u.port_or_known_default().unwrap_or(if is_https { 443 } else { 80 });
    let mut path = u.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(q) = u.query() {
        path.push('?');
        path.push_str(q);
    }

    let payload = body
        .map(|b| serde_json::to_vec(b).unwrap_or_default())
        .unwrap_or_default();
    let timeout_ms = (timeout_s.max(0.5) * 1000.0) as i32;

    let session = if fresh {
        open_session()?
    } else {
        shared_session()?
    };
    let conn_label = if fresh { "new" } else { "pooled" };

    let host_w = HSTRING::from(host);
    let hconn_raw = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0) };
    if hconn_raw.is_null() {
        return Err(HttpError::new("network").with_conn(conn_label));
    }
    let hconn = HInternet(hconn_raw);

    let verb_w = HSTRING::from(method);
    let path_w = HSTRING::from(path);
    let mut flags = WINHTTP_FLAG_REFRESH;
    if is_https {
        flags |= WINHTTP_FLAG_SECURE;
    }
    let hreq_raw = unsafe {
        WinHttpOpenRequest(
            hconn.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if hreq_raw.is_null() {
        return Err(HttpError::new("network").with_conn(conn_label));
    }
    let hreq = HInternet(hreq_raw);

    unsafe {
        let _ = WinHttpSetTimeouts(hreq.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    let mut hdr_block = String::from("Accept: application/json\r\n");
    if body.is_some() {
        hdr_block.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("accept") || k.eq_ignore_ascii_case("content-type") {
            continue;
        }
        hdr_block.push_str(k);
        hdr_block.push_str(": ");
        hdr_block.push_str(v);
        hdr_block.push_str("\r\n");
    }
    let hdr_w: Vec<u16> = hdr_block.encode_utf16().collect();

    let send_ptr = if payload.is_empty() {
        None
    } else {
        Some(payload.as_ptr() as *const c_void)
    };
    let send_ok = unsafe {
        WinHttpSendRequest(
            hreq.0,
            Some(&hdr_w),
            send_ptr,
            payload.len() as u32,
            payload.len() as u32,
            0,
        )
    };
    if send_ok.is_err() {
        let code = unsafe { GetLastError().0 };
        let kind = if code == ERROR_WINHTTP_TIMEOUT {
            "timeout"
        } else {
            "network"
        };
        return Err(HttpError::new(kind).with_conn(conn_label));
    }

    let recv_ok = unsafe { WinHttpReceiveResponse(hreq.0, std::ptr::null_mut()) };
    if recv_ok.is_err() {
        let code = unsafe { GetLastError().0 };
        let kind = if code == ERROR_WINHTTP_TIMEOUT {
            "timeout"
        } else {
            "network"
        };
        return Err(HttpError::new(kind).with_conn(conn_label));
    }

    // Status code
    let mut status_buf = [0u16; 16];
    let mut status_len = (status_buf.len() * 2) as u32;
    let status_code = if unsafe {
        WinHttpQueryHeaders(
            hreq.0,
            WINHTTP_QUERY_STATUS_CODE,
            PCWSTR::null(),
            Some(status_buf.as_mut_ptr() as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
    }
    .is_ok()
    {
        let chars = (status_len as usize) / 2;
        String::from_utf16_lossy(&status_buf[..chars])
            .trim_matches('\0')
            .trim()
            .parse::<u16>()
            .unwrap_or(0)
    } else {
        0
    };

    // Retry-After (for 429)
    let retry_after = if status_code == 429 {
        let mut ra_buf = [0u16; 64];
        let mut ra_len = (ra_buf.len() * 2) as u32;
        if unsafe {
            WinHttpQueryHeaders(
                hreq.0,
                WINHTTP_QUERY_RETRY_AFTER,
                PCWSTR::null(),
                Some(ra_buf.as_mut_ptr() as *mut c_void),
                &mut ra_len,
                std::ptr::null_mut(),
            )
        }
        .is_ok()
        {
            let chars = (ra_len as usize) / 2;
            String::from_utf16_lossy(&ra_buf[..chars])
                .trim_matches('\0')
                .trim()
                .parse::<f64>()
                .unwrap_or(0.0)
        } else {
            0.0
        }
    } else {
        0.0
    };

    // Read body (bounded to 8 MiB)
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut read_bytes = 0u32;
        let ok = unsafe {
            WinHttpReadData(
                hreq.0,
                chunk.as_mut_ptr() as *mut c_void,
                chunk.len() as u32,
                &mut read_bytes,
            )
        };
        if ok.is_err() {
            let code = unsafe { GetLastError().0 };
            let kind = if code == ERROR_WINHTTP_TIMEOUT {
                "timeout"
            } else {
                "network"
            };
            return Err(HttpError::new(kind).with_conn(conn_label));
        }
        if read_bytes == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read_bytes as usize]);
        if raw.len() > (8 << 20) {
            return Err(HttpError::with_status("parse", status_code, String::new()));
        }
    }

    let detail = if status_code >= 400 {
        extract_detail(&raw)
    } else {
        String::new()
    };
    if status_code == 401 || status_code == 403 {
        return Err(HttpError::with_status("auth", status_code, detail));
    }
    if status_code == 404 {
        return Err(HttpError::with_status("notFound", status_code, detail));
    }
    if status_code == 429 {
        return Err(HttpError::with_status("rate", status_code, detail).with_retry_after(retry_after));
    }
    if status_code >= 400 {
        return Err(HttpError::with_status("http", status_code, detail));
    }

    serde_json::from_slice::<Value>(&raw)
        .map_err(|_| HttpError::with_status("parse", status_code, String::new()))
}

/// Send an HTTP request with arbitrary raw bytes body and return `(status_code, raw_bytes)`.
/// Uses the same WinHTTP session honoring system/PAC proxy settings.
pub fn request_raw(
    method: &str,
    url_str: &str,
    headers: &HashMap<String, String>,
    body: Option<&[u8]>,
    content_type: Option<&str>,
    timeout_s: f64,
    user_agent: Option<&str>,
) -> Result<(u16, Vec<u8>), HttpError> {
    let u = Url::parse(url_str).map_err(|_| HttpError::new("badUrl"))?;
    let is_https = match u.scheme() {
        "https" => true,
        "http" => false,
        _ => return Err(HttpError::new("badUrl")),
    };
    let host = u.host_str().ok_or_else(|| HttpError::new("badUrl"))?;
    let port = u.port_or_known_default().unwrap_or(if is_https { 443 } else { 80 });
    let mut path = u.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(q) = u.query() {
        path.push('?');
        path.push_str(q);
    }

    let session = if let Some(ua) = user_agent {
        let ua_w = HSTRING::from(ua);
        let h = unsafe {
            WinHttpOpen(
                PCWSTR(ua_w.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if h.is_null() {
            return Err(HttpError::new("network"));
        }
        Arc::new(HInternet(h))
    } else {
        shared_session()?
    };

    let host_w = HSTRING::from(host);
    let hconn_raw = unsafe { WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0) };
    if hconn_raw.is_null() {
        return Err(HttpError::new("network"));
    }
    let hconn = HInternet(hconn_raw);

    let verb_w = HSTRING::from(method);
    let path_w = HSTRING::from(path);
    let mut flags = WINHTTP_FLAG_REFRESH;
    if is_https {
        flags |= WINHTTP_FLAG_SECURE;
    }
    let hreq_raw = unsafe {
        WinHttpOpenRequest(
            hconn.0,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if hreq_raw.is_null() {
        return Err(HttpError::new("network"));
    }
    let hreq = HInternet(hreq_raw);

    let timeout_ms = (timeout_s.max(0.5) * 1000.0) as i32;
    unsafe {
        let _ = WinHttpSetTimeouts(hreq.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    let mut hdr_block = String::new();
    if let Some(ct) = content_type {
        hdr_block.push_str("Content-Type: ");
        hdr_block.push_str(ct);
        hdr_block.push_str("\r\n");
    }
    for (k, v) in headers {
        if content_type.is_some() && k.eq_ignore_ascii_case("content-type") {
            continue;
        }
        hdr_block.push_str(k);
        hdr_block.push_str(": ");
        hdr_block.push_str(v);
        hdr_block.push_str("\r\n");
    }
    let hdr_w: Vec<u16> = hdr_block.encode_utf16().collect();
    let payload = body.unwrap_or(&[]);
    let send_ptr = if payload.is_empty() {
        None
    } else {
        Some(payload.as_ptr() as *const c_void)
    };
    let send_ok = unsafe {
        WinHttpSendRequest(
            hreq.0,
            if hdr_w.is_empty() { None } else { Some(&hdr_w) },
            send_ptr,
            payload.len() as u32,
            payload.len() as u32,
            0,
        )
    };
    if send_ok.is_err() {
        let code = unsafe { GetLastError().0 };
        let kind = if code == ERROR_WINHTTP_TIMEOUT { "timeout" } else { "network" };
        return Err(HttpError::new(kind));
    }
    let recv_ok = unsafe { WinHttpReceiveResponse(hreq.0, std::ptr::null_mut()) };
    if recv_ok.is_err() {
        let code = unsafe { GetLastError().0 };
        let kind = if code == ERROR_WINHTTP_TIMEOUT { "timeout" } else { "network" };
        return Err(HttpError::new(kind));
    }

    let mut status_buf = [0u16; 16];
    let mut status_len = (status_buf.len() * 2) as u32;
    let status_code = if unsafe {
        WinHttpQueryHeaders(
            hreq.0,
            WINHTTP_QUERY_STATUS_CODE,
            PCWSTR::null(),
            Some(status_buf.as_mut_ptr() as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
    }
    .is_ok()
    {
        let chars = (status_len as usize) / 2;
        String::from_utf16_lossy(&status_buf[..chars])
            .trim_matches('\0')
            .trim()
            .parse::<u16>()
            .unwrap_or(0)
    } else {
        0
    };

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut read_bytes = 0u32;
        let ok = unsafe {
            WinHttpReadData(
                hreq.0,
                chunk.as_mut_ptr() as *mut c_void,
                chunk.len() as u32,
                &mut read_bytes,
            )
        };
        if ok.is_err() {
            let code = unsafe { GetLastError().0 };
            let kind = if code == ERROR_WINHTTP_TIMEOUT { "timeout" } else { "network" };
            return Err(HttpError::new(kind));
        }
        if read_bytes == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..read_bytes as usize]);
        if raw.len() > (4 << 20) {
            return Err(HttpError::with_status("parse", status_code, String::new()));
        }
    }
    Ok((status_code, raw))
}

/// Extract `<type>: <message>` from JSON error bodies (OpenAI/Claude/Gemini/OpenCode shapes), <= 200 chars.
pub fn extract_detail(raw: &[u8]) -> String {
    let Ok(obj) = serde_json::from_slice::<Value>(raw) else {
        return String::new();
    };
    let err = match obj.get("error") {
        Some(v) => v,
        None => &obj,
    };
    if let Some(s) = err.as_str() {
        return s.chars().take(200).collect();
    }
    let Some(map) = err.as_object() else {
        return String::new();
    };
    let kind = map
        .get("type")
        .or_else(|| map.get("code"))
        .or_else(|| map.get("status"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .unwrap_or_default();
    let msg = map
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let combined = if !kind.is_empty() && !msg.is_empty() {
        format!("{kind}: {msg}")
    } else if !kind.is_empty() {
        kind
    } else {
        msg
    };
    combined.chars().take(200).collect()
}
