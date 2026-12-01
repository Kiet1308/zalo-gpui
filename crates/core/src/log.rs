//! Diagnostic log: which call failed and with what code. Never parameters, message text, cookies or tokens.

use std::{
    fs::File,
    io::{Seek, Write},
    path::Path,
    sync::Mutex,
};

static FILE: Mutex<Option<File>> = Mutex::new(None);
const LIMIT: u64 = 512 << 10;

/// Keeps the previous run's log next to the new one.
pub fn open(dir: &Path) {
    let path = dir.join("zalo.log");
    let _ = std::fs::rename(&path, dir.join("zalo.old.log"));
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = File::create(path).ok();
}

pub fn write(line: impl std::fmt::Display) {
    let mut slot = FILE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(f) = slot.as_mut() else { return };
    let secs = crate::now_ms() / 1000;
    // A full disk must not take the app down over a log line.
    let _ = writeln!(f, "{:02}:{:02}:{:02}Z {line}", secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if f.stream_position().is_ok_and(|p| p > LIMIT) {
        let _ = f.set_len(0).and_then(|_| f.rewind());
    }
}
