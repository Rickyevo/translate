//! Microsoft Pinyin observer via native Windows UI Automation COM.
//! No injection, no keyboard hooks, reads only IME_Candidate_Window list items in TextInputHost/ChsIME.

use crate::log;
use crate::model::{AppEvent, Rect, SourceEvent};
use crate::win32;
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows::core::{implement, Result as WinResult};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationEventHandler, IUIAutomationEventHandler_Impl,
    IUIAutomationTreeWalker, TreeScope_Descendants, UIA_ControlTypePropertyId,
    UIA_ListItemControlTypeId, UIA_MenuClosedEventId, UIA_MenuOpenedEventId, UIA_NamePropertyId,
};

const CANDIDATE_WINDOW_ID: &str = "IME_Candidate_Window";
const POLL_OPEN: Duration = Duration::from_millis(40);
const POLL_IDLE: Duration = Duration::from_millis(1000);

fn is_host_process(exe: &str) -> bool {
    let low = exe.to_lowercase();
    low == "textinputhost.exe" || low == "chsime.exe"
}

fn rect_from_win(r: windows::Win32::Foundation::RECT) -> Option<Rect> {
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if w > 0 && h > 0 {
        Some(Rect {
            x: r.left,
            y: r.top,
            w,
            h,
        })
    } else {
        None
    }
}

struct SharedMenu {
    // Store raw IUnknown? Better: store HWND or marshal via CoMarshalInterThreadInterfaceInStream;
    // since this thread is COINIT_MULTITHREADED (MTA), COM pointers are freely usable across MTA threads!
    menu: Option<SendElement>,
    closed: bool,
    woken: bool,
}

struct SendElement(IUIAutomationElement);
// SAFETY: observer runs in the process-wide MTA (COINIT_MULTITHREADED).
unsafe impl Send for SendElement {}
unsafe impl Sync for SendElement {}

#[implement(IUIAutomationEventHandler)]
struct MenuHandler {
    shared: Arc<(Mutex<SharedMenu>, Condvar)>,
}

impl IUIAutomationEventHandler_Impl for MenuHandler_Impl {
    fn HandleAutomationEvent(
        &self,
        sender: windows_core::Ref<'_, IUIAutomationElement>,
        event_id: windows::Win32::UI::Accessibility::UIA_EVENT_ID,
    ) -> WinResult<()> {
        let Some(el) = sender.as_ref() else {
            return Ok(());
        };
        let Ok(auto_id) = (unsafe { el.CurrentAutomationId() }) else {
            return Ok(());
        };
        if auto_id.to_string() != CANDIDATE_WINDOW_ID {
            return Ok(());
        }
        let Ok(pid) = (unsafe { el.CurrentProcessId() }) else {
            return Ok(());
        };
        if !is_host_process(&win32::process_exe(pid as u32)) {
            return Ok(());
        }
        let (lock, cv) = &*self.shared;
        let mut g = lock.lock();
        if event_id == UIA_MenuOpenedEventId {
            g.menu = Some(SendElement(el.clone()));
            g.closed = false;
            g.woken = true;
            cv.notify_one();
        } else if event_id == UIA_MenuClosedEventId {
            g.closed = true;
            g.woken = true;
            cv.notify_one();
        }
        Ok(())
    }
}

fn snapshot(
    menu: &IUIAutomationElement,
    cond: &IUIAutomationCondition,
    cache: &IUIAutomationCacheRequest,
    walker: &IUIAutomationTreeWalker,
) -> Option<(Vec<String>, Rect, Rect)> {
    let rect = rect_from_win(unsafe { menu.CurrentBoundingRectangle().ok()? })?;
    if unsafe { menu.CurrentIsOffscreen().ok()?.as_bool() } {
        return None;
    }
    let items = unsafe { menu.FindAllBuildCache(TreeScope_Descendants, cond, cache).ok()? };
    let len = unsafe { items.Length().ok()? };
    let mut texts = Vec::new();
    for i in 0..len {
        if let Ok(el) = unsafe { items.GetElement(i) } {
            if let Ok(name) = unsafe { el.CachedName() } {
                let s = name.to_string();
                if !s.is_empty() {
                    texts.push(s);
                }
            }
        }
    }
    let canvas = unsafe { walker.GetParentElement(menu).ok() }
        .and_then(|p| unsafe { p.CurrentBoundingRectangle().ok() })
        .and_then(rect_from_win)
        .unwrap_or_else(|| rect.clone());
    Some((texts, rect, canvas))
}

pub fn run(post: Arc<dyn Fn(AppEvent) + Send + Sync>, stop: Arc<AtomicBool>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let shared = Arc::new((
        Mutex::new(SharedMenu {
            menu: None,
            closed: false,
            woken: false,
        }),
        Condvar::new(),
    ));

    let setup: WinResult<(
        IUIAutomation,
        IUIAutomationCondition,
        IUIAutomationCacheRequest,
        IUIAutomationTreeWalker,
    )> = (|| unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let root = uia.GetRootElement()?;
        let handler: IUIAutomationEventHandler = MenuHandler {
            shared: shared.clone(),
        }
        .into();
        uia.AddAutomationEventHandler(
            UIA_MenuOpenedEventId,
            &root,
            TreeScope_Descendants,
            None,
            &handler,
        )?;
        uia.AddAutomationEventHandler(
            UIA_MenuClosedEventId,
            &root,
            TreeScope_Descendants,
            None,
            &handler,
        )?;
        let val = VARIANT::from(UIA_ListItemControlTypeId.0 as i32);
        let cond = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &val)?;
        let cache = uia.CreateCacheRequest()?;
        cache.AddProperty(UIA_NamePropertyId)?;
        let walker = uia.ControlViewWalker()?;
        Ok((uia, cond, cache, walker))
    })();

    let (uia, cond, cache, walker) = match setup {
        Ok(x) => x,
        Err(_) => {
            log::info("mspinyin: UI Automation setup failed");
            post(AppEvent::Source(SourceEvent::Connection {
                ime: "mspinyin".into(),
                state: "failed".into(),
                epoch: 1,
                code: Some("uia_missing".into()),
            }));
            unsafe { CoUninitialize() };
            return;
        }
    };

    post(AppEvent::Source(SourceEvent::Connection {
        ime: "mspinyin".into(),
        state: "connected".into(),
        epoch: 1,
        code: None,
    }));

    let mut last: Option<(Vec<String>, Rect, Rect)> = None;
    while !stop.load(Ordering::Relaxed) {
        let (menu_opt, closed) = {
            let (lock, cv) = &*shared;
            let mut g = lock.lock();
            if !g.woken {
                let wait = if g.menu.is_some() { POLL_OPEN } else { POLL_IDLE };
                cv.wait_for(&mut g, wait);
            }
            g.woken = false;
            (g.menu.as_ref().map(|m| m.0.clone()), g.closed)
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Some(menu) = menu_opt else {
            continue;
        };
        let snap = if closed {
            None
        } else {
            snapshot(&menu, &cond, &cache, &walker)
        };
        match snap {
            None => {
                {
                    let (lock, _) = &*shared;
                    let mut g = lock.lock();
                    g.menu = None;
                }
                if last.is_some() {
                    last = None;
                    post(AppEvent::Source(SourceEvent::MsPy {
                        ime: "mspinyin".into(),
                        texts: vec![],
                        rect: None,
                        canvas: None,
                        foreground: win32::foreground(),
                    }));
                }
            }
            Some((texts, _, _)) if texts.is_empty() => {
                {
                    let (lock, _) = &*shared;
                    let mut g = lock.lock();
                    g.menu = None;
                }
                if last.is_some() {
                    last = None;
                    post(AppEvent::Source(SourceEvent::MsPy {
                        ime: "mspinyin".into(),
                        texts: vec![],
                        rect: None,
                        canvas: None,
                        foreground: win32::foreground(),
                    }));
                }
            }
            Some(s) => {
                if last.as_ref() != Some(&s) {
                    last = Some(s.clone());
                    post(AppEvent::Source(SourceEvent::MsPy {
                        ime: "mspinyin".into(),
                        texts: s.0,
                        rect: Some(s.1),
                        canvas: Some(s.2),
                        foreground: win32::foreground(),
                    }));
                }
            }
        }
    }

    unsafe {
        let _ = uia.RemoveAllEventHandlers();
        CoUninitialize();
    }
    let _ = thread::yield_now();
}
