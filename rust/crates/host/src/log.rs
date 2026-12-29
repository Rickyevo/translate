//! Rotating diagnostic log in %APPDATA%\Translate\logs (capped at 1 MiB, one rotation).

use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_BYTES: u64 = 1 << 20;

static LOG_FILE: OnceCell<Mutex<PathBuf>> = OnceCell::new();

pub fn init(user_data: &Path) {
    let dir = user_data.join("logs");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("translate.log");
    let _ = LOG_FILE.set(Mutex::new(path));
}

fn write_line(level: &str, msg: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() % 86_400;
    let line = format!(
        "{:02}:{:02}:{:02}.{:03} {level} host: {msg}\n",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60,
        now.subsec_millis()
    );
    let Some(cell) = LOG_FILE.get() else {
        return;
    };
    let path = cell.lock();
    if let Ok(meta) = fs::metadata(&*path) {
        if meta.len() > MAX_BYTES {
            let rotated = path.with_extension("log.1");
            let _ = fs::rename(&*path, rotated);
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&*path) {
        let _ = f.write_all(line.as_bytes());
    }
}

pub fn info(msg: impl AsRef<str>) {
    write_line("I", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    write_line("W", msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    write_line("E", msg.as_ref());
}
