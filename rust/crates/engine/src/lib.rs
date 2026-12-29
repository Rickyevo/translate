//! TranslateEngine — pure Rust drop-in replacement for the Python `translate_backend`.
//! Same JSON Lines v1 protocol on stdio, same CLI flags, zero Python dependency.

mod ime;
mod log;
mod model;
mod mspinyin;
mod protocol;
pub mod translate;
mod wetype;
mod win32;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use ime::{ImeEventOut, ImeSources};
use model::{parse_rect, AppEvent, Candidate, CandidateList, Foreground, Rect, Scheduler, SimSource, SimTranslator, SourceEvent, WindowRect};
use parking_lot::{Condvar, Mutex};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use translate::pipeline::Pipeline;
use translate::{providers, secrets};
use wetype::encode;
use wetype::source::denied;

const VERSION: &str = "0.2.4";
const COMPOSITION_CANCEL_TIMEOUT: Duration = Duration::from_millis(500);
const SETTLE_AFTER_CANCEL: Duration = Duration::from_millis(15);

#[derive(Clone)]
struct EventQueue {
    inner: Arc<(Mutex<VecDeque<AppEvent>>, Condvar)>,
}

impl EventQueue {
    fn new() -> Self {
        EventQueue {
            inner: Arc::new((Mutex::new(VecDeque::new()), Condvar::new())),
        }
    }

    fn push(&self, ev: AppEvent) {
        let (lock, cv) = &*self.inner;
        lock.lock().push_back(ev);
        cv.notify_one();
    }

    fn pop(&self) -> AppEvent {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock();
        loop {
            if let Some(ev) = g.pop_front() {
                return ev;
            }
            cv.wait(&mut g);
        }
    }

    fn pop_timeout(&self, timeout: Duration) -> Option<AppEvent> {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(ev) = g.pop_front() {
                return Some(ev);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            cv.wait_for(&mut g, deadline - now);
        }
    }
}

struct DryInput {
    log: Vec<Value>,
    on_escape: String,
    held: Vec<String>,
}

impl DryInput {
    fn new() -> Self {
        DryInput {
            log: Vec::new(),
            on_escape: "clear".into(),
            held: Vec::new(),
        }
    }
}

struct Backend {
    test_mode: bool,
    replay: bool,
    paused: bool,
    running: bool,
    config: Map<String, Value>,
    queue: EventQueue,
    post: Arc<dyn Fn(AppEvent) + Send + Sync>,
    backlog: VecDeque<AppEvent>,
    sched: Scheduler,
    ime: Option<ImeSources>,
    sim_source: Option<SimSource>,
    sim_translator: Option<SimTranslator>,
    pipeline: Option<Pipeline>,
    dry_input: Option<DryInput>,
    stale_results: u64,
    requested_gen: u64,
    stop_typing: Arc<AtomicBool>,
}

impl Backend {
    fn new(test_mode: bool, source: &str, force_live_translator: bool) -> Self {
        let queue = EventQueue::new();
        let q_clone = queue.clone();
        let post: Arc<dyn Fn(AppEvent) + Send + Sync> = Arc::new(move |ev| q_clone.push(ev));
        let sched = Scheduler::new(post.clone());

        let replay = test_mode && (source == "wetype-replay" || source == "mspy-replay");
        let mut config = Map::new();
        config.insert("target".into(), json!("en"));
        config.insert("count".into(), json!(5));
        config.insert("denylist".into(), json!([]));
        config.insert("localOnly".into(), json!(false));

        let (ime, sim_source, sim_translator, pipeline, dry_input) = if test_mode && !replay {
            (
                None,
                Some(SimSource::new(sched.clone())),
                None,
                None,
                None,
            )
        } else {
            let ime = ImeSources::new(replay, post.clone(), sched.clone());
            if replay && !force_live_translator {
                (
                    Some(ime),
                    None,
                    Some(SimTranslator::new(sched.clone())),
                    None,
                    Some(DryInput::new()),
                )
            } else {
                let pipe = Pipeline::new(sched.clone(), post.clone());
                let dry = if replay { Some(DryInput::new()) } else { None };
                (Some(ime), None, None, Some(pipe), dry)
            }
        };

        Backend {
            test_mode,
            replay,
            paused: false,
            running: true,
            config,
            queue,
            post,
            backlog: VecDeque::new(),
            sched,
            ime,
            sim_source,
            sim_translator,
            pipeline,
            dry_input,
            stale_results: 0,
            requested_gen: 0,
            stop_typing: Arc::new(AtomicBool::new(false)),
        }
    }

    fn translation_mode(&self) -> &'static str {
        if self.pipeline.is_some() {
            "live"
        } else if self.sim_translator.is_some() {
            "simulated"
        } else {
            "fixture"
        }
    }

    fn target_lang(&self) -> String {
        self.config
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or("en")
            .to_string()
    }

    fn send_service_state(&self, state: Option<String>) {
        if let Some(st) = state {
            let mut f = Map::new();
            f.insert("service".into(), json!({"state": st}));
            protocol::send("status", f);
        }
    }

    fn deliver(
        &mut self,
        gen: u64,
        n: usize,
        state: &str,
        text: Option<String>,
        source: Option<&str>,
        reason: Option<&str>,
    ) {
        let Some(ime) = self.ime.as_mut() else {
            self.stale_results += 1;
            return;
        };
        let Some(cl) = ime.current_mut() else {
            self.stale_results += 1;
            return;
        };
        if cl.gen != gen || n == 0 || n > cl.items.len() {
            self.stale_results += 1;
            return;
        }
        let item = &mut cl.items[n - 1];
        item.state = state.to_string();
        item.translation = text.clone();
        item.source = source.map(str::to_string);
        item.reason = reason.map(str::to_string);
        let mut f = Map::new();
        f.insert("gen".into(), json!(gen));
        f.insert("n".into(), json!(n));
        f.insert("state".into(), json!(state));
        f.insert("text".into(), text.map(Value::String).unwrap_or(Value::Null));
        f.insert("source".into(), source.map(|s| json!(s)).unwrap_or(Value::Null));
        f.insert("reason".into(), reason.map(|s| json!(s)).unwrap_or(Value::Null));
        protocol::send("translation", f);
    }

    fn emit_list(&mut self, cl: &CandidateList) {
        let fg = if let Some(ime) = &self.ime {
            ime.foreground()
        } else {
            win32::foreground()
        };
        let items: Vec<Value> = cl
            .items
            .iter()
            .map(|c| json!({"n": c.n, "text": c.text, "state": c.state}))
            .collect();
        let mut f = Map::new();
        f.insert("gen".into(), json!(cl.gen));
        f.insert("pinyin".into(), json!(cl.pinyin));
        f.insert("items".into(), Value::Array(items));
        f.insert("anchor".into(), cl.anchor.clone());
        f.insert("foreground".into(), json!({"pid": fg.pid, "exe": fg.exe}));
        protocol::send("candidates", f);

        if cl.gen > self.requested_gen {
            if self.pipeline.is_some() || self.sim_translator.is_some() {
                self.requested_gen = cl.gen;
                let target = self.target_lang();
                if let Some(pipe) = self.pipeline.as_mut() {
                    let (delivs, st_change) = pipe.request(cl.gen, &cl.items, &target);
                    for (g, n, st, txt, src, rsn) in delivs {
                        self.deliver(g, n, st, txt, src, rsn);
                    }
                    self.send_service_state(st_change);
                } else if let Some(tr) = self.sim_translator.as_ref() {
                    tr.request(cl.gen, &cl.items, &target);
                }
            }
        }
        log::debug(format!("list gen={} items={}", cl.gen, cl.items.len()));
    }

    fn emit_sim_translation(&self, gen: u64, item: &Candidate) {
        let mut f = Map::new();
        f.insert("gen".into(), json!(gen));
        f.insert("n".into(), json!(item.n));
        f.insert("state".into(), json!(item.state));
        f.insert(
            "text".into(),
            item.translation
                .as_ref()
                .map(|s| Value::String(s.clone()))
                .unwrap_or(Value::Null),
        );
        f.insert(
            "source".into(),
            if self.ime.is_some() {
                json!("sim")
            } else {
                Value::Null
            },
        );
        f.insert("simulated".into(), json!(true));
        protocol::send("translation", f);
    }

    fn emit_end(&self, gen: u64) {
        let mut f = Map::new();
        f.insert("gen".into(), json!(gen));
        protocol::send("composition.end", f);
    }

    fn flush_ime_events(&mut self, events: Vec<ImeEventOut>) {
        for ev in events {
            match ev {
                ImeEventOut::List(cl) => self.emit_list(&cl),
                ImeEventOut::End(g) => self.emit_end(g),
                ImeEventOut::Status {
                    state,
                    code,
                    name,
                    all,
                } => {
                    let mut f = Map::new();
                    f.insert(
                        "ime".into(),
                        json!({"state": state, "code": code, "name": name, "all": all}),
                    );
                    f.insert("translationMode".into(), json!(self.translation_mode()));
                    protocol::send("status", f);
                }
            }
        }
    }

    fn handle_sim_translation(&mut self, gen: u64, n: usize, text: String) {
        if let Some(ime) = self.ime.as_mut() {
            if let Some(cl) = ime.current_mut() {
                if cl.gen == gen && n > 0 && n <= cl.items.len() {
                    let item = &mut cl.items[n - 1];
                    item.translation = Some(text);
                    item.state = "done".into();
                    let cloned = item.clone();
                    self.emit_sim_translation(gen, &cloned);
                    return;
                }
            }
            self.stale_results += 1;
        }
    }

    fn handle_host(&mut self, msg: Map<String, Value>) {
        let t = msg.get("type").and_then(Value::as_str).unwrap_or("");
        match t {
            "config.set" => {
                if let Some(Value::Object(cfg)) = msg.get("config") {
                    for (k, v) in cfg {
                        self.config.insert(k.clone(), v.clone());
                    }
                }
                if let Some(ime) = self.ime.as_mut() {
                    let mut out = Vec::new();
                    ime.configure(&self.config, &mut out);
                    self.flush_ime_events(out);
                }
                if let Some(pipe) = self.pipeline.as_mut() {
                    let st = pipe.configure(&self.config);
                    self.send_service_state(st);
                }
                let mut f = Map::new();
                f.insert("config".into(), Value::Object(self.config.clone()));
                protocol::reply(&msg, "config.ack", f);
            }
            "secret.set" => {
                let provider = msg.get("provider").and_then(Value::as_str).unwrap_or("");
                let key = msg.get("key").and_then(Value::as_str).unwrap_or("");
                let ok = secrets::set_key(provider, key);
                if let Some(pipe) = self.pipeline.as_mut() {
                    let st = pipe.key_changed();
                    self.send_service_state(st);
                }
                let mut f = Map::new();
                f.insert("ok".into(), json!(ok));
                f.insert("provider".into(), json!(provider));
                protocol::reply(&msg, "secret.ack", f);
            }
            "secret.status" => {
                let mut keys = Map::new();
                for &p in providers::PRESET_IDS {
                    keys.insert(p.into(), json!(secrets::has_key(p)));
                }
                let mut f = Map::new();
                f.insert("keys".into(), Value::Object(keys));
                protocol::reply(&msg, "secret.status", f);
            }
            "service.test" | "service.models" => self.handle_service_call(msg),
            "cache.stats" => {
                let (count, bytes, memory) = self
                    .pipeline
                    .as_ref()
                    .map(|p| p.cache.stats())
                    .unwrap_or((0, 0, 0));
                let mut f = Map::new();
                f.insert("count".into(), json!(count));
                f.insert("bytes".into(), json!(bytes));
                f.insert("memory".into(), json!(memory));
                protocol::reply(&msg, "cache.stats", f);
            }
            "cache.clear" => {
                if let Some(pipe) = self.pipeline.as_mut() {
                    pipe.cache.clear();
                }
                let (count, bytes, memory) = self
                    .pipeline
                    .as_ref()
                    .map(|p| p.cache.stats())
                    .unwrap_or((0, 0, 0));
                let mut f = Map::new();
                f.insert("count".into(), json!(count));
                f.insert("bytes".into(), json!(bytes));
                f.insert("memory".into(), json!(memory));
                protocol::reply(&msg, "cache.stats", f);
            }
            "retry" => self.handle_retry(&msg),
            "pause" => {
                self.paused = true;
                if let Some(ime) = self.ime.as_mut() {
                    let mut out = Vec::new();
                    ime.set_paused(true, &mut out);
                    self.flush_ime_events(out);
                } else if let Some(sim) = self.sim_source.as_mut() {
                    if let Some(g) = sim.end() {
                        self.emit_end(g);
                    }
                }
                let mut f = Map::new();
                f.insert("paused".into(), json!(true));
                protocol::reply(&msg, "status", f);
            }
            "resume" => {
                self.paused = false;
                if let Some(ime) = self.ime.as_mut() {
                    let mut out = Vec::new();
                    ime.set_paused(false, &mut out);
                    self.flush_ime_events(out);
                }
                let mut f = Map::new();
                f.insert("paused".into(), json!(false));
                protocol::reply(&msg, "status", f);
            }
            "insert" => self.handle_insert(&msg),
            "composition.cancel" => {
                if let Some(ime) = self.ime.as_mut() {
                    let mut out = Vec::new();
                    ime.end(&mut out);
                    self.flush_ime_events(out);
                } else if let Some(sim) = self.sim_source.as_mut() {
                    if let Some(g) = sim.end() {
                        self.emit_end(g);
                    }
                }
            }
            "ping" => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64();
                let mut f = Map::new();
                f.insert("t".into(), json!(ts));
                protocol::reply(&msg, "pong", f);
            }
            "shutdown" => {
                protocol::reply(&msg, "bye", Map::new());
                self.running = false;
            }
            _ if t.starts_with("debug.") && self.test_mode => self.handle_debug(msg),
            other => {
                let mut f = Map::new();
                f.insert("code".into(), json!("unknown_type"));
                f.insert("message".into(), json!(format!("Unknown message type: {other}")));
                protocol::reply(&msg, "error", f);
            }
        }
    }

    fn handle_service_call(&self, msg: Map<String, Value>) {
        let svc_obj = msg
            .get("service")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut svc = providers::resolve(&svc_obj);
        svc.json_mode = svc_obj
            .get("jsonMode")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                self.config
                    .get("jsonMode")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
            });
        let draft_key = msg.get("key").and_then(Value::as_str).unwrap_or("");
        let key = if !draft_key.is_empty() {
            draft_key.to_string()
        } else {
            secrets::get_key(&svc.provider)
        };
        let timeout = self
            .config
            .get("timeout")
            .and_then(Value::as_f64)
            .filter(|&v| v > 0.0)
            .unwrap_or(8.0);
        let target = self.target_lang();
        let msg_type = msg
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        thread::Builder::new()
            .name("service-call".into())
            .spawn(move || {
                if msg_type == "service.test" {
                    let out = providers::test(&svc, &key, &target, timeout);
                    protocol::reply(&msg, "service.test", out);
                    return;
                }
                match providers::models(&svc, &key, timeout) {
                    Ok(models) => {
                        let mut f = Map::new();
                        f.insert("ok".into(), json!(true));
                        f.insert("models".into(), json!(models));
                        protocol::reply(&msg, "service.models", f);
                    }
                    Err(e) => {
                        let mut f = Map::new();
                        f.insert("ok".into(), json!(false));
                        f.insert("error".into(), json!(e.kind));
                        f.insert("status".into(), json!(e.status));
                        f.insert("detail".into(), json!(e.detail));
                        protocol::reply(&msg, "service.models", f);
                    }
                }
            })
            .ok();
    }

    fn handle_retry(&mut self, msg: &Map<String, Value>) {
        if self.pipeline.is_none() {
            return;
        }
        let Some(gen) = msg.get("gen").and_then(Value::as_u64) else {
            return;
        };
        let Some(n) = msg.get("n").and_then(Value::as_u64).map(|x| x as usize) else {
            return;
        };
        let target = self.target_lang();
        let retry_text = self.ime.as_ref().and_then(|ime| {
            let cl = ime.current()?;
            if cl.gen != gen || n == 0 || n > cl.items.len() {
                return None;
            }
            let item = &cl.items[n - 1];
            if item.state == "failed" || item.state == "noEntry" {
                Some(item.text.clone())
            } else {
                None
            }
        });
        if let Some(text) = retry_text {
            self.deliver(gen, n, "loading", None, None, None);
            if let Some(pipe) = self.pipeline.as_mut() {
                pipe.retry(gen, n, &text, &target);
            }
        }
    }

    fn modifiers_down(&self) -> Vec<String> {
        if let Some(d) = &self.dry_input {
            d.held.clone()
        } else {
            win32::modifiers_down()
        }
    }

    fn send_key(&mut self, vk: u16) -> usize {
        if let Some(d) = self.dry_input.as_mut() {
            d.log.push(json!({"key": vk}));
            if vk == win32::VK_ESCAPE {
                if let Some(ime) = &self.ime {
                    let active = ime.active.unwrap_or("wetype");
                    if active == "mspinyin" {
                        if d.on_escape == "clear" || d.on_escape == "hide" {
                            self.post(AppEvent::Source(SourceEvent::MsPy {
                                ime: "mspinyin".into(),
                                texts: vec![],
                                rect: None,
                                canvas: None,
                                foreground: ime.foreground(),
                            }));
                        }
                    } else if d.on_escape == "clear" {
                        self.post(AppEvent::Source(SourceEvent::Bytes {
                            ime: "wetype".into(),
                            epoch: ime.wetype_epoch(),
                            handle: "replay".into(),
                            data: encode::composition(""),
                            ack: None,
                        }));
                    } else if d.on_escape == "hide" {
                        self.post(AppEvent::Source(SourceEvent::Window {
                            ime: "wetype".into(),
                            rect: None,
                            foreground: ime.foreground(),
                            error: false,
                        }));
                    }
                }
            }
            return 2;
        }
        win32::send_key(vk)
    }

    fn send_unicode(&mut self, text: &str) -> usize {
        if let Some(d) = self.dry_input.as_mut() {
            d.log.push(json!({"text": text}));
            return text.encode_utf16().count() * 2;
        }
        win32::send_unicode(text)
    }

    fn post(&self, ev: AppEvent) {
        (self.post)(ev);
    }

    fn handle_insert(&mut self, msg: &Map<String, Value>) {
        let t0 = Instant::now();
        let gen = msg.get("gen").and_then(Value::as_u64);
        let n = msg.get("n").and_then(Value::as_u64).map(|x| x as usize);

        let reply_done = |ok: bool, error: Option<&str>, exe: Option<String>| {
            let mut f = Map::new();
            f.insert("ok".into(), json!(ok));
            f.insert("gen".into(), gen.map(Value::from).unwrap_or(Value::Null));
            f.insert("n".into(), n.map(Value::from).unwrap_or(Value::Null));
            f.insert("error".into(), error.map(|s| json!(s)).unwrap_or(Value::Null));
            if let Some(ref e) = exe {
                f.insert("target".into(), json!({"exe": e}));
            }
            protocol::reply(msg, "insert.result", f);
            log::info(format!(
                "insert gen={gen:?} n={n:?} ok={ok} error={error:?} ms={}",
                t0.elapsed().as_millis()
            ));
        };

        let cur = if let Some(ime) = &self.ime {
            ime.current()
        } else {
            self.sim_source.as_ref().and_then(|s| s.current.as_ref())
        };
        let Some(cl) = cur else {
            reply_done(false, Some("stale"), None);
            return;
        };
        if Some(cl.gen) != gen {
            reply_done(false, Some("stale"), None);
            return;
        }
        let Some(n_val) = n.filter(|&x| x > 0 && x <= cl.items.len()) else {
            reply_done(false, Some("unavailable"), None);
            return;
        };
        let item = &cl.items[n_val - 1];
        let Some(text) = item
            .translation
            .clone()
            .filter(|t| !t.is_empty() && item.state == "done")
        else {
            reply_done(false, Some("unavailable"), None);
            return;
        };

        let exe = if let Some(ime) = &self.ime {
            if let Some(err) = ime.check_target() {
                reply_done(false, Some(err), None);
                return;
            }
            ime.foreground().exe
        } else {
            let fg = win32::foreground();
            if denied(&fg.exe, &self.config) {
                reply_done(false, Some("denied"), None);
                return;
            }
            fg.exe
        };

        if self.modifiers_down().iter().any(|m| m == "alt") {
            self.send_key(0xE8);
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while !self.modifiers_down().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if !self.modifiers_down().is_empty() {
            reply_done(false, Some("modifiers"), None);
            return;
        }

        if self.ime.is_some() {
            let should_esc = self
                .ime
                .as_ref()
                .map(|i| i.composing() && i.composition_visible())
                .unwrap_or(false);
            if should_esc {
                self.send_key(win32::VK_ESCAPE);
                let ok_cancel = self.wait_until_not_composing(COMPOSITION_CANCEL_TIMEOUT);
                if !ok_cancel {
                    reply_done(false, Some("ime"), None);
                    return;
                }
                thread::sleep(SETTLE_AFTER_CANCEL);
            }
            let mut end_out = Vec::new();
            let expected_fg = {
                let ime = self.ime.as_mut().unwrap();
                let exp = ime.foreground();
                ime.end(&mut end_out);
                exp
            };
            self.flush_ime_events(end_out);
            let cur_fg = self.ime.as_ref().unwrap().fg_info();
            if (cur_fg.hwnd, cur_fg.pid) != (expected_fg.hwnd, expected_fg.pid) {
                reply_done(false, Some("stale"), None);
                return;
            }
        } else if let Some(sim) = self.sim_source.as_mut() {
            if let Some(g) = sim.end() {
                self.emit_end(g);
            }
        }

        let sent = self.send_unicode(&text);
        let expected = text.encode_utf16().count() * 2;
        let ok = sent >= expected;
        reply_done(ok, if ok { None } else { Some("blocked") }, Some(exe));
    }

    fn wait_until_not_composing(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if !self.ime.as_ref().map(|i| i.composing()).unwrap_or(false) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let Some(ev) = self.queue.pop_timeout(deadline - now) else {
                return false;
            };
            match ev {
                AppEvent::Source(sev) => {
                    let mut out = Vec::new();
                    if let Some(ime) = self.ime.as_mut() {
                        ime.accept(sev, &mut out);
                    }
                    self.flush_ime_events(out);
                }
                AppEvent::SimTranslation { gen, n, text } => {
                    self.handle_sim_translation(gen, n, text);
                }
                AppEvent::SvcFlush { gen, target } => {
                    if let Some(p) = self.pipeline.as_mut() {
                        p.on_flush(gen, &target);
                    }
                }
                AppEvent::SvcResult(res) => self.handle_svc_result(res),
                AppEvent::SvcHedge { job } => {
                    if let Some(p) = self.pipeline.as_mut() {
                        p.on_hedge(job);
                    }
                }
                AppEvent::CacheSave => {
                    if let Some(p) = self.pipeline.as_mut() {
                        p.on_cache_save();
                    }
                }
                other => self.backlog.push_back(other),
            }
        }
    }

    fn handle_svc_result(&mut self, res: translate::pipeline::ServiceResult) {
        let current = self.ime.as_ref().and_then(|i| i.current().cloned());
        let Some(pipe) = self.pipeline.as_mut() else {
            return;
        };
        let (delivs, st_change) = pipe.on_result(res, current.as_ref());
        self.send_service_state(st_change);
        for (g, n, st, txt, src, rsn) in delivs {
            self.deliver(g, n, st, txt, src, rsn);
        }
    }

    fn handle_debug(&mut self, msg: Map<String, Value>) {
        let t = msg.get("type").and_then(Value::as_str).unwrap_or("");
        if t.starts_with("debug.wetype.") || t.starts_with("debug.mspy.") || t == "debug.input" {
            self.handle_debug_replay(msg);
            return;
        }
        if self.ime.is_some() {
            let mut f = Map::new();
            f.insert("code".into(), json!("unknown_type"));
            f.insert("message".into(), json!(format!("Not available with this source: {t}")));
            protocol::reply(&msg, "error", f);
            return;
        }
        match t {
            "debug.compose" => {
                if !self.paused {
                    let scenario = msg.get("scenario").and_then(Value::as_str).unwrap_or("short");
                    let pinyin = msg.get("pinyin").and_then(Value::as_str).unwrap_or("shi'jian");
                    let anchor = msg
                        .get("anchor")
                        .cloned()
                        .unwrap_or_else(|| json!({"x": 400, "y": 400, "w": 470, "h": 52}));
                    let target = self.target_lang();
                    let latency = msg.get("latency").and_then(Value::as_u64).unwrap_or(120);
                    let count = self.config.get("count").and_then(Value::as_u64).unwrap_or(5) as usize;
                    if let Some(sim) = self.sim_source.as_mut() {
                        let cl = sim.compose(scenario, pinyin, anchor, &target, latency, count);
                        self.emit_list(&cl);
                    }
                }
                protocol::reply(&msg, "debug.ack", Map::new());
            }
            "debug.end" => {
                if let Some(sim) = self.sim_source.as_mut() {
                    if let Some(g) = sim.end() {
                        self.emit_end(g);
                    }
                }
                protocol::reply(&msg, "debug.ack", Map::new());
            }
            "debug.typing" => {
                self.spawn_sim_typing(&msg);
                protocol::reply(&msg, "debug.ack", Map::new());
            }
            "debug.foreground" => {
                let fg = win32::foreground();
                let mut f = Map::new();
                f.insert("hwnd".into(), json!(fg.hwnd));
                f.insert("pid".into(), json!(fg.pid));
                f.insert("exe".into(), json!(fg.exe));
                f.insert("focus".into(), json!(fg.focus));
                f.insert("password".into(), json!(fg.password));
                protocol::reply(&msg, "debug.foreground", f);
            }
            _ => {}
        }
    }

    fn parse_fg(v: Option<&Value>, fallback: Foreground) -> Foreground {
        let Some(o) = v.and_then(Value::as_object) else {
            return if fallback.pid != 0 || fallback.hwnd != 0 {
                fallback
            } else {
                Foreground {
                    hwnd: 1,
                    pid: 4242,
                    exe: "replay-target.exe".into(),
                    ..Default::default()
                }
            };
        };
        Foreground {
            hwnd: o.get("hwnd").and_then(Value::as_i64).unwrap_or(0) as isize,
            pid: o.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32,
            exe: o.get("exe").and_then(Value::as_str).unwrap_or("").to_string(),
            focus: o.get("focus").and_then(Value::as_i64).unwrap_or(0) as isize,
            password: o.get("password").and_then(Value::as_bool).unwrap_or(false),
            caret: o.get("caret").and_then(parse_rect),
        }
    }

    fn handle_debug_replay(&mut self, msg: Map<String, Value>) {
        if !self.replay {
            let mut f = Map::new();
            f.insert("code".into(), json!("unknown_type"));
            f.insert("message".into(), json!("Replay source not active"));
            protocol::reply(&msg, "error", f);
            return;
        }
        let t = msg.get("type").and_then(Value::as_str).unwrap_or("");
        if t == "debug.input" {
            let inp = self.dry_input.as_mut().unwrap();
            if let Some(esc) = msg.get("onEscape").and_then(Value::as_str) {
                inp.on_escape = esc.to_string();
            }
            if let Some(held) = msg.get("held").and_then(Value::as_array) {
                inp.held = held
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
            }
            let log_copy = inp.log.clone();
            if msg.get("clear").and_then(Value::as_bool).unwrap_or(false) {
                inp.log.clear();
            }
            let mut f = Map::new();
            f.insert("log".into(), Value::Array(log_copy));
            protocol::reply(&msg, "debug.input", f);
            return;
        }

        let mut out = Vec::new();
        let fallback_fg = self.ime.as_ref().unwrap().foreground();
        let wt_epoch = self.ime.as_ref().unwrap().wetype_epoch();
        match t {
            "debug.wetype.connection" => {
                let state = msg.get("state").and_then(Value::as_str).unwrap_or("connected").to_string();
                let epoch = msg.get("epoch").and_then(Value::as_u64).unwrap_or(wt_epoch + 1);
                let code = msg.get("code").and_then(Value::as_str).map(str::to_string);
                self.ime.as_mut().unwrap().accept(
                    SourceEvent::Connection {
                        ime: "wetype".into(),
                        state,
                        epoch,
                        code,
                    },
                    &mut out,
                );
            }
            "debug.wetype.window" => {
                let rect = msg.get("rect").and_then(|v| if v.is_null() { None } else { WindowRect::from_json(v) });
                let fg = Self::parse_fg(msg.get("foreground"), fallback_fg);
                self.ime.as_mut().unwrap().accept(
                    SourceEvent::Window {
                        ime: "wetype".into(),
                        rect,
                        foreground: fg,
                        error: false,
                    },
                    &mut out,
                );
            }
            "debug.wetype.bytes" => {
                let data = if let Some(b64) = msg.get("b64").and_then(Value::as_str) {
                    B64.decode(b64).unwrap_or_default()
                } else {
                    let steps = msg.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
                    encode::build(&steps)
                };
                let chunk = msg
                    .get("chunk")
                    .and_then(Value::as_u64)
                    .map(|c| c.max(1) as usize)
                    .unwrap_or_else(|| data.len().max(1));
                let epoch = msg.get("epoch").and_then(Value::as_u64).unwrap_or(wt_epoch);
                let handle = msg.get("handle").and_then(Value::as_str).unwrap_or("replay").to_string();
                for slice in data.chunks(chunk) {
                    self.ime.as_mut().unwrap().accept(
                        SourceEvent::Bytes {
                            ime: "wetype".into(),
                            epoch,
                            handle: handle.clone(),
                            data: slice.to_vec(),
                            ack: None,
                        },
                        &mut out,
                    );
                }
            }
            "debug.mspy.connection" => {
                let state = msg.get("state").and_then(Value::as_str).unwrap_or("connected").to_string();
                let code = msg.get("code").and_then(Value::as_str).map(str::to_string);
                self.ime.as_mut().unwrap().accept(
                    SourceEvent::Connection {
                        ime: "mspinyin".into(),
                        state,
                        epoch: 1,
                        code,
                    },
                    &mut out,
                );
            }
            "debug.mspy.list" => {
                let texts: Vec<String> = msg
                    .get("texts")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let rect = msg.get("rect").and_then(parse_rect);
                let canvas = msg.get("canvas").and_then(parse_rect);
                let fg = Self::parse_fg(msg.get("foreground"), fallback_fg);
                self.ime.as_mut().unwrap().accept(
                    SourceEvent::MsPy {
                        ime: "mspinyin".into(),
                        texts,
                        rect,
                        canvas,
                        foreground: fg,
                    },
                    &mut out,
                );
            }
            "debug.mspy.close" => {
                self.ime.as_mut().unwrap().accept(
                    SourceEvent::MsPy {
                        ime: "mspinyin".into(),
                        texts: vec![],
                        rect: None,
                        canvas: None,
                        foreground: fallback_fg,
                    },
                    &mut out,
                );
            }
            "debug.wetype.typing" => {
                let interval = Duration::from_millis(msg.get("interval").and_then(Value::as_u64).unwrap_or(150));
                let duration = Duration::from_secs_f64(msg.get("duration").and_then(Value::as_f64).unwrap_or(60.0));
                let base = msg.get("rect").and_then(parse_rect).unwrap_or(Rect {
                    x: 40,
                    y: 600,
                    w: 470,
                    h: 46,
                });
                let fg = Self::parse_fg(msg.get("foreground"), fallback_fg);
                let post = self.post.clone();
                let stop = self.stop_typing.clone();
                let epoch = wt_epoch;
                thread::Builder::new()
                    .name("replay-typing".into())
                    .spawn(move || {
                        let words = [
                            "时间",
                            "事件",
                            "实践",
                            "世间",
                            "试剑",
                            "我们明天下午三点在会议室讨论这个问题请大家提前准备好上周的数据",
                            "我们",
                            "我",
                        ];
                        let end = Instant::now() + duration;
                        let mut k = 0usize;
                        while Instant::now() < end && !stop.load(Ordering::Relaxed) {
                            k += 1;
                            let step = k % 7;
                            if step == 0 {
                                post(AppEvent::Source(SourceEvent::Bytes {
                                    ime: "wetype".into(),
                                    epoch,
                                    handle: "replay".into(),
                                    data: encode::commit(),
                                    ack: None,
                                }));
                                post(AppEvent::Source(SourceEvent::Window {
                                    ime: "wetype".into(),
                                    rect: None,
                                    foreground: fg.clone(),
                                    error: false,
                                }));
                            } else {
                                let wr = WindowRect {
                                    x: base.x + (step as i32) * 9,
                                    y: base.y,
                                    w: base.w,
                                    h: base.h,
                                    canvas: None,
                                    caret: None,
                                    measured: true,
                                };
                                post(AppEvent::Source(SourceEvent::Window {
                                    ime: "wetype".into(),
                                    rect: Some(wr),
                                    foreground: fg.clone(),
                                    error: false,
                                }));
                                let list: Vec<String> = (0..6)
                                    .map(|i| words[(k + i) % words.len()].to_string())
                                    .collect();
                                let mut bytes = encode::composition(&"py".repeat(step));
                                bytes.extend(encode::candidates(&list));
                                post(AppEvent::Source(SourceEvent::Bytes {
                                    ime: "wetype".into(),
                                    epoch,
                                    handle: "replay".into(),
                                    data: bytes,
                                    ack: None,
                                }));
                            }
                            thread::sleep(interval);
                        }
                        post(AppEvent::Source(SourceEvent::Bytes {
                            ime: "wetype".into(),
                            epoch,
                            handle: "replay".into(),
                            data: encode::commit(),
                            ack: None,
                        }));
                        post(AppEvent::Source(SourceEvent::Window {
                            ime: "wetype".into(),
                            rect: None,
                            foreground: fg,
                            error: false,
                        }));
                    })
                    .ok();
            }
            _ => {}
        }
        self.flush_ime_events(out);
        let ime = self.ime.as_ref().unwrap();
        let mut f = Map::new();
        f.insert(
            "gen".into(),
            ime.current().map(|c| json!(c.gen)).unwrap_or(Value::Null),
        );
        f.insert("composing".into(), json!(ime.composing()));
        f.insert("connection".into(), json!(ime.connection()));
        f.insert("staleResults".into(), json!(self.stale_results));
        protocol::reply(&msg, "debug.ack", f);
    }

    fn spawn_sim_typing(&self, msg: &Map<String, Value>) {
        let interval = Duration::from_millis(msg.get("interval").and_then(Value::as_u64).unwrap_or(150));
        let duration = Duration::from_secs_f64(msg.get("duration").and_then(Value::as_f64).unwrap_or(60.0));
        let base = msg.get("anchor").and_then(parse_rect).unwrap_or(Rect {
            x: 40,
            y: 600,
            w: 470,
            h: 52,
        });
        let scenarios: Vec<String> = msg
            .get("scenarios")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| vec!["short".into(), "short".into(), "sentence".into()]);
        let post = self.post.clone();
        let stop = self.stop_typing.clone();
        thread::Builder::new()
            .name("sim-typing".into())
            .spawn(move || {
                let end = Instant::now() + duration;
                let mut k = 0usize;
                while Instant::now() < end && !stop.load(Ordering::Relaxed) {
                    k += 1;
                    if k % 7 == 0 {
                        let mut m = Map::new();
                        m.insert("type".into(), json!("debug.end"));
                        post(AppEvent::Host(m));
                    } else {
                        let mut m = Map::new();
                        m.insert("type".into(), json!("debug.compose"));
                        m.insert("scenario".into(), json!(scenarios[k % scenarios.len()]));
                        m.insert("pinyin".into(), json!(format!("py{}", k % 50)));
                        m.insert(
                            "anchor".into(),
                            json!({
                                "x": base.x + ((k % 12) as i32) * 9,
                                "y": base.y,
                                "w": base.w,
                                "h": base.h,
                            }),
                        );
                        m.insert("latency".into(), json!(90));
                        post(AppEvent::Host(m));
                    }
                    thread::sleep(interval);
                }
                let mut m = Map::new();
                m.insert("type".into(), json!("debug.end"));
                post(AppEvent::Host(m));
            })
            .ok();
    }

    fn run(mut self, embedded_rx: Option<std::sync::mpsc::Receiver<Map<String, Value>>>) -> i32 {
        let dpi_aware = win32::enable_dpi_awareness();
        let adapters: Vec<&str> = if self.ime.is_some() {
            if self.replay {
                vec!["replay"]
            } else {
                vec!["wetype", "mspinyin"]
            }
        } else {
            vec!["sim"]
        };
        let mut ready = Map::new();
        ready.insert("version".into(), json!(VERSION));
        ready.insert("protocol".into(), json!(protocol::PROTOCOL_VERSION));
        ready.insert("pid".into(), json!(std::process::id()));
        ready.insert("dpiAware".into(), json!(dpi_aware));
        ready.insert("testMode".into(), json!(self.test_mode));
        ready.insert("adapters".into(), json!(adapters));
        ready.insert("translationMode".into(), json!(self.translation_mode()));
        protocol::send("ready", ready);

        let q_in = self.queue.clone();
        match embedded_rx {
            Some(rx) => {
                thread::Builder::new()
                    .name("engine-in".into())
                    .spawn(move || {
                        while let Ok(msg) = rx.recv() {
                            q_in.push(AppEvent::Host(msg));
                        }
                        q_in.push(AppEvent::Eof);
                    })
                    .expect("spawn engine-in reader");
            }
            None => {
                thread::Builder::new()
                    .name("stdin".into())
                    .spawn(move || {
                        protocol::read_messages(|msg| {
                            q_in.push(AppEvent::Host(msg));
                        });
                        q_in.push(AppEvent::Eof);
                    })
                    .expect("spawn stdin reader");
            }
        }

        while self.running {
            let ev = if let Some(b) = self.backlog.pop_front() {
                b
            } else {
                self.queue.pop()
            };
            match ev {
                AppEvent::Eof => {
                    log::info("host closed stdin; exiting");
                    break;
                }
                AppEvent::Source(sev) => {
                    let mut out = Vec::new();
                    if let Some(ime) = self.ime.as_mut() {
                        ime.accept(sev, &mut out);
                    }
                    self.flush_ime_events(out);
                }
                AppEvent::SimTranslation { gen, n, text } => {
                    self.handle_sim_translation(gen, n, text);
                }
                AppEvent::SimFixtureTranslation { gen, n, text } => {
                    if let Some(sim) = self.sim_source.as_mut() {
                        if let Some(item) = sim.apply_translation(gen, n, text) {
                            self.emit_sim_translation(gen, &item);
                        } else {
                            self.stale_results += 1;
                        }
                    }
                }
                AppEvent::SvcFlush { gen, target } => {
                    if let Some(pipe) = self.pipeline.as_mut() {
                        pipe.on_flush(gen, &target);
                    }
                }
                AppEvent::SvcResult(res) => self.handle_svc_result(res),
                AppEvent::SvcHedge { job } => {
                    if let Some(pipe) = self.pipeline.as_mut() {
                        pipe.on_hedge(job);
                    }
                }
                AppEvent::CacheSave => {
                    if let Some(pipe) = self.pipeline.as_mut() {
                        pipe.on_cache_save();
                    }
                }
                AppEvent::Host(msg) => self.handle_host(msg),
            }
        }

        self.stop_typing.store(true, Ordering::Relaxed);
        if let Some(ime) = self.ime.as_mut() {
            let mut out = Vec::new();
            ime.close(&mut out);
            self.flush_ime_events(out);
        }
        if let Some(pipe) = self.pipeline.as_mut() {
            pipe.close();
        }
        self.sched.close();
        0
    }
}

pub fn run_embedded(
    rx: std::sync::mpsc::Receiver<Map<String, Value>>,
    on_out: Arc<dyn Fn(Value) + Send + Sync>,
    on_log: Arc<dyn Fn(String) + Send + Sync>,
    test_mode: bool,
    source: &str,
    force_live: bool,
) -> i32 {
    log::init();
    log::set_sink(on_log);
    protocol::set_sink(on_out);
    Backend::new(test_mode, source, force_live).run(Some(rx))
}

pub fn run_stdio() -> i32 {
    log::init();
    let args: Vec<String> = std::env::args().collect();
    let test_mode = args.iter().any(|a| a == "--test");
    let source = args
        .iter()
        .find_map(|a| a.strip_prefix("--source="))
        .unwrap_or("");
    let force_live = args.iter().any(|a| a == "--translator=live");
    Backend::new(test_mode, source, force_live).run(None)
}
