//! Runs the pure-Rust translation engine in-process on a background thread.
//! Uses the exact same JSON v1 message schema via `mpsc` channels (zero subprocess, zero pipes).

use crate::log;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

pub enum BackendEvent {
    Message(u64, Value),
    Exited(u64, Option<i32>),
}

pub struct Backend {
    test_mode: bool,
    source: String,
    force_live: bool,
    tx_in: Arc<Mutex<Option<Sender<Map<String, Value>>>>>,
    handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    current_epoch: Arc<AtomicU64>,
    pub pid: u32,
    pub epoch: u64,
}

impl Backend {
    pub fn new(test_mode: bool, source: String, force_live: bool) -> Self {
        Backend {
            test_mode,
            source,
            force_live,
            tx_in: Arc::new(Mutex::new(None)),
            handle: Arc::new(Mutex::new(None)),
            current_epoch: Arc::new(AtomicU64::new(0)),
            pid: std::process::id(),
            epoch: 0,
        }
    }

    pub fn start<E: From<BackendEvent> + Send + 'static>(&mut self, tx: Sender<E>) -> Result<(), String> {
        self.epoch += 1;
        let epoch = self.epoch;
        self.current_epoch.store(epoch, Ordering::SeqCst);

        let (in_tx, in_rx) = mpsc::channel::<Map<String, Value>>();
        *self.tx_in.lock() = Some(in_tx);

        let tx_out = tx.clone();
        let cur_epoch = self.current_epoch.clone();
        let on_out: Arc<dyn Fn(Value) + Send + Sync> = Arc::new(move |v| {
            let ep = cur_epoch.load(Ordering::SeqCst);
            let _ = tx_out.send(E::from(BackendEvent::Message(ep, v)));
        });
        let on_log: Arc<dyn Fn(String) + Send + Sync> = Arc::new(|line| {
            if !line.trim().is_empty() {
                log::info(format!("[engine] {line}"));
            }
        });

        let test_mode = self.test_mode;
        let source = self.source.clone();
        let force_live = self.force_live;
        let jh = std::thread::Builder::new()
            .name("engine-main".into())
            .spawn(move || {
                let code = translate_engine::run_embedded(
                    in_rx, on_out, on_log, test_mode, &source, force_live,
                );
                let _ = tx.send(E::from(BackendEvent::Exited(epoch, Some(code))));
            })
            .map_err(|e| e.to_string())?;
        *self.handle.lock() = Some(jh);
        Ok(())
    }

    pub fn send(&self, msg_type: &str, mut fields: Map<String, Value>) {
        fields.insert("v".into(), json!(1));
        fields.insert("type".into(), json!(msg_type));
        if let Some(s) = self.tx_in.lock().as_ref() {
            let _ = s.send(fields);
        }
    }

    pub fn stop(&self, wait_ms: u64) {
        self.send("shutdown", Map::from_iter([("id".to_string(), json!(0))]));
        *self.tx_in.lock() = None;
        let jh = self.handle.lock().take();
        if let Some(handle) = jh {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}
