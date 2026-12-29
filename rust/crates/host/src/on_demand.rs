//! Reusable on-demand subprocess manager for secondary Slint windows
//! (`--popup`, `--vocab`, `--ocr`) over JSON Lines stdio.
//! Destroyed cleanly when closed so background idle memory stays unchanged.

use crate::log;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub enum ToolEvent {
    Message(&'static str, Value),
    Exited(&'static str),
}

pub struct ToolProc {
    tag: &'static str,
    flag: &'static str,
    exe: PathBuf,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    child: Arc<Mutex<Option<Child>>>,
}

impl ToolProc {
    pub fn new(tag: &'static str, flag: &'static str, exe: PathBuf) -> Self {
        Self {
            tag,
            flag,
            exe,
            stdin: Arc::new(Mutex::new(None)),
            child: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_open(&self) -> bool {
        self.child.lock().is_some()
    }

    pub fn ensure_open_args<E: From<ToolEvent> + Send + 'static>(
        &self,
        extra_args: &[String],
        init_msg: Option<Value>,
        tx: Sender<E>,
    ) -> Result<(), String> {
        if self.is_open() {
            if let Some(m) = init_msg {
                self.send(m);
            } else {
                self.send(json!({"type": "focus"}));
            }
            return Ok(());
        }
        if !self.exe.is_file() {
            return Err("Translate.exe not found".into());
        }
        let mut cmd = Command::new(&self.exe);
        cmd.arg(self.flag);
        for a in extra_args {
            cmd.arg(a);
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

        let tag = self.tag;
        let tx_out = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let t = line.trim();
                if t.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<Value>(t) {
                    if tx_out.send(E::from(ToolEvent::Message(tag, v))).is_err() {
                        break;
                    }
                }
            }
        });
        let tag_err = self.tag;
        std::thread::spawn(move || {
            for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !l.trim().is_empty() {
                    log::info(format!("[{tag_err}] {l}"));
                }
            }
        });
        let child_arc = self.child.clone();
        let stdin_arc = self.stdin.clone();
        let tag_ex = self.tag;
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
            let _ = tx.send(E::from(ToolEvent::Exited(tag_ex)));
        });

        if let Some(m) = init_msg {
            self.send(m);
        }
        Ok(())
    }

    pub fn ensure_open<E: From<ToolEvent> + Send + 'static>(
        &self,
        init_msg: Option<Value>,
        tx: Sender<E>,
    ) -> Result<(), String> {
        self.ensure_open_args(&[], init_msg, tx)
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
