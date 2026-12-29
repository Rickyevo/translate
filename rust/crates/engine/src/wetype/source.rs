//! WeType candidate source state machine (matches backend/translate_backend/wetype/source.py).

use super::native_transport::{self, Connection};
use super::protocol::{decode, Framer, WetypeEvent};
use crate::log;
use crate::model::{
    AppEvent, Candidate, CandidateList, Foreground, Scheduler, SourceEvent, WindowRect,
};
use crate::win32;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const HIDE_GRACE: Duration = Duration::from_millis(150);

fn letters(pinyin: &str) -> String {
    pinyin
        .to_lowercase()
        .chars()
        .filter(|&c| c != '\'' && c != ' ')
        .collect()
}

pub fn denied(exe: &str, config: &Map<String, Value>) -> bool {
    let target = exe.to_lowercase();
    let target = target.strip_suffix(".exe").unwrap_or(&target);
    config
        .get("denylist")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter().any(|v| {
                let s = v.as_str().unwrap_or("").trim().to_lowercase();
                let s = s.strip_suffix(".exe").unwrap_or(&s);
                !s.is_empty() && s == target
            })
        })
        .unwrap_or(false)
}

#[derive(Default)]
struct Stats {
    lists: u64,
    pinyin: u64,
    dup: u64,
    dropped: u64,
    late: u64,
}

pub enum SourceOut {
    List(CandidateList),
    End(u64),
    Status { state: String, code: Option<String> },
}

pub struct WeTypeSource {
    pub replay: bool,
    pub current: Option<CandidateList>,
    pub foreground: Foreground,
    pub config: Map<String, Value>,
    pub paused: bool,
    pub composing: bool,
    pub connection: String,
    pub epoch: u64,
    gen_box: Arc<AtomicU64>,
    shown: Option<u64>,
    pinyin: String,
    words: Vec<String>,
    framers: HashMap<String, Framer>,
    hide_token: u64,
    window: Option<WindowRect>,
    connected: bool,
    started: bool,
    needs_composition: bool,
    data_seen: bool,
    stats: Stats,
    stop: Arc<AtomicBool>,
    live_conn: Arc<Mutex<Option<Connection>>>,
    watcher_handle: Option<win32::WindowEventsHandle>,
    threads: Vec<thread::JoinHandle<()>>,
    post: Arc<dyn Fn(AppEvent) + Send + Sync>,
    sched: Scheduler,
}

impl WeTypeSource {
    pub fn new(
        replay: bool,
        gen_box: Arc<AtomicU64>,
        post: Arc<dyn Fn(AppEvent) + Send + Sync>,
        sched: Scheduler,
    ) -> Self {
        let mut cfg = Map::new();
        cfg.insert("count".into(), Value::from(5));
        cfg.insert("target".into(), Value::from("en"));
        cfg.insert("denylist".into(), Value::Array(vec![]));
        WeTypeSource {
            replay,
            current: None,
            foreground: Foreground::default(),
            config: cfg,
            paused: false,
            composing: false,
            connection: "starting".into(),
            epoch: 0,
            gen_box,
            shown: None,
            pinyin: String::new(),
            words: Vec::new(),
            framers: HashMap::new(),
            hide_token: 0,
            window: None,
            connected: false,
            started: false,
            needs_composition: true,
            data_seen: false,
            stats: Stats::default(),
            stop: Arc::new(AtomicBool::new(false)),
            live_conn: Arc::new(Mutex::new(None)),
            watcher_handle: None,
            threads: Vec::new(),
            post,
            sched,
        }
    }

    pub fn configure(&mut self, config: &Map<String, Value>) {
        let changed = ["target", "count", "denylist"]
            .iter()
            .any(|k| config.get(*k) != self.config.get(*k));
        self.config = config.clone();
        if changed {
            self.end_internal();
            self.needs_composition = true;
        }
        if !self.started {
            self.started = true;
            if self.replay {
                return;
            }
            let p1 = self.post.clone();
            let s1 = self.stop.clone();
            let c1 = self.live_conn.clone();
            self.threads.push(
                thread::Builder::new()
                    .name("wetype-transport".into())
                    .spawn(move || native_transport::run(p1, s1, c1))
                    .expect("spawn wetype-transport"),
            );

            let wh = win32::create_window_events_handle();
            let wh_thread = wh.clone_for_thread();
            let wh_sample = wh.clone_for_thread();
            let p2 = self.post.clone();
            let sched2 = self.sched.clone();
            self.watcher_handle = Some(wh);
            self.threads.push(
                thread::Builder::new()
                    .name("wetype-window".into())
                    .spawn(move || {
                        let prev = Mutex::new(None::<(Option<WindowRect>, isize, u32, isize, bool)>);
                        let retries = Mutex::new(0u32);
                        win32::run_window_events(
                            &wh_thread,
                            win32::wetype_candidate_hwnd,
                            move || {
                                let h = wh_sample.target_hwnd();
                                let mut rect =
                                    win32::wetype_candidate_rect(if h != 0 { Some(h) } else { None });
                                let fg = win32::foreground();
                                if let (Some(r), Some(c)) = (rect.as_mut(), fg.caret.as_ref()) {
                                    r.caret = Some(c.clone());
                                }
                                let key = (rect.clone(), fg.hwnd, fg.pid, fg.focus, fg.password);
                                {
                                    let mut p = prev.lock();
                                    if p.as_ref() != Some(&key) {
                                        *p = Some(key);
                                        p2(AppEvent::Source(SourceEvent::Window {
                                            ime: "wetype".into(),
                                            rect: rect.clone(),
                                            foreground: fg,
                                            error: false,
                                        }));
                                    }
                                }
                                let mut rt = retries.lock();
                                if let Some(r) = rect.as_ref() {
                                    if !r.measured && *rt < 3 {
                                        *rt += 1;
                                        let delay = Duration::from_millis(60 * (*rt as u64));
                                        sched2.at(
                                            delay,
                                            AppEvent::Source(SourceEvent::Probe {
                                                ime: "wetype".into(),
                                            }),
                                        );
                                    } else if r.measured {
                                        *rt = 0;
                                    }
                                } else {
                                    *rt = 0;
                                }
                            },
                            2000,
                        );
                    })
                    .expect("spawn wetype-window"),
            );
        }
    }

    fn end_internal(&mut self) -> Option<u64> {
        self.invalidate();
        self.pinyin.clear();
        let shown = self.shown.take();
        if let Some(g) = shown {
            log::info(format!(
                "composition end gen={g} lists={} pinyin={} dup={} dropped={} late={}",
                self.stats.lists, self.stats.pinyin, self.stats.dup, self.stats.dropped, self.stats.late
            ));
        }
        self.stats = Stats::default();
        shown
    }

    pub fn end(&mut self, out: &mut Vec<SourceOut>) {
        if let Some(g) = self.end_internal() {
            out.push(SourceOut::End(g));
        }
    }

    fn invalidate(&mut self) {
        self.current = None;
        self.words.clear();
    }

    pub fn set_paused(&mut self, paused: bool, out: &mut Vec<SourceOut>) {
        self.paused = paused;
        self.end(out);
        self.composing = false;
        self.framers.clear();
        self.needs_composition = true;
    }

    pub fn composition_visible(&self) -> bool {
        if self.replay {
            self.window.is_some()
        } else {
            win32::wetype_candidate_rect(None).is_some()
        }
    }

    fn fg_hwnd(&self) -> isize {
        if self.replay {
            self.foreground.hwnd
        } else {
            win32::foreground_hwnd()
        }
    }

    pub fn fg_info(&self) -> Foreground {
        if self.replay {
            self.foreground.clone()
        } else {
            win32::foreground()
        }
    }

    pub fn input_allowed(&self) -> bool {
        !self.paused
            && self.foreground.pid != 0
            && !self.foreground.password
            && !denied(&self.foreground.exe, &self.config)
    }

    fn allowed(&self) -> bool {
        self.input_allowed() && self.window.is_some()
    }

    fn transport_healthy(&self) -> bool {
        let g = self.live_conn.lock();
        match g.as_ref() {
            None => true,
            Some(c) => c.healthy(),
        }
    }

    pub fn check_target(&self) -> Option<&'static str> {
        if !self.transport_healthy() {
            return Some("stale");
        }
        let fg = self.fg_info();
        if fg.password || denied(&fg.exe, &self.config) {
            return Some("denied");
        }
        if self.current.is_none()
            || !self.allowed()
            || (fg.hwnd, fg.pid) != (self.foreground.hwnd, self.foreground.pid)
        {
            return Some("stale");
        }
        None
    }

    fn reset(&mut self, out: &mut Vec<SourceOut>) {
        self.end(out);
        self.composing = false;
        self.framers.clear();
        self.needs_composition = true;
    }

    fn publish(&mut self, out: &mut Vec<SourceOut>) {
        let Some(anchor) = self.window.as_ref().map(WindowRect::to_json) else {
            return;
        };
        let Some(cl) = self.current.as_mut() else {
            return;
        };
        cl.anchor = anchor;
        if cl.pending {
            self.stats.late += 1;
            cl.pending = false;
        }
        self.shown = Some(cl.gen);
        out.push(SourceOut::List(cl.clone()));
    }

    fn probe_later(&self) {
        if self.replay {
            return;
        }
        for ms in [30u64, 100, 300] {
            self.sched.at(
                Duration::from_millis(ms),
                AppEvent::Source(SourceEvent::Probe {
                    ime: "wetype".into(),
                }),
            );
        }
    }

    pub fn accept(&mut self, ev: SourceEvent, out: &mut Vec<SourceOut>) {
        match ev {
            SourceEvent::Connection {
                state,
                epoch,
                code,
                ..
            } => {
                if epoch < self.epoch {
                    return;
                }
                self.epoch = epoch;
                self.connected = state == "connected";
                self.connection = state.clone();
                self.data_seen = false;
                log::info(format!("wetype status state={state} epoch={epoch} code={code:?}"));
                self.reset(out);
                out.push(SourceOut::Status { state, code });
            }
            SourceEvent::Gap { epoch, ack, .. } => {
                if epoch == self.epoch {
                    self.reset(out);
                }
                if let Some(a) = ack {
                    a();
                }
            }
            SourceEvent::Window {
                rect, foreground, ..
            } => {
                let switched = (foreground.hwnd, foreground.pid)
                    != (self.foreground.hwnd, self.foreground.pid);
                let old_rect = self.window.clone();
                self.foreground = foreground;
                self.window = rect.clone();
                if switched || !self.input_allowed() {
                    self.reset(out);
                } else if rect.is_none() {
                    if self.shown.is_some() {
                        self.hide_token += 1;
                        let tok = self.hide_token;
                        self.sched.at(
                            HIDE_GRACE,
                            AppEvent::Source(SourceEvent::HideCheck {
                                ime: "wetype".into(),
                                token: tok,
                            }),
                        );
                    }
                } else if self.hide_token != 0
                    && old_rect.is_none()
                    && self.shown.is_some()
                    && self.current.as_ref().map(|c| c.gen) == self.shown
                {
                    self.hide_token += 1;
                    let anchor = rect.as_ref().unwrap().to_json();
                    if let Some(cl) = self.current.as_mut() {
                        cl.anchor = anchor;
                        out.push(SourceOut::List(cl.clone()));
                    }
                } else if let Some(cl) = self.current.as_ref() {
                    if self.shown != Some(cl.gen) {
                        self.publish(out);
                    } else if rect != old_rect {
                        let anchor = rect.as_ref().unwrap().to_json();
                        if let Some(cl_mut) = self.current.as_mut() {
                            cl_mut.anchor = anchor;
                            out.push(SourceOut::List(cl_mut.clone()));
                        }
                    }
                }
            }
            SourceEvent::HideCheck { token, .. } => {
                if token == self.hide_token && self.window.is_none() && self.shown.is_some() {
                    self.reset(out);
                }
            }
            SourceEvent::Probe { .. } => {
                if let Some(cl) = self.current.as_ref() {
                    if self.shown != Some(cl.gen) && self.window.is_none() {
                        if let Some(rect) = win32::wetype_candidate_rect(None) {
                            self.window = Some(rect);
                            self.publish(out);
                        }
                    }
                }
            }
            SourceEvent::Bytes {
                epoch,
                handle,
                data,
                ack,
                ..
            } => {
                if epoch == self.epoch && self.connected {
                    if !self.transport_healthy() {
                        self.reset(out);
                    } else {
                        if !self.data_seen {
                            self.data_seen = true;
                            log::info(format!("ime data flowing (epoch {})", self.epoch));
                        }
                        if self.fg_hwnd() != self.foreground.hwnd {
                            let fg = self.fg_info();
                            if self.foreground.pid != 0 || self.foreground.hwnd != 0 {
                                self.reset(out);
                            }
                            self.foreground = fg;
                        }
                        if !self.input_allowed() {
                            log::debug(format!(
                                "wetype drop bytes paused={} pid={} pwd={} exe={}",
                                self.paused, self.foreground.pid, self.foreground.password, self.foreground.exe
                            ));
                            self.framers.clear();
                        } else {
                            if !self.framers.contains_key(&handle) && self.framers.len() >= 16 {
                                self.framers.clear();
                            }
                            let msgs = self
                                .framers
                                .entry(handle)
                                .or_insert_with(Framer::new)
                                .feed(&data);
                            for msg in msgs {
                                if let Some(ev) = decode(&msg) {
                                    self.decoded(ev, out);
                                }
                            }
                        }
                    }
                }
                if let Some(a) = ack {
                    a();
                }
            }
            _ => {}
        }
    }

    fn decoded(&mut self, ev: WetypeEvent, out: &mut Vec<SourceOut>) {
        match ev {
            WetypeEvent::Composition(pinyin) => {
                if pinyin.is_empty() {
                    self.end(out);
                    self.composing = false;
                    self.needs_composition = true;
                } else if letters(&pinyin) == letters(&self.pinyin) {
                    self.pinyin = pinyin;
                    self.composing = true;
                    self.needs_composition = false;
                } else if pinyin != self.pinyin {
                    self.invalidate();
                    self.pinyin = pinyin;
                    self.composing = true;
                    self.needs_composition = false;
                    self.stats.pinyin += 1;
                }
            }
            WetypeEvent::Commit => {
                self.end(out);
                self.composing = false;
                self.needs_composition = true;
            }
            WetypeEvent::List(texts) => {
                if self.needs_composition {
                    self.stats.dropped += 1;
                    return;
                }
                let max_count = self
                    .config
                    .get("count")
                    .and_then(Value::as_i64)
                    .unwrap_or(5)
                    .clamp(1, 9) as usize;
                let words: Vec<String> = texts.into_iter().take(max_count).collect();
                if words.is_empty() {
                    self.end(out);
                    return;
                }
                if self.current.is_some() && words == self.words {
                    self.stats.dup += 1;
                    return;
                }
                let gen = self.gen_box.fetch_add(1, Ordering::Relaxed) + 1;
                self.words = words.clone();
                self.stats.lists += 1;
                let items = words
                    .into_iter()
                    .enumerate()
                    .map(|(i, t)| Candidate::new(i + 1, t))
                    .collect();
                let anchor = self
                    .window
                    .as_ref()
                    .map(WindowRect::to_json)
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let mut cl = CandidateList::new(gen, self.pinyin.clone(), items, anchor);
                if self.window.is_some() {
                    self.current = Some(cl);
                    self.publish(out);
                } else {
                    cl.pending = true;
                    self.current = Some(cl);
                    self.probe_later();
                }
            }
            WetypeEvent::Other(_) => {}
        }
    }

    pub fn close(&mut self, out: &mut Vec<SourceOut>) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(wh) = self.watcher_handle.take() {
            wh.stop();
        }
        if let Some(conn) = self.live_conn.lock().take() {
            conn.close();
        }
        for th in self.threads.drain(..) {
            let _ = th.join();
        }
        self.end(out);
        self.framers.clear();
    }
}
