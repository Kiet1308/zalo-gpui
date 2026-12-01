//! Tries sending for real, only ever to one's own "Cloud của tôi". Prints outcomes and times, never content.
//! `cargo run --release --example cloud -- <data dir> [video or folder]...` while the app is closed. Given those, it
//! only sends them.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use zalo_core::{Body, Cmd, Engine, Event, Thread, engine::Net};

struct Run {
    engine: Engine,
    cloud: Thread,
    /// Client id to server id, 0 for a failed send.
    sent: HashMap<u64, u64>,
    /// Pending messages in the order they were shown.
    pending: Vec<u64>,
    /// Latest body by server id.
    bodies: HashMap<u64, Body>,
    reacts: HashMap<u64, usize>,
    notices: Vec<String>,
    stickers: Vec<zalo_core::Sticker>,
    packs: Vec<zalo_core::packs::Pack>,
    pack: HashMap<u64, Vec<zalo_core::Sticker>>,
    saved: HashMap<String, PathBuf>,
    progress: usize,
}

impl Run {
    /// Handles events until `done` or the time is up.
    fn until(&mut self, limit: Duration, done: impl Fn(&Run) -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            if done(self) {
                return true;
            }
            match self.engine.events.try_recv() {
                Ok(e) => self.take(e),
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        done(self)
    }

    fn take(&mut self, e: Event) {
        match e {
            Event::Message { thread, msg, .. } if thread == self.cloud => {
                if msg.id == 0 {
                    self.pending.push(msg.cli_id);
                } else {
                    self.bodies.insert(msg.id, msg.body);
                }
            }
            Event::Updated { thread, msg } if thread == self.cloud => {
                self.reacts.insert(msg.id, msg.reacts.len());
                self.bodies.insert(msg.id, msg.body);
            }
            Event::Sent { thread, cli, id } if thread == self.cloud => drop(self.sent.insert(cli, id)),
            Event::Notice(n) => self.notices.push(n),
            Event::Stickers(_, list) => self.stickers = list,
            Event::Packs(list) => self.packs = list,
            Event::Pack(id, list) => drop(self.pack.insert(id, list)),
            Event::Transfer { .. } => self.progress += 1,
            Event::Downloaded { url, path, .. } => drop(self.saved.insert(url, path)),
            _ => {}
        }
    }

    /// Sends, and waits for `n` messages to be accepted. Returns their server ids in order.
    fn send(&mut self, what: &str, n: usize, limit: u64, cmd: Cmd) -> Vec<u64> {
        let before = self.pending.len();
        self.progress = 0;
        let start = Instant::now();
        self.engine.send(cmd);
        let ok = self.until(Duration::from_secs(limit), |r| {
            r.pending.len() >= before + n && r.pending[before..].iter().all(|c| r.sent.contains_key(c))
        });
        let ids: Vec<u64> = self.pending[before..].iter().filter_map(|c| self.sent.get(c).copied()).collect();
        let good = ok && ids.len() == n && ids.iter().all(|i| *i != 0);
        println!(
            "{:<34} {} {:>6} ms, {} progress events{}",
            what,
            if good { "OK  " } else { "FAIL" },
            start.elapsed().as_millis(),
            self.progress,
            if good { String::new() } else { format!(", notices {:?}", self.notices) }
        );
        self.notices.clear();
        ids
    }

    /// What the server made of a message: its kind and where the content is.
    fn echo(&mut self, id: u64) -> String {
        self.until(Duration::from_secs(8), |r| r.bodies.get(&id).is_some_and(|b| !format!("{b:?}").contains("local:")));
        let host =
            |u: &str| url::Url::parse(u).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or("-".into());
        match self.bodies.get(&id) {
            Some(Body::Photo { url, w, h, .. }) => format!("Photo {w}x{h} at {}", host(url)),
            Some(Body::File { url, size, name }) => {
                let ext = name.rsplit('.').next().unwrap_or_default().to_owned();
                format!("File {size} bytes .{ext} at {}", host(url))
            }
            Some(Body::Video { url, thumb, w, h, secs }) => {
                format!("Video {w}x{h}, {secs} s at {}, picture at {}", host(url), host(thumb))
            }
            Some(b) => format!("{b:?}").split([' ', '{']).next().unwrap_or_default().to_owned(),
            None => "no echo".into(),
        }
    }
}

fn picture(path: &Path, w: u32, h: u32, seed: u32) {
    // 24-bit BMP rows turned into a PNG with stored blocks: no image library needed here.
    let mut raw = vec![];
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            raw.extend([(x * 255 / w) as u8, (y * 255 / h) as u8, (seed * 60) as u8]);
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::fast());
    std::io::Write::write_all(&mut z, &raw).unwrap();
    let data = z.finish().unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], body: &[u8]| {
        out.extend((body.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(body);
        out.extend(kind);
        out.extend(body);
        out.extend(crc.sum().to_be_bytes());
    };
    let mut head = vec![];
    head.extend(w.to_be_bytes());
    head.extend(h.to_be_bytes());
    head.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &head);
    chunk(b"IDAT", &data);
    chunk(b"IEND", b"");
    std::fs::write(path, out).unwrap();
}

fn main() {
    let dir = PathBuf::from(std::env::args().nth(1).expect("data dir"));
    let engine = Engine::start(dir, false, false).expect("close the app first");
    let none = Thread { kind: zalo_core::Kind::User, id: 0 };
    let (mut cloud, mut online) = (none, false);
    let start = Instant::now();
    while (!online || cloud.id == 0) && start.elapsed() < Duration::from_secs(40) {
        match engine.events.try_recv() {
            Ok(Event::Net(Net::Online)) => online = true,
            Ok(Event::Contacts { friends, .. }) => {
                if let Some(c) = friends.iter().find(|c| c.name == "Cloud của tôi") {
                    cloud.id = c.id;
                }
            }
            Ok(Event::NeedLogin(e)) => return println!("needs login: {e:?}"),
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    println!("online {online} after {} ms, cloud found {}", start.elapsed().as_millis(), cloud.id != 0);
    if !online || cloud.id == 0 {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("zalo-cloud-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut r = Run {
        engine,
        cloud,
        sent: HashMap::new(),
        pending: vec![],
        bodies: HashMap::new(),
        reacts: HashMap::new(),
        notices: vec![],
        stickers: vec![],
        packs: vec![],
        pack: HashMap::new(),
        saved: HashMap::new(),
        progress: 0,
    };
    let text = |s: &str| Cmd::SendText { thread: cloud, text: s.into(), quote: None, mentions: vec![] };

    let videos: Vec<PathBuf> = std::env::args().skip(2).map(PathBuf::from).collect();
    if !videos.is_empty() {
        let mut last = vec![];
        for v in &videos {
            let size = std::fs::metadata(v).unwrap().len() / 1000;
            let cmd = match v.is_dir() {
                true => Cmd::SendFolder(cloud, v.clone()),
                false => Cmd::SendVideos(cloud, vec![v.clone()]),
            };
            last = r.send(&format!("{}, {size} kB", if v.is_dir() { "folder" } else { "video" }), 1, 180, cmd);
            println!("    echo: {}", last.first().map_or("none".into(), |id| r.echo(*id)));
        }
        if let Some(Body::Video { url, .. } | Body::File { url, .. }) =
            last.first().and_then(|id| r.bodies.get(id)).cloned()
        {
            r.engine.send(Cmd::Download { url: url.clone(), name: "zalo-gpui-thu.mp4".into(), open: false });
            r.until(Duration::from_secs(60), |r| r.saved.contains_key(&url) || !r.notices.is_empty());
            let size = r.saved.get(&url).map(|p| std::fs::metadata(p).unwrap().len() / 1000);
            println!("download it again: {size:?} kB, {:?}", r.notices);
            r.saved.get(&url).map(std::fs::remove_file);
            r.notices.clear();
        }
        if let Some(id) = last.first().copied() {
            let fw = r.send("forward a video", 1, 60, Cmd::Forward { from: cloud, id, to: vec![cloud] });
            println!("    echo: {}", fw.first().map_or("none".into(), |id| r.echo(*id)));
            order_recall(&mut r, "recall the forwarded video", &fw);
        }
        // Stickers: one from the search, one from a pack.
        r.engine.send(Cmd::Stickers("xin chào".into()));
        r.until(Duration::from_secs(15), |r| !r.stickers.is_empty());
        r.engine.send(Cmd::Packs);
        r.until(Duration::from_secs(30), |r| r.packs.len() > 1);
        let (ours, shop) = (r.packs.iter().filter(|p| p.key.is_empty()).count(), r.packs.len());
        println!("sticker search {}, packs {shop}, of those only of the account {ours}", r.stickers.len());
        let mut sent = vec![];
        for id in r.packs.iter().map(|p| p.id).take(1).chain(r.packs.last().map(|p| p.id)).collect::<Vec<_>>() {
            r.engine.send(Cmd::Pack(id));
            r.until(Duration::from_secs(15), |r| r.pack.get(&id).is_some_and(|l| !l.is_empty()));
            let list = r.pack.get(&id).cloned().unwrap_or_default();
            println!("    a pack of {}, kinds known {}", list.len(), list.iter().filter(|s| s.kind != 0).count());
            if let Some(s) = list.first().cloned() {
                sent.extend(r.send("sticker of a pack", 1, 20, Cmd::SendSticker(cloud, s.clone())));
                sent.extend(r.send(
                    "its kind not known",
                    1,
                    20,
                    Cmd::SendSticker(cloud, zalo_core::Sticker { kind: 0, ..s }),
                ));
            }
        }
        if let Some(s) = r.stickers.last().cloned() {
            sent.extend(r.send("sticker found by name", 1, 20, Cmd::SendSticker(cloud, s)));
        }
        for id in &sent {
            println!("    echo: {}", r.echo(*id));
        }
        order_recall(&mut r, "recall the stickers", &sent);
        std::fs::remove_dir_all(tmp).unwrap();
        return;
    }

    let first = r.send("text", 1, 20, text("[zalo-gpui] thử gửi chữ"));
    println!("    echo: {}", r.echo(first[0]));
    let before = r.pending.len();
    let start = Instant::now();
    for i in 1..=4 {
        r.engine.send(text(&format!("[zalo-gpui] thứ tự {i}")));
    }
    r.until(Duration::from_secs(20), |r| {
        r.pending.len() >= before + 4 && r.pending[before..].iter().all(|c| r.sent.contains_key(c))
    });
    let order: Vec<u64> = r.pending[before..].iter().map(|c| r.sent.get(c).copied().unwrap_or(0)).collect();
    let sorted = order.windows(2).all(|w| w[0] < w[1]) && order.len() == 4 && order[0] != 0;
    println!(
        "{:<34} {} {:>6} ms",
        "4 texts at once keep their order",
        if sorted { "OK  " } else { "FAIL" },
        start.elapsed().as_millis()
    );

    let quoted = Cmd::SendText {
        thread: cloud,
        text: "[zalo-gpui] trả lời".into(),
        quote: first.first().copied(),
        mentions: vec![],
    };
    let quote = r.send("reply", 1, 20, quoted);

    let one = tmp.join("anh.png");
    picture(&one, 1280, 800, 1);
    let photo = r.send("one photo", 1, 60, Cmd::SendFiles(cloud, vec![one]));
    println!("    echo: {}", photo.first().map_or("none".into(), |id| r.echo(*id)));

    let many: Vec<PathBuf> = (0..3).map(|i| tmp.join(format!("luoi-{i}.png"))).collect();
    many.iter().enumerate().for_each(|(i, p)| picture(p, 900, 900, i as u32 + 1));
    let grid = r.send("three photos as a grid", 3, 90, Cmd::SendFiles(cloud, many));
    for id in &grid {
        println!("    echo: {}", r.echo(*id));
    }

    let txt = tmp.join("message.txt");
    std::fs::write(&txt, "Dòng thử của zalo-gpui.\n".repeat(200)).unwrap();
    let note = r.send("text as message.txt", 1, 90, Cmd::SendFiles(cloud, vec![txt]));
    println!("    echo: {}", note.first().map_or("none".into(), |id| r.echo(*id)));

    // Not compressible, several parts.
    let big = tmp.join("thu-20MB.bin");
    let mut x = 88172645463325252u64;
    let bytes: Vec<u8> = (0..20_000_000 / 8)
        .flat_map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()
        })
        .collect();
    std::fs::write(&big, &bytes).unwrap();
    let start = Instant::now();
    let large = r.send("20 MB file in parallel parts", 1, 180, Cmd::SendFiles(cloud, vec![big]));
    println!("    about {:.1} MB/s", 20. / start.elapsed().as_secs_f64());
    println!("    echo: {}", large.first().map_or("none".into(), |id| r.echo(*id)));

    if let Some(Body::File { url, .. }) = large.first().and_then(|id| r.bodies.get(id)).cloned() {
        let start = Instant::now();
        r.progress = 0;
        r.engine.send(Cmd::Download { url: url.clone(), name: "zalo-gpui-thu.bin".into(), open: false });
        r.until(Duration::from_secs(120), |r| r.saved.contains_key(&url) || !r.notices.is_empty());
        match r.saved.get(&url) {
            Some(p) => {
                let same = std::fs::read(p).unwrap() == bytes;
                let secs = start.elapsed().as_secs_f64();
                println!(
                    "{:<34} {} {:>6.0} ms, {:.0} MB/s, {} progress events",
                    "download it again",
                    if same { "OK  " } else { "DIFFERS" },
                    secs * 1e3,
                    20. / secs,
                    r.progress
                );
                std::fs::remove_file(p).unwrap();
            }
            None => println!("download FAIL {:?}", r.notices),
        }
        r.notices.clear();
    }

    r.engine.send(Cmd::Stickers("xin chào".into()));
    r.until(Duration::from_secs(15), |r| !r.stickers.is_empty());
    println!("{:<34} {}", "sticker search", r.stickers.len());
    let mut stickers = vec![];
    if let Some(s) = r.stickers.first().cloned() {
        stickers = r.send("sticker", 1, 20, Cmd::SendSticker(cloud, s));
    }

    if let Some(id) = first.first().copied() {
        for (what, code, want) in [("reaction", zalo_core::REACTIONS[0].0, 1), ("reaction taken back", "", 0)] {
            let start = Instant::now();
            r.reacts.remove(&id);
            r.engine.send(Cmd::React(cloud, id, code));
            let shown = r.until(Duration::from_secs(5), |r| r.reacts.get(&id) == Some(&want));
            let at = start.elapsed().as_millis();
            // Refused by the server, it is taken back again.
            r.until(Duration::from_secs(3), |r| !r.notices.is_empty());
            let good = shown && r.notices.is_empty() && r.reacts.get(&id) == Some(&want);
            println!("{:<34} {} shown after {} ms {:?}", what, if good { "OK  " } else { "FAIL" }, at, r.notices);
            r.notices.clear();
        }
        let fw = r.send("forward a text", 1, 20, Cmd::Forward { from: cloud, id, to: vec![cloud] });
        order_recall(&mut r, "recall", &[first.clone(), order, quote, fw, stickers, large, photo].concat());
    }
    if let Some(id) = grid.first().copied() {
        let fw = r.send("forward a photo", 1, 60, Cmd::Forward { from: cloud, id, to: vec![cloud] });
        println!("    echo: {}", fw.first().map_or("none".into(), |id| r.echo(*id)));
        order_recall(&mut r, "recall the forwarded photo", &fw);
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

/// Takes back what was only a test. The grid and the text file stay, to be looked at on the phone.
fn order_recall(r: &mut Run, what: &str, ids: &[u64]) {
    let start = Instant::now();
    for id in ids.iter().filter(|id| **id != 0) {
        r.engine.send(Cmd::Recall(r.cloud, *id));
    }
    r.until(Duration::from_secs(20), |r| {
        ids.iter().all(|id| matches!(r.bodies.get(id), Some(Body::Recalled))) || r.notices.len() >= ids.len()
    });
    let done = ids.iter().filter(|id| matches!(r.bodies.get(id), Some(Body::Recalled))).count();
    println!("{:<34} {done}/{} in {} ms {:?}", what, ids.len(), start.elapsed().as_millis(), r.notices);
    r.notices.clear();
}
