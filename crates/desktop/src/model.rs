//! Window-independent state. It outlives the window so the app can sit in the tray with almost nothing loaded.

use crate::{
    images, preview, text,
    update::{self, Release},
};
use gpui::{App, AppContext, Context, EventEmitter, RenderImage, SharedString, Task};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use zalo_core::{
    Cmd, Contact, Conv, Engine, Event, Kind, Media, Message, Request, Status, Sticker, Thread,
    engine::{Net, SyncState},
    packs::Pack,
};

pub enum Login {
    /// Waiting for a code; `error` is why the last attempt ended.
    Out {
        error: Option<String>,
    },
    Loading,
    Qr(Arc<RenderImage>),
    Scanned(String),
    In,
}

pub struct Row {
    pub conv: Conv,
    pub title: SharedString,
    pub preview: SharedString,
    pub key: String,
}

pub struct Person {
    pub thread: Thread,
    pub name: SharedString,
    pub avatar: String,
    pub extra: i64,
    pub key: String,
}

pub struct Hit {
    pub thread: Thread,
    pub id: u64,
    pub title: SharedString,
    pub preview: SharedString,
    pub ts: i64,
}

/// What the open chat needs to hear about.
pub enum ChatEvent {
    Page {
        msgs: Vec<Message>,
        /// The position these come before; none for the newest.
        before: Option<(i64, u64)>,
        end: bool,
    },
    /// More at the end of a view that does not reach it.
    Newer {
        msgs: Vec<Message>,
        end: bool,
    },
    Around {
        msgs: Vec<Message>,
        focus: u64,
        more: bool,
    },
    Found {
        query: String,
        ids: Vec<u64>,
    },
    Media {
        what: Media,
        msgs: Vec<Message>,
        end: bool,
    },
    Message {
        msg: Message,
        live: bool,
    },
    Updated(Message),
    Sent {
        cli: u64,
        id: u64,
    },
    Discarded(u64),
    Receipt {
        id: u64,
        status: Status,
    },
    Typing(String),
    Members {
        list: Vec<Contact>,
        owner: u64,
        deputies: Vec<u64>,
    },
}

pub enum Changed {
    /// Login state, connection, notices.
    App,
    Lists,
    /// Downloads and uploads.
    Transfers,
    /// Something arrived that deserves a sound and a flashing taskbar button.
    Alert,
    /// Packs, what is in them, or what a search found.
    Stickers,
    /// A phone number was looked up.
    FoundPhone,
    Dialog(Dialog),
    /// A group was made, or could not be.
    Created(Option<Thread>),
    Select(Thread),
    /// Keyboard commands, handled by the window.
    Dismiss,
    FocusSearch,
    Find,
    /// Everything larger or smaller by a step, or normal again.
    Zoom(i32),
    Chat(Thread, Rc<std::cell::RefCell<Option<ChatEvent>>>),
}

/// A download or upload under way.
pub struct Transfer {
    pub done: u64,
    pub total: u64,
    since: Instant,
}

impl Transfer {
    /// 0 to 1, also while the total is unknown.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 { 0. } else { (self.done as f32 / self.total as f32).min(1.) }
    }

    pub fn describe(&self) -> SharedString {
        let mut s = text::size(self.done);
        if self.total > 0 {
            s = format!("{s} / {}", text::size(self.total));
        }
        // The first moments say little about the speed.
        let secs = self.since.elapsed().as_secs_f64();
        if secs > 0.5 && self.done > 0 {
            s = format!("{s} · {}/s", text::size((self.done as f64 / secs) as u64));
        }
        s.into()
    }
}

fn show_file(path: &Path, cx: &App) {
    if runs(path) {
        cx.reveal_path(path);
    } else {
        cx.open_with_system(path);
    }
}

/// Files that run something when opened. They are shown in their folder instead.
fn runs(path: &Path) -> bool {
    const KINDS: &str = " exe com bat cmd msi msix appx msc scr pif cpl jar js jse vbs vbe wsf wsh ps1 reg hta lnk url \
                          inf chm application appinstaller gadget iso img vhd vhdx library-ms search-ms ";
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    KINDS.contains(&format!(" {ext} "))
}

/// Windows within the window.
#[derive(Clone, Copy, PartialEq)]
pub enum Dialog {
    NewGroup,
    /// A Markdown file, the one in [`Model::reading`].
    Read,
    AddFriend,
    /// Makes the PIN that hidden conversations need, then hides this one.
    Pin(Thread),
}

/// What was being written in a conversation and has not been sent.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct Draft {
    pub text: SharedString,
    pub files: Vec<Kept>,
    /// Message being answered.
    #[serde(default)]
    pub reply: u64,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum Kept {
    File(PathBuf),
    /// A video to be sent as a file.
    Plain(PathBuf),
    Folder(PathBuf),
    /// A recording and its length in milliseconds.
    Voice(PathBuf, u32),
    Text {
        name: SharedString,
        text: SharedString,
    },
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.files.is_empty()
    }

    pub fn preview(&self) -> SharedString {
        if self.text.trim().is_empty() {
            return format!("[{} tệp đính kèm]", self.files.len()).into();
        }
        // Enough for one line of the list.
        self.text.chars().take(120).map(|c| if c == '\n' { ' ' } else { c }).collect::<String>().into()
    }
}

/// Whose drafts these are, and the drafts.
#[derive(Default, Serialize, Deserialize)]
struct SavedDrafts {
    account: u64,
    drafts: HashMap<String, Draft>,
}

fn load_drafts(path: &Path) -> (u64, HashMap<Thread, Draft>) {
    let text = std::fs::read(path).unwrap_or_default();
    let saved: SavedDrafts = serde_json::from_slice(&text).unwrap_or_else(|_| SavedDrafts {
        // Written before accounts were told apart.
        drafts: serde_json::from_slice(&text).unwrap_or_default(),
        account: 0,
    });
    (saved.account, saved.drafts.into_iter().filter_map(|(tag, d)| Some((thread_of_tag(&tag)?, d))).collect())
}

fn save_drafts(path: &Path, account: u64, drafts: &HashMap<Thread, Draft>) -> std::io::Result<()> {
    if drafts.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let drafts = drafts.iter().map(|(t, d)| (tag(*t), d.clone())).collect();
    // Never half a file, whatever happens meanwhile.
    let whole = path.with_extension("tmp");
    std::fs::write(&whole, serde_json::to_vec(&SavedDrafts { account, drafts })?)?;
    std::fs::rename(whole, path)
}

pub struct Model {
    pub engine: Rc<Engine>,
    pub me: Option<Contact>,
    pub login: Login,
    pub net: Net,
    pub rows: Vec<Row>,
    /// Hidden and archived conversations, not among the others.
    pub aside: Vec<Row>,
    /// MD5 of the PIN for hidden ones, empty without one, and whether it has been entered.
    pub pin: String,
    pub unlocked: bool,
    /// People written to who are neither friends nor in the list.
    strangers: HashMap<Thread, Contact>,
    pub friends: Vec<Person>,
    pub groups: Vec<Person>,
    pub hits: Vec<Hit>,
    /// People who want to be friends, then those we asked.
    pub requests: Vec<Request>,
    /// The phone number looked up last, and whose it is.
    pub found: Option<(String, Option<Contact>)>,
    pub update: Update,
    /// The message search `hits` belong to, and whether it is still running.
    query: String,
    pub searching: bool,
    pub open: Option<Thread>,
    pub pack_list: Vec<Pack>,
    pub packs: HashMap<u64, Vec<Sticker>>,
    /// What the last search was for, and what it found.
    pub found_stickers: Option<(String, Vec<Sticker>)>,
    pub notice: Option<SharedString>,
    pub sync: Option<SyncState>,
    pub window_active: bool,
    pub drafts: HashMap<Thread, Draft>,
    drafts_of: u64,
    /// By the url in the message.
    pub transfers: HashMap<String, Transfer>,
    /// Finished downloads by url.
    pub saved: HashMap<String, PathBuf>,
    /// The Markdown file to be read in the app.
    pub reading: Option<PathBuf>,
    /// Where drafts outlive the window, which is gone while the app waits in the tray.
    drafts_file: Option<PathBuf>,
    saving: Option<Task<()>>,
    /// Conversation to show once the lists are in.
    first: Option<Thread>,
    notice_id: usize,
    lists_changed: bool,
}

impl EventEmitter<Changed> for Model {}

fn sort_key(c: &Conv) -> (bool, i64) {
    (!c.pinned, -c.last_ts)
}

/// A newer version of this program.
#[derive(Clone, PartialEq)]
pub enum Update {
    None,
    Found(Release),
    Installing,
    Ready,
}

/// Says who wrote the last message, where that is not obvious.
fn preview(conv: &Conv, me: u64) -> String {
    if conv.preview.is_empty() {
        String::new()
    } else if me != 0 && conv.last_from == me {
        format!("Bạn: {}", conv.preview)
    } else if conv.thread.kind == Kind::Group && !conv.last_name.is_empty() {
        format!("{}: {}", conv.last_name, conv.preview)
    } else {
        conv.preview.clone()
    }
}

fn row(conv: Conv, me: u64) -> Row {
    let title = if conv.name.is_empty() { format!("Người dùng {}", conv.thread.id) } else { conv.name.clone() };
    Row { key: text::fold(&title), title: title.into(), preview: preview(&conv, me).into(), conv }
}

fn people(kind: Kind, list: Vec<Contact>) -> Vec<Person> {
    let mut out: Vec<_> = list
        .into_iter()
        .map(|c| Person {
            thread: Thread { kind, id: c.id },
            key: text::fold(&c.name),
            name: c.name.into(),
            avatar: c.avatar,
            extra: c.extra,
        })
        .collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

impl Model {
    pub fn new(engine: Rc<Engine>, first: Option<Thread>, drafts_file: Option<PathBuf>) -> Self {
        let (drafts_of, drafts) = drafts_file.as_deref().map(load_drafts).unwrap_or_default();
        Self {
            engine,
            me: None,
            login: Login::Out { error: None },
            net: Net::Connecting,
            rows: vec![],
            aside: vec![],
            pin: String::new(),
            unlocked: false,
            strangers: HashMap::new(),
            friends: vec![],
            groups: vec![],
            hits: vec![],
            requests: vec![],
            found: None,
            update: Update::None,
            query: String::new(),
            searching: false,
            saving: None,
            open: None,
            pack_list: vec![],
            packs: HashMap::new(),
            found_stickers: None,
            notice: None,
            sync: None,
            window_active: false,
            drafts,
            drafts_of,
            drafts_file,
            transfers: HashMap::new(),
            saved: HashMap::new(),
            reading: None,
            first,
            notice_id: 0,
            lists_changed: false,
        }
    }

    pub fn keep_draft(&mut self, t: Thread, draft: Draft, cx: &mut Context<Self>) {
        if draft.is_empty() {
            self.drafts.remove(&t);
        } else {
            self.drafts.insert(t, draft);
        }
        // Soon after the typing stops, in case the program never gets to close properly.
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            this.update(cx, |this, _| this.save_drafts()).ok();
        }));
    }

    /// Puts something among the drafts of a conversation that is no longer on screen.
    pub fn keep_file(&mut self, t: Thread, file: Kept, cx: &mut Context<Self>) {
        let mut draft = self.drafts.get(&t).cloned().unwrap_or_default();
        draft.files.push(file);
        self.keep_draft(t, draft, cx);
        cx.emit(Changed::Lists);
    }

    /// Asks for a newer version. Quiet when there is none, or no way to know.
    pub fn check_update(&mut self, cx: &mut Context<Self>) {
        let check = cx.background_spawn(async { update::check() });
        cx.spawn(async move |this, cx| {
            let Some(r) = check.await else { return };
            this.update(cx, |this, cx| {
                if this.update == Update::None {
                    this.notify_user(format!("Có bản mới {}, cập nhật trong phần cài đặt", r.tag), cx);
                    this.update = Update::Found(r);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        let Update::Found(r) = self.update.clone() else { return };
        self.update = Update::Installing;
        cx.emit(Changed::App);
        let release = r.clone();
        let work = cx.background_spawn(async move { update::install(&release) });
        cx.spawn(async move |this, cx| {
            let done = work.await;
            this.update(cx, |this, cx| {
                match done {
                    Ok(()) => {
                        this.update = Update::Ready;
                        this.notify_user("Bản mới đã sẵn sàng, mở lại trong phần cài đặt", cx);
                    }
                    Err(e) => {
                        this.update = Update::Found(r);
                        this.notify_user(e, cx);
                    }
                }
                cx.emit(Changed::App);
            })
            .ok();
        })
        .detach();
    }

    /// Answers or takes back a request.
    pub fn settle_request(&mut self, id: u64, cmd: Cmd, cx: &mut Context<Self>) {
        self.requests.retain(|r| r.who.id != id);
        self.send(cmd);
        cx.emit(Changed::Lists);
    }

    /// Requests waiting for our answer.
    pub fn asked(&self) -> usize {
        self.requests.iter().filter(|r| !r.sent).count()
    }

    /// Looks through the messages. An empty query clears the results.
    pub fn search(&mut self, query: String) {
        self.searching = !query.is_empty();
        self.query = query.clone();
        if query.is_empty() {
            self.hits.clear();
        } else {
            self.send(Cmd::Search(query));
        }
    }

    fn notify_away(&self, thread: Option<Thread>, title: &str, body: String, face: String, cx: &mut Context<Self>) {
        cx.emit(Changed::Alert);
        // In front of the user the list says it already.
        if self.window_active {
            return;
        }
        #[cfg(windows)]
        {
            let mut note = crate::popup::Note { thread, title: title.to_owned(), text: body, face: None };
            if face.is_empty() {
                return crate::popup::show(note);
            }
            let picture = self.engine.fetch(face);
            cx.background_spawn(async move {
                note.face = picture.await.ok().flatten();
                crate::popup::show(note);
            })
            .detach();
        }
        #[cfg(not(windows))]
        {
            let _ = face;
            cx.show_system_notification(gpui::SystemNotification {
                tag: thread.map(tag).unwrap_or_default().into(),
                title: title.to_owned().into(),
                body: body.into(),
                actions: vec![],
            });
        }
    }

    /// The conversation is being read: its notification has served its purpose.
    pub fn seen(&self, t: Thread, cx: &App) {
        self.send(Cmd::Seen(t));
        #[cfg(windows)]
        {
            let _ = cx;
            crate::popup::dismiss(t);
        }
        #[cfg(not(windows))]
        cx.dismiss_system_notification(&tag(t)).detach();
    }

    pub fn save_drafts(&self) {
        if let Some(path) = &self.drafts_file {
            // The window is closing, so there is nobody left to tell.
            let _ = save_drafts(path, self.drafts_of, &self.drafts);
        }
    }

    /// Opens a file that was downloaded before, or downloads it. `open` is what to do once it is here.
    pub fn open_file(&mut self, url: &str, name: &str, open: bool, cx: &mut Context<Self>) {
        if let Some(path) = self.saved.get(url) {
            if path.is_file() {
                let path = path.clone();
                return self.show(path, cx);
            }
            // Moved or deleted since.
            self.saved.remove(url);
        }
        if !self.transfers.contains_key(url) {
            self.transfers.insert(url.to_owned(), Transfer { done: 0, total: 0, since: Instant::now() });
            self.send(Cmd::Download { url: url.to_owned(), name: name.to_owned(), open });
            cx.emit(Changed::Transfers);
        }
    }

    /// Markdown is read in the app, the rest opens with what Windows has for it.
    fn show(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if crate::doc::readable(&path) {
            self.reading = Some(path);
            return cx.emit(Changed::Dialog(Dialog::Read));
        }
        show_file(&path, cx);
    }

    pub fn send(&self, cmd: Cmd) {
        self.engine.send(cmd);
    }

    pub fn start_sync(&mut self, cx: &mut Context<Self>) {
        self.sync = Some(SyncState::Working("Đang chuẩn bị đồng bộ…".into()));
        self.send(Cmd::Sync);
        cx.emit(Changed::App);
    }

    /// A short line on the running sync, and how far along it is.
    pub fn sync_progress(&self) -> Option<(String, Option<f32>)> {
        match self.sync.as_ref()? {
            SyncState::Working(text) => Some((text.clone(), None)),
            SyncState::Progress { done, total, messages } => Some((
                format!("Đang đồng bộ {done}/{total} cuộc trò chuyện, {messages} tin nhắn"),
                Some(*done as f32 / (*total).max(1) as f32),
            )),
            SyncState::Never | SyncState::Done { .. } | SyncState::Failed(_) => None,
        }
    }

    pub fn start_qr(&mut self, cx: &mut Context<Self>) {
        self.login = Login::Loading;
        self.send(Cmd::StartQr);
        cx.emit(Changed::App);
    }

    pub fn row(&self, t: Thread) -> Option<&Row> {
        self.rows.iter().chain(&self.aside).find(|r| r.conv.thread == t)
    }

    pub fn archived(&self) -> impl Iterator<Item = &Row> {
        self.aside.iter().filter(|r| !r.conv.hidden)
    }

    /// Unread messages that count. None when signed out.
    pub fn unread(&self) -> u32 {
        if !matches!(self.login, Login::In) {
            return 0;
        }
        self.rows.iter().filter(|r| !r.conv.muted).map(|r| r.conv.unread).sum()
    }

    /// Opens a conversation with somebody who may not be in any list.
    pub fn write_to(&mut self, who: &Contact, cx: &mut Context<Self>) {
        let t = Thread { kind: Kind::User, id: who.id };
        self.strangers.insert(t, who.clone());
        self.select(t, cx);
    }

    pub fn person(&self, t: Thread) -> Option<&Person> {
        let list = if t.kind == Kind::User { &self.friends } else { &self.groups };
        list.iter().find(|p| p.thread == t)
    }

    /// (title, avatar) for any thread we know of.
    pub fn describe(&self, t: Thread) -> (SharedString, String) {
        if let Some(r) = self.row(t) {
            return (r.title.clone(), r.conv.avatar.clone());
        }
        match (self.person(t), self.strangers.get(&t)) {
            (Some(p), _) => (p.name.clone(), p.avatar.clone()),
            (None, Some(who)) => (who.name.clone().into(), who.avatar.clone()),
            (None, None) => (format!("Người dùng {}", t.id).into(), String::new()),
        }
    }

    pub fn select(&mut self, t: Thread, cx: &mut Context<Self>) {
        let hidden = self.row(t).is_some_and(|r| r.conv.hidden);
        if hidden && !self.unlocked {
            return self.notify_user("Trò chuyện này đang ẩn. Gõ mã PIN vào ô tìm kiếm để mở", cx);
        }
        self.unlocked = hidden;
        self.open = Some(t);
        self.send(Cmd::Open(t));
        if self.row(t).is_some_and(|r| r.conv.unread > 0) {
            self.seen(t, cx);
        }
        cx.emit(Changed::Select(t));
        cx.emit(Changed::Lists);
    }

    /// Opens the conversation so many places further down the list.
    pub fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let at = self.rows.iter().position(|r| Some(r.conv.thread) == self.open);
        let next = match at {
            Some(i) => i.checked_add_signed(by),
            None => Some(0),
        };
        if let Some(t) = next.and_then(|i| self.rows.get(i)).map(|r| r.conv.thread) {
            self.select(t, cx);
        }
    }

    /// Opens a conversation at one message.
    pub fn select_at(&mut self, t: Thread, id: u64, cx: &mut Context<Self>) {
        self.select(t, cx);
        self.send(Cmd::Jump(t, id));
    }

    pub fn notify_user(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        self.notice_id += 1;
        let id = self.notice_id;
        cx.emit(Changed::App);
        cx.spawn(async move |this, cx| {
            // The time counts from when somebody can see it.
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let seen = this.update(cx, |this, cx| {
                    if this.notice_id != id {
                        return true;
                    }
                    if this.window_active {
                        this.notice = None;
                        cx.emit(Changed::App);
                    }
                    this.window_active
                });
                if seen.unwrap_or(true) {
                    break;
                }
            }
        })
        .detach();
    }

    fn chat(&self, t: Thread, e: ChatEvent, cx: &mut Context<Self>) {
        if self.open == Some(t) {
            cx.emit(Changed::Chat(t, Rc::new(Some(e).into())));
        }
    }

    /// A conversation hidden while it is open goes away, unless it was opened with the PIN.
    fn close_hidden(&mut self, cx: &mut Context<Self>) {
        if !self.unlocked && self.open.and_then(|t| self.row(t)).is_some_and(|r| r.conv.hidden) {
            self.open = None;
            cx.emit(Changed::App);
        }
    }

    /// Whether the text is the PIN for hidden conversations.
    pub fn is_pin(&self, text: &str) -> bool {
        !self.pin.is_empty() && zalo_core::crypto::md5_hex(text.as_bytes()).eq_ignore_ascii_case(&self.pin)
    }

    fn upsert(&mut self, c: Conv) {
        self.rows.retain(|r| r.conv.thread != c.thread);
        self.aside.retain(|r| r.conv.thread != c.thread);
        if c.removed {
            return;
        }
        let list = if c.hidden || c.archived { &mut self.aside } else { &mut self.rows };
        let at = list.partition_point(|r| sort_key(&r.conv) <= sort_key(&c));
        let me = self.me.as_ref().map_or(0, |m| m.id);
        list.insert(at, row(c, me));
    }

    fn incoming(&mut self, t: Thread, msg: &Message, cx: &mut Context<Self>) {
        if self.me.as_ref().is_some_and(|m| m.id == msg.from) {
            return;
        }
        // The timeline knows whether the end is in view, and says when it has been read.
        if self.window_active && self.open == Some(t) {
            return;
        }
        if self.row(t).is_some_and(|r| r.conv.quiet()) {
            return;
        }
        let (title, face) = self.describe(t);
        self.notify_away(Some(t), &title, notification_text(t, msg), face, cx);
    }

    /// Applies a burst of events with a single refresh of the lists.
    pub fn apply_all(&mut self, events: impl IntoIterator<Item = Event>, cx: &mut Context<Self>) {
        events.into_iter().for_each(|e| self.apply(e, cx));
        if std::mem::take(&mut self.lists_changed) {
            cx.emit(Changed::Lists);
        }
    }

    fn apply(&mut self, e: Event, cx: &mut Context<Self>) {
        match e {
            Event::Sync(state) => {
                // The welcome screen shows the outcome itself.
                let outcome = match &state {
                    SyncState::Failed(e) => Some(format!("Chưa đồng bộ được: {e}")),
                    SyncState::Done { conversations, messages } => {
                        Some(format!("Đồng bộ xong: {conversations} cuộc trò chuyện, {messages} tin nhắn mới"))
                    }
                    _ => None,
                };
                if let Some(text) = outcome.filter(|_| self.open.is_some()) {
                    self.notify_user(text, cx);
                }
                self.sync = Some(state);
                cx.emit(Changed::App);
            }
            Event::NeedLogin(error) => {
                self.sync = None;
                // First time here, or the session ended: fetch a code right away. After failed attempts, wait.
                let ended = matches!(self.login, Login::In | Login::Out { error: None });
                let left = error.is_none();
                self.login = if left || ended { Login::Loading } else { Login::Out { error: error.clone() } };
                if matches!(self.login, Login::Loading) {
                    self.send(Cmd::StartQr);
                }
                if let Some(e) = error.filter(|_| ended) {
                    self.notify_user(e, cx);
                }
                self.me = None;
                self.open = None;
                // A session that ended by itself may well be the same person signing in again.
                if left {
                    self.drafts.clear();
                    self.save_drafts();
                }
                self.hits.clear();
                self.friends.clear();
                self.groups.clear();
                cx.emit(Changed::App);
            }
            Event::Qr(png) => {
                if let Some(img) = images::from_bytes(&png, 512) {
                    self.login = Login::Qr(img);
                    cx.emit(Changed::App);
                }
            }
            Event::QrScanned(name) => {
                self.login = Login::Scanned(name);
                cx.emit(Changed::App);
            }
            Event::Me(me) => {
                if !matches!(self.drafts_of, 0) && self.drafts_of != me.id {
                    self.drafts.clear();
                    self.save_drafts();
                }
                self.drafts_of = me.id;
                self.me = Some(me);
                self.login = Login::In;
                cx.emit(Changed::App);
            }
            Event::Net(net) => {
                if self.net != net {
                    self.net = net;
                    match net {
                        // What failed without a connection gets another chance.
                        Net::Online => {
                            self.send(Cmd::Requests);
                            if let Some(t) = self.open.filter(|t| t.kind == Kind::Group) {
                                self.send(Cmd::Members(t.id));
                            }
                            images::retry(cx);
                            preview::retry(cx);
                            cx.emit(Changed::Transfers);
                        }
                        Net::Replaced if !self.window_active => {
                            let body = "Tài khoản vừa được mở ở nơi khác, ở đây tạm dừng nhận tin".to_owned();
                            self.notify_away(None, "Zalo GPUI", body, String::new(), cx);
                        }
                        _ => {}
                    }
                    cx.emit(Changed::App);
                }
            }
            Event::Convs(list) => {
                let me = self.me.as_ref().map_or(0, |m| m.id);
                (self.aside, self.rows) =
                    list.into_iter().map(|c| row(c, me)).partition(|r| r.conv.hidden || r.conv.archived);
                if let Some(t) = self.first.take_if(|_| !self.rows.is_empty())
                    && !self.row(t).is_some_and(|r| r.conv.hidden)
                {
                    self.select(t, cx);
                }
                self.close_hidden(cx);
                self.lists_changed = true;
            }
            Event::Conv(c) => {
                if c.removed && self.open == Some(c.thread) {
                    self.open = None;
                    cx.emit(Changed::App);
                }
                self.upsert(c);
                self.close_hidden(cx);
                self.lists_changed = true;
            }
            Event::Contacts { friends, groups } => {
                self.friends = people(Kind::User, friends);
                self.groups = people(Kind::Group, groups);
                self.lists_changed = true;
            }
            // An answer to an earlier query.
            Event::Search { query, .. } if query != self.query => {}
            Event::Search { query, hits } => {
                self.searching = false;
                let list = hits.into_iter().map(|(t, m)| {
                    let found = text::excerpt(&m.body.preview(), &query);
                    let preview = if t.kind == Kind::Group && !m.from_name.is_empty() {
                        format!("{}: {found}", m.from_name)
                    } else {
                        found
                    };
                    Hit { thread: t, id: m.id, title: self.describe(t).0, preview: preview.into(), ts: m.ts }
                });
                self.hits = list.collect();
                self.lists_changed = true;
            }
            Event::Packs(list) => {
                self.pack_list = list;
                cx.emit(Changed::Stickers);
            }
            Event::Pack(id, list) => {
                self.packs.insert(id, list);
                cx.emit(Changed::Stickers);
            }
            Event::Stickers(query, list) => {
                self.found_stickers = Some((query, list));
                cx.emit(Changed::Stickers);
            }
            Event::Notice(text) => self.notify_user(text, cx),
            Event::Transfer { url, done, total } => {
                let t = self.transfers.entry(url).or_insert(Transfer { done, total, since: Instant::now() });
                (t.done, t.total) = (done, total);
                cx.emit(Changed::Transfers);
            }
            Event::Stopped(url) => {
                self.transfers.remove(&url);
                cx.emit(Changed::Transfers);
            }
            Event::Saved(list) => self.saved.extend(list),
            Event::Downloaded { url, path, open } => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if open {
                    self.show(path.clone(), cx);
                } else {
                    self.notify_user(format!("Đã tải {name}"), cx);
                }
                self.transfers.remove(&url);
                self.saved.insert(url, path);
                cx.emit(Changed::Transfers);
            }
            Event::Missed(n) => {
                if !self.window_active {
                    let body = format!("{n} tin nhắn mới trong lúc mất kết nối");
                    self.notify_away(None, "Zalo GPUI", body, String::new(), cx);
                }
            }
            Event::Media { thread, what, msgs, end } => self.chat(thread, ChatEvent::Media { what, msgs, end }, cx),
            Event::Found { thread, query, ids } => self.chat(thread, ChatEvent::Found { query, ids }, cx),
            Event::Newer { thread, msgs, end } => self.chat(thread, ChatEvent::Newer { msgs, end }, cx),
            Event::Message { thread, msg, live } => {
                if live {
                    self.incoming(thread, &msg, cx);
                }
                self.chat(thread, ChatEvent::Message { msg, live }, cx);
            }
            Event::Page { thread, msgs, before, end } => self.chat(thread, ChatEvent::Page { msgs, before, end }, cx),
            Event::Around { thread, msgs, focus, more } => {
                self.chat(thread, ChatEvent::Around { msgs, focus, more }, cx)
            }
            Event::Updated { thread, msg } => self.chat(thread, ChatEvent::Updated(msg), cx),
            Event::Sent { thread, cli, id } => self.chat(thread, ChatEvent::Sent { cli, id }, cx),
            Event::Discarded { thread, cli } => self.chat(thread, ChatEvent::Discarded(cli), cx),
            Event::Receipt { thread, id, status } => self.chat(thread, ChatEvent::Receipt { id, status }, cx),
            Event::Typing { thread, name } => self.chat(thread, ChatEvent::Typing(name), cx),
            Event::Members { group, list, owner, deputies } => {
                let t = Thread { kind: Kind::Group, id: group };
                self.chat(t, ChatEvent::Members { list, owner, deputies }, cx)
            }
            Event::Requests(list) => {
                self.requests = list;
                self.lists_changed = true;
            }
            Event::Asked(who) => {
                let body = "muốn kết bạn với bạn".to_owned();
                if self.window_active {
                    self.notify_user(format!("{} {body}", who.name), cx);
                } else {
                    self.notify_away(None, &who.name, body, who.avatar, cx);
                }
            }
            Event::FoundPhone(phone, who) => {
                self.found = Some((phone, who));
                cx.emit(Changed::FoundPhone);
            }
            Event::Created(t) => cx.emit(Changed::Created(t)),
            Event::Pin(pin) => self.pin = pin,
            Event::Closed(t) => {
                let name = self.describe(t).0;
                if self.open == Some(t) {
                    self.open = None;
                    cx.emit(Changed::App);
                }
                self.notify_user(format!("Bạn không còn trong nhóm {name}"), cx);
            }
        }
    }
}

pub fn notification_text(t: Thread, msg: &Message) -> String {
    let body = msg.body.preview();
    if t.kind == Kind::Group { format!("{}: {body}", msg.from_name) } else { body }
}

pub fn tag(t: Thread) -> String {
    format!("{}:{}", t.kind as u8, t.id)
}

/// Parses a notification tag back into its thread.
pub fn thread_of_tag(tag: &str) -> Option<Thread> {
    let (kind, id) = tag.split_once(':')?;
    Some(Thread { kind: kind.parse::<u8>().ok()?.into(), id: id.parse().ok()? })
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("HOME"));
    base.map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("zalo-gpui")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_say_who() {
        let mut c = Conv {
            thread: Thread { kind: Kind::Group, id: 1 },
            name: "n".into(),
            avatar: String::new(),
            preview: "chào".into(),
            last_from: 7,
            last_name: "An".into(),
            last_ts: 1,
            unread: 0,
            pinned: false,
            muted: false,
            hidden: false,
            archived: false,
            removed: false,
        };
        assert_eq!(preview(&c, 7), "Bạn: chào");
        assert_eq!(preview(&c, 8), "An: chào");
        c.thread.kind = Kind::User;
        assert_eq!(preview(&c, 8), "chào");
        c.preview.clear();
        assert_eq!(preview(&c, 7), "");
    }

    #[test]
    fn programs_are_not_started() {
        for name in ["a.exe", "B.EXE", "x.pdf.lnk", "y.Ps1", "z.url"] {
            assert!(runs(Path::new(name)), "{name}");
        }
        for name in ["a.pdf", "b.mp4", "c", "d.docx", "e.exe.txt"] {
            assert!(!runs(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn transfers_are_described() {
        let now = Instant::now();
        let t = Transfer { done: 5 << 20, total: 10 << 20, since: now };
        assert_eq!((t.fraction(), &*t.describe()), (0.5, "5.0 MB / 10.0 MB"));
        let t = Transfer { done: 0, total: 0, since: now };
        assert_eq!((t.fraction(), &*t.describe()), (0., "0 B"));
        let t = Transfer { done: 4 << 20, total: 0, since: now - std::time::Duration::from_secs(2) };
        assert!(t.describe().starts_with("4.0 MB · 2.0 MB/s"), "{}", t.describe());
    }

    #[test]
    fn drafts_survive_the_window() {
        let path = std::env::temp_dir().join(format!("zalo-drafts-{}.json", std::process::id()));
        let t = Thread { kind: Kind::Group, id: 9 };
        let d = Draft {
            text: "dở\ndang".into(),
            files: vec![
                Kept::File("a.png".into()),
                Kept::Text { name: "message.txt".into(), text: "x".repeat(5000).into() },
            ],
            reply: 9,
        };
        assert_eq!(d.preview(), "dở dang");
        assert_eq!(Draft { text: " ".into(), ..d.clone() }.preview(), "[2 tệp đính kèm]");
        assert!(Draft { text: "\n".into(), ..Default::default() }.is_empty());
        save_drafts(&path, 5, &HashMap::from([(t, d.clone())])).unwrap();
        assert_eq!(load_drafts(&path), (5, HashMap::from([(t, d.clone())])));
        std::fs::write(&path, r#"{"1:7":{"text":"a","files":[]}}"#).unwrap();
        assert_eq!(load_drafts(&path).1.len(), 1);
        save_drafts(&path, 5, &HashMap::new()).unwrap();
        assert!(!path.exists());
        save_drafts(&path, 5, &HashMap::new()).unwrap();
    }

    #[test]
    fn tags_roundtrip() {
        let t = Thread { kind: Kind::Group, id: 77 };
        assert_eq!(thread_of_tag(&tag(t)), Some(t));
        assert_eq!(thread_of_tag("nope"), None);
    }

    #[test]
    fn pinned_first_then_newest() {
        let c = |id, pinned, last_ts| Conv {
            last_from: 0,
            last_name: String::new(),
            thread: Thread { kind: Kind::User, id },
            name: String::new(),
            avatar: String::new(),
            preview: String::new(),
            last_ts,
            unread: 0,
            pinned,
            muted: false,
            hidden: false,
            archived: false,
            removed: false,
        };
        let mut v = [c(1, false, 9), c(2, true, 1), c(3, false, 10)];
        v.sort_by_key(sort_key);
        assert_eq!(v.map(|c| c.thread.id), [2, 3, 1]);
    }
}
