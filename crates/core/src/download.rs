//! Saves files to the Downloads folder, going on where a broken connection left off.

use crate::{Error, Result, engine::safe_name, now_ms};
use reqwest::{StatusCode, header};
use std::{
    fs::File,
    io::{Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use url::Url;

const STALL: Duration = Duration::from_secs(30);
/// Attempts in a row that bring nothing.
const TRIES: u32 = 6;
const TICK: Duration = Duration::from_millis(100);

/// An unfinished file, removed unless it gets finished.
struct Part {
    file: Option<File>,
    path: PathBuf,
}

impl Part {
    fn create(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut id = now_ms();
        loop {
            let path = dir.join(format!("zalo-{id}.part"));
            match File::create_new(&path) {
                Ok(f) => return Ok(Self { file: Some(f), path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => id += 1,
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn file(&mut self) -> Result<&mut File> {
        self.file.as_mut().ok_or_else(|| Error::Other("Tệp đã đóng".into()))
    }

    /// Gives the file its real name, next to whatever is already there.
    fn finish(mut self, dir: &Path, name: &str) -> Result<PathBuf> {
        drop(self.file.take());
        // Mark of the web, so Windows warns before running what a contact sent.
        #[cfg(windows)]
        {
            let mut stream = self.path.clone().into_os_string();
            stream.push(":Zone.Identifier");
            let _ = std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n");
        }
        let name = safe_name(name);
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) => (s.to_owned(), format!(".{e}")),
            None => (name.clone(), String::new()),
        };
        for n in 0..1000 {
            let path = dir.join(if n == 0 { name.clone() } else { format!("{stem} ({n}){ext}") });
            // Claiming the name first means a file the user has is never replaced.
            match File::create_new(&path) {
                Ok(_) => {
                    std::fs::rename(&self.path, &path)?;
                    return Ok(path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        Err(Error::Other(format!("Đã có quá nhiều tệp tên {name}")))
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Removes what a download cut off by exit left behind.
pub fn clean(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let id = name.to_str().and_then(|n| n.strip_prefix("zalo-")?.strip_suffix(".part"));
        if id.is_some_and(|id| id.len() == 13 && id.bytes().all(|b| b.is_ascii_digit())) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Dropping the future cancels the download and leaves nothing behind. `progress` gets bytes done and in total.
///
/// One connection is enough: measured on Zalo's servers, splitting a file over 2 to 8 brought nothing (80-106 MB/s
/// either way), and small files got slower.
pub async fn save(
    http: &reqwest::Client,
    url: Url,
    dir: &Path,
    name: &str,
    progress: impl Fn(u64, u64),
) -> Result<PathBuf> {
    let mut part = Part::create(dir)?;
    let (mut done, mut tries) = (0, 0);
    loop {
        let before = done;
        match receive(http, &url, &mut part, &mut done, &progress).await {
            Ok(()) => return part.finish(dir, name),
            Err(e) => {
                let fatal = match &e {
                    Error::Http(e) => e.status().is_some_and(|s| s.is_client_error()),
                    Error::Io(_) => true,
                    _ => false,
                };
                tries = if done > before { 1 } else { tries + 1 };
                if fatal || tries >= TRIES {
                    return Err(e);
                }
                tokio::time::sleep(Duration::from_millis(250 << tries)).await;
            }
        }
    }
}

async fn receive(
    http: &reqwest::Client,
    url: &Url,
    part: &mut Part,
    done: &mut u64,
    progress: &impl Fn(u64, u64),
) -> Result<()> {
    // The client's own time limit is meant for pictures. Compressed answers cannot be resumed.
    let mut req =
        http.get(url.clone()).timeout(Duration::from_secs(86_400)).header(header::ACCEPT_ENCODING, "identity");
    if *done > 0 {
        req = req.header(header::RANGE, format!("bytes={done}-"));
    }
    let mut res = req.send().await?.error_for_status()?;
    if *done > 0 && res.status() != StatusCode::PARTIAL_CONTENT {
        // The server starts over.
        part.file()?.set_len(0)?;
        part.file()?.rewind()?;
        *done = 0;
    }
    let total = res.content_length().map_or(0, |n| *done + n);
    let mut shown = Instant::now();
    progress(*done, total);
    while let Some(chunk) = tokio::time::timeout(STALL, res.chunk())
        .await
        .map_err(|_| Error::Other("Máy chủ ngừng gửi dữ liệu".into()))??
    {
        part.file()?.write_all(&chunk)?;
        *done += chunk.len() as u64;
        if shown.elapsed() >= TICK {
            shown = Instant::now();
            progress(*done, total);
        }
    }
    Ok(())
}

/// The folder may have been moved to another drive.
#[cfg(windows)]
pub fn folder() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath},
    };
    let mut raw = std::ptr::null_mut();
    // SAFETY: on success `raw` is a NUL-terminated string; it is freed here in every case, as the call asks for.
    unsafe {
        let found = SHGetKnownFolderPath(&FOLDERID_Downloads, 0, std::ptr::null_mut(), &mut raw) == 0;
        let path = found.then(|| {
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, len)).into()
        });
        CoTaskMemFree(raw.cast());
        path
    }
}

#[cfg(not(windows))]
pub fn folder() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Downloads"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        io::{BufRead, BufReader},
        net::TcpListener,
    };

    /// Answers each connection with the next reply and returns the `range` headers it saw.
    fn serve(replies: Vec<Vec<u8>>) -> (Url, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", l.local_addr().unwrap()).parse().unwrap();
        let seen = std::thread::spawn(move || {
            let answer = |reply: Vec<u8>| {
                let (mut s, _) = l.accept().unwrap();
                let mut range = String::new();
                for line in BufReader::new(s.try_clone().unwrap()).lines() {
                    let line = line.unwrap().to_lowercase();
                    if let Some(r) = line.strip_prefix("range: ") {
                        range = r.to_owned();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                s.write_all(&reply).unwrap();
                range
            };
            replies.into_iter().map(answer).collect()
        });
        (url, seen)
    }

    fn reply(status: &str, length: usize, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}").into_bytes()
    }

    fn dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("zalo-dl-{name}-{}", std::process::id()))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    fn block<T>(f: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    #[test]
    fn goes_on_after_a_cut_and_never_replaces_a_file() {
        let d = dir("cut");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "mine").unwrap();
        let (url, seen) = serve(vec![reply("200 OK", 10, "01234"), reply("206 Partial Content", 5, "56789")]);
        let last = Cell::new((0, 0));
        let path =
            block(save(&reqwest::Client::new(), url, &d, "a.txt", |done, total| last.set((done, total)))).unwrap();
        assert_eq!(path.file_name().unwrap(), "a (1).txt");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "0123456789");
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "mine");
        assert_eq!(last.get(), (5, 10));
        assert_eq!(seen.join().unwrap(), ["", "bytes=5-"]);
        assert_eq!(names(&d), ["a (1).txt", "a.txt"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn starts_over_when_the_server_cannot_resume() {
        let d = dir("over");
        let (url, _) = serve(vec![reply("200 OK", 10, "xxxxx"), reply("200 OK", 10, "0123456789")]);
        let path = block(save(&reqwest::Client::new(), url, &d, "b", |_, _| {})).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "0123456789");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn failure_and_cancel_leave_nothing_behind() {
        let d = dir("gone");
        let (url, _) = serve(vec![reply("404 Not Found", 0, "")]);
        assert!(block(save(&reqwest::Client::new(), url, &d, "c", |_, _| {})).is_err());
        assert!(names(&d).is_empty());

        // Promises more than it sends, so the download is still waiting when it is dropped.
        let (url, _) = serve(vec![reply("200 OK", 10, "01234")]);
        block(async {
            let http = reqwest::Client::new();
            let cut = tokio::time::timeout(Duration::from_millis(300), save(&http, url, &d, "c", |_, _| {}));
            assert!(cut.await.is_err());
        });
        assert!(names(&d).is_empty());

        std::fs::write(d.join("zalo-1700000000000.part"), "").unwrap();
        std::fs::write(d.join("zalo-notes.part"), "").unwrap();
        clean(&d);
        assert_eq!(names(&d), ["zalo-notes.part"]);
        std::fs::remove_dir_all(d).unwrap();
    }
}
