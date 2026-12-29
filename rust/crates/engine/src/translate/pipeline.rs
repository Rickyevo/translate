//! Translation pipeline: cache -> local dictionary -> debounced/hedged translation service.

use super::cache::Cache;
use super::dictionary::Dictionary;
use super::providers::{self, ServiceConfig};
use super::secrets;
use crate::log;
use crate::model::{AppEvent, Candidate, CandidateList, Scheduler};
use parking_lot::{Condvar, Mutex};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const HEDGE_S: f64 = 3.0;
const DEBOUNCE_MS: u64 = 250;

#[derive(Debug, Clone)]
pub struct ServiceJob {
    pub id: u64,
    pub gen: u64,
    pub texts: BTreeMap<usize, String>,
    pub target: String,
    pub svc: ServiceConfig,
    pub key: String,
    pub timeout: f64,
    pub hedge: bool,
}

#[derive(Debug, Clone)]
pub struct ServiceResult {
    pub job: ServiceJob,
    pub skipped: bool,
    pub out: BTreeMap<usize, String>,
    pub error: Option<String>,
    pub status: u16,
    pub conn: String,
    pub ms: u64,
}

enum WorkerTask {
    Warm(ServiceConfig),
    Run(ServiceJob),
    Stop,
}

struct JobQueue {
    items: VecDeque<WorkerTask>,
}

pub struct Pipeline {
    sched: Scheduler,
    pub dictionary: Dictionary,
    pub cache: Cache,
    config: Map<String, Value>,
    pub svc: ServiceConfig,
    state: String,
    has_key: bool,
    latest: Arc<AtomicU64>,
    warm_sent: bool,
    pending: HashMap<u64, BTreeMap<usize, String>>,
    inflight: HashMap<String, HashSet<String>>,
    queue: Arc<(Mutex<JobQueue>, Condvar)>,
    save_due: bool,
    job_id: u64,
    open: Arc<Mutex<HashMap<u64, usize>>>,
}

impl Pipeline {
    pub fn new(sched: Scheduler, post: Arc<dyn Fn(AppEvent) + Send + Sync>) -> Self {
        let queue = Arc::new((
            Mutex::new(JobQueue {
                items: VecDeque::new(),
            }),
            Condvar::new(),
        ));
        let latest = Arc::new(AtomicU64::new(0));
        let open = Arc::new(Mutex::new(HashMap::<u64, usize>::new()));

        for i in 0..3 {
            let q = queue.clone();
            let p = post.clone();
            let lat = latest.clone();
            let op = open.clone();
            thread::Builder::new()
                .name(format!("translate-{i}"))
                .spawn(move || loop {
                    let task = {
                        let (lock, cv) = &*q;
                        let mut g = lock.lock();
                        while g.items.is_empty() {
                            cv.wait(&mut g);
                        }
                        g.items.pop_front().unwrap()
                    };
                    match task {
                        WorkerTask::Stop => return,
                        WorkerTask::Warm(svc) => {
                            let _ = providers::warm(&svc);
                        }
                        WorkerTask::Run(mut job) => {
                            if job.hedge && !op.lock().contains_key(&job.id) {
                                continue;
                            }
                            if !job.hedge
                                && job.gen < lat.load(Ordering::Relaxed)
                                && job.texts.len() > 1
                            {
                                job.key.clear();
                                p(AppEvent::SvcResult(ServiceResult {
                                    job,
                                    skipped: true,
                                    out: BTreeMap::new(),
                                    error: None,
                                    status: 0,
                                    conn: String::new(),
                                    ms: 0,
                                }));
                                continue;
                            }
                            let t0 = Instant::now();
                            let res = providers::translate(
                                &job.svc,
                                &job.key,
                                &job.texts,
                                &job.target,
                                job.timeout,
                                job.hedge,
                            );
                            let ms = t0.elapsed().as_millis() as u64;
                            job.key.clear();
                            match res {
                                Ok(out) => {
                                    p(AppEvent::SvcResult(ServiceResult {
                                        job,
                                        skipped: false,
                                        out,
                                        error: None,
                                        status: 200,
                                        conn: String::new(),
                                        ms,
                                    }));
                                }
                                Err(e) => {
                                    if e.kind == "timeout" {
                                        providers::new_session();
                                    }
                                    p(AppEvent::SvcResult(ServiceResult {
                                        job,
                                        skipped: false,
                                        out: BTreeMap::new(),
                                        error: Some(e.kind),
                                        status: e.status,
                                        conn: e.conn,
                                        ms,
                                    }));
                                }
                            }
                        }
                    }
                })
                .expect("spawn translate worker");
        }

        Pipeline {
            sched,
            dictionary: Dictionary::new(),
            cache: Cache::new(),
            config: Map::new(),
            svc: providers::resolve(&Map::new()),
            state: String::new(),
            has_key: false,
            latest,
            warm_sent: false,
            pending: HashMap::new(),
            inflight: HashMap::new(),
            queue,
            save_due: false,
            job_id: 0,
            open,
        }
    }

    fn enqueue(&self, task: WorkerTask) {
        let (lock, cv) = &*self.queue;
        lock.lock().items.push_back(task);
        cv.notify_one();
    }

    pub fn configure(&mut self, config: &Map<String, Value>) -> Option<String> {
        self.config = config.clone();
        let pid = config
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("openai");
        let mut svc_map = config
            .get("services")
            .and_then(Value::as_object)
            .and_then(|s| s.get(pid))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        svc_map.insert("provider".into(), Value::String(pid.to_string()));
        self.svc = providers::resolve(&svc_map);
        self.svc.json_mode = config
            .get("jsonMode")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if let Some(dir) = config.get("dataDir").and_then(Value::as_str) {
            if !dir.is_empty() {
                self.cache.open(dir);
            }
        }
        self.has_key = secrets::has_key(&self.svc.provider);
        self.set_state(self.baseline_state())
    }

    fn baseline_state(&self) -> String {
        if self
            .config
            .get("localOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return "localOnly".into();
        }
        if self.svc.endpoint.is_empty() || self.svc.model.is_empty() {
            return "noService".into();
        }
        if providers::needs_key(&self.svc) && !self.has_key {
            return "noService".into();
        }
        if self.state.is_empty() || self.state == "noService" || self.state == "localOnly" {
            "ok".into()
        } else {
            self.state.clone()
        }
    }

    fn set_state(&mut self, state: String) -> Option<String> {
        if state != self.state {
            self.state = state.clone();
            Some(state)
        } else {
            None
        }
    }

    pub fn key_changed(&mut self) -> Option<String> {
        self.has_key = secrets::has_key(&self.svc.provider);
        self.state.clear();
        self.set_state(self.baseline_state())
    }

    /// Returns `(deliveries, optional_new_service_state)`.
    pub fn request(
        &mut self,
        gen: u64,
        items: &[Candidate],
        target: &str,
    ) -> (Vec<(u64, usize, &'static str, Option<String>, Option<&'static str>, Option<&'static str>)>, Option<String>) {
        self.latest.store(gen, Ordering::Relaxed);
        let mut waiting = BTreeMap::new();
        let mut provisional = BTreeMap::new();
        let mut deliveries = Vec::new();
        let local_dict = self
            .config
            .get("localDict")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        for it in items {
            if let Some(hit) = self.cache.get_lru(target, &it.text) {
                deliveries.push((gen, it.n, "done", Some(hit), Some("cache"), None));
                continue;
            }
            if local_dict && target == "en" {
                if let Some(g) = self.dictionary.lookup(&it.text) {
                    deliveries.push((gen, it.n, "done", Some(g), Some("dict"), None));
                    provisional.insert(it.n, it.text.clone());
                    continue;
                }
            }
            waiting.insert(it.n, it.text.clone());
        }

        let baseline = self.baseline_state();
        if baseline != "localOnly" && baseline != "noService" {
            for (n, t) in provisional {
                waiting.insert(n, t);
            }
        }
        if waiting.is_empty() {
            return (deliveries, None);
        }
        if baseline == "localOnly" || baseline == "noService" {
            let st_change = self.set_state(baseline);
            let reason = if target != "en" && local_dict {
                "noEntryLang"
            } else {
                "noEntry"
            };
            for n in waiting.keys() {
                deliveries.push((gen, *n, "noEntry", None, None, Some(reason)));
            }
            return (deliveries, st_change);
        }
        let busy = self.inflight.get(target);
        let rest: BTreeMap<usize, String> = waiting
            .into_iter()
            .filter(|(_, t)| busy.map(|s| !s.contains(t)).unwrap_or(true))
            .collect();
        if !rest.is_empty() && !self.warm_sent {
            self.warm_sent = true;
            self.enqueue(WorkerTask::Warm(self.svc.clone()));
        }
        if !rest.is_empty() {
            self.pending.insert(gen, rest);
            self.sched.at(
                Duration::from_millis(DEBOUNCE_MS),
                AppEvent::SvcFlush {
                    gen,
                    target: target.to_string(),
                },
            );
        }
        (deliveries, None)
    }

    pub fn retry(&mut self, gen: u64, n: usize, text: &str, target: &str) {
        let prev = self.latest.load(Ordering::Relaxed);
        if gen > prev {
            self.latest.store(gen, Ordering::Relaxed);
        }
        let mut texts = BTreeMap::new();
        texts.insert(n, text.to_string());
        self.submit(gen, texts, target);
    }

    fn submit(&mut self, gen: u64, texts: BTreeMap<usize, String>, target: &str) {
        let entry = self.inflight.entry(target.to_string()).or_default();
        for t in texts.values() {
            entry.insert(t.clone());
        }
        let key = if providers::needs_key(&self.svc) {
            secrets::get_key(&self.svc.provider)
        } else {
            String::new()
        };
        let timeout = self
            .config
            .get("timeout")
            .and_then(Value::as_f64)
            .filter(|&v| v > 0.0)
            .unwrap_or(8.0);
        self.job_id += 1;
        let id = self.job_id;
        self.open.lock().insert(id, 1);
        let job = ServiceJob {
            id,
            gen,
            texts,
            target: target.to_string(),
            svc: self.svc.clone(),
            key,
            timeout,
            hedge: false,
        };
        let mut hedge_job = job.clone();
        hedge_job.key.clear();
        self.enqueue(WorkerTask::Run(job));
        self.sched.at(
            Duration::from_secs_f64(HEDGE_S),
            AppEvent::SvcHedge { job: hedge_job },
        );
    }

    pub fn on_flush(&mut self, gen: u64, target: &str) {
        let texts = self.pending.remove(&gen);
        let latest = self.latest.load(Ordering::Relaxed);
        if let Some(t) = texts {
            if gen == latest && !t.is_empty() {
                self.submit(gen, t, target);
            }
        }
        self.pending.retain(|&g, _| g >= latest);
    }

    pub fn on_hedge(&mut self, mut job: ServiceJob) {
        let latest = self.latest.load(Ordering::Relaxed);
        if job.gen != latest {
            return;
        }
        {
            let mut open = self.open.lock();
            if open.get(&job.id).copied() != Some(1) {
                return;
            }
            open.insert(job.id, 2);
        }
        job.key = if providers::needs_key(&job.svc) {
            secrets::get_key(&job.svc.provider)
        } else {
            String::new()
        };
        job.hedge = true;
        self.enqueue(WorkerTask::Run(job));
    }

    pub fn on_cache_save(&mut self) {
        self.save_due = false;
        if self.cache.save().is_err() {
            log::error("cache save failed");
        }
    }

    /// Handles a completed service result. Returns `(deliveries, optional_new_service_state)`.
    pub fn on_result(
        &mut self,
        res: ServiceResult,
        current: Option<&CandidateList>,
    ) -> (Vec<(u64, usize, &'static str, Option<String>, Option<&'static str>, Option<&'static str>)>, Option<String>) {
        let job = res.job;
        let target = job.target.clone();
        let texts = job.texts;
        let mut deliveries = Vec::new();

        if res.skipped {
            self.open.lock().remove(&job.id);
        } else {
            let mut open = self.open.lock();
            match open.get(&job.id).copied() {
                None => {
                    drop(open);
                    for (n, t) in &texts {
                        if let Some(tr) = res.out.get(n) {
                            let dict = &mut self.dictionary;
                            self.cache.put(&target, t, tr, |w| dict.is_headword(w));
                        }
                    }
                    return (deliveries, None);
                }
                Some(left) if res.error.is_some() && left > 1 => {
                    open.insert(job.id, left - 1);
                    return (deliveries, None);
                }
                Some(_) => {
                    open.remove(&job.id);
                }
            }
        }

        if let Some(set) = self.inflight.get_mut(&target) {
            for t in texts.values() {
                set.remove(t);
            }
        }

        let latest = self.latest.load(Ordering::Relaxed);
        if res.skipped {
            if let Some(cl) = current {
                if cl.gen == latest {
                    let text_set: HashSet<&String> = texts.values().collect();
                    let again: BTreeMap<usize, String> = cl
                        .items
                        .iter()
                        .filter(|it| it.state == "loading" && text_set.contains(&it.text))
                        .map(|it| (it.n, it.text.clone()))
                        .collect();
                    if !again.is_empty() {
                        self.submit(cl.gen, again, &target);
                    }
                }
            }
            return (deliveries, None);
        }

        if let Some(kind) = res.error {
            log::info(format!(
                "service error kind={kind} status={} items={} ms={} conn={} hedge={}",
                res.status,
                texts.len(),
                res.ms,
                res.conn,
                job.hedge
            ));
            let new_state = match kind.as_str() {
                "network" | "timeout" => "offline",
                "auth" => "auth",
                _ => "failed",
            };
            let st_change = self.set_state(new_state.into());
            let reason: &'static str = match kind.as_str() {
                "timeout" => "timeout",
                "network" => "network",
                "auth" => "auth",
                "rate" => "rate",
                "http" => "http",
                "notFound" => "http",
                "badUrl" => "network",
                "parse" => "parse",
                "refused" => "refused",
                _ => "internal",
            };
            if let Some(cl) = current {
                let text_set: HashSet<&String> = texts.values().collect();
                for it in &cl.items {
                    if it.state == "loading" && text_set.contains(&it.text) {
                        deliveries.push((cl.gen, it.n, "failed", None, None, Some(reason)));
                    }
                }
            }
            return (deliveries, st_change);
        }

        self.warm_sent = false;
        log::info(format!(
            "service ok items={} translated={} ms={} hedge={}",
            texts.len(),
            res.out.len(),
            res.ms,
            job.hedge
        ));
        let st_change = self.set_state("ok".into());
        let mut by_text = HashMap::new();
        for (n, t) in &texts {
            if let Some(tr) = res.out.get(n) {
                by_text.insert(t.clone(), tr.clone());
                let dict = &mut self.dictionary;
                self.cache.put(&target, t, tr, |w| dict.is_headword(w));
            }
        }
        if self.cache.dirty() && !self.save_due {
            self.save_due = true;
            self.sched.at(Duration::from_secs(5), AppEvent::CacheSave);
        }
        if let Some(cl) = current {
            let text_set: HashSet<&String> = texts.values().collect();
            for it in &cl.items {
                if !text_set.contains(&it.text) {
                    continue;
                }
                let tr = by_text.get(&it.text).cloned();
                if it.state == "loading" {
                    if let Some(tr_val) = tr {
                        deliveries.push((cl.gen, it.n, "done", Some(tr_val), Some("ai"), None));
                    } else {
                        deliveries.push((cl.gen, it.n, "failed", None, None, Some("parse")));
                    }
                } else if it.source.as_deref() == Some("dict") {
                    if let Some(tr_val) = tr {
                        if it.translation.as_deref() != Some(tr_val.as_str()) {
                            deliveries.push((cl.gen, it.n, "done", Some(tr_val), Some("ai"), None));
                        }
                    }
                }
            }
        }
        (deliveries, st_change)
    }

    pub fn close(&mut self) {
        for _ in 0..3 {
            self.enqueue(WorkerTask::Stop);
        }
        let _ = self.cache.save();
        self.dictionary.close();
    }
}
