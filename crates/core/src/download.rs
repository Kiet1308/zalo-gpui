//! Saves files to the Downloads folder: in parts over several connections, going on where a broken one left off.

use crate::{Error, Result, engine::safe_name, now_ms};
use reqwest::{Response, StatusCode, header};
use std::{
    cell::Cell,
    fs::File,
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use url::Url;

const STALL: Duration = Duration::from_secs(30);
/// Attempts in a row that bring nothing.
const TRIES: u32 = 6;
const TICK: Duration = Duration::from_millis(100);
const BLOCK: u64 = 4 << 20;
const CONNECTIONS: u64 = 6;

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

    fn file(&self) -> Result<&File> {
        self.file.as_ref().ok_or_else(|| Error::Other("Tệp đã đóng".into()))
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
/// Measured: Zalo's file servers give one connection 13 to 31 MB/s and six of them 70 to 100. Its video servers give
/// 80 to 100 either way.
pub async fn save(
    http: &reqwest::Client,
    url: Url,
    dir: &Path,
    name: &str,
    progress: impl Fn(u64, u64),
) -> Result<PathBuf> {
    let part = Part::create(dir)?;
    let job = Job { http, url, file: part.file()?, progress, done: Cell::new(0), shown: Cell::new(Instant::now()) };
    job.run(BLOCK).await?;
    part.finish(dir, name)
}

struct Job<'a, P> {
    http: &'a reqwest::Client,
    url: Url,
    file: &'a File,
    progress: P,
    done: Cell<u64>,
    shown: Cell<Instant>,
}

impl<P: Fn(u64, u64)> Job<'_, P> {
    async fn run(&self, block: u64) -> Result<()> {
        let mut tries = 0;
        // The answer to the first part tells the size, and whether parts can be had at all.
        let (first, total) = loop {
            match self.get(Some(0..block)).await {
                Ok(res) => {
                    let total = total(&res);
                    break (res, total);
                }
                Err(e) => self.pause(e, &mut tries).await?,
            }
        };
        let Some(total) = total else { return self.whole(first).await };
        (self.progress)(0, total);
        let blocks = total.div_ceil(block);
        let next = Cell::new(1);
        // Taken in order, so the file grows from the front and nothing has to be filled with zeros first.
        let worker = async |mut first: Option<Response>| {
            let mut i = if first.is_some() { 0 } else { next.replace(next.get() + 1) };
            while i < blocks {
                let range = i * block..((i + 1) * block).min(total);
                self.block(range, total, first.take()).await?;
                i = next.replace(next.get() + 1);
            }
            Ok::<_, Error>(())
        };
        let mut workers = vec![worker(Some(first))];
        workers.extend((1..blocks.min(CONNECTIONS)).map(|_| worker(None)));
        futures_util::future::try_join_all(workers).await?;
        Ok(())
    }

    async fn get(&self, range: Option<Range<u64>>) -> Result<Response> {
        // The client's own time limit is meant for pictures. Compressed answers cannot be taken in parts.
        let mut req = self.http.get(self.url.clone()).timeout(Duration::from_secs(86_400));
        req = req.header(header::ACCEPT_ENCODING, "identity");
        if let Some(r) = range {
            req = req.header(header::RANGE, format!("bytes={}-{}", r.start, r.end - 1));
        }
        Ok(req.send().await?.error_for_status()?)
    }

    /// One part, going on where a broken connection left off.
    async fn block(&self, range: Range<u64>, total: u64, mut answer: Option<Response>) -> Result<()> {
        let (mut at, mut tries) = (range.start, 0);
        while at < range.end {
            let before = at;
            let res: Result<()> = async {
                let mut res = match answer.take() {
                    Some(res) => res,
                    None => self.get(Some(at..range.end)).await?,
                };
                if self::total(&res) != Some(total) {
                    return Err(Error::Io(std::io::Error::other("tệp trên máy chủ đã thay đổi")));
                }
                while let Some(chunk) = next_chunk(&mut res).await? {
                    // Never more than was asked for, whatever the server sends.
                    let chunk = &chunk[..chunk.len().min((range.end - at) as usize)];
                    write_at(self.file, chunk, at)?;
                    at += chunk.len() as u64;
                    self.count(chunk.len() as u64, total);
                }
                Ok(())
            }
            .await;
            if at > before {
                tries = 0;
            }
            match res {
                Err(e) => self.pause(e, &mut tries).await?,
                Ok(()) if at < range.end => {
                    self.pause(Error::Other("Máy chủ gửi thiếu dữ liệu".into()), &mut tries).await?
                }
                Ok(()) => {}
            }
        }
        Ok(())
    }

    /// From a server that only gives whole files. After a break it starts over.
    async fn whole(&self, first: Response) -> Result<()> {
        let (mut answer, mut tries) = (Some(first), 0);
        loop {
            self.file.set_len(0)?;
            self.done.set(0);
            let res: Result<()> = async {
                let mut res = match answer.take() {
                    Some(res) => res,
                    None => self.get(None).await?,
                };
                let total = res.content_length().unwrap_or(0);
                (self.progress)(0, total);
                while let Some(chunk) = next_chunk(&mut res).await? {
                    write_at(self.file, &chunk, self.done.get())?;
                    self.count(chunk.len() as u64, total);
                }
                Ok(())
            }
            .await;
            match res {
                Ok(()) => return Ok(()),
                Err(e) => self.pause(e, &mut tries).await?,
            }
        }
    }

    fn count(&self, n: u64, total: u64) {
        self.done.set(self.done.get() + n);
        if self.shown.get().elapsed() >= TICK {
            self.shown.set(Instant::now());
            (self.progress)(self.done.get(), total);
        }
    }

    /// Waits before another try, or gives the error back when there is no point in one.
    async fn pause(&self, e: Error, tries: &mut u32) -> Result<()> {
        let fatal = match &e {
            Error::Http(e) => e.status().is_some_and(|s| s.is_client_error()),
            Error::Io(_) => true,
            _ => false,
        };
        *tries += 1;
        if fatal || *tries >= TRIES {
            return Err(e);
        }
        tokio::time::sleep(Duration::from_millis(250 << *tries)).await;
        Ok(())
    }
}

async fn next_chunk(res: &mut Response) -> Result<Option<bytes::Bytes>> {
    match tokio::time::timeout(STALL, res.chunk()).await {
        Ok(chunk) => Ok(chunk?),
        Err(_) => Err(Error::Other("Máy chủ ngừng gửi dữ liệu".into())),
    }
}

/// Size of the whole file, when the answer is a part of it.
fn total(res: &Response) -> Option<u64> {
    let range = res.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
    let total = range.rsplit('/').next()?.parse().ok()?;
    (res.status() == StatusCode::PARTIAL_CONTENT).then_some(total)
}

#[cfg(windows)]
fn write_at(file: &File, mut data: &[u8], mut at: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = file.seek_write(data, at)?;
        data = &data[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(file: &File, data: &[u8], at: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, data, at)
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
        io::{BufRead, BufReader, Write},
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

    fn part(range: &str, length: usize, body: &str) -> Vec<u8> {
        let head = format!("206 Partial Content\r\ncontent-range: bytes {range}");
        reply(&head, length, body)
    }

    #[test]
    fn goes_on_after_a_cut_and_never_replaces_a_file() {
        let d = dir("cut");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), "mine").unwrap();
        let (url, seen) = serve(vec![part("0-9/10", 10, "01234"), part("5-9/10", 5, "56789")]);
        let path = block(save(&reqwest::Client::new(), url, &d, "a.txt", |_, _| {})).unwrap();
        assert_eq!(path.file_name().unwrap(), "a (1).txt");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "0123456789");
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "mine");
        assert_eq!(seen.join().unwrap(), ["bytes=0-4194303", "bytes=5-9"]);
        assert_eq!(names(&d), ["a (1).txt", "a.txt"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn starts_over_when_the_server_gives_no_parts() {
        let d = dir("over");
        let (url, _) = serve(vec![reply("200 OK", 10, "xxxxxxx"), reply("200 OK", 10, "0123456789")]);
        let path = block(save(&reqwest::Client::new(), url, &d, "b", |_, _| {})).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "0123456789");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_file_that_changes_meanwhile_is_not_mixed() {
        let d = dir("mixed");
        let (url, _) = serve(vec![part("0-9/10", 10, "01234"), part("5-11/12", 7, "abcdefg")]);
        assert!(block(save(&reqwest::Client::new(), url, &d, "x", |_, _| {})).is_err());
        assert!(names(&d).is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Serves parts of `data` on any number of connections; every third answer is cut short.
    fn serve_parts(data: Vec<u8>) -> Url {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", l.local_addr().unwrap()).parse().unwrap();
        let data = std::sync::Arc::new(data);
        std::thread::spawn(move || {
            for (i, s) in l.incoming().enumerate() {
                let (data, mut s) = (data.clone(), s.unwrap());
                std::thread::spawn(move || {
                    let mut asked = (0, 0);
                    for line in BufReader::new(s.try_clone().unwrap()).lines() {
                        let line = line.unwrap().to_lowercase();
                        if let Some(r) = line.strip_prefix("range: bytes=") {
                            let (from, to) = r.split_once('-').unwrap();
                            asked = (from.parse::<usize>().unwrap(), to.parse::<usize>().unwrap().min(data.len() - 1));
                        }
                        if line.is_empty() {
                            break;
                        }
                    }
                    let body = &data[asked.0..=asked.1];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes {}-{}/{}\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n",
                        asked.0,
                        asked.1,
                        data.len(),
                        body.len()
                    );
                    let sent = if i % 3 == 2 { body.len() / 2 } else { body.len() };
                    s.write_all(head.as_bytes()).unwrap();
                    s.write_all(&body[..sent]).unwrap();
                });
            }
        });
        url
    }

    #[test]
    fn parts_come_together_in_order() {
        let d = dir("parts");
        let data: Vec<u8> = (0..1_000_003u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let part = Part::create(&d).unwrap();
        let last = Cell::new((0, 0));
        block(async {
            let http = reqwest::Client::new();
            let url = serve_parts(data.clone());
            let progress = |done, total| last.set((done, total));
            let (done, shown) = (Cell::new(0), Cell::new(Instant::now()));
            let job = Job { http: &http, url, file: part.file().unwrap(), progress, done, shown };
            job.run(64 << 10).await.unwrap();
            assert_eq!(job.done.get(), data.len() as u64);
        });
        assert_eq!(last.get().1, data.len() as u64);
        let path = part.finish(&d, "p.bin").unwrap();
        assert!(std::fs::read(path).unwrap() == data);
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
