//! Multiplexer across WeChat Input Method (WeType) and Microsoft Pinyin ("auto" | "wetype" | "mspinyin").

use crate::model::{AppEvent, CandidateList, Foreground, Scheduler, SourceEvent};
use crate::mspinyin::source::MsPinyinSource;
use crate::wetype::source::{SourceOut, WeTypeSource};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

pub enum ImeEventOut {
    List(CandidateList),
    End(u64),
    Status {
        state: String,
        code: Option<String>,
        name: String,
        all: HashMap<String, String>,
    },
}

pub struct ImeSources {
    pub replay: bool,
    pub mode: String,
    pub wetype: Option<WeTypeSource>,
    pub mspinyin: Option<MsPinyinSource>,
    pub active: Option<&'static str>,
    statuses: HashMap<&'static str, (String, Option<String>)>,
    gen_box: Arc<AtomicU64>,
    post: Arc<dyn Fn(AppEvent) + Send + Sync>,
    sched: Scheduler,
}

impl ImeSources {
    pub fn new(
        replay: bool,
        post: Arc<dyn Fn(AppEvent) + Send + Sync>,
        sched: Scheduler,
    ) -> Self {
        let gen_box = Arc::new(AtomicU64::new(0));
        let mut s = ImeSources {
            replay,
            mode: "auto".into(),
            wetype: None,
            mspinyin: None,
            active: None,
            statuses: HashMap::new(),
            gen_box,
            post,
            sched,
        };
        s.ensure(&["wetype", "mspinyin"], &mut Vec::new());
        s
    }

    fn ensure(&mut self, names: &[&str], out: &mut Vec<ImeEventOut>) {
        let want_wt = names.contains(&"wetype");
        let want_ms = names.contains(&"mspinyin");

        if !want_wt {
            if let Some(mut wt) = self.wetype.take() {
                let mut raw = Vec::new();
                if self.active == Some("wetype") {
                    wt.end(&mut raw);
                    self.active = None;
                }
                wt.close(&mut raw);
                self.statuses.remove("wetype");
                self.forward_raw("wetype", raw, out);
            }
        }
        if !want_ms {
            if let Some(mut ms) = self.mspinyin.take() {
                let mut raw = Vec::new();
                if self.active == Some("mspinyin") {
                    ms.end(&mut raw);
                    self.active = None;
                }
                ms.close(&mut raw);
                self.statuses.remove("mspinyin");
                self.forward_raw("mspinyin", raw, out);
            }
        }
        if want_wt && self.wetype.is_none() {
            self.wetype = Some(WeTypeSource::new(
                self.replay,
                self.gen_box.clone(),
                self.post.clone(),
                self.sched.clone(),
            ));
        }
        if want_ms && self.mspinyin.is_none() {
            self.mspinyin = Some(MsPinyinSource::new(
                self.replay,
                self.gen_box.clone(),
                self.post.clone(),
            ));
        }
    }

    fn forward_raw(&mut self, ime: &'static str, raw: Vec<SourceOut>, out: &mut Vec<ImeEventOut>) {
        for ev in raw {
            match ev {
                SourceOut::List(cl) => out.push(ImeEventOut::List(cl)),
                SourceOut::End(g) => out.push(ImeEventOut::End(g)),
                SourceOut::Status { state, code } => {
                    self.statuses.insert(ime, (state, code));
                    self.report(out);
                }
            }
        }
    }

    fn report(&self, out: &mut Vec<ImeEventOut>) {
        let rank = |s: &str| match s {
            "connected" => 0,
            "waiting" => 1,
            "starting" => 2,
            "failed" => 3,
            _ => 9,
        };
        let picked = if let Some(a) = self.active {
            if self.statuses.contains_key(a) {
                Some(a)
            } else {
                None
            }
        } else {
            None
        }
        .or_else(|| {
            self.statuses
                .iter()
                .min_by_key(|(_, (st, _))| rank(st))
                .map(|(&k, _)| k)
        });
        let Some(name) = picked else { return };
        let (state, code) = self.statuses[name].clone();
        let all: HashMap<String, String> = self
            .statuses
            .iter()
            .map(|(k, (st, _))| ((*k).to_string(), st.clone()))
            .collect();
        out.push(ImeEventOut::Status {
            state,
            code,
            name: name.to_string(),
            all,
        });
    }

    pub fn configure(&mut self, config: &Map<String, Value>, out: &mut Vec<ImeEventOut>) {
        let mode = config
            .get("ime")
            .and_then(Value::as_str)
            .unwrap_or("auto");
        let names: &[&str] = match mode {
            "wetype" => {
                self.mode = "wetype".into();
                &["wetype"]
            }
            "mspinyin" => {
                self.mode = "mspinyin".into();
                &["mspinyin"]
            }
            _ => {
                self.mode = "auto".into();
                &["wetype", "mspinyin"]
            }
        };
        self.ensure(names, out);
        if let Some(wt) = self.wetype.as_mut() {
            wt.configure(config);
        }
        if let Some(ms) = self.mspinyin.as_mut() {
            ms.configure(config);
        }
        self.report(out);
    }

    pub fn accept(&mut self, ev: SourceEvent, out: &mut Vec<ImeEventOut>) {
        let ime = match &ev {
            SourceEvent::Connection { ime, .. }
            | SourceEvent::Gap { ime, .. }
            | SourceEvent::Window { ime, .. }
            | SourceEvent::HideCheck { ime, .. }
            | SourceEvent::Probe { ime, .. }
            | SourceEvent::Bytes { ime, .. }
            | SourceEvent::Fg { ime, .. }
            | SourceEvent::MsPy { ime, .. } => ime.as_str(),
        };
        let mut raw = Vec::new();
        let tag: &'static str;
        let composing: bool;
        let has_current: bool;
        if ime == "mspinyin" {
            let Some(ms) = self.mspinyin.as_mut() else {
                return;
            };
            tag = "mspinyin";
            ms.accept(ev, &mut raw);
            composing = ms.composing;
            has_current = ms.current.is_some();
        } else {
            let Some(wt) = self.wetype.as_mut() else {
                return;
            };
            tag = "wetype";
            wt.accept(ev, &mut raw);
            composing = wt.composing;
            has_current = wt.current.is_some();
        }
        self.forward_raw(tag, raw, out);
        if composing && self.active != Some(tag) {
            if let Some(prev) = self.active {
                let mut prev_raw = Vec::new();
                if prev == "wetype" {
                    if let Some(wt) = self.wetype.as_mut() {
                        if wt.composing {
                            wt.end(&mut prev_raw);
                            wt.composing = false;
                        }
                    }
                    self.forward_raw("wetype", prev_raw, out);
                } else if let Some(ms) = self.mspinyin.as_mut() {
                    if ms.composing {
                        ms.end(&mut prev_raw);
                        ms.composing = false;
                    }
                    self.forward_raw("mspinyin", prev_raw, out);
                }
            }
            self.active = Some(tag);
            self.report(out);
        } else if self.active.is_none() && has_current {
            self.active = Some(tag);
        }
    }

    pub fn end(&mut self, out: &mut Vec<ImeEventOut>) {
        if let Some(wt) = self.wetype.as_mut() {
            let mut raw = Vec::new();
            wt.end(&mut raw);
            self.forward_raw("wetype", raw, out);
        }
        if let Some(ms) = self.mspinyin.as_mut() {
            let mut raw = Vec::new();
            ms.end(&mut raw);
            self.forward_raw("mspinyin", raw, out);
        }
    }

    pub fn set_paused(&mut self, paused: bool, out: &mut Vec<ImeEventOut>) {
        if let Some(wt) = self.wetype.as_mut() {
            let mut raw = Vec::new();
            wt.set_paused(paused, &mut raw);
            self.forward_raw("wetype", raw, out);
        }
        if let Some(ms) = self.mspinyin.as_mut() {
            let mut raw = Vec::new();
            ms.set_paused(paused, &mut raw);
            self.forward_raw("mspinyin", raw, out);
        }
    }

    pub fn close(&mut self, out: &mut Vec<ImeEventOut>) {
        if let Some(mut wt) = self.wetype.take() {
            let mut raw = Vec::new();
            wt.close(&mut raw);
            self.forward_raw("wetype", raw, out);
        }
        if let Some(mut ms) = self.mspinyin.take() {
            let mut raw = Vec::new();
            ms.close(&mut raw);
            self.forward_raw("mspinyin", raw, out);
        }
    }

    fn primary_kind(&self) -> Option<&'static str> {
        if let Some(a) = self.active {
            if (a == "wetype" && self.wetype.is_some()) || (a == "mspinyin" && self.mspinyin.is_some()) {
                return Some(a);
            }
        }
        if self.wetype.is_some() {
            Some("wetype")
        } else if self.mspinyin.is_some() {
            Some("mspinyin")
        } else {
            None
        }
    }

    pub fn current(&self) -> Option<&CandidateList> {
        match self.primary_kind()? {
            "wetype" => self.wetype.as_ref()?.current.as_ref(),
            _ => self.mspinyin.as_ref()?.current.as_ref(),
        }
    }

    pub fn current_mut(&mut self) -> Option<&mut CandidateList> {
        match self.primary_kind()? {
            "wetype" => self.wetype.as_mut()?.current.as_mut(),
            _ => self.mspinyin.as_mut()?.current.as_mut(),
        }
    }

    pub fn foreground(&self) -> Foreground {
        match self.primary_kind() {
            Some("wetype") => self.wetype.as_ref().unwrap().foreground.clone(),
            Some("mspinyin") => self.mspinyin.as_ref().unwrap().foreground.clone(),
            _ => Foreground::default(),
        }
    }

    pub fn composing(&self) -> bool {
        match self.primary_kind() {
            Some("wetype") => self.wetype.as_ref().unwrap().composing,
            Some("mspinyin") => self.mspinyin.as_ref().unwrap().composing,
            _ => false,
        }
    }

    pub fn connection(&self) -> &str {
        match self.primary_kind() {
            Some("wetype") => &self.wetype.as_ref().unwrap().connection,
            Some("mspinyin") => &self.mspinyin.as_ref().unwrap().connection,
            _ => "starting",
        }
    }

    pub fn wetype_epoch(&self) -> u64 {
        self.wetype.as_ref().map(|w| w.epoch).unwrap_or(0)
    }

    pub fn composition_visible(&self) -> bool {
        match self.primary_kind() {
            Some("wetype") => self.wetype.as_ref().unwrap().composition_visible(),
            Some("mspinyin") => self.mspinyin.as_ref().unwrap().composition_visible(),
            _ => false,
        }
    }

    pub fn check_target(&self) -> Option<&'static str> {
        match self.primary_kind() {
            Some("wetype") => self.wetype.as_ref().unwrap().check_target(),
            Some("mspinyin") => self.mspinyin.as_ref().unwrap().check_target(),
            _ => Some("stale"),
        }
    }

    pub fn fg_info(&self) -> Foreground {
        match self.primary_kind() {
            Some("wetype") => self.wetype.as_ref().unwrap().fg_info(),
            Some("mspinyin") => self.mspinyin.as_ref().unwrap().fg_info(),
            _ => Foreground::default(),
        }
    }
}
