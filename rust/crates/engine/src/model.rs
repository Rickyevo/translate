//! Core candidate types, sample fixture lists, simulated source/translator, and shared timer scheduler.

use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const SIM_MARK: &str = "[sim] ";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Foreground {
    pub hwnd: isize,
    pub pid: u32,
    pub exe: String,
    pub focus: isize,
    pub password: bool,
    pub caret: Option<Rect>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub canvas: Option<Rect>,
    pub caret: Option<Rect>,
    pub measured: bool,
}

impl WindowRect {
    pub fn to_json(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("x".into(), Value::from(self.x));
        m.insert("y".into(), Value::from(self.y));
        m.insert("w".into(), Value::from(self.w));
        m.insert("h".into(), Value::from(self.h));
        if let Some(c) = &self.canvas {
            m.insert(
                "canvas".into(),
                serde_json::json!({"x": c.x, "y": c.y, "w": c.w, "h": c.h}),
            );
        }
        if let Some(c) = &self.caret {
            m.insert(
                "caret".into(),
                serde_json::json!({"x": c.x, "y": c.y, "w": c.w, "h": c.h}),
            );
        }
        m.insert("measured".into(), Value::from(self.measured));
        Value::Object(m)
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let x = obj.get("x")?.as_i64()? as i32;
        let y = obj.get("y")?.as_i64()? as i32;
        let w = obj.get("w")?.as_i64()? as i32;
        let h = obj.get("h")?.as_i64()? as i32;
        let canvas = obj.get("canvas").and_then(parse_rect);
        let caret = obj.get("caret").and_then(parse_rect);
        let measured = obj.get("measured").and_then(Value::as_bool).unwrap_or(true);
        Some(WindowRect {
            x,
            y,
            w,
            h,
            canvas,
            caret,
            measured,
        })
    }
}

pub fn parse_rect(v: &Value) -> Option<Rect> {
    let o = v.as_object()?;
    Some(Rect {
        x: o.get("x")?.as_i64()? as i32,
        y: o.get("y")?.as_i64()? as i32,
        w: o.get("w")?.as_i64()? as i32,
        h: o.get("h")?.as_i64()? as i32,
    })
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub n: usize,
    pub text: String,
    pub translation: Option<String>,
    pub state: String,          // loading | done | failed | noEntry
    pub source: Option<String>, // cache | dict | ai | sim
    pub reason: Option<String>,
}

impl Candidate {
    pub fn new(n: usize, text: String) -> Self {
        Candidate {
            n,
            text,
            translation: None,
            state: "loading".to_string(),
            source: None,
            reason: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CandidateList {
    pub gen: u64,
    pub pinyin: String,
    pub items: Vec<Candidate>,
    pub anchor: Value,
    pub pending: bool,
}

impl CandidateList {
    pub fn new(gen: u64, pinyin: String, items: Vec<Candidate>, anchor: Value) -> Self {
        CandidateList {
            gen,
            pinyin,
            items,
            anchor,
            pending: false,
        }
    }
}

pub fn sample_list(scenario: &str) -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    match scenario {
        "sentence" => vec![
            (
                "我们明天下午三点在会议室讨论这个问题请大家提前准备好上周的数据",
                "We'll discuss this in the meeting room at 3 p.m. tomorrow — please have last week's figures ready beforehand.",
                "明日の午後3時に会議室でこの件について話し合います。事前に先週のデータを準備しておいてください。",
                "내일 오후 3시에 회의실에서 이 문제를 논의하겠습니다. 미리 지난주 데이터를 준비해 주세요.",
            ),
            (
                "我们明天下午三点",
                "We, at 3 p.m. tomorrow",
                "私たちは明日の午後3時に",
                "우리는 내일 오후 3시에",
            ),
            ("我们明天", "We, tomorrow", "私たちは明日", "우리는 내일"),
            ("我们", "we", "私たち", "우리"),
            ("我", "I", "私", "나"),
        ],
        "unicode" => vec![
            ("你好", "Hello — naïve café ✓ 😀", "こんにちは", "안녕하세요"),
            ("谢谢", "Thanks", "ありがとう", "감사합니다"),
            ("再见", "Goodbye", "さようなら", "안녕히 가세요"),
        ],
        _ => vec![
            ("时间", "time", "時間", "시간"),
            ("事件", "event", "出来事", "사건"),
            ("实践", "practice", "実践", "실천"),
            ("世间", "the world", "世の中", "세상"),
            ("试剑", "test a sword", "試し斬り", "칼을 시험하다"),
        ],
    }
}

pub fn simulate(text: &str, target: &str) -> String {
    for scen in ["short", "sentence", "unicode"] {
        for (zh, en, ja, ko) in sample_list(scen) {
            if zh == text {
                let tr = match target {
                    "ja" => ja,
                    "ko" => ko,
                    _ => en,
                };
                return format!("{SIM_MARK}{tr}");
            }
        }
    }
    format!("{SIM_MARK}{text}")
}

/// Events placed on the single backend dispatch queue.
pub enum AppEvent {
    Host(serde_json::Map<String, Value>),
    Eof,
    Source(SourceEvent),
    SimTranslation { gen: u64, n: usize, text: String },
    SimFixtureTranslation { gen: u64, n: usize, text: String },
    SvcFlush { gen: u64, target: String },
    SvcResult(crate::translate::pipeline::ServiceResult),
    SvcHedge { job: crate::translate::pipeline::ServiceJob },
    CacheSave,
}

#[derive(Clone)]
pub enum SourceEvent {
    Connection {
        ime: String,
        state: String,
        epoch: u64,
        code: Option<String>,
    },
    Gap {
        ime: String,
        epoch: u64,
        ack: Option<Arc<dyn Fn() + Send + Sync>>,
    },
    Window {
        ime: String,
        rect: Option<WindowRect>,
        foreground: Foreground,
        error: bool,
    },
    HideCheck {
        ime: String,
        token: u64,
    },
    Probe {
        ime: String,
    },
    Bytes {
        ime: String,
        epoch: u64,
        handle: String,
        data: Vec<u8>,
        ack: Option<Arc<dyn Fn() + Send + Sync>>,
    },
    Fg {
        ime: String,
        foreground: Foreground,
    },
    MsPy {
        ime: String,
        texts: Vec<String>,
        rect: Option<Rect>,
        canvas: Option<Rect>,
        foreground: Foreground,
    },
}

// SAFETY: only Send+Sync fields
impl std::fmt::Debug for AppEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AppEvent")
    }
}

struct ScheduledItem {
    at: Instant,
    seq: u64,
    event: AppEvent,
}

impl PartialEq for ScheduledItem {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at && self.seq == other.seq
    }
}
impl Eq for ScheduledItem {}
impl PartialOrd for ScheduledItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for ScheduledItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .at
            .cmp(&self.at)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct SchedState {
    heap: BinaryHeap<ScheduledItem>,
    seq: u64,
    closed: bool,
}

/// Single background timer thread for all delayed events (debounce, hedge, cache save, sim translations).
#[derive(Clone)]
pub struct Scheduler {
    inner: Arc<(Mutex<SchedState>, Condvar)>,
}

impl Scheduler {
    pub fn new(post: Arc<dyn Fn(AppEvent) + Send + Sync>) -> Self {
        let inner = Arc::new((
            Mutex::new(SchedState {
                heap: BinaryHeap::new(),
                seq: 0,
                closed: false,
            }),
            Condvar::new(),
        ));
        let inner_bg = inner.clone();
        thread::Builder::new()
            .name("scheduler".into())
            .spawn(move || {
                loop {
                    let event = {
                        let (lock, cv) = &*inner_bg;
                        let mut st = lock.lock();
                        loop {
                            if st.closed {
                                return;
                            }
                            match st.heap.peek() {
                                None => {
                                    cv.wait(&mut st);
                                }
                                Some(top) => {
                                    let top_at = top.at;
                                    let now = Instant::now();
                                    if top_at <= now {
                                        break st.heap.pop().unwrap().event;
                                    }
                                    cv.wait_for(&mut st, top_at - now);
                                }
                            }
                        }
                    };
                    post(event);
                }
            })
            .expect("spawn scheduler");
        Scheduler { inner }
    }

    pub fn at(&self, delay: Duration, event: AppEvent) {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock();
        let seq = st.seq;
        st.seq += 1;
        st.heap.push(ScheduledItem {
            at: Instant::now() + delay,
            seq,
            event,
        });
        cv.notify_one();
    }

    pub fn close(&self) {
        let (lock, cv) = &*self.inner;
        let mut st = lock.lock();
        st.closed = true;
        cv.notify_all();
    }
}

/// Simulated translation provider for replay mode (no network, visibly prefixed with `[sim] `).
pub struct SimTranslator {
    sched: Scheduler,
    pub latency_ms: u64,
    pub step_ms: u64,
}

impl SimTranslator {
    pub fn new(sched: Scheduler) -> Self {
        SimTranslator {
            sched,
            latency_ms: 60,
            step_ms: 20,
        }
    }

    pub fn request(&self, gen: u64, items: &[Candidate], target: &str) {
        for (i, item) in items.iter().enumerate() {
            let delay = Duration::from_millis(self.latency_ms + self.step_ms * i as u64);
            self.sched.at(
                delay,
                AppEvent::SimTranslation {
                    gen,
                    n: item.n,
                    text: simulate(&item.text, target),
                },
            );
        }
    }
}

/// Simulated candidate source for `--test` fixture mode.
pub struct SimSource {
    gen: u64,
    pub current: Option<CandidateList>,
    sched: Scheduler,
}

impl SimSource {
    pub fn new(sched: Scheduler) -> Self {
        SimSource {
            gen: 0,
            current: None,
            sched,
        }
    }

    pub fn compose(
        &mut self,
        scenario: &str,
        pinyin: &str,
        anchor: Value,
        target: &str,
        latency_ms: u64,
        count: usize,
    ) -> CandidateList {
        let data = sample_list(scenario);
        let take = count.min(data.len());
        self.gen += 1;
        let gen = self.gen;
        let items: Vec<Candidate> = data[..take]
            .iter()
            .enumerate()
            .map(|(i, (zh, _, _, _))| Candidate::new(i + 1, (*zh).to_string()))
            .collect();
        let cl = CandidateList::new(gen, pinyin.to_string(), items, anchor);
        self.current = Some(cl.clone());
        for (i, (_, en, ja, ko)) in data[..take].iter().enumerate() {
            let text = match target {
                "ja" => *ja,
                "ko" => *ko,
                _ => *en,
            }
            .to_string();
            let delay = Duration::from_millis(latency_ms + 25 * i as u64);
            self.sched.at(
                delay,
                AppEvent::SimFixtureTranslation {
                    gen,
                    n: i + 1,
                    text,
                },
            );
        }
        cl
    }

    pub fn apply_translation(&mut self, gen: u64, n: usize, text: String) -> Option<Candidate> {
        let cl = self.current.as_mut()?;
        if cl.gen != gen || n == 0 || n > cl.items.len() {
            return None;
        }
        let item = &mut cl.items[n - 1];
        item.translation = Some(text);
        item.state = "done".to_string();
        Some(item.clone())
    }

    pub fn end(&mut self) -> Option<u64> {
        self.current.take().map(|cl| cl.gen)
    }
}
