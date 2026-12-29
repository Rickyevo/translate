//! Microsoft Pinyin candidate source state machine.

use super::observer;
use crate::log;
use crate::model::{
    AppEvent, Candidate, CandidateList, Foreground, SourceEvent, WindowRect,
};
use crate::wetype::source::{denied, SourceOut};
use crate::win32;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;

pub struct MsPinyinSource {
    pub replay: bool,
    pub current: Option<CandidateList>,
    pub foreground: Foreground,
    pub config: Map<String, Value>,
    pub paused: bool,
    pub composing: bool,
    pub connection: String,
    gen_box: Arc<AtomicU64>,
    shown: Option<u64>,
    words: Vec<String>,
    window: Option<WindowRect>,
    connected: bool,
    started: bool,
    lists_count: u64,
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
    watcher_handle: Option<win32::WindowEventsHandle>,
    post: Arc<dyn Fn(AppEvent) + Send + Sync>,
}

impl MsPinyinSource {
    pub fn new(
        replay: bool,
        gen_box: Arc<AtomicU64>,
        post: Arc<dyn Fn(AppEvent) + Send + Sync>,
    ) -> Self {
        let mut cfg = Map::new();
        cfg.insert("count".into(), Value::from(5));
        cfg.insert("target".into(), Value::from("en"));
        cfg.insert("denylist".into(), Value::Array(vec![]));
        MsPinyinSource {
            replay,
            current: None,
            foreground: Foreground::default(),
            config: cfg,
            paused: false,
            composing: false,
            connection: "starting".into(),
            gen_box,
            shown: None,
            words: Vec::new(),
            window: None,
            connected: false,
            started: false,
            lists_count: 0,
            stop: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
            watcher_handle: None,
            post,
        }
    }

    pub fn configure(&mut self, config: &Map<String, Value>) {
        let changed = ["target", "count", "denylist"]
            .iter()
            .any(|k| config.get(*k) != self.config.get(*k));
        self.config = config.clone();
        if changed {
            self.end_internal();
        }
        if !self.started {
            self.started = true;
            if self.replay {
                return;
            }
            let p1 = self.post.clone();
            let s1 = self.stop.clone();
            self.threads.push(
                thread::Builder::new()
                    .name("mspinyin-uia".into())
                    .spawn(move || observer::run(p1, s1))
                    .expect("spawn mspinyin-uia"),
            );

            let p2 = self.post.clone();
            let wh = win32::create_window_events_handle();
            let wh_tid = wh.clone_for_thread();
            self.watcher_handle = Some(wh);
            self.threads.push(
                thread::Builder::new()
                    .name("mspinyin-focus".into())
                    .spawn(move || {
                        let prev = Mutex::new(None::<(isize, u32, isize, bool)>);
                        win32::run_window_events(
                            &wh_tid,
                            || 0,
                            move || {
                                let fg = win32::foreground();
                                let key = (fg.hwnd, fg.pid, fg.focus, fg.password);
                                let mut g = prev.lock();
                                if g.as_ref() != Some(&key) {
                                    *g = Some(key);
                                    p2(AppEvent::Source(SourceEvent::Fg {
                                        ime: "mspinyin".into(),
                                        foreground: fg,
                                    }));
                                }
                            },
                            2000,
                        );
                    })
                    .expect("spawn mspinyin-focus"),
            );
        }
    }

    fn end_internal(&mut self) -> Option<u64> {
        self.current = None;
        self.words.clear();
        let shown = self.shown.take();
        if let Some(g) = shown {
            log::info(format!("composition end gen={g} lists={}", self.lists_count));
        }
        self.lists_count = 0;
        shown
    }

    pub fn end(&mut self, out: &mut Vec<SourceOut>) {
        if let Some(g) = self.end_internal() {
            out.push(SourceOut::End(g));
        }
    }

    pub fn set_paused(&mut self, paused: bool, out: &mut Vec<SourceOut>) {
        self.paused = paused;
        self.end(out);
        self.composing = false;
        self.window = None;
    }

    pub fn composition_visible(&self) -> bool {
        self.window.is_some()
    }

    pub fn fg_info(&self) -> Foreground {
        if self.replay {
            self.foreground.clone()
        } else {
            win32::foreground()
        }
    }

    fn input_allowed(&self) -> bool {
        !self.paused
            && self.foreground.pid != 0
            && !self.foreground.password
            && !denied(&self.foreground.exe, &self.config)
    }

    pub fn check_target(&self) -> Option<&'static str> {
        let fg = self.fg_info();
        if fg.password || denied(&fg.exe, &self.config) {
            return Some("denied");
        }
        if self.current.is_none()
            || !self.input_allowed()
            || self.window.is_none()
            || (fg.hwnd, fg.pid) != (self.foreground.hwnd, self.foreground.pid)
        {
            return Some("stale");
        }
        None
    }

    pub fn accept(&mut self, ev: SourceEvent, out: &mut Vec<SourceOut>) {
        match ev {
            SourceEvent::Connection { state, code, .. } => {
                self.connected = state == "connected";
                self.connection = state.clone();
                self.end(out);
                self.composing = false;
                self.window = None;
                out.push(SourceOut::Status { state, code });
            }
            SourceEvent::Fg { foreground, .. } => {
                let switched = (foreground.hwnd, foreground.pid)
                    != (self.foreground.hwnd, self.foreground.pid);
                self.foreground = foreground;
                if switched || !self.input_allowed() {
                    self.window = None;
                    self.end(out);
                    self.composing = false;
                }
            }
            SourceEvent::MsPy {
                texts,
                rect,
                canvas,
                foreground,
                ..
            } => {
                if !self.connected {
                    return;
                }
                let had_fg = self.foreground.hwnd != 0 || self.foreground.pid != 0;
                if had_fg
                    && (foreground.hwnd, foreground.pid)
                        != (self.foreground.hwnd, self.foreground.pid)
                {
                    self.end(out);
                    self.composing = false;
                }
                self.foreground = foreground.clone();
                let clean: Vec<String> = texts.into_iter().filter(|t| !t.is_empty()).collect();
                if clean.is_empty() || rect.is_none() || !self.input_allowed() {
                    self.window = None;
                    self.end(out);
                    self.composing = false;
                    return;
                }
                let r = rect.unwrap();
                let w = WindowRect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                    canvas: Some(canvas.unwrap_or(r)),
                    caret: foreground.caret,
                    measured: true,
                };
                let old = self.window.replace(w.clone());
                self.composing = true;
                let max_count = self
                    .config
                    .get("count")
                    .and_then(Value::as_i64)
                    .unwrap_or(5)
                    .clamp(1, 9) as usize;
                let words: Vec<String> = clean.into_iter().take(max_count).collect();
                if self.current.is_some() && words == self.words {
                    if old.as_ref() != Some(&w) {
                        let anchor = w.to_json();
                        if let Some(cl) = self.current.as_mut() {
                            cl.anchor = anchor;
                            out.push(SourceOut::List(cl.clone()));
                        }
                    }
                    return;
                }
                self.current = None;
                let gen = self.gen_box.fetch_add(1, Ordering::Relaxed) + 1;
                self.words = words.clone();
                self.lists_count += 1;
                let items = words
                    .into_iter()
                    .enumerate()
                    .map(|(i, t)| Candidate::new(i + 1, t))
                    .collect();
                let cl = CandidateList::new(gen, String::new(), items, w.to_json());
                self.shown = Some(gen);
                self.current = Some(cl.clone());
                out.push(SourceOut::List(cl));
            }
            _ => {}
        }
    }

    pub fn close(&mut self, out: &mut Vec<SourceOut>) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(wh) = self.watcher_handle.take() {
            wh.stop();
        }
        for th in self.threads.drain(..) {
            let _ = th.join();
        }
        self.end(out);
    }
}
