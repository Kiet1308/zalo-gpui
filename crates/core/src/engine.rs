//! Owns the network, the store and the session on one thread. The UI talks to it over channels.

use crate::{
    Body, Contact, Conv, Error, GroupChange, Kind, Media, Message, Quote, Request, Result, Status, Sticker, Thread,
    api::{self, Api},
    crypto, download,
    http::{Client, USER_AGENT, is_zalo_host},
    id_of, int_of,
    login::{QrEnd, QrEvent},
    now_ms,
    packs::{self, Pack},
    parse_message,
    socket::{self, Frame, Reader, Writer},
    store::{Flag, Store},
    str_of, sync, unwrap_json,
    vault::{self, Session},
    video, zip,
};
use futures_util::StreamExt;
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, Semaphore, mpsc, oneshot},
    task::{AbortHandle, spawn_local},
};

pub const PAGE: u32 = 40;
/// An unattended sign-in screen stops asking the server for new codes after this many.
const QR_RENEWALS: usize = 6;
/// How far back a sync reaches, as in the web app.
const SYNC_DAYS: u64 = 14;
const SYNC_LIMIT: usize = 256 << 20;
/// Time to accept on the phone, and the longest pause between parts after that.
const CONFIRM: Duration = Duration::from_secs(120);
const BATCH: Duration = Duration::from_secs(40);
const MEDIA_LIMIT: usize = 32 << 20;
const CACHE_LIMIT: u64 = 256 << 20;

pub enum Cmd {
    StartQr,
    Open(Thread),
    /// Page of messages before the (ts, id) cursor.
    Older(Thread, i64, u64),
    SendText {
        thread: Thread,
        text: String,
        quote: Option<u64>,
        mentions: Vec<(u64, usize, usize)>,
    },
    SendFiles(Thread, Vec<PathBuf>),
    SendSticker(Thread, Sticker),
    /// The mentions are those of the text being sent again.
    Retry(Thread, u64, Vec<(u64, usize, usize)>),
    Discard(Thread, u64),
    /// Empty code clears the reaction.
    React(Thread, u64, &'static str),
    Recall(Thread, u64),
    Typing(Thread),
    Seen(Thread),
    Members(u64),
    /// What follows the message at this time, for a view that does not reach the end.
    Newer(Thread, i64, u64),
    /// Shows the history around one message.
    Jump(Thread, u64),
    /// Copies recent history from the phone.
    Sync,
    Pin(Thread, bool),
    /// For so many seconds; -1 is until further notice and 0 ends it.
    Mute(Thread, i64),
    Hide(Thread, bool),
    Archive(Thread, bool),
    /// Takes a conversation off the list here, until the next message. Nothing is deleted.
    Remove(Thread),
    /// Four digits that show the hidden conversations, and one to hide right away.
    SetPin(String, Option<Thread>),
    Search(String),
    Stickers(String),
    /// All sticker packs.
    Packs,
    /// What is in one; 0 for what was used last.
    Pack(u64),
    Fetch(String, oneshot::Sender<Option<Vec<u8>>>),
    /// The beginning of a file.
    Peek(String, oneshot::Sender<Option<Vec<u8>>>),
    /// The cached copy turned out to be useless.
    Forget(String),
    Download {
        url: String,
        name: String,
        open: bool,
    },
    CancelDownload(String),
    /// A file on this computer with what a message links to.
    LocalCopy {
        url: String,
        name: String,
        done: async_channel::Sender<Option<PathBuf>>,
    },
    /// What was sent in a conversation, before a point in time.
    Media(Thread, Media, Option<(i64, u64)>),
    /// Searches one conversation.
    Find(Thread, String),
    Forward {
        from: Thread,
        id: u64,
        to: Vec<Thread>,
    },
    /// Everything in a folder, as one file.
    SendFolder(Thread, PathBuf),
    /// Videos that play inside the conversation.
    SendVideos(Thread, Vec<PathBuf>),
    /// A recording and its length in milliseconds.
    SendVoice(Thread, PathBuf, u32),
    Requests,
    AnswerRequest(u64, bool),
    UndoRequest(u64),
    FindPhone(String),
    AddFriend(u64, String),
    Unfriend(u64),
    CreateGroup(String, Vec<u64>),
    ChangeGroup(u64, GroupChange),
    Reconnect,
    /// The computer woke up. Unlike `Reconnect` it does not take the session back from another place.
    Woke,
    Logout,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Net {
    Connecting,
    Online,
    /// Started to read local data only.
    Offline,
    /// Another Zalo Web session took over; stays off until the user asks.
    Replaced,
}

#[derive(Clone, PartialEq, Debug)]
pub enum SyncState {
    /// This account's history was never copied to this computer.
    Never,
    /// What is going on, in words.
    Working(String),
    Progress {
        done: usize,
        total: usize,
        messages: usize,
    },
    Done {
        conversations: usize,
        messages: usize,
    },
    Failed(String),
}

pub enum Event {
    Sync(SyncState),
    NeedLogin(Option<String>),
    Qr(Vec<u8>),
    QrScanned(String),
    Me(Contact),
    Convs(Vec<Conv>),
    Conv(Conv),
    Contacts {
        friends: Vec<Contact>,
        groups: Vec<Contact>,
    },
    Page {
        thread: Thread,
        msgs: Vec<Message>,
        /// The position these come before; none for the newest.
        before: Option<(i64, u64)>,
        end: bool,
    },
    /// Messages around `focus`. `more` means newer ones exist past the end.
    Around {
        thread: Thread,
        msgs: Vec<Message>,
        focus: u64,
        more: bool,
    },
    Message {
        thread: Thread,
        msg: Message,
        live: bool,
    },
    Updated {
        thread: Thread,
        msg: Message,
    },
    Sent {
        thread: Thread,
        cli: u64,
        id: u64,
    },
    Discarded {
        thread: Thread,
        cli: u64,
    },
    Receipt {
        thread: Thread,
        id: u64,
        status: Status,
    },
    Typing {
        thread: Thread,
        name: String,
    },
    Members {
        group: u64,
        list: Vec<Contact>,
        owner: u64,
        deputies: Vec<u64>,
    },
    Requests(Vec<Request>),
    /// Somebody asks to be a friend.
    Asked(Contact),
    /// Who has this phone number.
    FoundPhone(String, Option<Contact>),
    /// A group was made, or could not be.
    Created(Option<Thread>),
    /// MD5 of the PIN for hidden conversations, empty without one.
    Pin(String),
    /// A conversation that is over: left, or gone.
    Closed(Thread),
    Search {
        query: String,
        hits: Vec<(Thread, Message)>,
    },
    /// What a search found.
    Stickers(String, Vec<Sticker>),
    Packs(Vec<Pack>),
    Pack(u64, Vec<Sticker>),
    /// Bytes of a download or an upload, by the url in its message. `total` is 0 while unknown.
    Transfer {
        url: String,
        done: u64,
        total: u64,
    },
    /// A transfer ended without a file to show for it: an upload, a failure or a cancelled download.
    Stopped(String),
    Newer {
        thread: Thread,
        msgs: Vec<Message>,
        end: bool,
    },
    /// New messages that came while we were not connected.
    Missed(u32),
    Downloaded {
        url: String,
        path: PathBuf,
        open: bool,
    },
    Media {
        thread: Thread,
        what: Media,
        msgs: Vec<Message>,
        end: bool,
    },
    /// Messages of one conversation that match, newest first.
    Found {
        thread: Thread,
        query: String,
        ids: Vec<u64>,
    },
    /// Earlier downloads.
    Saved(Vec<(String, PathBuf)>),
    Net(Net),
    Notice(String),
}

pub struct Engine {
    tx: mpsc::UnboundedSender<Cmd>,
    pub events: async_channel::Receiver<Event>,
}

impl Engine {
    /// `offline` only shows what is stored in `dir`.
    /// `handoff` goes on for a process that just ended, also in being paused.
    pub fn start(dir: PathBuf, offline: bool, handoff: bool) -> Result<Self> {
        std::fs::create_dir_all(dir.join("cache"))?;
        crate::log::open(&dir);
        let store = Store::open(&dir.join("zalo.db"))?;
        if !handoff {
            store.set("replaced", "")?;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let (etx, events) = async_channel::unbounded();
        let spawned = std::thread::Builder::new().name("zalo".into()).stack_size(1 << 20).spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                // DNS and file IO only; the default of 512 is for servers.
                .max_blocking_threads(4)
                .thread_stack_size(256 << 10)
                .build()
                .expect("tokio runtime");
            tokio::task::LocalSet::new().block_on(&rt, run(dir, store, rx, etx, offline));
        });
        spawned?;
        Ok(Self { tx, events })
    }

    pub fn send(&self, cmd: Cmd) {
        // Only fails once the engine thread is gone, which means the process is exiting.
        let _ = self.tx.send(cmd);
    }

    /// Fetches media from any thread, for as long as the engine runs.
    pub fn fetcher(&self) -> impl Fn(String) -> Option<Vec<u8>> + Send + use<> {
        let commands = self.tx.clone();
        move |url| {
            let (tx, rx) = oneshot::channel();
            commands.send(Cmd::Fetch(url, tx)).ok()?;
            rx.blocking_recv().ok()?
        }
    }

    /// The first few kilobytes of a file.
    pub fn peek(&self, url: String) -> oneshot::Receiver<Option<Vec<u8>>> {
        let (tx, rx) = oneshot::channel();
        self.send(Cmd::Peek(url, tx));
        rx
    }

    pub fn fetch(&self, url: String) -> oneshot::Receiver<Option<Vec<u8>>> {
        let (tx, rx) = oneshot::channel();
        self.send(Cmd::Fetch(url, tx));
        rx
    }
}

struct Ctx {
    dir: PathBuf,
    store: Store,
    events: async_channel::Sender<Event>,
    api: RefCell<Option<Api>>,
    writer: tokio::sync::Mutex<Option<Writer>>,
    me: Cell<u64>,
    last_cli: Cell<u64>,
    /// Uploads waiting for the socket to report the final url, and urls that arrived first.
    waiting: RefCell<HashMap<String, oneshot::Sender<String>>>,
    finished: RefCell<HashMap<String, String>>,
    /// Socket requests waiting for their answer: (error code, data).
    requests: RefCell<HashMap<String, oneshot::Sender<(i64, Value)>>>,
    request_id: Cell<u32>,
    /// Where a running sync listens for what the phone reports.
    sync_events: RefCell<Option<mpsc::UnboundedSender<(String, Value)>>>,
    /// Groups whose server history is exhausted, or read from the archive tier.
    drained: RefCell<HashSet<u64>>,
    archive: RefCell<HashSet<u64>>,
    unknown: RefCell<HashSet<Thread>>,
    lookup: Notify,
    /// Tasks tied to the signed-in account.
    session: RefCell<Vec<AbortHandle>>,
    media: reqwest::Client,
    /// Running downloads; dropping the sender cancels one.
    downloads: RefCell<HashMap<String, oneshot::Sender<()>>>,
    texts: tokio::sync::Mutex<()>,
    media_slots: Semaphore,
    reconnect: Notify,
    /// Messages may be missing that came while we were away.
    hole: Cell<bool>,
    /// Groups in which that has been taken note of.
    checked: RefCell<HashSet<u64>>,
    /// Requests made for what is queued, since connecting.
    queue_pages: Cell<u32>,
    /// Something arrived on this connection.
    live_seen: Cell<bool>,
    opened: Cell<Option<Thread>>,
    /// Members looked up in the last minutes.
    crowds: RefCell<HashMap<u64, Crowd>>,
    /// Friend requests as the server last told them.
    asked: RefCell<Vec<Request>>,
}

struct Crowd {
    at: Instant,
    list: Vec<Contact>,
    owner: u64,
    deputies: Vec<u64>,
}

type Shared = Rc<Ctx>;

async fn run(
    dir: PathBuf,
    store: Store,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    events: async_channel::Sender<Event>,
    offline: bool,
) {
    let media = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .referer(false)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .pool_max_idle_per_host(6)
        .pool_idle_timeout(Duration::from_secs(90))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() < 4 && media_allowed(a.url()) { a.follow() } else { a.stop() }
        }))
        .build();
    let media = match media {
        Ok(m) => m,
        Err(e) => {
            let _ = events.send(Event::Notice(Error::from(e).to_string())).await;
            return;
        }
    };
    let cx = Rc::new(Ctx::new(dir, store, events, media));

    match vault::load(&cx.session_path()) {
        _ if offline => {
            cx.emit(Event::Net(Net::Offline));
            cx.show_cached();
        }
        Ok(Some(s)) => {
            cx.show_cached();
            let h = spawn_local(resume(cx.clone(), s));
            cx.session.borrow_mut().push(h.abort_handle());
        }
        Ok(None) => cx.emit(Event::NeedLogin(None)),
        Err(e) => cx.emit(Event::NeedLogin(Some(e.to_string()))),
    }

    // Nobody waits for the cache sweep; it only trims old files.
    let cache = cx.dir.join("cache");
    tokio::task::spawn_blocking(move || {
        prune(&cache, CACHE_LIMIT);
        if let Some(dir) = download::folder().filter(|_| !offline) {
            download::clean(&dir);
        }
    });
    if let Ok(saved) = cx.store.saved() {
        cx.emit(Event::Saved(saved));
    }

    let mut qr: Option<AbortHandle> = None;
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::StartQr => {
                if let Some(h) = qr.take() {
                    h.abort();
                }
                qr = Some(spawn_local(login(cx.clone())).abort_handle());
            }
            Cmd::Logout => {
                let cx = cx.clone();
                spawn_local(async move { cx.logout().await });
            }
            cmd => {
                let cx = cx.clone();
                // Nobody asked for these, so nobody is told.
                let silent = matches!(cmd, Cmd::Open(_) | Cmd::Members(_) | Cmd::Seen(_));
                spawn_local(async move {
                    if let Err(e) = cx.handle(cmd).await {
                        quiet(&e);
                        if !silent {
                            cx.emit(Event::Notice(e.to_string()));
                        }
                    }
                });
            }
        }
    }
}

fn quiet(e: &Error) {
    crate::log::write(format!("command failed: {e}"));
}

/// Media urls come from other users, so they may only point at Zalo's own CDNs over https.
fn media_allowed(url: &url::Url) -> bool {
    // The hosts Zalo Web allows itself to fetch from; videos redirect from one to another.
    let cdn =
        ["zmdcdn.me", "zascdn.me", "dlfl.vn", "dlfl.me", "dlfl.info", "dlmd.me", "mdchat.me", "flchat.vn", "pchat.vn"];
    url.scheme() == "https"
        && url.host_str().is_some_and(|h| {
            is_zalo_host(h) || cdn.iter().any(|d| h.strip_suffix(d).is_some_and(|p| p.is_empty() || p.ends_with('.')))
        })
}

/// Whether a video may be played from this address.
pub fn playable_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| media_allowed(&u))
}

/// What a photo will be once it is here.
fn photo_ext(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or_default().to_lowercase();
    ["png", "gif", "webp"].into_iter().find(|e| path.ends_with(&format!(".{e}"))).unwrap_or("jpg")
}

/// Most photos come as JPEG XL, which nothing here decodes. The servers keep a JPEG under the matching name.
fn as_jpeg(url: &str) -> String {
    url.replace("/jxl/", "/jpg/").replace(".jxl", ".jpg")
}

/// Reading a file marks it as used now and then, since `prune` goes by that time.
fn read_cached(path: &Path) -> Option<Vec<u8>> {
    let data = std::fs::read(path).ok()?;
    let old = path.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if old.is_some_and(|age| age > Duration::from_secs(86_400))
        && let Ok(f) = std::fs::File::options().write(true).open(path)
    {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
    Some(data)
}

/// Deletes the least recently used cache files until the directory fits.
fn prune(dir: &Path, limit: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, path) in files {
        if total <= limit {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
}

/// A received file name may not escape the download folder or hit a reserved device name.
pub fn safe_name(name: &str) -> String {
    let clean: String =
        name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).take(150).collect();
    let clean = clean.trim_matches([' ', '.']);
    let stem = clean.split('.').next().unwrap_or_default().trim().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")));
    if clean.is_empty() {
        "tep-zalo".into()
    } else if reserved {
        format!("_{clean}")
    } else {
        clean.into()
    }
}

/// Key pair from the sync module, off the network thread.
async fn new_keys(wasm: Arc<Vec<u8>>) -> Result<sync::Keys> {
    let made = tokio::task::spawn_blocking(move || crate::zproto::ZProto::new(&wasm)?.key_pair());
    made.await.map_err(|_| Error::Crypto("sync worker"))?
}

async fn login(cx: Shared) {
    let result = async {
        let mut shown = false;
        for attempt in 0..QR_RENEWALS {
            let client = Client::new(&crypto::new_imei(USER_AGENT)?, None)?;
            let end = client
                .login_qr(|e| {
                    shown = true;
                    cx.emit(match e {
                        QrEvent::Code(png) => Event::Qr(png),
                        QrEvent::Scanned { name } => Event::QrScanned(name),
                    })
                })
                .await;
            match end {
                Ok(QrEnd::Done) => {
                    return Ok(Session { imei: client.imei.to_string(), cookies: client.jar.export()? });
                }
                Ok(QrEnd::Expired) => {}
                Ok(QrEnd::Declined) => return Err(Error::Other("Bạn đã từ chối đăng nhập trên điện thoại".into())),
                // The first request sometimes fails for no stated reason; a fresh start goes through.
                Err(Error::Api { .. }) if !shown && attempt == 0 => tokio::time::sleep(Duration::from_secs(2)).await,
                Err(e) => return Err(e),
            }
        }
        Err(Error::Other("Mã QR đã hết hạn, bấm để lấy mã mới".into()))
    }
    .await;
    match result {
        Ok(s) => {
            let h = spawn_local(resume(cx.clone(), s));
            cx.session.borrow_mut().push(h.abort_handle());
        }
        Err(e) => {
            crate::log::write(format!("login stopped: {e}"));
            cx.emit(Event::NeedLogin(Some(e.to_string())));
        }
    }
}

/// Opens the session, retrying for as long as the network is the problem.
async fn resume(cx: Shared, session: Session) {
    if !sign_in(&cx, &session).await {
        return;
    }
    let sync = cx.clone();
    let h = spawn_local(async move {
        let _ = sync.sync_flags().await.inspect_err(quiet);
        if let Err(e) = sync.sync_people().await {
            sync.emit(Event::Notice(format!("Không đồng bộ được danh bạ: {e}")));
        }
    });
    cx.session.borrow_mut().push(h.abort_handle());
    let names = cx.clone();
    let h = spawn_local(async move {
        loop {
            names.lookup.notified().await;
            // Let a burst of messages pile up into one request.
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = names.resolve_unknown().await;
        }
    });
    cx.session.borrow_mut().push(h.abort_handle());
    loop {
        sockets(&cx).await;
        // Another session may have ended this one.
        if !sign_in(&cx, &session).await {
            return;
        }
    }
}

/// Keeps trying until Zalo answers. Returns false when the answer is that the session is over.
async fn sign_in(cx: &Shared, session: &Session) -> bool {
    let mut delay = 1;
    loop {
        cx.emit(Event::Net(Net::Connecting));
        match cx.sign_in(session).await {
            Ok(()) => return true,
            // Also an error page of some server in between: no reason to ask for a new sign-in.
            Err(e @ (Error::Http(_) | Error::Json(_))) => {
                crate::log::write(format!("sign in: {e}"));
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
                    _ = cx.reconnect.notified() => {}
                }
                delay = (delay * 2).min(60);
            }
            Err(e) => {
                crate::log::write(format!("sign in failed: {e}"));
                cx.emit(Event::NeedLogin(Some(e.to_string())));
                return false;
            }
        }
    }
}

/// Keeps the connection up. Returns when another session took over and the user wants it back, or when a minute of
/// trying was for nothing: perhaps the session has ended, which only signing in tells.
async fn sockets(cx: &Shared) {
    let Some(api) = cx.api() else { return };
    if cx.store.get("replaced").as_deref() == Some("1") {
        return cx.paused().await;
    }
    let mut attempt = 0usize;
    loop {
        cx.emit(Event::Net(Net::Connecting));
        let endpoints = &api.acc.sockets;
        let Some(endpoint) = endpoints.get(attempt % endpoints.len().max(1)) else {
            cx.emit(Event::Notice("Máy chủ không cung cấp kênh realtime".into()));
            return cx.reconnect.notified().await;
        };
        let connect = tokio::time::timeout(Duration::from_secs(15), socket::connect(&api.client, endpoint));
        let code = match connect.await {
            Ok(Ok((writer, reader))) => {
                *cx.writer.lock().await = Some(writer);
                let code = cx.pump(reader, api.acc.ping, &mut attempt).await;
                if let Some(mut w) = cx.writer.lock().await.take() {
                    w.close().await;
                }
                code
            }
            _ => 1006,
        };
        crate::log::write(format!("socket closed: {code}"));
        if matches!(code, socket::DUPLICATE | socket::KICKED) {
            // Retrying at once would fight the other session forever.
            let _ = cx.store.set("replaced", "1");
            return cx.paused().await;
        }
        cx.emit(Event::Net(Net::Connecting));
        let wait = Duration::from_secs(1 << attempt.min(5));
        attempt += 1;
        if attempt > 6 {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = cx.reconnect.notified() => {}
        }
    }
}

impl Ctx {
    fn new(dir: PathBuf, store: Store, events: async_channel::Sender<Event>, media: reqwest::Client) -> Self {
        Self {
            dir,
            store,
            events,
            api: RefCell::default(),
            writer: Default::default(),
            me: Cell::new(0),
            last_cli: Cell::new(0),
            waiting: RefCell::default(),
            finished: RefCell::default(),
            requests: RefCell::default(),
            request_id: Cell::new(0),
            sync_events: RefCell::default(),
            drained: RefCell::default(),
            archive: RefCell::default(),
            unknown: RefCell::default(),
            lookup: Notify::new(),
            session: RefCell::default(),
            media,
            downloads: RefCell::default(),
            texts: Default::default(),
            media_slots: Semaphore::new(6),
            reconnect: Notify::new(),
            hole: Cell::new(false),
            checked: RefCell::default(),
            queue_pages: Cell::new(0),
            live_seen: Cell::new(false),
            opened: Cell::new(None),
            crowds: RefCell::default(),
            asked: RefCell::default(),
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.events.try_send(e);
    }

    fn api(&self) -> Option<Api> {
        self.api.borrow().clone()
    }

    fn need_api(&self) -> Result<Api> {
        self.api().ok_or_else(|| Error::Other("Chưa kết nối tới Zalo".into()))
    }

    /// Another session has taken over: waits for the user to want it back.
    async fn paused(&self) {
        self.emit(Event::Net(Net::Replaced));
        self.reconnect.notified().await;
        let _ = self.store.set("replaced", "");
    }

    /// Waits for a sign-in that is under way, so what is sent right after the start goes out instead of failing.
    async fn api_soon(&self) -> Result<Api> {
        for _ in 0..80 {
            // No task, no sign-in: signed out or offline.
            if self.api().is_some() || self.session.borrow().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        self.need_api()
    }

    fn session_path(&self) -> PathBuf {
        self.dir.join("session.bin")
    }

    /// Client ids double as timestamps and must be unique per message.
    fn next_cli(&self) -> u64 {
        let id = now_ms().max(self.last_cli.get() + 1);
        self.last_cli.set(id);
        id
    }

    fn show_cached(&self) {
        let me = self.store.get("me").and_then(|s| {
            let v: Value = serde_json::from_str(&s).ok()?;
            Some(Contact {
                id: id_of(&v["id"]),
                name: str_of(&v["name"]),
                avatar: str_of(&v["avatar"]),
                ..Default::default()
            })
        });
        let Some(me) = me else { return };
        self.me.set(me.id);
        self.emit(Event::Me(me));
        self.emit(Event::Pin(self.store.get("pin").unwrap_or_default()));
        self.show_lists();
    }

    fn show_lists(&self) {
        if let Ok(list) = self.store.convs() {
            self.emit(Event::Convs(list));
        }
        if let (Ok(friends), Ok(groups)) = (self.store.contacts(Kind::User), self.store.contacts(Kind::Group)) {
            self.emit(Event::Contacts { friends, groups });
        }
    }

    fn show_conv(&self, t: Thread) {
        if let Ok(Some(c)) = self.store.conv(t) {
            self.emit(Event::Conv(c));
        }
    }

    async fn sign_in(&self, session: &Session) -> Result<()> {
        let mut client = Client::new(&session.imei, Some(&session.cookies))?;
        let cached: Option<(String, u32)> = self.store.get("web_version").and_then(|s| serde_json::from_str(&s).ok());
        // Looked up once a day: it costs a page load before anything else can start.
        match cached.clone().filter(|_| self.fresh("web_version_at", Duration::from_secs(86_400))) {
            Some(known) => client.api_version = known.1,
            None => {
                if let Some(found) = client.detect_version(cached).await {
                    client.api_version = found.1;
                    self.store.set("web_version", &serde_json::to_string(&found)?)?;
                    self.store.set("web_version_at", &now_ms().to_string())?;
                }
            }
        }
        let acc = client.sign_in().await?;
        let uid = acc.uid;
        let cloud = acc.cloud;
        let api = Api { client, acc: Arc::new(acc) };
        let me = api.me().await.unwrap_or_default();
        let me = Contact { id: uid, ..me };

        if self.store.get("uid").is_some_and(|old| old != uid.to_string()) {
            self.store.wipe()?;
        }
        self.store.set("uid", &uid.to_string())?;
        self.store.set("cloud", &cloud.to_string())?;
        self.add_cloud()?;
        self.store.set("me", &serde_json::json!({ "id": uid, "name": me.name, "avatar": me.avatar }).to_string())?;
        vault::save(&self.session_path(), &Session { imei: session.imei.clone(), cookies: api.client.jar.export()? })?;
        self.me.set(uid);
        *self.api.borrow_mut() = Some(api);
        self.emit(Event::Me(me));
        if self.store.get("synced").is_none() {
            self.emit(Event::Sync(SyncState::Never));
        }
        self.show_lists();
        Ok(())
    }

    /// Whether the time stored under `key` is no longer ago than this.
    fn fresh(&self, key: &str, age: Duration) -> bool {
        let at = self.store.get(key).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        now_ms().saturating_sub(at) < age.as_millis() as u64
    }

    /// The conversation with oneself is not among the friends, but can be found and written to like one.
    fn add_cloud(&self) -> Result<()> {
        match self.store.get("cloud").and_then(|s| s.parse().ok()) {
            Some(id) if id != 0 => {
                let name = "Cloud của tôi".to_owned();
                self.store.put_contact(Kind::User, &Contact { id, name, is_friend: true, ..Default::default() })
            }
            _ => Ok(()),
        }
    }

    async fn hide(&self, t: Thread, on: bool) -> Result<()> {
        self.need_api()?.hide(t, on).await?;
        self.mark(t, Flag::Hidden, on as i64)?;
        self.show_lists();
        let hint = if on { "Đã ẩn. Gõ mã PIN vào ô tìm kiếm để xem lại" } else { "Đã bỏ ẩn" };
        self.emit(Event::Notice(hint.into()));
        Ok(())
    }

    fn mark(&self, t: Thread, flag: Flag, value: i64) -> Result<()> {
        self.store.flag(t, flag, value)?;
        self.show_conv(t);
        Ok(())
    }

    /// What conversations are marked as. A failure keeps the last known state.
    async fn sync_flags(&self) -> Result<()> {
        let api = self.need_api()?;
        let (pinned, muted, hidden, archived) = tokio::join!(api.pinned(), api.muted(), api.hidden(), api.archived());
        let on = |list: Vec<Thread>| -> Vec<(Thread, i64)> { list.into_iter().map(|t| (t, 1)).collect() };
        let mut counts = vec![];
        for (flag, list) in [
            (Flag::Pinned, pinned.map(on)),
            (Flag::Muted, muted),
            (Flag::Archived, archived.map(on)),
            (
                Flag::Hidden,
                hidden.map(|(pin, list)| {
                    let _ = self.store.set("pin", &pin);
                    self.emit(Event::Pin(pin));
                    on(list)
                }),
            ),
        ] {
            match list {
                Ok(list) => {
                    self.store.set_flags(flag, &list)?;
                    // Not necessarily anybody we know, and never asked about otherwise.
                    if flag == Flag::Hidden {
                        list.iter().for_each(|(t, _)| self.identify(*t));
                    }
                    counts.push(format!("{flag:?} {}", list.len()));
                }
                Err(e) => quiet(&e),
            }
        }
        crate::log::write(counts.join(", "));
        self.show_lists();
        Ok(())
    }

    async fn sync_people(&self) -> Result<()> {
        // Closing and reopening the window signs in again; the lists do not change that fast.
        if self.fresh("people_at", Duration::from_secs(3600)) {
            return Ok(());
        }
        let api = self.need_api()?;
        self.store.set_contacts(Kind::User, &api.friends().await?)?;
        self.add_cloud()?;
        self.show_lists();
        let ids = api.group_ids().await?;
        let mut groups = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(100) {
            groups.extend(api.groups(chunk).await?.into_iter().map(|g| g.contact));
        }
        self.store.set_contacts(Kind::Group, &groups)?;
        self.store.set("people_at", &now_ms().to_string())?;
        self.show_lists();
        Ok(())
    }

    async fn logout(&self) {
        for h in self.session.borrow_mut().drain(..) {
            h.abort();
        }
        if let Some(mut w) = self.writer.lock().await.take() {
            w.close().await;
        }
        let api = self.api.borrow_mut().take();
        if let Some(api) = api {
            // Best effort: local data goes away even when the server cannot be told.
            let _ = tokio::time::timeout(Duration::from_secs(6), api.client.logout()).await;
        }
        self.me.set(0);
        self.unknown.borrow_mut().clear();
        self.drained.borrow_mut().clear();
        self.archive.borrow_mut().clear();
        let _ = std::fs::remove_file(self.session_path());
        let _ = self.store.wipe();
        prune(&self.dir.join("cache"), 0);
        self.emit(Event::Convs(vec![]));
        self.emit(Event::NeedLogin(None));
    }

    // ---- socket ----

    /// Reads until the connection ends and returns its close code.
    async fn pump(self: &Rc<Self>, mut reader: Reader, ping: Duration, attempt: &mut usize) -> u16 {
        let mut timer = tokio::time::interval(ping.max(Duration::from_secs(5)));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        timer.tick().await;
        loop {
            let frame = tokio::select! {
                f = reader.next() => f,
                _ = self.reconnect.notified() => return 1006,
                _ = timer.tick() => {
                    let mut w = self.writer.lock().await;
                    match w.as_mut() {
                        Some(w) => match w.ping().await { Ok(()) => continue, Err(_) => return 1006 },
                        _ => return 1006,
                    }
                }
            };
            match frame {
                Frame::Closed(code) => return code,
                Frame::Ready => {
                    *attempt = 0;
                    crate::log::write("socket ready");
                    self.emit(Event::Net(Net::Online));
                    self.queue_pages.set(0);
                    self.live_seen.set(false);
                    self.checked.borrow_mut().clear();
                    self.hole.set(self.queue_at(true) == 0);
                    if let Some(w) = self.writer.lock().await.as_mut() {
                        for group in [false, true] {
                            // What came since the last action read, and the newest whatever that says.
                            for (i, last) in [self.queue_at(group), 0].into_iter().enumerate() {
                                let id = group as u32 * 2 + i as u32;
                                if (i == 1 || last != 0) && w.request_recent(id, group, last, true).await.is_err() {
                                    return 1006;
                                }
                            }
                        }
                    }
                }
                Frame::Data { cmd, code, data, .. } if (590..=592).contains(&cmd) => self.answered(cmd, code, data),
                Frame::Data { cmd, sub, data, .. } => {
                    if let Err(e) = self.frame(cmd, sub, data) {
                        crate::log::write(format!("frame {cmd}/{sub}: {e}"));
                        self.emit(Event::Notice(e.to_string()));
                    }
                }
            }
        }
    }

    fn frame(self: &Rc<Self>, cmd: u16, sub: u8, data: Value) -> Result<()> {
        let list = |k: &str| data[k].as_array().map(Vec::as_slice).unwrap_or_default();
        match (cmd, sub) {
            (501 | 521 | 551, 0) => {
                let group = cmd == 521;
                let (msgs, kind) = if group { ("groupMsgs", Kind::Group) } else { ("msgs", Kind::User) };
                if !self.live_seen.replace(true) {
                    let keys: Vec<_> = data.as_object().into_iter().flatten().map(|(k, _)| k.as_str()).collect();
                    crate::log::write(format!("live frame {cmd}: {}", keys.join(" ")));
                }
                self.incoming(list(msgs), kind, true)?;
                // Read, so it need not come again after the next time we were away.
                self.queue_read(group, &data).map(drop)
            }
            (510, 1) => self.queued(false, &data, list("msgs")),
            (511, 1) => self.queued(true, &data, list("groupMsgs")),
            (610..=612, _) => {
                let sets = [("reacts", Kind::User), ("reactGroups", Kind::Group)];
                sets.iter()
                    .try_for_each(|(k, kind)| list(k).iter().try_for_each(|r| self.reaction(r, *kind, cmd == 612)))
            }
            (601, 0) => {
                list("controls").iter().for_each(|c| self.control(&c["content"]));
                Ok(())
            }
            (602, 0) => {
                list("actions").iter().for_each(|a| self.typing(a));
                Ok(())
            }
            (502, 0) => {
                for d in list("delivereds") {
                    let uid = id_of(&d["deliveredUids"][0]);
                    self.receipt(Thread { kind: Kind::User, id: uid }, d, Status::Delivered)?;
                }
                list("seens")
                    .iter()
                    .try_for_each(|s| self.receipt(Thread { kind: Kind::User, id: id_of(&s["idTo"]) }, s, Status::Seen))
            }
            (522, 0) => {
                for (k, status) in [("delivereds", Status::Delivered), ("groupSeens", Status::Seen)] {
                    for d in list(k) {
                        self.receipt(Thread { kind: Kind::Group, id: id_of(&d["groupId"]) }, d, status)?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The last action read from the server's queue of messages, 0 when none was.
    fn queue_at(&self, group: bool) -> u64 {
        self.store.get(if group { "queue:511" } else { "queue:510" }).and_then(|s| s.parse().ok()).unwrap_or(0)
    }

    fn queue_read(&self, group: bool, data: &Value) -> Result<u64> {
        let last = id_of(&data["lastActionId"]);
        if last > self.queue_at(group) {
            self.store.set(if group { "queue:511" } else { "queue:510" }, &last.to_string())?;
        }
        Ok(last)
    }

    /// What was queued while we were away, one page at a time.
    fn queued(self: &Rc<Self>, group: bool, data: &Value, msgs: &[Value]) -> Result<()> {
        let evicted = data["queueStatus"].as_object().is_some_and(|q| q.values().any(|s| int_of(&s["evict"]) == 1));
        if evicted {
            self.hole.set(true);
        }
        self.incoming(msgs, if group { Kind::Group } else { Kind::User }, false)?;
        let last = self.queue_read(group, data)?;
        let more = data["more"].as_bool().unwrap_or_else(|| int_of(&data["more"]) == 1);
        crate::log::write(format!(
            "queue {group}: {} messages, more {more}, cursor {}, evicted {evicted}",
            msgs.len(),
            last != 0
        ));
        if !more || last == 0 {
            return Ok(());
        }
        if self.queue_pages.replace(self.queue_pages.get() + 1) > 80 {
            self.hole.set(true);
            return Ok(());
        }
        let cx = self.clone();
        let h = spawn_local(async move {
            if let Some(w) = cx.writer.lock().await.as_mut() {
                let _ = w.request_recent(8 + cx.queue_pages.get(), group, last, false).await;
            }
        });
        self.session.borrow_mut().push(h.abort_handle());
        Ok(())
    }

    fn incoming(&self, raw: &[Value], kind: Kind, live: bool) -> Result<()> {
        let me = self.me.get();
        let mut touched = HashSet::new();
        let mut fresh = vec![];
        let mut known: HashMap<Thread, (i64, bool)> = HashMap::new();
        let mut missed = 0;
        self.store.batch(|store| {
            for (t, m) in raw.iter().filter_map(|r| parse_message(r, kind, me)) {
                touched.insert(t);
                match m {
                    Ok(m) => {
                        // What came while we were away is new when it is later than all we had. A chat we had
                        // nothing of is history being filled in.
                        let (last, quiet) = match known.get(&t) {
                            Some(known) => *known,
                            None => {
                                let conv = store.conv(t)?;
                                *known.entry(t).or_insert((
                                    conv.as_ref().map_or(0, |c| c.last_ts),
                                    conv.is_some_and(|c| c.quiet()),
                                ))
                            }
                        };
                        let new = live || (last > 0 && m.ts > last);
                        let unread = new && m.from != me;
                        if kind == Kind::Group && new && self.hole.get() && self.checked.borrow_mut().insert(t.id) {
                            let key = format!("gap:{}", t.id);
                            if last > 0 && store.get(&key).is_none_or(|v| v.is_empty()) {
                                store.set(&key, &last.to_string())?;
                            }
                        }
                        if m.from == me && new {
                            // Answered from another device.
                            store.ensure_conv(t)?;
                            store.read(t)?;
                        }
                        if store.put_msg(t, &m, unread)? {
                            missed += (unread && !live && !quiet) as u32;
                            fresh.push((t, m));
                        } else if m.from == me {
                            self.emit(Event::Sent { thread: t, cli: m.cli_id, id: m.id });
                            if let Some(msg) = store.msg(t, m.id)? {
                                self.emit(Event::Updated { thread: t, msg });
                            }
                        }
                    }
                    Err(id) => {
                        store.recall(t, id)?;
                        if let Some(msg) = store.msg(t, id)? {
                            self.emit(Event::Updated { thread: t, msg });
                        }
                    }
                }
            }
            Ok(())
        })?;
        for t in touched {
            self.show_conv(t);
            self.identify(t);
        }
        for (thread, msg) in fresh {
            self.emit(Event::Message { thread, msg, live });
        }
        if missed > 0 {
            self.emit(Event::Missed(missed));
        }
        Ok(())
    }

    /// Queues a profile lookup for a thread we have no name for.
    fn identify(&self, t: Thread) {
        if matches!(self.store.contact(t), Ok(Some(_))) || !self.unknown.borrow_mut().insert(t) {
            return;
        }
        self.lookup.notify_one();
    }

    /// Resolves the queued unknown threads, one request per kind.
    async fn resolve_unknown(&self) -> Result<()> {
        let api = self.need_api()?;
        let ids: Vec<Thread> = self.unknown.borrow_mut().drain().collect();
        for kind in [Kind::User, Kind::Group] {
            let ids: Vec<u64> = ids.iter().filter(|t| t.kind == kind).map(|t| t.id).collect();
            if ids.is_empty() {
                continue;
            }
            let found = match kind {
                Kind::User => api.users(&ids).await?,
                Kind::Group => api.groups(&ids).await?.into_iter().map(|g| g.contact).collect(),
            };
            for id in ids {
                let t = Thread { kind, id };
                // An empty entry records that the server does not know this id, so it is not asked again.
                let c = found.iter().find(|c| c.id == id).cloned().unwrap_or(Contact { id, ..Default::default() });
                self.store.put_contact(kind, &c)?;
                self.show_conv(t);
            }
        }
        Ok(())
    }

    fn reaction(&self, raw: &Value, kind: Kind, live: bool) -> Result<()> {
        let me = self.me.get();
        let (from, to) = (id_of(&raw["uidFrom"]), id_of(&raw["idTo"]));
        let id = if kind == Kind::Group || from == 0 || from == me { to } else { from };
        let c = unwrap_json(&raw["content"]);
        let msg_id = id_of(&c["rMsg"][0]["gMsgID"]);
        if id == 0 || msg_id == 0 {
            return Ok(());
        }
        let t = Thread { kind, id };
        let icon = if int_of(&c["rType"]) < 0 { String::new() } else { str_of(&c["rIcon"]) };
        self.store.react(t, msg_id, if from == 0 { me } else { from }, &icon)?;
        if live && let Some(msg) = self.store.msg(t, msg_id)? {
            self.emit(Event::Updated { thread: t, msg });
        }
        Ok(())
    }

    fn control(self: &Rc<Self>, c: &Value) {
        if c["act_type"] == "transfer_sync2" {
            if let Some(tx) = self.sync_events.borrow().as_ref() {
                let _ = tx.send((str_of(&c["act"]), unwrap_json(&c["data"])));
            }
            return;
        }
        if matches!(c["act_type"].as_str(), Some("mute" | "pinned_convers" | "hidden_chat" | "archived_chat")) {
            let cx = self.clone();
            let h = spawn_local(async move {
                // The change may take a moment to show up in the lists.
                tokio::time::sleep(Duration::from_secs(1)).await;
                let _ = cx.sync_flags().await.inspect_err(quiet);
            });
            self.session.borrow_mut().push(h.abort_handle());
            return;
        }
        if let Some(kind @ ("fr" | "group")) = c["act_type"].as_str() {
            let (kind, act, data) = (kind.to_owned(), str_of(&c["act"]), unwrap_json(&c["data"]));
            let cx = self.clone();
            let h = spawn_local(async move {
                if let Err(e) = cx.social(kind, act, data).await {
                    quiet(&e);
                }
            });
            self.session.borrow_mut().push(h.abort_handle());
            return;
        }
        if c["act_type"] != "file_done" {
            return;
        }
        let (id, url) = (str_of(&c["fileId"]), str_of(&c["data"]["url"]));
        match self.waiting.borrow_mut().remove(&id) {
            Some(tx) => drop(tx.send(url)),
            None => {
                let mut done = self.finished.borrow_mut();
                // Uploads from other devices land here too; nobody will claim those.
                if done.len() > 64 {
                    done.clear();
                }
                done.insert(id, url);
            }
        }
    }

    fn typing(&self, a: &Value) {
        if a["act_type"] != "typing" {
            return;
        }
        let Ok(d) = serde_json::from_str::<Value>(&format!("{{{}}}", str_of(&a["data"]))) else { return };
        let uid = id_of(&d["uid"]);
        let thread = match a["act"].as_str() {
            Some("gtyping") => Thread { kind: Kind::Group, id: id_of(&d["gid"]) },
            _ => Thread { kind: Kind::User, id: uid },
        };
        let name = self.store.contact(Thread { kind: Kind::User, id: uid }).ok().flatten().map(|c| c.name);
        self.emit(Event::Typing { thread, name: name.unwrap_or_default() });
    }

    fn receipt(&self, t: Thread, raw: &Value, status: Status) -> Result<()> {
        let id = [id_of(&raw["realMsgId"]), id_of(&raw["msgId"])].into_iter().find(|i| *i != 0).unwrap_or(0);
        let mine = raw["seenUids"].as_array().is_some_and(|l| l.len() == 1 && id_of(&l[0]) == self.me.get());
        if t.id == 0 || id == 0 {
            return Ok(());
        }
        if mine {
            // Read on another device.
            self.store.read(t)?;
            self.show_conv(t);
            return Ok(());
        }
        self.store.receipt(t, self.me.get(), id, status)?;
        self.emit(Event::Receipt { thread: t, id, status });
        Ok(())
    }

    // ---- history sync ----

    /// Sends a request over the socket and waits for its answer.
    async fn ask(&self, cmd: u16, data: Value, wait: Duration) -> Result<Value> {
        let id = format!("req_{}", self.request_id.replace(self.request_id.get() + 1) + 100);
        let (tx, rx) = oneshot::channel();
        // The answer may omit the id, so the command is part of the key.
        let key = format!("{cmd}:{id}");
        self.requests.borrow_mut().insert(key.clone(), tx);
        let sent = match self.writer.lock().await.as_mut() {
            Some(w) => w.send(cmd, 0, &serde_json::json!({ "data": data, "reqId": id })).await,
            None => Err(Error::Other("Chưa kết nối tới Zalo".into())),
        };
        let answer = match sent {
            Ok(()) => tokio::time::timeout(wait, rx).await,
            Err(e) => {
                self.requests.borrow_mut().remove(&key);
                return Err(e);
            }
        };
        self.requests.borrow_mut().remove(&key);
        let Ok(Ok((code, data))) = answer else { return Err(Error::Other("Máy chủ không trả lời".into())) };
        match if code != 0 { code } else { int_of(&data["err"]) } {
            0 => Ok(data),
            code => Err(Error::Api { code, message: "Máy chủ từ chối yêu cầu đồng bộ".into() }),
        }
    }

    fn answered(&self, cmd: u16, code: i64, data: Value) {
        let mut waiting = self.requests.borrow_mut();
        let exact = format!("{cmd}:{}", str_of(&data["reqId"]));
        let prefix = format!("{cmd}:");
        let key = if waiting.contains_key(&exact) {
            Some(exact)
        } else {
            waiting.keys().find(|k| k.starts_with(&prefix)).cloned()
        };
        if let Some(tx) = key.and_then(|k| waiting.remove(&k)) {
            let inner = if data["data"].is_object() { data["data"].clone() } else { data };
            let _ = tx.send((code, inner));
        }
    }

    fn syncing(&self, s: SyncState) {
        crate::log::write(format!("sync: {s:?}"));
        self.emit(Event::Sync(s));
    }

    async fn sync_history(self: &Rc<Self>) -> Result<()> {
        if self.sync_events.borrow().is_some() {
            return Ok(());
        }
        match self.run_sync().await {
            Ok((conversations, messages)) => {
                self.store.set("synced", "1")?;
                self.syncing(SyncState::Done { conversations, messages });
            }
            Err(e) => self.syncing(SyncState::Failed(e.to_string())),
        }
        *self.sync_events.borrow_mut() = None;
        Ok(())
    }

    async fn run_sync(self: &Rc<Self>) -> Result<(usize, usize)> {
        let api = self.need_api()?;
        self.syncing(SyncState::Working("Đang chuẩn bị đồng bộ…".into()));
        let wasm = Arc::new(sync::download_module(&api.client).await?);
        let identity = Arc::new(new_keys(wasm.clone()).await?);
        let from = now_ms().saturating_sub(SYNC_DAYS * 86_400_000);

        let all =
            serde_json::json!([{ "partition": "", "from": from, "to": 9_007_199_254_740_991u64, "limit": i32::MAX }]);
        let mut convs = HashMap::new();
        for chunk in self.sync_session(&wasm, &identity, "conversation", all, 0).await? {
            convs.extend(sync::conversations(&chunk)?.into_iter().map(|c| (c.partition.clone(), c)));
        }
        let mut convs: Vec<_> = convs.into_values().collect();
        convs.sort_by_key(|c| -c.last_ts);
        let (total, mut messages) = (convs.len(), 0);
        self.syncing(SyncState::Progress { done: 0, total, messages });

        let mut ids = HashMap::new();
        for (i, part) in convs.chunks(30).enumerate() {
            let queries: Vec<Value> = part
                .iter()
                .map(|c| serde_json::json!({ "partition": c.partition, "from": from, "to": c.last_ts, "limit": i32::MAX }))
                .collect();
            let chunks = self.sync_session(&wasm, &identity, "message", queries.into(), i as u32 + 1).await?;
            messages += self.keep(&api, part, chunks, &mut ids).await?;
            self.show_lists();
            self.syncing(SyncState::Progress { done: ((i + 1) * 30).min(total), total, messages });
        }
        Ok((total, messages))
    }

    /// One request to the phone: ask, collect what it uploads, decrypt.
    async fn sync_session(
        &self,
        wasm: &Arc<Vec<u8>>,
        identity: &Arc<sync::Keys>,
        kind: &str,
        queries: Value,
        index: u32,
    ) -> Result<Vec<Vec<u8>>> {
        let ephemeral = Arc::new(new_keys(wasm.clone()).await?);
        let mut rnd = [0; 16];
        getrandom::fill(&mut rnd).map_err(|_| Error::Crypto("rng"))?;
        let sync_id = hex::encode(rnd);
        let (tx, mut rx) = mpsc::unbounded_channel();
        *self.sync_events.borrow_mut() = Some(tx);

        let collected = async {
            let ask = sync::request(&sync_id, kind, queries, index, identity, &ephemeral);
            self.ask(590, ask, Duration::from_secs(12)).await?;
            let (mut wait, mut woken) = (CONFIRM, false);
            let (mut files, mut count) = (std::collections::BTreeMap::new(), None);
            while count != Some(files.len()) {
                let Ok(Some((act, data))) = tokio::time::timeout(wait, rx.recv()).await else {
                    return Err(Error::Other(
                        "Điện thoại không phản hồi. Hãy mở Zalo trên điện thoại rồi thử lại".into(),
                    ));
                };
                if str_of(&data["syncId"]) != sync_id {
                    continue;
                }
                if act == "transfer_status" {
                    let status = int_of(&data["status"]);
                    crate::log::write(format!("sync device status {status}"));
                    if let Some(why) = sync::device_error(status) {
                        return Err(Error::Other(why.into()));
                    }
                    wait = match status {
                        2 | 3 => CONFIRM,
                        _ => BATCH,
                    };
                    if status == 3 {
                        let text = "Mở Zalo trên điện thoại và đồng ý đồng bộ tin nhắn";
                        self.syncing(SyncState::Working(text.into()));
                    }
                    if status == 2 && !std::mem::replace(&mut woken, true) {
                        self.syncing(SyncState::Working("Đang gọi Zalo trên điện thoại, hãy mở ứng dụng lên".into()));
                        let wake = serde_json::json!({ "syncId": sync_id, "toDevice": 0 });
                        let _ = self.ask(592, wake, Duration::from_secs(3)).await;
                    }
                } else if let Some((idx, last, file)) = sync::batch(&data) {
                    files.insert(idx, file);
                    if last {
                        count = Some(idx as usize + 1);
                    }
                    wait = BATCH;
                }
            }
            Ok(files)
        }
        .await;

        let reason = if collected.is_ok() { 1 } else { 2 };
        let release = serde_json::json!({ "syncId": sync_id, "toDevice": 0, "reason": reason });
        let _ = self.ask(591, release, Duration::from_secs(3)).await;

        let mut files = vec![];
        for (idx, file) in collected? {
            match file {
                Ok((url, keys)) => files.push((keys, self.sync_file(&url).await?)),
                // The phone could not read this part; the rest is still good.
                Err(code) => crate::log::write(format!("sync batch {idx} failed: {code}")),
            }
        }
        let (wasm, identity) = (wasm.clone(), identity.clone());
        let open = tokio::task::spawn_blocking(move || sync::unpack(&wasm, &files, &identity, &ephemeral));
        open.await.map_err(|_| Error::Crypto("sync worker"))?
    }

    async fn sync_file(&self, url: &str) -> Result<Vec<u8>> {
        let mut res = self.media.get(url).send().await?.error_for_status()?;
        let mut buf = vec![];
        while let Some(chunk) = res.chunk().await? {
            if buf.len() + chunk.len() > SYNC_LIMIT {
                return Err(Error::Other("Dữ liệu đồng bộ quá lớn".into()));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }

    /// Stores one group of synced conversations and returns how many messages were new.
    async fn keep(
        &self,
        api: &Api,
        convs: &[sync::Conversation],
        chunks: Vec<Vec<u8>>,
        ids: &mut HashMap<String, u64>,
    ) -> Result<usize> {
        let mut parts = vec![];
        for chunk in &chunks {
            parts.extend(sync::messages(chunk)?);
        }
        let raws = || parts.iter().flat_map(|p| &p.1);
        let mut noised: HashSet<String> = convs.iter().map(|c| c.id.clone()).collect();
        noised.extend(raws().map(|r| r.sender.clone()));
        noised.extend(raws().filter_map(|r| r.quote.as_ref().map(|q| q.0.clone())));
        noised.retain(|n| !n.is_empty() && !ids.contains_key(n));
        for some in noised.into_iter().collect::<Vec<_>>().chunks(50) {
            ids.extend(api.resolve_ids(some).await?);
        }

        let senders: HashSet<u64> = raws().filter_map(|r| ids.get(&r.sender).copied()).collect();
        let mut names = HashMap::new();
        let mut unknown = vec![];
        for id in senders {
            match self.store.contact(Thread { kind: Kind::User, id })? {
                Some(c) => drop(names.insert(id, c.name)),
                None => unknown.push(id),
            }
        }
        for some in unknown.chunks(50) {
            // Names are decoration: a failed lookup must not lose the messages.
            for c in api.users(some).await.unwrap_or_default() {
                self.store.put_contact(Kind::User, &c)?;
                names.insert(c.id, c.name);
            }
        }

        let me = self.me.get();
        self.store.batch(|s| {
            let mut n = 0;
            for (partition, list) in parts {
                let Some((kind, noised)) = partition.split_once('/') else { continue };
                let Some(id) = ids.get(noised).copied() else { continue };
                let t = Thread { kind: if kind == "group" { Kind::Group } else { Kind::User }, id };
                for m in list.into_iter().filter_map(|r| sync::to_message(r, me, ids, &names)) {
                    n += s.put_msg(t, &m, false)? as usize;
                }
                self.identify(t);
            }
            Ok(n)
        })
    }

    // ---- commands ----

    async fn handle(self: &Rc<Self>, cmd: Cmd) -> Result<()> {
        match cmd {
            Cmd::StartQr | Cmd::Logout => unreachable!("handled by the run loop"),
            Cmd::Open(t) => {
                self.opened.set(Some(t));
                self.open_thread(t).await
            }
            Cmd::Older(t, ts, id) => self.older(t, ts, id).await,
            Cmd::SendText { thread, text, quote, mentions } => self.send_text(thread, text, quote, mentions).await,
            Cmd::SendFiles(t, files) => self.send_files(t, files).await,
            Cmd::SendSticker(t, s) => self.send_sticker(t, s).await,
            Cmd::Retry(t, cli, mentions) => self.retry(t, cli, mentions).await,
            Cmd::Discard(t, cli) => {
                self.store.discard(t, cli)?;
                self.emit(Event::Discarded { thread: t, cli });
                Ok(())
            }
            Cmd::React(t, id, code) => {
                let api = self.need_api()?;
                let Some(m) = self.store.msg(t, id)? else { return Ok(()) };
                let rtype = crate::REACTIONS.iter().find(|r| r.0 == code).map_or(-1, |r| r.1 as i32);
                let me = self.me.get();
                let before = m.reacts.iter().find(|r| r.0 == me).map_or(String::new(), |r| r.1.clone());
                let show = |icon: &str| -> Result<()> {
                    self.store.react(t, id, me, icon)?;
                    if let Some(msg) = self.store.msg(t, id)? {
                        self.emit(Event::Updated { thread: t, msg });
                    }
                    Ok(())
                };
                show(code)?;
                let res = api.react(t, &m, code, rtype).await;
                if res.is_err() {
                    show(&before)?;
                }
                res
            }
            Cmd::Recall(t, id) => {
                let Some(m) = self.store.msg(t, id)? else { return Ok(()) };
                self.need_api()?.undo(t, id, m.cli_id).await?;
                self.store.recall(t, id)?;
                if let Some(msg) = self.store.msg(t, id)? {
                    self.emit(Event::Updated { thread: t, msg });
                }
                self.show_conv(t);
                Ok(())
            }
            Cmd::Typing(t) => {
                // Best effort: a lost typing hint is not worth telling anyone about.
                if let Some(api) = self.api() {
                    let _ = api.typing(t).await;
                }
                Ok(())
            }
            Cmd::Seen(t) => self.seen(t).await,
            Cmd::Members(group) => self.members(group).await,
            Cmd::Jump(t, id) => {
                let Some(m) = self.store.msg(t, id)? else {
                    return Err(Error::Other("Tin nhắn này chưa được lưu trên máy".into()));
                };
                let mut msgs = self.store.page(t, Some((m.ts, m.id)), PAGE)?;
                let after = self.store.page_from(t, (m.ts, m.id), PAGE * 2)?;
                let more = after.len() as u32 == PAGE * 2;
                msgs.extend(after);
                self.emit(Event::Around { thread: t, msgs, focus: id, more });
                Ok(())
            }
            Cmd::Newer(t, ts, id) => {
                // The position itself comes along, so one more is asked for.
                let mut msgs = self.store.page_from(t, (ts, id), PAGE + 1)?;
                let end = msgs.len() as u32 <= PAGE;
                msgs.retain(|m| m.id != id);
                self.emit(Event::Newer { thread: t, msgs, end });
                Ok(())
            }
            Cmd::Sync => self.sync_history().await,
            Cmd::Pin(t, on) => {
                self.need_api()?.pin(t, on).await?;
                self.mark(t, Flag::Pinned, on as i64)
            }
            Cmd::Mute(t, secs) => {
                self.need_api()?.mute(t, secs).await?;
                self.mark(t, Flag::Muted, if secs > 0 { now_ms() as i64 / 1000 + secs } else { -secs })
            }
            Cmd::Hide(t, on) => self.hide(t, on).await,
            Cmd::Archive(t, on) => {
                self.need_api()?.archive(t, on).await?;
                self.mark(t, Flag::Archived, on as i64)
            }
            Cmd::Remove(t) => {
                self.store.read(t)?;
                self.mark(t, Flag::Removed, now_ms() as i64)?;
                self.emit(Event::Notice("Đã bỏ khỏi danh sách, có tin mới sẽ hiện lại".into()));
                Ok(())
            }
            Cmd::SetPin(pin, hide) => {
                let pin = crypto::md5_hex(pin.as_bytes());
                self.need_api()?.set_pin(&pin).await?;
                self.store.set("pin", &pin)?;
                self.emit(Event::Pin(pin));
                match hide {
                    Some(t) => self.hide(t, true).await,
                    None => Ok(()),
                }
            }
            Cmd::Search(query) => {
                let hits = self.store.search(&query, 50)?;
                self.emit(Event::Search { query, hits });
                Ok(())
            }
            Cmd::Stickers(keyword) => self.stickers(keyword).await,
            Cmd::Packs => self.packs().await,
            Cmd::Pack(id) => self.pack(id).await,
            Cmd::Fetch(url, tx) => {
                let _ = tx.send(self.fetch(&url).await);
                Ok(())
            }
            Cmd::Peek(url, tx) => {
                let _ = tx.send(self.peek(&url).await);
                Ok(())
            }
            Cmd::Forget(url) => {
                let _ = std::fs::remove_file(self.cache_path(&as_jpeg(&url)));
                Ok(())
            }
            Cmd::Download { url, name, open } => {
                let (stop, stopped) = oneshot::channel::<()>();
                if self.downloads.borrow().contains_key(&url) {
                    return Ok(());
                }
                self.downloads.borrow_mut().insert(url.clone(), stop);
                let res = tokio::select! {
                    r = self.download(&url, &name) => Some(r),
                    _ = stopped => None,
                };
                self.downloads.borrow_mut().remove(&url);
                match res {
                    Some(Ok(path)) => {
                        self.store.set_saved(&url, &path)?;
                        self.emit(Event::Downloaded { url, path, open });
                        Ok(())
                    }
                    res => {
                        self.emit(Event::Stopped(url));
                        res.map_or(Ok(()), |r| r.map(drop))
                    }
                }
            }
            Cmd::CancelDownload(url) => {
                self.downloads.borrow_mut().remove(&url);
                Ok(())
            }
            Cmd::LocalCopy { url, name, done } => {
                let path = self.local_copy(&url, &name).await;
                let _ = done.try_send(path.as_ref().ok().cloned());
                self.emit(Event::Stopped(url));
                path.map(drop)
            }
            Cmd::Media(thread, what, before) => {
                let msgs = self.store.media(thread, what, before, 60)?;
                let end = msgs.len() < 60;
                self.emit(Event::Media { thread, what, msgs, end });
                Ok(())
            }
            Cmd::Find(thread, query) => {
                let ids = self.store.search_in(thread, &query, 500)?;
                self.emit(Event::Found { thread, query, ids });
                Ok(())
            }
            Cmd::Forward { from, id, to } => self.forward(from, id, to).await,
            Cmd::SendFolder(t, dir) => self.send_folder(t, dir).await,
            Cmd::SendVideos(t, files) => self.send_videos(t, files).await,
            Cmd::SendVoice(t, path, ms) => self.send_voice(t, path, ms).await,
            Cmd::Requests => self.reload_requests().await,
            Cmd::AnswerRequest(id, accept) => {
                let done = match self.need_api() {
                    Ok(api) => api.answer_request(id, accept).await,
                    Err(e) => Err(e),
                };
                if done.is_err() {
                    self.emit(Event::Requests(self.asked.borrow().clone()));
                    return done;
                }
                self.reload_people().await
            }
            Cmd::UndoRequest(id) => {
                let done = match self.need_api() {
                    Ok(api) => api.undo_request(id).await,
                    Err(e) => Err(e),
                };
                if done.is_err() {
                    self.emit(Event::Requests(self.asked.borrow().clone()));
                    return done;
                }
                self.reload_requests().await
            }
            Cmd::FindPhone(phone) => {
                let found = match self.api() {
                    Some(api) => api.find_phone(&phone).await,
                    None => self.need_api().map(|_| None),
                };
                let found = match found {
                    Ok(found) => found,
                    Err(e) => {
                        // Nobody must wait for an answer that will not come.
                        self.emit(Event::FoundPhone(phone, None));
                        return Err(e);
                    }
                };
                if let Some(c) = &found {
                    let t = Thread { kind: Kind::User, id: c.id };
                    if self.store.contact(t)?.is_none() {
                        self.store.put_contact(Kind::User, c)?;
                    }
                }
                self.emit(Event::FoundPhone(phone, found));
                Ok(())
            }
            Cmd::AddFriend(id, message) => {
                self.need_api()?.request_friend(id, &message).await?;
                self.emit(Event::Notice("Đã gửi lời mời kết bạn".into()));
                self.reload_requests().await
            }
            Cmd::Unfriend(id) => {
                self.need_api()?.unfriend(id).await?;
                self.reload_people().await
            }
            Cmd::CreateGroup(name, members) => {
                let made = match self.need_api() {
                    Ok(api) => api.create_group(&name, &members).await,
                    Err(e) => Err(e),
                };
                let id = match made {
                    Ok(id) => id,
                    Err(e) => {
                        self.emit(Event::Created(None));
                        return Err(e);
                    }
                };
                let t = Thread { kind: Kind::Group, id };
                // Made it is, even if what it looks like does not arrive.
                let _ = self.reload_group(id).await.inspect_err(quiet);
                self.store.start(t)?;
                self.show_lists();
                self.emit(Event::Created(Some(t)));
                Ok(())
            }
            Cmd::ChangeGroup(id, change) => {
                self.need_api()?.change_group(id, &change).await?;
                if matches!(change, GroupChange::Leave | GroupChange::Disband) {
                    let t = Thread { kind: Kind::Group, id };
                    self.store.forget_group(id)?;
                    self.emit(Event::Closed(t));
                    self.show_lists();
                    return Ok(());
                }
                self.reload_group(id).await?;
                self.crowds.borrow_mut().remove(&id);
                self.members(id).await
            }
            Cmd::Reconnect => {
                // Not `notify_one`, which would end the connection being made once it stands.
                self.reconnect.notify_waiters();
                Ok(())
            }
            Cmd::Woke => {
                if self.store.get("replaced").as_deref() != Some("1") {
                    self.reconnect.notify_waiters();
                }
                Ok(())
            }
        }
    }

    async fn open_thread(&self, t: Thread) -> Result<()> {
        let local = self.store.page(t, None, PAGE)?;
        let enough = local.len() as u32 == PAGE || t.kind == Kind::User;
        // Up to where there is no hole: before what was missed, or else the newest here.
        let gap = format!("gap:{}", t.id);
        let whole = self.store.get(&gap).and_then(|s| s.parse().ok());
        let whole = whole.or_else(|| local.iter().rev().find(|m| m.id != 0).map(|m| m.ts));
        self.emit(Event::Page { thread: t, msgs: local, before: None, end: t.kind == Kind::User && !enough });
        if t.kind == Kind::User || self.api().is_none() {
            return Ok(());
        }
        let Ok(new) = self.pull_group(t, 0, whole).await.inspect_err(quiet) else { return Ok(()) };
        self.store.set(&gap, "")?;
        if new > 0 {
            let msgs = self.store.page(t, None, PAGE)?;
            self.emit(Event::Page { thread: t, msgs, before: None, end: false });
            self.show_conv(t);
        }
        Ok(())
    }

    async fn older(&self, t: Thread, ts: i64, id: u64) -> Result<()> {
        let mut msgs = self.store.page(t, Some((ts, id)), PAGE)?;
        let can_pull = t.kind == Kind::Group && self.api().is_some();
        if (msgs.len() as u32) < PAGE && can_pull && !self.drained.borrow().contains(&t.id) {
            let oldest = msgs.first().map_or((ts, id), |m| (m.ts, m.id));
            // Without the network, what is stored still gets shown.
            if let Some(from) = self.store.server_id(t, oldest)? {
                let _ = self.pull_group(t, from, None).await.inspect_err(quiet);
            }
            msgs = self.store.page(t, Some((ts, id)), PAGE)?;
        }
        let end = (msgs.len() as u32) < PAGE && (!can_pull || self.drained.borrow().contains(&t.id));
        self.emit(Event::Page { thread: t, msgs, before: Some((ts, id)), end });
        Ok(())
    }

    /// Fetches group history into the store and returns how many messages were new. Goes on until it meets the time
    /// given, so no hole is left in between, or else until something new came.
    async fn pull_group(&self, t: Thread, before: u64, meet: Option<i64>) -> Result<usize> {
        let (mut cursor, mut sum) = (before, 0);
        // shortcut: 40 pages of 50; a group that went on for longer while we were away keeps a hole.
        for _ in 0..if meet.is_some() { 40 } else { 4 } {
            let (new, oldest, next) = self.pull_group_page(t, cursor).await?;
            sum += new;
            let more = meet.map_or(new == 0, |ts| oldest > ts);
            match next {
                Some(next) if next != cursor && more => cursor = next,
                _ => break,
            }
        }
        Ok(sum)
    }

    /// One request. Returns how many messages were new, the time of the oldest and, when more exist, where to go on.
    async fn pull_group_page(&self, t: Thread, before: u64) -> Result<(usize, i64, Option<u64>)> {
        let api = self.need_api()?;
        let old = before != 0 && self.archive.borrow().contains(&t.id);
        let v = match api.group_history(t.id, before, old).await {
            Ok(v) => v,
            // -69: the server has nothing more for this request.
            Err(Error::Api { code: -69, .. }) => {
                self.drained.borrow_mut().insert(t.id);
                return Ok((0, 0, None));
            }
            Err(e) => return Err(e),
        };
        let more = int_of(&v["hasMore"]) == 1;
        if !more {
            self.drained.borrow_mut().insert(t.id);
        }
        if int_of(&v["isOld"]) == 1 {
            self.archive.borrow_mut().insert(t.id);
        }
        let me = self.me.get();
        let raw = v["groupMsgs"].as_array().map(Vec::as_slice).unwrap_or_default();
        let (new, oldest) = self.store.batch(|s| {
            let (mut n, mut oldest) = (0, i64::MAX);
            for (t, m) in raw.iter().filter_map(|r| parse_message(r, Kind::Group, me)) {
                if let Ok(m) = m {
                    oldest = oldest.min(m.ts);
                    n += s.put_msg(t, &m, false)? as usize;
                }
            }
            Ok((n, oldest))
        })?;
        Ok((new, oldest, Some(id_of(&v["lastMsgId"])).filter(|id| more && *id != 0)))
    }

    /// Stores and shows an outgoing message before the network is involved.
    fn pending(&self, t: Thread, body: Body, msg_type: &str, quote: Option<Box<Quote>>) -> Result<u64> {
        let cli = self.next_cli();
        let msg = Message {
            id: 0,
            cli_id: cli,
            from: self.me.get(),
            from_name: String::new(),
            ts: cli as i64,
            msg_type: msg_type.into(),
            body,
            quote,
            status: Status::Sending,
            reacts: vec![],
        };
        self.store.put_msg(t, &msg, false)?;
        self.emit(Event::Message { thread: t, msg, live: false });
        self.show_conv(t);
        Ok(cli)
    }

    /// Records the outcome of a send. The failed row itself tells the user, along with the reason.
    fn settle(&self, t: Thread, cli: u64, res: Result<u64>) -> Result<()> {
        let id = *res.as_ref().unwrap_or(&0);
        self.store.sent(t, cli, id)?;
        self.emit(Event::Sent { thread: t, cli, id });
        res.map(drop)
    }

    async fn send_text(
        &self,
        t: Thread,
        text: String,
        quote: Option<u64>,
        mentions: Vec<(u64, usize, usize)>,
    ) -> Result<()> {
        let quoted = quote.map(|id| self.store.msg(t, id)).transpose()?.flatten();
        let q = quoted.as_ref().map(|m| {
            Box::new(Quote { owner: m.from, msg_id: m.id, name: m.from_name.clone(), text: m.body.preview() })
        });
        let cli = self.pending(t, Body::Text { text: text.clone() }, "webchat", q)?;
        // One at a time: two quick messages on different connections could swap places.
        let _turn = self.texts.lock().await;
        let res = match self.api_soon().await {
            Ok(api) => api.send_text(t, cli, &text, quoted.as_ref(), &mentions).await,
            Err(e) => Err(e),
        };
        self.settle(t, cli, res)
    }

    async fn retry(&self, t: Thread, cli: u64, mentions: Vec<(u64, usize, usize)>) -> Result<()> {
        let Some(m) = self.store.pending(t, cli)? else { return Ok(()) };
        match m.body {
            Body::Text { text } => {
                self.store.discard(t, cli)?;
                self.emit(Event::Discarded { thread: t, cli });
                self.send_text(t, text, m.quote.map(|q| q.msg_id), mentions).await
            }
            Body::Sticker { id, cate, kind } => {
                self.store.discard(t, cli)?;
                self.emit(Event::Discarded { thread: t, cli });
                let url = packs::picture(id);
                self.send_sticker(t, Sticker { id, cate, kind, url }).await
            }
            Body::Voice { url, ms } => {
                let Some(path) = self.store.own_file(&url).filter(|p| p.is_file()) else {
                    return Err(Error::Other("Bản ghi âm không còn trên máy".into()));
                };
                self.store.discard(t, cli)?;
                self.emit(Event::Discarded { thread: t, cli });
                self.send_voice(t, path, ms).await
            }
            Body::Video { url, .. } => {
                let Some(path) = self.store.own_file(&url).filter(|p| p.is_file()) else {
                    return Err(Error::Other("Hãy chọn lại video để gửi".into()));
                };
                self.store.discard(t, cli)?;
                self.emit(Event::Discarded { thread: t, cli });
                self.send_videos(t, vec![path]).await
            }
            Body::Photo { url, .. } | Body::File { url, .. } => {
                let Some(path) = self.store.own_file(&url).filter(|p| p.exists()) else {
                    return Err(Error::Other("Hãy chọn lại tệp để gửi".into()));
                };
                self.store.discard(t, cli)?;
                self.emit(Event::Discarded { thread: t, cli });
                if path.is_dir() {
                    return self.send_folder(t, path).await;
                }
                self.send_files(t, vec![path]).await
            }
            _ => Err(Error::Other("Không gửi lại được loại tin này".into())),
        }
    }

    /// Sends what a message holds to other conversations, as if it were new.
    async fn forward(&self, from: Thread, id: u64, to: Vec<Thread>) -> Result<()> {
        let Some(m) = self.store.msg(from, id)? else { return Ok(()) };
        let text = match &m.body {
            Body::Text { text } => Some(text.clone()),
            Body::Link { url, .. } => Some(url.clone()),
            Body::Location { lat, lng, .. } => Some(format!("https://www.google.com/maps?q={lat},{lng}")),
            Body::Photo { caption, .. } if !caption.is_empty() => Some(caption.clone()),
            _ => None,
        };
        let file = match &m.body {
            Body::Photo { url, thumb, .. } => {
                let url = if url.is_empty() { thumb } else { url };
                Some((url, format!("anh-{id}.{}", photo_ext(url))))
            }
            Body::File { url, name, .. } => Some((url, name.clone())),
            _ => None,
        };
        let path = match file {
            Some((url, name)) => Some(self.local_copy(url, &name).await?),
            None => None,
        };
        // One that fails says so in its own conversation and must not hold back the others.
        let mut failed = None;
        for t in to.iter().copied() {
            let mut results = vec![];
            if let Some(path) = &path {
                results.push(self.send_files(t, vec![path.clone()]).await);
            }
            if let Some(text) = &text {
                results.push(self.send_text(t, text.clone(), None, vec![]).await);
            }
            if let Body::Voice { url, ms } = &m.body {
                results.push(self.forward_voice(t, url, *ms).await);
            }
            if let Body::Video { url, thumb, w, h, secs } = &m.body {
                results.push(self.forward_video(t, url, thumb, (*w, *h), *secs).await);
            }
            if let Body::Sticker { id, cate, kind } = m.body {
                let url = packs::picture(id);
                results.push(self.send_sticker(t, Sticker { id, cate, kind, url }).await);
            }
            failed = results.into_iter().find_map(Result::err).or(failed);
        }
        if let Some(e) = failed {
            return Err(e);
        }
        self.emit(Event::Notice(match to.len() {
            1 => "Đã chuyển tiếp".into(),
            n => format!("Đã chuyển tiếp tới {n} nơi"),
        }));
        Ok(())
    }

    /// The server keeps the recording; only a new message has to point at it.
    async fn forward_voice(&self, t: Thread, url: &str, ms: u32) -> Result<()> {
        let cli = self.pending(t, Body::Voice { url: url.to_owned(), ms }, "chat.voice", None)?;
        let res = match self.api_soon().await {
            Ok(api) => api.send_voice(t, cli, url, 0).await,
            Err(e) => Err(e),
        };
        self.settle(t, cli, res)
    }

    /// The server has it already, so nothing is uploaded again.
    async fn forward_video(&self, t: Thread, url: &str, thumb: &str, (w, h): (u32, u32), secs: u32) -> Result<()> {
        if let Some(path) = self.store.own_file(url) {
            return self.send_videos(t, vec![path]).await;
        }
        let body = Body::Video { url: url.to_owned(), thumb: thumb.to_owned(), w, h, secs };
        let cli = self.pending(t, body, "chat.video.msg", None)?;
        let v = video::Info { w, h, ms: secs * 1000, thumb: PathBuf::new(), blind: false };
        let res = match self.api_soon().await {
            Ok(api) => api.send_video(t, cli, url, thumb, 0, &v).await,
            Err(e) => Err(e),
        };
        self.settle(t, cli, res)
    }

    /// A file on disk with what a message links to, for sending it again.
    async fn local_copy(&self, url: &str, name: &str) -> Result<PathBuf> {
        if let Some(path) = self.store.own_file(url).filter(|p| p.is_file()) {
            return Ok(path);
        }
        let saved = self.store.get(&format!("saved:{url}")).map(PathBuf::from);
        if let Some(path) = saved.filter(|p| p.is_file()) {
            return Ok(path);
        }
        let source = url::Url::parse(&as_jpeg(url)).ok().filter(media_allowed);
        let source = source.ok_or_else(|| Error::Other("Tệp nằm ngoài máy chủ Zalo".into()))?;
        let dir = std::env::temp_dir().join("zalo-gpui").join(format!("fw-{}", self.next_cli()));
        let progress = |done, total| self.emit(Event::Transfer { url: url.to_owned(), done, total });
        download::save(&self.media, source, &dir, name, progress).await
    }

    async fn send_folder(&self, t: Thread, dir: PathBuf) -> Result<()> {
        let name = format!("{}.zip", dir.file_name().map_or("folder".into(), |n| n.to_string_lossy()));
        let source = dir.clone();
        let (_, size) = tokio::task::spawn_blocking(move || zip::measure(&source)).await.unwrap_or_default();
        let url = format!("local:{}", self.next_cli());
        self.store.set(&url, &dir.to_string_lossy())?;
        let body = Body::File { url: url.clone(), name: name.clone(), size };
        let cli = self.pending(t, body, "share.file", None)?;
        let temp = std::env::temp_dir().join("zalo-gpui").join(format!("folder-{cli}"));
        let res = async {
            std::fs::create_dir_all(&temp)?;
            let (tx, mut rx) = mpsc::unbounded_channel();
            let out = temp.join(&name);
            let target = out.clone();
            let mut work = tokio::task::spawn_blocking(move || {
                // Not for every block: the window shows no more than this anyway.
                let last = Cell::new(0);
                zip::pack(&dir, &target, |done, total| {
                    if done - last.get() > 4 << 20 {
                        last.set(done);
                        let _ = tx.send((done, total));
                    }
                })
            });
            let count = loop {
                tokio::select! {
                    done = &mut work => break done.unwrap_or_else(|_| Err(Error::Other("zip worker".into())))?,
                    Some((done, total)) = rx.recv() => {
                        self.emit(Event::Transfer { url: url.clone(), done, total });
                    }
                }
            };
            let mut up = self.upload(t, cli, &url, &out, None).await?;
            // 2: a folder, which other clients can look into.
            up.params.insert("fType".into(), 2.into());
            up.params.insert("fileCount".into(), count.into());
            self.need_api()?.send_uploaded(t, up).await
        }
        .await;
        let _ = std::fs::remove_dir_all(temp);
        self.emit(Event::Stopped(url));
        self.settle(t, cli, res)
    }

    async fn send_videos(&self, t: Thread, files: Vec<PathBuf>) -> Result<()> {
        let local = |p: &Path| -> Result<String> {
            let url = format!("local:{}", self.next_cli());
            self.store.set(&url, &p.to_string_lossy())?;
            Ok(url)
        };
        // Everything shows up at once, then goes out one by one.
        let (mut queue, mut unread) = (vec![], vec![]);
        for path in files {
            let dir = std::env::temp_dir().join("zalo-gpui").join(format!("video-{}", self.next_cli()));
            std::fs::create_dir_all(&dir)?;
            let (file, pic) = (path.clone(), dir.join("thumb.jpg"));
            let looked = tokio::task::spawn_blocking(move || video::look(&file, &pic)).await;
            match looked.unwrap_or_else(|_| Err(Error::Other("video worker".into()))) {
                Ok(v) => {
                    if v.blind {
                        let hint = "Video HEVC: máy này không có bộ giải mã nên gửi nguyên bản, điện thoại quá cũ có thể không phát được";
                        self.emit(Event::Notice(hint.into()));
                    }
                    let (url, thumb) = (local(&path)?, local(&v.thumb)?);
                    let body = Body::Video { url: url.clone(), thumb, w: v.w, h: v.h, secs: v.ms / 1000 };
                    queue.push((self.pending(t, body, "chat.video.msg", None)?, url, path, dir, v));
                }
                // Windows has no decoder for it; the receiver may have one.
                Err(e) => {
                    quiet(&e);
                    unread.push(path);
                }
            }
        }
        let mut failed = None;
        for (cli, url, path, dir, v) in queue {
            let res = self.upload_video(t, cli, &url, &path, &dir, &v).await;
            let _ = std::fs::remove_file(dir.join("video.mp4"));
            self.emit(Event::Stopped(url));
            failed = self.settle(t, cli, res).err().or(failed);
        }
        if !unread.is_empty() {
            self.emit(Event::Notice("Windows không đọc được video này, nên gửi dạng tệp".into()));
            failed = self.send_files(t, unread).await.err().or(failed);
        }
        failed.map_or(Ok(()), Err)
    }

    /// Encodes when needed, uploads and sends. Progress runs twice: once for each of the long steps.
    async fn upload_video(
        &self,
        t: Thread,
        cli: u64,
        url: &str,
        path: &Path,
        dir: &Path,
        info: &video::Info,
    ) -> Result<u64> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (source, to, look) = (path.to_owned(), dir.to_owned(), info.clone());
        let mut work =
            tokio::task::spawn_blocking(move || video::playable(&source, &look, &to, move |part| _ = tx.send(part)));
        let file = loop {
            tokio::select! {
                done = &mut work => break done.unwrap_or_else(|_| Err(Error::Other("video worker".into())))?,
                Some(part) = rx.recv() => {
                    let done = (part * 1000.) as u64;
                    self.emit(Event::Transfer { url: url.to_owned(), done, total: 1000 });
                }
            }
        };
        let api = self.api_soon().await?;
        let pic = api.upload(t, self.next_cli(), &info.thumb, None, |_, _| {}).await?;
        let pic = ["thumbUrl", "rawUrl", "hdUrl"].iter().filter_map(|k| pic.params.get(*k)).map(str_of);
        let pic = pic.into_iter().find(|u| !u.is_empty()).unwrap_or_default();
        let size = std::fs::metadata(&file)?.len();
        let up = self.upload(t, cli, url, &file, None).await?;
        let link = up.params.get("fileUrl").map(str_of).unwrap_or_default();
        if link.is_empty() {
            return Err(Error::Other("Máy chủ không nhận video".into()));
        }
        let info = if file == path { info.clone() } else { video::encoded(info) };
        api.send_video(t, cli, &link, &pic, size, &info).await
    }

    async fn send_voice(&self, t: Thread, path: PathBuf, ms: u32) -> Result<()> {
        let url = format!("local:{}", self.next_cli());
        self.store.set(&url, &path.to_string_lossy())?;
        let cli = self.pending(t, Body::Voice { url: url.clone(), ms }, "chat.voice", None)?;
        let res: Result<u64> = async {
            let size = std::fs::metadata(&path)?.len();
            let up = self.upload(t, cli, &url, &path, None).await?;
            let Some(link) = up.params.get("fileUrl").map(str_of) else {
                return Err(Error::Other("Máy chủ không nhận bản ghi âm".into()));
            };
            self.need_api()?.send_voice(t, cli, &link, size).await
        }
        .await;
        self.emit(Event::Stopped(url));
        self.settle(t, cli, res)
    }

    async fn send_sticker(&self, t: Thread, s: Sticker) -> Result<()> {
        let mut used: Vec<Sticker> = self.stored("stickers_used").unwrap_or_default();
        used.retain(|u| u.id != s.id);
        used.insert(0, s.clone());
        used.truncate(40);
        self.store.set("stickers_used", &serde_json::to_string(&used)?)?;
        self.emit(Event::Pack(0, used));
        let body = Body::Sticker { id: s.id, cate: s.cate, kind: s.kind };
        let cli = self.pending(t, body, "chat.sticker", None)?;
        let res = async {
            let api = self.api_soon().await?;
            // The shop does not say what kind it is.
            let s = if s.kind == 0 { api.sticker(s.id).await? } else { s };
            api.send_sticker(t, cli, &s).await
        }
        .await;
        self.settle(t, cli, res)
    }

    async fn send_files(&self, t: Thread, files: Vec<PathBuf>) -> Result<()> {
        let photos = files.iter().filter(|p| api::is_photo(p)).count();
        let mut places = api::Album::places(photos, now_ms()).into_iter();
        // Everything shows up at once, then goes out one by one.
        let mut queue = Vec::with_capacity(files.len());
        for path in files {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let size = std::fs::metadata(&path).map_or(0, |m| m.len());
            let url = format!("local:{}", self.next_cli());
            let photo = if api::is_photo(&path) { imagesize::size(&path).ok() } else { None };
            let (body, kind, album) = match photo {
                Some(d) => {
                    let (w, h) = (d.width as u32, d.height as u32);
                    let body = Body::Photo { thumb: url.clone(), url: url.clone(), w, h, caption: String::new() };
                    (body, "chat.photo", places.next().flatten())
                }
                None => (Body::File { url: url.clone(), name, size }, "share.file", None),
            };
            self.store.set(&url, &path.to_string_lossy())?;
            queue.push((self.pending(t, body, kind, None)?, url, path, album));
        }
        let mut failed = None;
        // Uploaded a few at a time, sent in the order they were picked.
        let uploads = queue.into_iter().map(|(cli, url, path, album)| async move {
            let up = self.upload(t, cli, &url, &path, album).await;
            (cli, url, up)
        });
        let mut uploads = std::pin::pin!(futures_util::stream::iter(uploads).buffered(3));
        while let Some((cli, url, up)) = uploads.next().await {
            let res = match up {
                Ok(up) => match self.need_api() {
                    Ok(api) => api.send_uploaded(t, up).await,
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            self.emit(Event::Stopped(url));
            // One bad file must not hold back the rest.
            if let Err(e) = self.settle(t, cli, res) {
                failed = Some(e);
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Brings a file to the server, ready to be sent.
    async fn upload(
        &self,
        t: Thread,
        cli: u64,
        url: &str,
        path: &Path,
        album: Option<api::Album>,
    ) -> Result<api::Uploaded> {
        let api = self.api_soon().await?;
        let progress = |done, total| self.emit(Event::Transfer { url: url.to_owned(), done, total });
        let mut up = api.upload(t, cli, path, album, progress).await?;
        if let Some(id) = up.wait_for.take() {
            let ready = self.finished.borrow_mut().remove(&id);
            let url = match ready {
                Some(u) => u,
                None => {
                    let (tx, rx) = oneshot::channel();
                    self.waiting.borrow_mut().insert(id.clone(), tx);
                    let got = tokio::time::timeout(Duration::from_secs(120), rx).await;
                    self.waiting.borrow_mut().remove(&id);
                    got.ok().and_then(|r| r.ok()).ok_or_else(|| Error::Other("Máy chủ xử lý tệp quá lâu".into()))?
                }
            };
            up.params.insert("fileUrl".into(), url.into());
        }
        Ok(up)
    }

    async fn seen(&self, t: Thread) -> Result<()> {
        self.store.read(t)?;
        self.show_conv(t);
        let me = self.me.get();
        let (Some(api), Some(m)) = (self.api(), self.store.last_incoming(t, me)?) else { return Ok(()) };
        // Best effort: the next message repeats it.
        let _ = api.seen(t, &m, me).await;
        Ok(())
    }

    async fn reload_requests(&self) -> Result<()> {
        let list = self.need_api()?.requests().await?;
        *self.asked.borrow_mut() = list.clone();
        self.emit(Event::Requests(list));
        Ok(())
    }

    /// Friends and requests, after one became the other.
    async fn reload_people(&self) -> Result<()> {
        let api = self.need_api()?;
        self.store.set_contacts(Kind::User, &api.friends().await?)?;
        self.add_cloud()?;
        self.show_lists();
        self.reload_requests().await
    }

    async fn reload_group(&self, id: u64) -> Result<()> {
        if let Some(g) = self.need_api()?.groups(&[id]).await?.pop() {
            self.store.put_contact(Kind::Group, &g.contact)?;
            self.show_conv(Thread { kind: Kind::Group, id });
            self.show_lists();
        }
        Ok(())
    }

    /// News about friends and groups, told by the server as it happens.
    async fn social(self: Rc<Self>, kind: String, act: String, data: Value) -> Result<()> {
        match (kind.as_str(), act.as_str()) {
            ("fr", "req_v2") => {
                let from = id_of(&data["fromUid"]);
                if from != self.me.get()
                    && let Some(who) = self.need_api()?.users(&[from]).await?.pop()
                {
                    self.emit(Event::Asked(who));
                }
                self.reload_requests().await
            }
            ("fr", "add" | "remove") => self.reload_people().await,
            ("fr", "reject" | "undo_req") => self.reload_requests().await,
            (
                "group",
                "join" | "leave" | "remove_member" | "update" | "update_avatar" | "add_admin" | "remove_admin",
            ) => {
                let id = id_of(&data["groupId"]);
                let me = self.me.get();
                let gone = data["updateMembers"].as_array().is_some_and(|l| l.iter().any(|m| id_of(&m["id"]) == me));
                if gone && matches!(act.as_str(), "leave" | "remove_member") {
                    self.store.forget_group(id)?;
                    self.emit(Event::Closed(Thread { kind: Kind::Group, id }));
                    self.show_lists();
                    return Ok(());
                }
                self.reload_group(id).await?;
                self.crowds.borrow_mut().remove(&id);
                if self.opened.get() == Some(Thread { kind: Kind::Group, id }) {
                    self.members(id).await?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn members(&self, group: u64) -> Result<()> {
        let known = |c: &Crowd| {
            let (list, deputies) = (c.list.clone(), c.deputies.clone());
            self.emit(Event::Members { group, list, owner: c.owner, deputies });
            c.at.elapsed() < Duration::from_secs(600)
        };
        if self.crowds.borrow().get(&group).is_some_and(known) {
            return Ok(());
        }
        let Some(api) = self.api() else { return Ok(()) };
        let Some(info) = api.groups(&[group]).await?.pop() else { return Ok(()) };
        let mut list = Vec::with_capacity(info.members.len());
        for chunk in info.members.chunks(100) {
            list.extend(api.members(chunk).await?);
        }
        list.sort_by_cached_key(|c| c.name.to_lowercase());
        let crowd = Crowd { at: Instant::now(), list, owner: info.owner, deputies: info.deputies };
        known(&crowd);
        let mut crowds = self.crowds.borrow_mut();
        if crowds.len() >= 8 {
            crowds.clear();
        }
        crowds.insert(group, crowd);
        Ok(())
    }

    async fn stickers(&self, keyword: String) -> Result<()> {
        let found = match self.need_api() {
            Ok(api) => api.find_stickers(&keyword).await,
            Err(e) => Err(e),
        };
        let list = found.as_ref().cloned().unwrap_or_default();
        self.emit(Event::Stickers(keyword, list));
        found.map(drop)
    }

    /// Something public that Zalo keeps on the web. It is compressed whether asked for or not.
    async fn public(&self, url: &str) -> Result<Value> {
        use std::io::Read;
        let url = url::Url::parse(&url.replacen("http://", "https://", 1)).ok().filter(media_allowed);
        let url = url.ok_or_else(|| Error::Other("Địa chỉ nằm ngoài Zalo".into()))?;
        let bytes =
            self.media.get(url).timeout(Duration::from_secs(20)).send().await?.error_for_status()?.bytes().await?;
        if !bytes.starts_with(&[0x1f, 0x8b]) {
            return Ok(serde_json::from_slice(&bytes)?);
        }
        let mut text = vec![];
        flate2::read::GzDecoder::new(&bytes[..]).take(16 << 20).read_to_end(&mut text)?;
        Ok(serde_json::from_slice(&text)?)
    }

    fn stored<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_str(&self.store.get(key)?).ok()
    }

    async fn packs(&self) -> Result<()> {
        self.emit(Event::Pack(0, self.stored("stickers_used").unwrap_or_default()));
        let known: Option<Vec<Pack>> = self.stored("packs");
        if let Some(list) = known.clone() {
            self.emit(Event::Packs(list));
        }
        if known.is_some() && self.fresh("packs_at", Duration::from_secs(86_400)) {
            return Ok(());
        }
        let own = async {
            let v = self.need_api()?.packs().await?;
            let without: Vec<u64> = v["exCateIds"].as_array().into_iter().flatten().map(id_of).collect();
            let listed = match str_of(&v["dataUrl"]) {
                url if url.is_empty() => vec![],
                url => packs::from_list(&self.public(&url).await.unwrap_or_default(), &without),
            };
            Ok::<_, Error>(if listed.is_empty() { packs::from_list(&v["data"], &without) } else { listed })
        };
        let (own, shop) = tokio::join!(own, self.public(packs::SHOP));
        let own = own.inspect_err(quiet).unwrap_or_default();
        let shop = shop.inspect_err(quiet).map(|v| packs::from_shop(&v)).unwrap_or_default();
        crate::log::write(format!("sticker packs: {} of the account, {} in the shop", own.len(), shop.len()));
        // Both are needed for the next look to wait a day.
        let whole = !own.is_empty() && !shop.is_empty();
        let list = packs::merge(own, shop);
        if list.is_empty() {
            return if known.is_some() {
                Ok(())
            } else {
                Err(Error::Other("Không tải được kho nhãn dán".into()))
            };
        }
        self.store.set("packs", &serde_json::to_string(&list)?)?;
        if whole {
            self.store.set("packs_at", &now_ms().to_string())?;
        }
        self.emit(Event::Packs(list));
        Ok(())
    }

    async fn pack(&self, id: u64) -> Result<()> {
        if id == 0 {
            self.emit(Event::Pack(0, self.stored("stickers_used").unwrap_or_default()));
            return Ok(());
        }
        let (key, at) = (format!("pack:{id}"), format!("pack_at:{id}"));
        let known: Option<Vec<Sticker>> = self.stored(&key);
        if let Some(list) = known.clone() {
            self.emit(Event::Pack(id, list));
            if self.fresh(&at, Duration::from_secs(7 * 86_400)) {
                return Ok(());
            }
        }
        let mut list = match self.api() {
            Some(api) => api.pack(id).await.inspect_err(quiet).unwrap_or_default(),
            None => vec![],
        };
        if list.is_empty() {
            let packs: Vec<Pack> = self.stored("packs").unwrap_or_default();
            let shop = packs.iter().find(|p| p.id == id).and_then(|p| packs::shop_pack(&p.key));
            if let Some(url) = shop {
                list = packs::shop_stickers(&self.public(&url).await?, id);
            }
        }
        if list.is_empty() {
            self.emit(Event::Pack(id, known.unwrap_or_default()));
            return Ok(());
        }
        self.store.set(&key, &serde_json::to_string(&list)?)?;
        self.store.set(&at, &now_ms().to_string())?;
        self.emit(Event::Pack(id, list));
        Ok(())
    }

    // ---- media ----

    async fn fetch(&self, url: &str) -> Option<Vec<u8>> {
        if let Some(path) = self.store.own_file(url) {
            return tokio::task::spawn_blocking(move || std::fs::read(path).ok()).await.ok()?;
        }
        let url = &as_jpeg(url);
        let path = self.cache_path(url);
        // Off this thread, which has messages to handle.
        let file = path.clone();
        if let Ok(Some(hit)) = tokio::task::spawn_blocking(move || read_cached(&file)).await {
            return Some(hit);
        }
        let url = url::Url::parse(url).ok().filter(media_allowed)?;
        let _slot = self.media_slots.acquire().await.ok()?;
        let mut res = self.media.get(url).send().await.ok()?.error_for_status().ok()?;
        let mut buf = Vec::with_capacity(res.content_length().unwrap_or(0).min(MEDIA_LIMIT as u64) as usize);
        while let Some(chunk) = res.chunk().await.ok()? {
            if buf.len() + chunk.len() > MEDIA_LIMIT {
                return None;
            }
            buf.extend_from_slice(&chunk);
        }
        // A cache that cannot be written just means another download. The rename keeps half a file from being read.
        let part = path.with_extension("part");
        let copy = buf.clone();
        tokio::task::spawn_blocking(move || std::fs::write(&part, copy).and_then(|_| std::fs::rename(&part, &path)));
        Some(buf)
    }

    /// The beginning of a file, from this computer if it is here, else no more of it than needed.
    async fn peek(&self, url: &str) -> Option<Vec<u8>> {
        const PEEK: usize = 8 << 10;
        let first = |path: PathBuf| {
            use std::io::Read;
            let mut buf = vec![];
            std::fs::File::open(path).ok()?.take(PEEK as u64).read_to_end(&mut buf).ok()?;
            Some(buf)
        };
        let saved = || self.store.get(&format!("saved:{url}")).map(PathBuf::from);
        if let Some(path) = self.store.own_file(url).or_else(saved).filter(|p| p.is_file()) {
            return tokio::task::spawn_blocking(move || first(path)).await.ok()?;
        }
        let path = self.cache_path(&format!("{url}#peek"));
        let file = path.clone();
        if let Ok(Some(hit)) = tokio::task::spawn_blocking(move || read_cached(&file)).await {
            return Some(hit);
        }
        let url = url::Url::parse(url).ok().filter(media_allowed)?;
        let _slot = self.media_slots.acquire().await.ok()?;
        let range = format!("bytes=0-{}", PEEK - 1);
        let res = self.media.get(url).header(reqwest::header::RANGE, range).send().await.ok()?;
        let mut res = res.error_for_status().ok()?;
        let mut buf = vec![];
        // A server that ignores the range is left after what is needed.
        while buf.len() < PEEK
            && let Some(chunk) = res.chunk().await.ok()?
        {
            buf.extend_from_slice(&chunk);
        }
        buf.truncate(PEEK);
        let copy = buf.clone();
        tokio::task::spawn_blocking(move || std::fs::write(path, copy));
        Some(buf)
    }

    fn cache_path(&self, url: &str) -> PathBuf {
        self.dir.join("cache").join(crypto::md5_hex(url))
    }

    async fn download(&self, url: &str, name: &str) -> Result<PathBuf> {
        let source = url::Url::parse(&as_jpeg(url)).ok().filter(media_allowed);
        let source = source.ok_or_else(|| Error::Other("Tệp nằm ngoài máy chủ Zalo".into()))?;
        let dir = download::folder().unwrap_or_else(|| self.dir.join("Downloads"));
        let progress = |done, total| self.emit(Event::Transfer { url: url.to_owned(), done, total });
        download::save(&self.media, source, &dir, name, progress).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_stay_in_the_folder() {
        assert_eq!(safe_name("..\\..\\evil.exe"), "_.._evil.exe");
        assert_eq!(safe_name("a/b:c?.txt"), "a_b_c_.txt");
        assert_eq!(safe_name(" .. "), "tep-zalo");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("LPT1"), "_LPT1");
        assert_eq!(safe_name("báo cáo.pdf"), "báo cáo.pdf");
    }

    /// An engine without a network, and what it tells the window.
    fn ctx(name: &str) -> (Ctx, async_channel::Receiver<Event>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("zalo-engine-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let cx = Ctx::new(dir.clone(), Store::open(&dir.join("t.db")).unwrap(), tx, reqwest::Client::new());
        cx.me.set(1);
        (cx, rx, dir)
    }

    fn raw(id: u64, from: u64, ts: i64) -> Value {
        serde_json::json!({ "msgId": id.to_string(), "cliMsgId": id.to_string(), "uidFrom": from.to_string(),
            "idTo": if from == 1 { "5" } else { "1" }, "ts": ts.to_string(), "msgType": "webchat", "content": "x" })
    }

    #[test]
    fn what_came_while_away_is_unread() {
        let (cx, rx, dir) = ctx("missed");
        let t = Thread { kind: Kind::User, id: 5 };
        let unread = || cx.store.conv(t).unwrap().unwrap().unread;
        let missed = || std::iter::from_fn(|| rx.try_recv().ok()).filter(|e| matches!(e, Event::Missed(_))).count();
        let catch_up = |list: &[Value]| cx.incoming(list, Kind::User, false).unwrap();

        // Nothing known of this chat: its history, not news.
        catch_up(&[raw(10, 5, 100), raw(11, 5, 110)]);
        assert_eq!((unread(), missed()), (0, 0));
        // Later than all we had. Known messages in the same answer do not count again.
        catch_up(&[raw(10, 5, 100), raw(12, 5, 120), raw(13, 5, 130)]);
        assert_eq!((unread(), missed()), (2, 1));
        catch_up(&[raw(12, 5, 120), raw(13, 5, 130)]);
        assert_eq!((unread(), missed()), (2, 0));
        // Older than what is here: filling in.
        catch_up(&[raw(9, 5, 90)]);
        assert_eq!(unread(), 2);
        // Our own later message means it was read elsewhere.
        catch_up(&[raw(14, 5, 140), raw(15, 1, 150)]);
        assert_eq!(unread(), 0);
        cx.incoming(&[raw(16, 5, 160)], Kind::User, true).unwrap();
        assert_eq!(unread(), 1);
        // Seen on another device.
        let seen = serde_json::json!({ "msgId": "16", "seenUids": ["1"] });
        cx.receipt(t, &seen, Status::Seen).unwrap();
        assert_eq!(unread(), 0);
        // Muted ones count for themselves, but call for no attention.
        missed();
        cx.store.flag(t, Flag::Muted, 1).unwrap();
        catch_up(&[raw(17, 5, 170)]);
        assert_eq!((unread(), missed()), (1, 0));
        drop(cx);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn holes_and_the_queue_are_remembered() {
        let (cx, _rx, dir) = ctx("queue");
        let cx = Rc::new(cx);
        let group = |id: u64, ts: i64| {
            let mut m = raw(id, 5, ts);
            m["idTo"] = "9".into();
            m
        };
        let gap = || cx.store.get("gap:9").unwrap_or_default();
        cx.incoming(&[group(1, 100)], Kind::Group, false).unwrap();
        assert_eq!(gap(), "");
        // Nothing lost, so nothing to fill in later.
        cx.incoming(&[group(2, 200)], Kind::Group, false).unwrap();
        assert_eq!(gap(), "");
        let data = serde_json::json!({ "lastActionId": "77", "more": 0, "queueStatus": { "511_1": { "evict": 1 } } });
        cx.queued(true, &data, &[group(3, 300), group(4, 400)]).unwrap();
        // What is missing lies after the last message from before.
        assert_eq!((gap().as_str(), cx.queue_at(true), cx.queue_at(false)), ("200", 77, 0));
        cx.queue_read(true, &serde_json::json!({ "lastActionId": "50" })).unwrap();
        assert_eq!(cx.queue_at(true), 77);
        drop(cx);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn photos_are_asked_for_as_jpeg() {
        assert_eq!(as_jpeg("https://p.zdn.vn/jxl/a/b.jxl?x=1"), "https://p.zdn.vn/jpg/a/b.jpg?x=1");
        assert_eq!(as_jpeg("https://p.zdn.vn/jpg/b.jpg"), "https://p.zdn.vn/jpg/b.jpg");
        assert_eq!(as_jpeg("local:5"), "local:5");
    }

    #[test]
    fn media_hosts() {
        let ok = |u: &str| media_allowed(&u.parse().unwrap());
        assert!(ok("https://f20-zpc.zdn.vn/jpg/1.jpg"));
        assert!(ok("https://s120-ava-talk.zadn.vn/x"));
        assert!(ok("https://v1.dlmd.me/x") && ok("https://a.b.mdchat.me/x"));
        assert!(!ok("https://evilmdchat.me/x"));
        assert!(!ok("http://f20-zpc.zdn.vn/x"));
        assert!(!ok("https://192.168.1.1/x"));
        assert!(!ok("https://zdn.vn.evil.com/x"));
        assert!(!ok("https://evildlfl.vn/x"));
    }

    #[test]
    fn prune_drops_oldest_first() {
        let dir = std::env::temp_dir().join(format!("zalo-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["a", "b", "c"] {
            std::fs::write(dir.join(n), [0; 10]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        prune(&dir, 20);
        assert!(!dir.join("a").exists() && dir.join("b").exists() && dir.join("c").exists());
        prune(&dir, 0);
        assert!(!dir.join("c").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
