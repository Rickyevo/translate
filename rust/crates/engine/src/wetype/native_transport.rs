//! Bounded native IPC for WeType, x64 Windows only.
//! Uses the existing C observer DLL (`TranslateObserver.dll`) and injector (`TranslateInject.exe`)
//! from `backend/native` with the exact same TrRing ABI (`TR_MAGIC = 0x54524e32`).

use crate::model::{AppEvent, SourceEvent};
use parking_lot::Mutex;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, FILETIME, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
};

const MAGIC: u32 = 0x5452_4E32;
const VERSION: u32 = 1;
const SLOTS: usize = 64;
const CHUNK: usize = 32768;
const RUNNING: i32 = 1;
const STOPPING: i32 = 2;
const HEADER_SIZE: usize = 64;
const SLOT_HEADER_SIZE: usize = 40;
const STRIDE: usize = SLOT_HEADER_SIZE + CHUNK;
const RING_SIZE: usize = HEADER_SIZE + SLOTS * STRIDE;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn find_native_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TRANSLATE_NATIVE_DIR") {
        let pb = PathBuf::from(p);
        if pb.is_dir() {
            return Some(pb);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent();
    for _ in 0..8 {
        let Some(d) = dir else { break };
        for rel in [
            "native",
            "resources/backend/translate_backend/wetype/native",
            "backend/translate_backend/wetype/native",
        ] {
            let cand = d.join(rel);
            if cand.is_dir() {
                return Some(cand);
            }
        }
        dir = d.parent();
    }
    None
}

fn binaries() -> Result<(PathBuf, PathBuf), &'static str> {
    let dir = find_native_dir().ok_or("native_missing")?;
    let manifest = dir.join("manifest.json");
    let observer_name = if manifest.is_file() {
        let raw = fs::read_to_string(&manifest).map_err(|_| "native_manifest")?;
        let trimmed = raw.trim_start_matches('\u{FEFF}');
        let val: serde_json::Value = serde_json::from_str(trimmed).map_err(|_| "native_manifest")?;
        let name = val
            .get("observer")
            .and_then(serde_json::Value::as_str)
            .ok_or("native_manifest")?;
        if Path::new(name).file_name().and_then(|s| s.to_str()) != Some(name)
            || !name.starts_with("TranslateObserver")
            || !name.ends_with(".dll")
        {
            return Err("native_manifest");
        }
        name.to_string()
    } else {
        "TranslateObserver.dll".to_string()
    };
    let dll = dir.join(observer_name);
    let injector = dir.join("TranslateInject.exe");
    if !dll.is_file() || !injector.is_file() {
        return Err("native_missing");
    }
    Ok((dll, injector))
}

fn fnv_short_digest(data: &[u8]) -> String {
    // Simple deterministic hex digest for cache filename isolation.
    // Note: Windows DLL load only needs a unique content-keyed filename per version.
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for &b in data {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.rotate_left(7) ^ (b as u64);
        h2 = h2.wrapping_mul(0x9e3779b97f4a7c15);
    }
    format!("{:08x}{:08x}", (h1 ^ (h1 >> 32)) as u32, (h2 ^ (h2 >> 32)) as u32)
}

fn runtime_dll(dll: &Path) -> Result<PathBuf, &'static str> {
    let data = fs::read(dll).map_err(|_| "native_missing")?;
    let digest = fnv_short_digest(&data);
    let root = if let Ok(p) = std::env::var("TRANSLATE_NATIVE_CACHE") {
        PathBuf::from(p)
    } else {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
        PathBuf::from(base).join("Translate").join("native")
    };
    fs::create_dir_all(&root).map_err(|_| "native_cache_integrity")?;
    // Reuse the manifest's content-versioned filename so Python and Rust never double-inject
    // two copies of the same observer DLL into wetype_server.exe.
    let target_name = dll
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| s.starts_with("TranslateObserver") && s.ends_with(".dll"))
        .map(str::to_string)
        .unwrap_or_else(|| format!("TranslateObserver-{digest}.dll"));
    let target = root.join(target_name);
    if !target.is_file() {
        let tmp = root.join(format!("{}.tmp", Uuid::new_v4().simple()));
        if fs::write(&tmp, &data).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err("native_cache_integrity");
        }
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(&tmp);
            if !target.is_file() {
                return Err("native_cache_integrity");
            }
        }
    }
    let check = fs::read(&target).map_err(|_| "native_cache_integrity")?;
    if check.len() != data.len() || fnv_short_digest(&check) != digest {
        return Err("native_cache_integrity");
    }
    Ok(target)
}

pub fn find_pid() -> Option<u32> {
    let mut own_session = 0u32;
    unsafe {
        if ProcessIdToSessionId(std::process::id(), &mut own_session).is_err() {
            return None;
        }
    }
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    unsafe {
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case("wetype_server.exe") {
                    let mut sess = 0u32;
                    if ProcessIdToSessionId(entry.th32ProcessID, &mut sess).is_ok() && sess == own_session {
                        found = Some(entry.th32ProcessID);
                        break;
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    found
}

struct SecurityDesc(PSECURITY_DESCRIPTOR);
impl Drop for SecurityDesc {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0 .0)));
            }
        }
    }
}

fn build_security_descriptor() -> Result<SecurityDesc, &'static str> {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() } {
        return Err("native_token");
    }
    let mut needed = 0u32;
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
    }
    let mut buf = vec![0u8; needed.max(1) as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
    };
    unsafe {
        let _ = CloseHandle(token);
    }
    if ok.is_err() {
        return Err("native_token_info");
    }
    let tu = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut sid_str = PWSTR::null();
    if unsafe { ConvertSidToStringSidW(tu.User.Sid, &mut sid_str).is_err() } || sid_str.0.is_null() {
        return Err("native_sid");
    }
    let sid = unsafe { sid_str.to_string().unwrap_or_default() };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sid_str.0 as _)));
    }
    let sddl = format!("D:(A;;GA;;;{sid})(A;;GA;;;SY)S:(ML;;NW;;;LW)");
    let sddl_w = wide_z(&sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let ok_sd = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_w.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    };
    if ok_sd.is_err() {
        return Err("native_security");
    }
    Ok(SecurityDesc(sd))
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}
impl SendHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
}

struct RingView(*mut u8);
unsafe impl Send for RingView {}
unsafe impl Sync for RingView {}

struct ConnInner {
    closed: bool,
    view: Option<RingView>,
    mapping: Option<SendHandle>,
    data_event: Option<SendHandle>,
    control_event: Option<SendHandle>,
    process: Option<SendHandle>,
    acknowledged: u64,
    gap_pending: bool,
    inflight: usize,
}

#[derive(Clone)]
pub struct Connection {
    inner: Arc<Mutex<ConnInner>>,
}

impl Connection {
    fn load_i64(ptr: *mut u8, offset: usize) -> i64 {
        let a = unsafe { &*(ptr.add(offset) as *const AtomicI64) };
        a.load(Ordering::Acquire)
    }

    fn store_i64(ptr: *mut u8, offset: usize, val: i64) {
        let a = unsafe { &*(ptr.add(offset) as *const AtomicI64) };
        a.store(val, Ordering::Release);
    }

    fn load_state(ptr: *mut u8) -> i32 {
        let a = unsafe { &*(ptr.add(48) as *const AtomicI32) };
        a.load(Ordering::Acquire)
    }

    fn store_stop(ptr: *mut u8, val: i32) {
        let a = unsafe { &*(ptr.add(52) as *const AtomicI32) };
        a.store(val, Ordering::Release);
    }

    pub fn open(pid: u32, stop: &Arc<AtomicBool>) -> Result<Self, String> {
        let (dll, injector) = binaries().map_err(str::to_string)?;
        let cached_dll = runtime_dll(&dll).map_err(str::to_string)?;
        let proc_h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }
            .map_err(|_| "native_open".to_string())?;

        let conn = Connection {
            inner: Arc::new(Mutex::new(ConnInner {
                closed: false,
                view: None,
                mapping: None,
                data_event: None,
                control_event: None,
                process: Some(SendHandle(proc_h)),
                acknowledged: 0,
                gap_pending: false,
                inflight: 0,
            })),
        };

        let result: Result<(), String> = (|| {
            let mut t_create = FILETIME::default();
            let mut t_exit = FILETIME::default();
            let mut t_kern = FILETIME::default();
            let mut t_user = FILETIME::default();
            if unsafe {
                GetProcessTimes(proc_h, &mut t_create, &mut t_exit, &mut t_kern, &mut t_user).is_err()
            } {
                return Err("native_identity".into());
            }
            let birth: u64 = ((t_create.dwHighDateTime as u64) << 32) | (t_create.dwLowDateTime as u64);
            let sd = build_security_descriptor().map_err(str::to_string)?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0 .0,
                bInheritHandle: false.into(),
            };
            let prefix = format!("Local\\TranslateNative-{}", Uuid::new_v4().simple());
            let map_name = format!("{prefix}-map");
            let data_name = format!("{prefix}-data");
            let ctrl_name = format!("{prefix}-control");

            let map_w = wide_z(&map_name);
            let mapping = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    Some(&sa),
                    PAGE_READWRITE,
                    0,
                    RING_SIZE as u32,
                    PCWSTR(map_w.as_ptr()),
                )
            }
            .map_err(|_| "native_mapping".to_string())?;
            conn.inner.lock().mapping = Some(SendHandle(mapping));

            let mapped = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, RING_SIZE) };
            if mapped.Value.is_null() {
                return Err("native_mapping".into());
            }
            let ptr = mapped.Value as *mut u8;
            unsafe {
                std::ptr::write_bytes(ptr, 0, HEADER_SIZE);
                *(ptr.add(0) as *mut u32) = MAGIC;
                *(ptr.add(4) as *mut u32) = VERSION;
                *(ptr.add(8) as *mut u32) = SLOTS as u32;
                *(ptr.add(12) as *mut u32) = CHUNK as u32;
                Self::store_i64(ptr, 40, GetTickCount64() as i64);
                *(ptr.add(56) as *mut u32) = std::process::id();
                *(ptr.add(60) as *mut u32) = 0;
            }
            conn.inner.lock().view = Some(RingView(ptr));

            let data_w = wide_z(&data_name);
            let data_ev = unsafe { CreateEventW(Some(&sa), false, false, PCWSTR(data_w.as_ptr())) }
                .map_err(|_| "native_event".to_string())?;
            conn.inner.lock().data_event = Some(SendHandle(data_ev));

            let ctrl_w = wide_z(&ctrl_name);
            let ctrl_ev = unsafe { CreateEventW(Some(&sa), false, false, PCWSTR(ctrl_w.as_ptr())) }
                .map_err(|_| "native_event".to_string())?;
            conn.inner.lock().control_event = Some(SendHandle(ctrl_ev));
            drop(sd);

            let mut loader = Command::new(&injector)
                .args([
                    pid.to_string(),
                    cached_dll.to_string_lossy().to_string(),
                    std::process::id().to_string(),
                    map_name,
                    data_name,
                    ctrl_name,
                    birth.to_string(),
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|_| "native_attach_spawn".to_string())?;

            let deadline = Instant::now() + Duration::from_secs(22);
            loop {
                if stop.load(Ordering::Relaxed) {
                    let _ = loader.kill();
                    let _ = loader.wait();
                    return Err("native_attach_cancelled".into());
                }
                if Instant::now() >= deadline {
                    let _ = loader.kill();
                    let _ = loader.wait();
                    return Err("native_attach_timeout".into());
                }
                match loader.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => thread::sleep(Duration::from_millis(50)),
                    Err(_) => break,
                }
            }
            let out = loader.wait_with_output().map_err(|_| "native_attach_999".to_string())?;
            let text = String::from_utf8_lossy(&out.stdout);
            let code = serde_json::from_str::<serde_json::Value>(text.trim())
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_i64()))
                .unwrap_or(999);
            if !out.status.success() || code != 0 {
                return Err(format!("native_attach_{code}"));
            }
            if Self::load_state(ptr) != RUNNING {
                return Err("native_start".into());
            }
            Ok(())
        })();

        if let Err(e) = result {
            conn.close();
            return Err(e);
        }
        Ok(conn)
    }

    pub fn healthy(&self) -> bool {
        let g = self.inner.lock();
        if g.closed {
            return false;
        }
        let (Some(view), Some(proc_h)) = (&g.view, &g.process) else {
            return false;
        };
        let ptr = view.0;
        if Self::load_state(ptr) != RUNNING {
            return false;
        }
        let loss = Self::load_i64(ptr, 32) as u64;
        if loss != g.acknowledged {
            return false;
        }
        if unsafe { WaitForSingleObject(proc_h.raw(), 0) } != WAIT_TIMEOUT {
            return false;
        }
        let hb = Self::load_i64(ptr, 40) as u64;
        let now = unsafe { GetTickCount64() };
        now.saturating_sub(hb) < 5000
    }

    fn make_ack(&self, generation: Option<u64>) -> Arc<dyn Fn() + Send + Sync> {
        let inner = self.inner.clone();
        let done = Arc::new(AtomicBool::new(false));
        Arc::new(move || {
            if done.swap(true, Ordering::AcqRel) {
                return;
            }
            let g_ev = {
                let mut g = inner.lock();
                if let Some(gen) = generation {
                    g.acknowledged = gen;
                    g.gap_pending = false;
                }
                g.inflight = g.inflight.saturating_sub(1);
                if !g.closed {
                    g.data_event.as_ref().map(|h| h.raw())
                } else {
                    None
                }
            };
            if let Some(h) = g_ev {
                unsafe {
                    let _ = SetEvent(h);
                }
            }
        })
    }

    pub fn poll(
        &self,
        post: &Arc<dyn Fn(AppEvent) + Send + Sync>,
        epoch: u64,
    ) -> Result<bool, &'static str> {
        let mut to_send = Vec::new();
        let mut progressed = false;
        {
            let mut g = self.inner.lock();
            if g.closed {
                return Err("native_disconnected");
            }
            let (Some(view), Some(proc_h)) = (&g.view, &g.process) else {
                return Err("native_disconnected");
            };
            let ptr = view.0;
            if Self::load_state(ptr) != RUNNING
                || unsafe { WaitForSingleObject(proc_h.raw(), 0) } != WAIT_TIMEOUT
            {
                return Err("native_disconnected");
            }
            let now = unsafe { GetTickCount64() } as i64;
            Self::store_i64(ptr, 40, now);
            let generation = Self::load_i64(ptr, 32) as u64;
            if generation != g.acknowledged && !g.gap_pending && g.inflight < 8 {
                g.gap_pending = true;
                g.inflight += 1;
                let ack = self.make_ack(Some(generation));
                to_send.push(SourceEvent::Gap {
                    ime: "wetype".into(),
                    epoch,
                    ack: Some(ack),
                });
            }
            for _ in 0..SLOTS {
                let read = Self::load_i64(ptr, 24) as u64;
                let offset = HEADER_SIZE + ((read as usize) % SLOTS) * STRIDE;
                let ready = Self::load_i64(ptr, offset) as u64;
                if ready != read + 1 {
                    break;
                }
                let (gen, handle, length) = unsafe {
                    let gen = *(ptr.add(offset + 8) as *const u64);
                    let handle = *(ptr.add(offset + 16) as *const u64);
                    let length = *(ptr.add(offset + 32) as *const u32) as usize;
                    (gen, handle, length)
                };
                if length > CHUNK {
                    return Err("native_packet");
                }
                if gen != generation || length == 0 {
                    Self::store_i64(ptr, 24, (read + 1) as i64);
                    progressed = true;
                    continue;
                }
                if generation != g.acknowledged || g.gap_pending || g.inflight >= 8 {
                    break;
                }
                let data = unsafe {
                    std::slice::from_raw_parts(ptr.add(offset + SLOT_HEADER_SIZE), length).to_vec()
                };
                Self::store_i64(ptr, 24, (read + 1) as i64);
                progressed = true;
                if (Self::load_i64(ptr, 32) as u64) != generation {
                    continue;
                }
                g.inflight += 1;
                let ack = self.make_ack(None);
                to_send.push(SourceEvent::Bytes {
                    ime: "wetype".into(),
                    epoch,
                    handle: format!("0x{handle:x}"),
                    data,
                    ack: Some(ack),
                });
            }
        }
        for ev in to_send {
            post(AppEvent::Source(ev));
        }
        Ok(progressed)
    }

    pub fn wait(&self, ms: u32) {
        let handles = {
            let g = self.inner.lock();
            if g.closed {
                return;
            }
            match (&g.data_event, &g.process) {
                (Some(d), Some(p)) => Some([d.raw(), p.raw()]),
                _ => None,
            }
        };
        if let Some(hs) = handles {
            unsafe {
                let _ = WaitForMultipleObjects(&hs, false, ms);
            }
        }
    }

    pub fn close(&self) {
        let (view, mapping, data_ev, ctrl_ev, proc_h) = {
            let mut g = self.inner.lock();
            if g.closed {
                return;
            }
            g.closed = true;
            (
                g.view.take(),
                g.mapping.take(),
                g.data_event.take(),
                g.control_event.take(),
                g.process.take(),
            )
        };
        if let (Some(v), Some(d), Some(c)) = (&view, &data_ev, &ctrl_ev) {
            Self::store_stop(v.0, 1);
            unsafe {
                let _ = SetEvent(c.raw());
            }
            let until = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < until {
                let st = Self::load_state(v.0);
                if st != RUNNING && st != STOPPING {
                    break;
                }
                if let Some(p) = &proc_h {
                    if unsafe { WaitForSingleObject(p.raw(), 0) } == WAIT_OBJECT_0 {
                        break;
                    }
                }
                unsafe {
                    let _ = WaitForSingleObject(d.raw(), 25);
                }
            }
        }
        if let Some(v) = view {
            unsafe {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: v.0 as _ });
            }
        }
        for h in [ctrl_ev, data_ev, mapping, proc_h].into_iter().flatten() {
            unsafe {
                let _ = CloseHandle(h.raw());
            }
        }
    }
}

pub fn run(
    post: Arc<dyn Fn(AppEvent) + Send + Sync>,
    stop: Arc<AtomicBool>,
    active_conn: Arc<Mutex<Option<Connection>>>,
) {
    let mut epoch = 0u64;
    let mut delay = Duration::from_millis(250);
    while !stop.load(Ordering::Relaxed) {
        epoch += 1;
        let mut conn_opt: Option<Connection> = None;
        let outcome: Result<(), String> = (|| {
            let Some(pid) = find_pid() else {
                post(AppEvent::Source(SourceEvent::Connection {
                    ime: "wetype".into(),
                    state: "waiting".into(),
                    epoch,
                    code: Some("not_running".into()),
                }));
                return Ok(());
            };
            let conn = Connection::open(pid, &stop)?;
            if stop.load(Ordering::Relaxed) {
                conn.close();
                return Ok(());
            }
            crate::log::info(format!("wetype native attached pid={pid} epoch={epoch}"));
            *active_conn.lock() = Some(conn.clone());
            conn_opt = Some(conn.clone());
            post(AppEvent::Source(SourceEvent::Connection {
                ime: "wetype".into(),
                state: "connected".into(),
                epoch,
                code: None,
            }));
            delay = Duration::from_millis(250);
            while !stop.load(Ordering::Relaxed) {
                if !conn.poll(&post, epoch).map_err(str::to_string)? {
                    conn.wait(250);
                }
            }
            Ok(())
        })();

        if let Err(code) = outcome {
            crate::log::info(format!("wetype native wait epoch={epoch} code={code}"));
            post(AppEvent::Source(SourceEvent::Connection {
                ime: "wetype".into(),
                state: "waiting".into(),
                epoch,
                code: Some(code),
            }));
        }
        if let Some(c) = conn_opt.take() {
            *active_conn.lock() = None;
            c.close();
        }
        if !stop.load(Ordering::Relaxed) {
            post(AppEvent::Source(SourceEvent::Connection {
                ime: "wetype".into(),
                state: "waiting".into(),
                epoch,
                code: None,
            }));
            let until = Instant::now() + delay;
            while !stop.load(Ordering::Relaxed) && Instant::now() < until {
                thread::sleep(Duration::from_millis(50));
            }
            delay = (delay * 2).min(Duration::from_secs(3));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wetype::encode;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;

    #[test]
    fn fixture_capture_roundtrip() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.cache/feasibility-bin/feasibility_fixture.exe");
        if !fixture.is_file() {
            return;
        }
        let native_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../backend/translate_backend/wetype/native");
        std::env::set_var("TRANSLATE_NATIVE_DIR", &native_dir);
        let cache_dir = std::env::temp_dir().join(format!("translate-rs-test-{}", Uuid::new_v4().simple()));
        std::env::set_var("TRANSLATE_NATIVE_CACHE", &cache_dir);

        let mut child = Command::new(&fixture)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn fixture");
        let pid = child.id();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).expect("fixture banner");

        let stop = Arc::new(AtomicBool::new(false));
        let conn = Connection::open(pid, &stop).expect("open fixture");
        assert!(conn.healthy(), "conn should be healthy after open");

        let mut payload = encode::composition("ni");
        payload.extend(encode::candidates(&["你好".into(), "😀".into()]));
        let hex: String = payload.iter().map(|b| format!("{b:02x}")).collect();
        writeln!(stdin, "nt 3 {hex}").unwrap();
        stdin.flush().unwrap();
        line.clear();
        reader.read_line(&mut line).unwrap();

        let (tx, rx) = mpsc::channel::<SourceEvent>();
        let post: Arc<dyn Fn(AppEvent) + Send + Sync> = Arc::new(move |ev| {
            if let AppEvent::Source(sev) = ev {
                let _ = tx.send(sev);
            }
        });
        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while received.len() < 3 && Instant::now() < deadline {
            if !conn.poll(&post, 1).expect("poll") {
                conn.wait(50);
            }
            while let Ok(sev) = rx.try_recv() {
                if let SourceEvent::Bytes { data, ack, .. } = sev {
                    received.push(data);
                    if let Some(a) = ack {
                        a();
                    }
                }
            }
        }
        assert_eq!(received.len(), 3, "expected 3 pipe packets");
        assert!(received.iter().all(|d| d == &payload));

        conn.close();
        let _ = writeln!(stdin, "quit");
        let _ = stdin.flush();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&cache_dir);
    }
}
