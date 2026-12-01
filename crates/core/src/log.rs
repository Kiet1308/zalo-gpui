//! Diagnostic log: which call failed and with what code. Never parameters, message text, cookies or tokens.

use std::{
    fs::File,
    io::{Seek, SeekFrom, Write},
    path::Path,
    sync::Mutex,
};

static FILE: Mutex<Option<File>> = Mutex::new(None);
const LIMIT: u64 = 512 << 10;

/// Goes on after the previous runs, until that is a lot.
pub fn open(dir: &Path) {
    let path = dir.join("zalo.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LIMIT / 2) {
        let _ = std::fs::rename(&path, dir.join("zalo.old.log"));
    }
    let file = File::options().write(true).create(true).truncate(false).open(path);
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = file.and_then(|mut f| f.seek(SeekFrom::End(0)).map(|_| f)).ok();
    write(format!("start {} on day {}", env!("CARGO_PKG_VERSION"), crate::now_ms() / 86_400_000));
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
