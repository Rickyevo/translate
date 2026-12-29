//! On-demand Settings window subprocess (`Translate.exe --settings`) over JSON Lines on stdio.
//! Uses 0 MB RAM while typing; destroyed cleanly when closed.

use crate::log;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::Arc;

pub enum SettingsEvent {
    Message(Value),
    Exited,
}

pub struct SettingsProc {
    exe: PathBuf,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Option<Child>>>,
}

impl SettingsProc {
    pub fn new(exe: PathBuf) -> Self {
        SettingsProc {
            exe,
            stdin: Arc::new(Mutex::new(None)),
            child: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_open(&self) -> bool {
        self.child.lock().is_some()
    }

    pub fn open<E: From<SettingsEvent> + Send + 'static>(
        &self,
        page: Option<&str>,
        user_data: Option<&std::path::Path>,
        tx: Sender<E>,
    ) -> Result<(), String> {
        if self.is_open() {
            let mut f = Map::new();
            f.insert("type".into(), json!("focus"));
            if let Some(p) = page {
                f.insert("page".into(), json!(p));
            }
            self.send(Value::Object(f));
            return Ok(());
        }
        if !self.exe.is_file() {
            return Err("Translate.exe not found".into());
        }
        let mut cmd = Command::new(&self.exe);
        cmd.arg("--settings");
        if let Some(p) = page {
            cmd.arg(format!("--page={p}"));
        }
        if let Some(ud) = user_data {
            cmd.arg(format!("--user-data-dir={}", ud.to_string_lossy()));
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        *self.stdin.lock() = child.stdin.take();
        *self.child.lock() = Some(child);

        let tx_out = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(t) {
                    if tx_out.send(E::from(SettingsEvent::Message(v))).is_err() {
                        break;
                    }
                }
            }
        });
        std::thread::spawn(move || {
            for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !l.trim().is_empty() {
                    log::info(format!("[settings] {l}"));
                }
            }
        });
        let child_arc = self.child.clone();
        let stdin_arc = self.stdin.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(150));
                let mut g = child_arc.lock();
                match g.as_mut().map(|c| c.try_wait()) {
                    Some(Ok(Some(_))) | Some(Err(_)) | None => {
                        *g = None;
                        *stdin_arc.lock() = None;
                        break;
                    }
                    Some(Ok(None)) => {}
                }
            }
            let _ = tx.send(E::from(SettingsEvent::Exited));
        });
        Ok(())
    }

    pub fn send(&self, msg: Value) {
        let Ok(mut line) = serde_json::to_string(&msg) else {
            return;
        };
        line.push('\n');
        if let Some(s) = self.stdin.lock().as_mut() {
            let _ = s.write_all(line.as_bytes()).and_then(|_| s.flush());
        }
    }

    pub fn close(&self) {
        self.send(json!({"type": "close"}));
        *self.stdin.lock() = None;
        if let Some(c) = self.child.lock().as_mut() {
            let _ = c.kill();
        }
    }
}
