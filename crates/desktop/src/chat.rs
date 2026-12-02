use crate::{
    audio::{AudioHandle, LONGEST, Recorder},
    clipboard::Picture,
    code,
    group::GroupPanel,
    images,
    media::{MediaPanel, Show},
    model::{Changed, ChatEvent, Draft, Kept, Model},
    picker::{Done, Picker, Purpose},
    player::{Closed, Film, VideoView},
    preview,
    settings::{self, Settings},
    shell::BAR,
    sidebar::avatar,
    stickers::{self, Pick, StickerPanel},
    text,
    theme::{appear, colors, icon, pt},
    timeline::{Ask, Timeline},
    tip::tip,
};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle,
    FontWeight, HighlightStyle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit,
    PathPromptOptions, Pixels, Point, ScrollHandle, SharedString, StyleRefinement, Subscription, Task, Window,
    anchored, deferred, div, img, point, prelude::*, px,
};
use gpui_base::input::{
    IndentInline, Input, InputEvent, InputState, MoveDown, MovePageDown, MovePageUp, MoveUp, Paste, TextDecoration,
    Textarea, TextareaState,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use zalo_core::{
    Body, Cmd, Contact, Kind, Message, REACTIONS, Status, Thread, blocks, reaction_emoji, video::is_video,
};

/// Faces, hands, hearts, animals and nature, food, things, signs.
const EMOJI: &str = "😀 😃 😄 😁 😆 😅 😂 🤣 😊 😇 🙂 🙃 😉 😌 😍 🥰 😘 😗 😙 😚 😋 😛 😝 😜 🤪 🤨 🧐 🤓 😎 🤩 🥳 😏 😒 😞 \
    😔 😟 😕 🙁 😣 😖 😫 😩 🥺 😢 😭 😤 😠 😡 🤬 🤯 😳 🥵 🥶 😱 😨 😰 😥 😓 🤗 🤔 🤭 🤫 🤥 😶 😐 😑 😬 🙄 😯 😦 😮 😲 🥱 😴 🤤 😪 \
    😵 🤐 🥴 🤢 🤮 🤧 😷 🤒 🤕 🤑 🤠 😈 👿 🤡 💩 👻 💀 👽 🤖 🎃 😺 😸 😹 😻 😼 😽 🙀 😿 😾 \
    👍 👎 👌 🤏 ✌️ 🤞 🤟 🤘 🤙 👈 👉 👆 👇 ☝️ ✋ 🖐️ 👋 ✊ 👊 🤛 🤜 👏 🙌 👐 🤝 🙏 ✍️ 💪 👀 👄 💋 🙋 🤦 🤷 🙅 🙆 💁 🙇 💃 🕺 👫 👨‍👩‍👧 \
    ❤️ 🧡 💛 💚 💙 💜 🖤 🤍 🤎 💔 ❣️ 💕 💞 💓 💗 💖 💘 💝 💟 💯 💢 💥 💫 💦 💨 💬 💤 🔥 ✨ 🌟 ⭐ 🎉 🎊 🎁 🎂 🎈 🏆 🥇 \
    🐶 🐱 🐭 🐰 🦊 🐻 🐼 🐯 🦁 🐮 🐷 🐸 🐵 🐔 🐧 🐦 🦄 🐝 🦋 🐢 🐍 🐙 🐬 🐳 🌹 🌸 🌷 🌻 🌲 🍀 🌞 🌙 🌈 ☁️ ⛄ ⚡ 🌊 \
    🍎 🍊 🍌 🍉 🍇 🍓 🍒 🍑 🥭 🍍 🥑 🍔 🍟 🍕 🌭 🍜 🍚 🍣 🍰 🍫 🍭 🍿 ☕ 🍵 🍺 🍻 🥂 🍷 ⚽ 🏀 🎮 🎲 🎵 🎤 🎧 📷 📱 💻 📚 ✏️ 📌 \
    📎 🔒 🔑 💡 💰 💸 🚗 🛵 ✈️ 🚀 🏠 🏥 🏫 ⏰ 📅 ✅ ❌ ❓ ❗ ⚠️ 🆗 🔔 ♻️ 🇻🇳";

/// From here on a text file is offered, and past the second one Enter turns the text into it.
/// The server does not announce its own limit, so plain text always stays possible.
const OFFER: usize = 600;
const LONG: usize = 2000;

/// Photos of the conversation, one of them on screen.
struct Viewer {
    photos: Vec<(String, u32, u32)>,
    at: usize,
    zoom: bool,
    scroll: ScrollHandle,
    /// Where the mouse went down on the photo, how far it was moved then, and whether it has been dragged.
    grab: Option<(Point<Pixels>, Point<Pixels>, bool)>,
    /// Keeps the keyboard away from the composer underneath.
    focus: FocusHandle,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Members,
    Media,
}

/// A voice message being made.
enum Recording {
    /// The microphone is being opened. Dropping the task calls it off.
    Opening {
        _wait: Task<()>,
    },
    On {
        recorder: Recorder,
        _tick: Task<()>,
    },
    /// Being written and handed over.
    Ending,
}

/// Title, picture and the line below: what the top of the chat shows.
type Head = (SharedString, String, String);

/// The search bar of this conversation.
struct Finder {
    query: Entity<InputState>,
    /// Newest first.
    ids: Vec<u64>,
    at: usize,
    wait: Option<Task<()>>,
    _sub: Subscription,
}

enum Attach {
    File(PathBuf, u64),
    /// Plays inside the conversation, unless it is wanted as a file.
    Video {
        path: PathBuf,
        size: u64,
        plain: bool,
    },
    /// Text that goes out as a file, under an editable name.
    Text {
        text: SharedString,
        length: usize,
        lines: usize,
        name: Entity<InputState>,
        _sub: Subscription,
    },
    /// How many files and bytes, once counted.
    Folder(PathBuf, Option<(usize, u64)>),
    /// A recording and its length in milliseconds.
    Voice(PathBuf, u32),
    /// A pasted picture being converted.
    Busy(u64),
}

impl Attach {
    fn file(path: PathBuf) -> Option<Self> {
        if path.is_dir() {
            return Some(Attach::Folder(path, None));
        }
        let size = std::fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
        Some(match is_video(&path) {
            true => Attach::Video { path, size, plain: false },
            false => Attach::File(path, size),
        })
    }

    fn text(text: SharedString, name: SharedString, window: &mut Window, cx: &mut Context<Chat>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("message.txt").default_value(name));
        let _sub = cx.subscribe_in(&name, window, |this, name, e: &InputEvent, window, cx| match e {
            InputEvent::PressEnter { .. } => this.send(window, cx),
            // A name typed without an extension gets `.txt`, so the whole name can be replaced.
            InputEvent::Focus => name.update(cx, |n, cx| n.set_selected_range(0..n.value().len(), cx)),
            InputEvent::Change => this.keep(cx),
            _ => {}
        });
        Attach::Text { length: text::length(&text), lines: text.lines().count(), text, name, _sub }
    }
}

fn temp() -> PathBuf {
    std::env::temp_dir().join("zalo-gpui")
}

/// Drops old pasted pictures and text files. Until then a failed send can be repeated.
pub fn clean_temp() {
    let Ok(entries) = std::fs::read_dir(temp()) else { return };
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if old.is_some_and(|age| age > Duration::from_secs(7 * 86_400)) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Writes one file into a folder of its own, so the name can be anything.
fn write_temp(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = temp().join(format!("{}-{}-{n}", zalo_core::now_ms(), std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// What a button does, for those who do not guess it from the picture.
fn label(id: &'static str) -> &'static str {
    match id {
        "find" => "Tìm trong trò chuyện (Ctrl+F)",
        "find-older" => "Kết quả cũ hơn",
        "find-newer" => "Kết quả mới hơn",
        "find-close" => "Đóng tìm kiếm",
        "media" => "Ảnh, tệp, liên kết",
        "members" => "Thành viên nhóm",
        "sticker" => "Nhãn dán",
        "emoji" => "Biểu tượng cảm xúc",
        "attach" => "Gửi tệp, ảnh, video, thư mục",
        "record" => "Ghi âm",
        "record-cancel" => "Huỷ ghi âm",
        "record-send" => "Gửi bản ghi âm",
        "cancel-reply" => "Bỏ trả lời",
        "send" => "Gửi (Enter)",
        _ => "",
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Emoji,
    Stickers,
}

pub struct Chat {
    model: Entity<Model>,
    pub thread: Thread,
    pub timeline: Entity<Timeline>,
    pub input: Entity<TextareaState>,
    stickers: Option<(Entity<StickerPanel>, Subscription)>,
    files: Vec<Attach>,
    /// Enter was pressed while a picture was still being converted.
    send_when_ready: bool,
    /// The user chose plain text for the long text now in the composer.
    plain: bool,
    reply: Option<Message>,
    /// The message a draft answers, until it is there.
    want_reply: u64,
    menu: Option<(Point<Pixels>, u64, u64)>,
    panel: Option<Panel>,
    viewer: Option<Viewer>,
    finder: Option<Finder>,
    forward: Option<(Entity<Picker>, Subscription)>,
    /// Members and what can be done with them, in a group.
    group: Option<Entity<GroupPanel>>,
    reacts: Option<(Point<Pixels>, u64)>,
    recording: Option<Recording>,
    members: Vec<Contact>,
    side: Option<Side>,
    /// The choice between files and a folder is open.
    pick_menu: bool,
    media: Option<(Entity<MediaPanel>, [Subscription; 2])>,
    video: Option<(Entity<VideoView>, Subscription)>,
    /// On screen, and the one the shared field writes for.
    live: bool,
    shown_head: Head,
    typing: Option<(String, Task<()>)>,
    last_typing: Option<Instant>,
    /// Group members matching the `@name` being typed, and where it starts.
    suggest: Vec<(u64, String)>,
    suggest_at: usize,
    /// The suggestion that Enter takes.
    pick: usize,
    /// First and last line of each piece of code being written, which get a panel behind them.
    code_rows: Vec<(usize, usize)>,
    /// Code was begun and not closed yet.
    in_code: bool,
    _subs: [Subscription; 3],
}

impl Chat {
    /// The field messages are written in. One for all conversations: moving the focus to another one would make
    /// gpui paint the whole window again.
    pub fn field(window: &mut Window, cx: &mut Context<TextareaState>) -> TextareaState {
        TextareaState::new(window, cx).auto_grow(1, 7).submit_on_enter(true).placeholder("Nhập tin nhắn")
    }

    pub fn new(
        model: Entity<Model>,
        input: Entity<TextareaState>,
        thread: Thread,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let timeline = cx.new(|cx| Timeline::new(model.clone(), thread, cx));
        let subs = [
            cx.subscribe_in(&timeline, window, |this, _, e, window, cx| {
                match e {
                    Ask::Menu { at, id, cli } => this.menu = Some((*at, *id, *cli)),
                    Ask::Reacts { at, id } => this.reacts = Some((*at, *id)),
                    Ask::View(url) => {
                        let mut photos = this.timeline.read(cx).photos();
                        let at = photos.iter().position(|p| p.0 == *url).unwrap_or_else(|| {
                            photos.push((url.clone(), 0, 0));
                            photos.len() - 1
                        });
                        this.view(photos, at, window, cx);
                    }
                    Ask::Watch(film) => this.watch(film.clone(), window, cx),
                    Ask::Sync => this.model.update(cx, |m, cx| m.start_sync(cx)),
                    Ask::Reply { id, cli } => {
                        this.reply = this.timeline.read(cx).message(*id, *cli).cloned();
                        this.keep(cx);
                        this.focus(window, cx);
                    }
                }
                cx.notify();
            }),
            cx.subscribe(&model, move |this: &mut Self, _, e, cx| match e {
                Changed::Chat(t, slot) if *t == this.thread => {
                    if let Some(e) = slot.borrow_mut().take() {
                        this.apply(e, cx);
                    }
                }
                Changed::Lists | Changed::App => {
                    let head = this.head(cx);
                    if head != this.shown_head {
                        this.shown_head = head;
                        cx.notify();
                    }
                }
                Changed::Transfers => this.timeline.update(cx, |_, cx| cx.notify()),
                _ => {}
            }),
            // The field is shared: what happens in it concerns only the conversation on screen.
            cx.subscribe_in(&input, window, |this, _, e: &InputEvent, window, cx| match e {
                _ if !this.live => {}
                // Like Discord: in code, Enter starts a new line and Ctrl+Enter sends.
                InputEvent::PressEnter { shift: false, secondary } if !secondary && this.caret_in_code(cx) => {
                    this.new_line(window, cx)
                }
                InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                InputEvent::Change => this.typed(cx),
                _ => {}
            }),
        ];
        if thread.kind == Kind::Group {
            model.read(cx).send(Cmd::Members(thread.id));
        }
        let group = (thread.kind == Kind::Group).then(|| cx.new(|cx| GroupPanel::new(model.clone(), thread.id, cx)));
        let kept = model.read(cx).drafts.get(&thread).map(|d| d.files.clone()).unwrap_or_default();
        let files = kept.into_iter().filter_map(|k| match k {
            Kept::File(path) | Kept::Folder(path) => Attach::file(path),
            Kept::Plain(path) => Attach::file(path).map(|f| match f {
                Attach::Video { path, size, .. } => Attach::Video { path, size, plain: true },
                f => f,
            }),
            Kept::Voice(path, ms) => path.is_file().then_some(Attach::Voice(path, ms)),
            Kept::Text { name, text } => Some(Attach::text(text, name, window, cx)),
        });
        let files = files.collect();
        let want_reply = model.read(cx).drafts.get(&thread).map_or(0, |d| d.reply);
        Self {
            model,
            thread,
            timeline,
            input,
            stickers: None,
            files,
            send_when_ready: false,
            plain: false,
            reply: None,
            want_reply,
            menu: None,
            panel: None,
            viewer: None,
            finder: None,
            forward: None,
            group,
            reacts: None,
            recording: None,
            members: vec![],
            side: None,
            pick_menu: false,
            media: None,
            video: None,
            live: false,
            shown_head: Default::default(),
            typing: None,
            last_typing: None,
            suggest: vec![],
            suggest_at: 0,
            pick: 0,
            code_rows: vec![],
            in_code: false,
            _subs: subs,
        }
    }

    /// Takes over the shared field, with what was being written here.
    pub fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live = true;
        self.shown_head = self.head(cx);
        self.count_folders(cx);
        let draft = self.model.read(cx).drafts.get(&self.thread).map(|d| d.text.clone()).unwrap_or_default();
        self.input.update(cx, |i, cx| {
            let end = draft.len();
            i.set_value(draft, window, cx);
            i.set_selected_range(end..end, cx);
            i.focus(window, cx);
        });
        self.mark_code(cx);
    }

    /// Lets go of the shared field. Nothing that happens in it counts for this conversation any more.
    pub fn leave(&mut self, cx: &mut Context<Self>) {
        self.live = false;
        // Nothing said is thrown away, and no microphone stays open.
        self.end_recording(false, cx);
    }

    fn head(&self, cx: &App) -> Head {
        let m = self.model.read(cx);
        let (title, pic) = m.describe(self.thread);
        let sub = match (&self.typing, m.person(self.thread)) {
            (Some((name, _)), _) if name.is_empty() || self.thread.kind == Kind::User => "Đang soạn tin…".to_owned(),
            (Some((name, _)), _) => format!("{name} đang soạn tin…"),
            (None, Some(p)) if self.thread.kind == Kind::Group => format!("{} thành viên", p.extra),
            (None, Some(p)) => text::last_seen(p.extra),
            (None, None) => String::new(),
        };
        (title, pic, sub)
    }

    fn me(&self, cx: &Context<Self>) -> u64 {
        self.model.read(cx).me.as_ref().map_or(0, |m| m.id)
    }

    fn cmd(&self, cmd: Cmd, cx: &Context<Self>) {
        self.model.read(cx).send(cmd);
    }

    // ---- events ----

    fn apply(&mut self, e: ChatEvent, cx: &mut Context<Self>) {
        match e {
            ChatEvent::Typing(name) => {
                let clear = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    this.update(cx, |this, cx| {
                        this.typing = None;
                        cx.notify();
                    })
                    .ok();
                });
                self.typing = Some((name, clear));
            }
            ChatEvent::Members { list, owner, deputies } => {
                let faces = list.iter().map(|c| (c.id, c.avatar.clone())).collect();
                let names = list.iter().map(|c| (c.id, c.name.clone())).collect();
                self.timeline.update(cx, |t, cx| {
                    t.faces = faces;
                    t.names = names;
                    cx.notify();
                });
                if let Some(group) = &self.group {
                    group.update(cx, |g, cx| g.set(list.clone(), owner, deputies, cx));
                }
                self.members = list;
            }
            ChatEvent::Media { what, msgs, end } => {
                if let Some((panel, _)) = &self.media {
                    panel.update(cx, |p, cx| p.add(what, msgs, end, cx));
                }
            }
            ChatEvent::Found { query, ids } => {
                if let Some(f) = self.finder.as_mut().filter(|f| *f.query.read(cx).value().trim() == *query) {
                    (f.ids, f.at) = (ids, 0);
                    self.show_found(cx);
                }
            }
            e => {
                if matches!(&e, ChatEvent::Message { msg, live: true } if msg.from != self.me(cx)) {
                    self.typing = None;
                }
                self.timeline.update(cx, |t, cx| t.apply(e, cx));
                if self.want_reply != 0 && self.reply.is_none() {
                    self.reply = self.timeline.read(cx).message(self.want_reply, 0).cloned();
                }
                if self.reply.is_some() {
                    self.want_reply = 0;
                }
            }
        }
        cx.notify();
    }

    /// Closes the topmost thing that is open. Returns false when there was nothing to close.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some((video, _)) = &self.video {
            // Full screen is left first.
            if !video.update(cx, |v, cx| v.leave_full(window, cx)) {
                self.close_video(window, cx);
            }
            return true;
        }
        if self.viewer.take().is_some() {
            images::trim(cx);
            cx.notify();
            return true;
        }
        let replying = self.reply.is_some();
        let members = self.side == Some(Side::Members);
        let inner = members && self.group.as_ref().is_some_and(|g| g.update(cx, |g, cx| g.dismiss(cx)));
        let closed = inner
            || self.reacts.take().is_some()
            || self.forward.take().is_some()
            || self.menu.take().is_some()
            || std::mem::take(&mut self.pick_menu)
            || self.close_find(cx)
            || !std::mem::take(&mut self.suggest).is_empty()
            || self.panel.take().is_some()
            || self.recording.take().is_some()
            || self.reply.take().is_some()
            || self.close_side();
        // A reply called off must not come back with the draft.
        if replying && self.reply.is_none() {
            self.want_reply = 0;
            self.keep(cx);
        }
        cx.notify();
        closed
    }

    fn close_side(&mut self) -> bool {
        // Made anew the next time, with what has come since.
        self.media = None;
        self.side.take().is_some()
    }

    fn toggle_side(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.side != Some(side);
        self.close_side();
        self.side = open.then_some(side);
        if self.side == Some(Side::Media) && self.media.is_none() {
            let (model, t) = (self.model.clone(), self.thread);
            let panel = cx.new(|cx| MediaPanel::new(model, t, cx));
            let sub = cx.subscribe_in(&panel, window, |this, _, Show(photos, at), window, cx| {
                this.view(photos.clone(), *at, window, cx);
            });
            let films = cx.subscribe_in(&panel, window, |this, _, film: &Film, window, cx| {
                this.watch(film.clone(), window, cx);
            });
            self.media = Some((panel, [sub, films]));
        }
        cx.notify();
    }

    pub fn watching(&self) -> bool {
        self.video.is_some()
    }

    fn watch(&mut self, film: Film, window: &mut Window, cx: &mut Context<Self>) {
        cx.global::<AudioHandle>().0.clone().update(cx, |a, cx| a.stop(cx));
        let model = self.model.clone();
        let view = cx.new(|cx| VideoView::new(model, film, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, _: &Closed, window, cx| this.close_video(window, cx));
        self.video = Some((view, sub));
        cx.notify();
    }

    fn close_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((view, _)) = self.video.take() {
            view.update(cx, |v, cx| v.close(window, cx));
        }
        self.focus(window, cx);
        cx.notify();
    }

    fn view(&mut self, photos: Vec<(String, u32, u32)>, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let scroll = ScrollHandle::new();
        self.viewer = Some(Viewer { photos, at, zoom: false, scroll, grab: None, focus });
        cx.notify();
    }

    // ---- search in this conversation ----

    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = match &self.finder {
            Some(f) => f.query.clone(),
            None => {
                let query = cx.new(|cx| InputState::new(window, cx).placeholder("Tìm trong cuộc trò chuyện"));
                let sub = cx.subscribe(&query, |this, _, e: &InputEvent, cx| match e {
                    InputEvent::Change => this.find(cx),
                    InputEvent::PressEnter { shift, .. } => this.next_found(if *shift { -1 } else { 1 }, cx),
                    _ => {}
                });
                self.finder = Some(Finder { query: query.clone(), ids: vec![], at: 0, wait: None, _sub: sub });
                query
            }
        };
        query.update(cx, |q, cx| {
            q.focus(window, cx);
            let end = q.value().len();
            q.set_selected_range(0..end, cx);
        });
        cx.notify();
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        let t = self.thread;
        let Some(f) = &mut self.finder else { return };
        f.ids.clear();
        let query = f.query.read(cx).value().trim().to_owned();
        self.timeline.update(cx, |t, cx| t.set_needle(&query, cx));
        f.wait = (!query.is_empty()).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                this.update(cx, |this, cx| this.cmd(Cmd::Find(t, query), cx)).ok();
            })
        });
        cx.notify();
    }

    /// Positive goes back in time.
    fn next_found(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some(f) = self.finder.as_mut().filter(|f| !f.ids.is_empty()) {
            f.at = (f.at as isize + by).rem_euclid(f.ids.len() as isize) as usize;
            self.show_found(cx);
        }
    }

    fn close_find(&mut self, cx: &mut Context<Self>) -> bool {
        self.timeline.update(cx, |t, cx| t.set_needle("", cx));
        self.finder.take().is_some()
    }

    fn show_found(&self, cx: &mut Context<Self>) {
        if let Some(id) = self.finder.as_ref().and_then(|f| f.ids.get(f.at)) {
            self.cmd(Cmd::Jump(self.thread, *id), cx);
        }
        cx.notify();
    }

    fn find_bar(&self, f: &Finder, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let empty = f.query.read(cx).value().trim().is_empty();
        let count = match f.ids.len() {
            _ if empty => String::new(),
            0 => "Không có".into(),
            n => format!("{}/{n}", f.at + 1),
        };
        div()
            .flex_none()
            .px_4()
            .py(px(6.))
            .flex()
            .items_center()
            .gap_2()
            .bg(c.panel)
            .border_b_1()
            .border_color(c.border)
            .child(icon("search", 15., c.muted))
            .child(div().flex_1().min_w_0().text_size(pt(13.)).child(Input::new(&f.query)))
            .child(div().flex_none().text_size(pt(12.)).text_color(c.muted).child(count))
            .child(self.button("find-older", "up", false, cx, |this, _, _, cx| this.next_found(1, cx)))
            .child(self.button("find-newer", "below", false, cx, |this, _, _, cx| this.next_found(-1, cx)))
            .child(self.button("find-close", "close", false, cx, |this, _, window, cx| {
                this.close_find(cx);
                this.focus(window, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    // ---- forward, copy ----

    fn open_forward(&mut self, m: &Message, window: &mut Window, cx: &mut Context<Self>) {
        let (from, id, model) = (self.thread, m.id, self.model.clone());
        let purpose = Purpose {
            title: "Chuyển tiếp",
            action: "Gửi",
            about: m.body.preview(),
            least: 1,
            // More at once looks like spam to Zalo.
            most: 10,
            friends: None,
            named: false,
        };
        let picker = cx.new(|cx| Picker::new(model, purpose, window, cx));
        let sub = cx.subscribe_in(&picker, window, move |this, _, e: &Done, window, cx| {
            if let Done::Pick(to, _) = e {
                this.cmd(Cmd::Forward { from, id, to: to.clone() }, cx);
            }
            this.forward = None;
            this.focus(window, cx);
            cx.notify();
        });
        self.forward = Some((picker, sub));
        cx.notify();
    }

    // ---- voice ----

    fn record(&mut self, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            return;
        }
        // Not into the microphone, please.
        cx.global::<AudioHandle>().0.clone().update(cx, |a, cx| a.stop(cx));
        let open = cx.background_spawn(async { Recorder::start() });
        let wait = cx.spawn(async move |this, cx| {
            let opened = open.await;
            this.update(cx, |this, cx| {
                // Dropping the recorder closes the microphone again when this was called off.
                if !matches!(this.recording, Some(Recording::Opening { .. })) {
                    return;
                }
                match opened {
                    Ok(recorder) => {
                        let _tick = cx.spawn(async move |this, cx| {
                            loop {
                                cx.background_executor().timer(Duration::from_millis(250)).await;
                                let more = this.update(cx, |this, cx| {
                                    cx.notify();
                                    match &this.recording {
                                        Some(Recording::On { recorder, .. }) if recorder.since.elapsed() > LONGEST => {
                                            // Not sent by itself: the microphone may have been forgotten.
                                            this.end_recording(false, cx);
                                            false
                                        }
                                        Some(Recording::On { .. }) => true,
                                        _ => false,
                                    }
                                });
                                if !more.unwrap_or(false) {
                                    break;
                                }
                            }
                        });
                        this.recording = Some(Recording::On { recorder, _tick });
                    }
                    Err(e) => {
                        this.recording = None;
                        this.complain(e, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.recording = Some(Recording::Opening { _wait: wait });
        cx.notify();
    }

    /// Sends what was recorded, or puts it with the files to be sent.
    fn end_recording(&mut self, send: bool, cx: &mut Context<Self>) {
        if !matches!(self.recording, Some(Recording::On { .. })) {
            return;
        }
        let Some(Recording::On { recorder, .. }) = self.recording.take() else { return };
        // A slip of the finger.
        if recorder.since.elapsed() < Duration::from_millis(700) {
            return cx.notify();
        }
        self.recording = Some(Recording::Ending);
        let save = cx.background_spawn(async move {
            let path = write_temp("thoai.m4a", &[]).map_err(|e| format!("Không lưu được bản ghi âm: {e}"))?;
            let length = recorder.finish(&path)?;
            Ok::<_, String>((path, length))
        });
        let (model, thread) = (self.model.clone(), self.thread);
        // Goes on without this view, when another conversation is opened meanwhile.
        cx.spawn(async move |this, cx| {
            let saved = save.await;
            let (path, ms) = match saved {
                Ok((path, length)) => (path, length.as_millis() as u32),
                Err(e) => return model.update(cx, |m, cx| m.notify_user(e, cx)),
            };
            if send {
                model.update(cx, |m, _| m.send(Cmd::SendVoice(thread, path.clone(), ms)));
            }
            let here = this.update(cx, |this, cx| {
                this.recording = None;
                if send {
                    this.timeline.update(cx, |t, cx| t.follow_end(cx));
                } else if this.live {
                    this.files.push(Attach::Voice(path.clone(), ms));
                    this.keep(cx);
                }
                cx.notify();
                this.live
            });
            if !send && !here.unwrap_or(false) {
                model.update(cx, |m, cx| {
                    m.keep_file(thread, Kept::Voice(path, ms), cx);
                    let name = m.describe(thread).0;
                    m.notify_user(format!("Bản ghi âm còn ở phần soạn tin của {name}"), cx);
                });
            }
        })
        .detach();
        cx.notify();
    }

    /// Takes the place of the composer while recording.
    fn recording_bar(&self, r: &Recording, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let text = match r {
            Recording::Opening { .. } => "Đang mở micro…".to_owned(),
            Recording::On { recorder, .. } => format!("Đang ghi âm {}", text::minutes(recorder.since.elapsed())),
            Recording::Ending => "Đang gửi…".into(),
        };
        div()
            .h(px(36.))
            .flex()
            .items_center()
            .gap_3()
            .text_size(pt(13.5))
            .child(div().size(px(10.)).rounded_full().bg(c.danger))
            .child(div().flex_1().child(text))
            .child(self.button("record-cancel", "close", false, cx, |this, _, window, cx| {
                this.recording = None;
                this.focus(window, cx);
                cx.notify();
            }))
            .child(self.button("record-send", "send", true, cx, |this, _, window, cx| {
                this.end_recording(true, cx);
                this.focus(window, cx);
            }))
            .into_any_element()
    }

    /// Who reacted to a message, and how.
    fn reacts_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (at, id) = self.reacts?;
        let c = colors(cx);
        let m = self.timeline.read(cx).message(id, 0)?;
        let me = self.me(cx);
        let name = |uid: u64| {
            let member = self.members.iter().find(|m| m.id == uid).map(|m| m.name.clone());
            let known = || self.model.read(cx).describe(Thread { kind: Kind::User, id: uid }).0.to_string();
            if uid == me { "Bạn".into() } else { member.unwrap_or_else(known) }
        };
        let rows = m.reacts.iter().take(100).map(|(uid, code)| {
            div()
                .px_2()
                .py(px(4.))
                .flex()
                .items_center()
                .gap_3()
                .child(div().flex_1().min_w_0().truncate().child(name(*uid)))
                .child(div().text_size(pt(16.)).child(reaction_emoji(code)))
        });
        let panel = div()
            .id("reacts-panel")
            .occlude()
            .w(px(230.))
            .max_h(px(300.))
            .overflow_y_scroll()
            .p_1()
            .rounded_lg()
            .bg(c.panel)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .text_size(pt(13.))
            .text_color(c.text)
            .children(rows)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.reacts = None;
                cx.notify();
            }));
        Some(deferred(anchored().position(at).snap_to_window().child(appear("reacts-in", panel))).into_any_element())
    }

    fn copy_photo(&self, url: String, cx: &mut Context<Self>) {
        let rx = self.model.read(cx).engine.fetch(url);
        cx.spawn(async move |this, cx| {
            let picture = match rx.await {
                Ok(Some(bytes)) => cx.background_spawn(async move { Picture::decode(&bytes) }).await,
                _ => None,
            };
            this.update(cx, |this, cx| {
                #[cfg(windows)]
                let done = picture.is_some_and(|p| p.copy());
                #[cfg(not(windows))]
                let done = picture.is_none() && false;
                this.complain(if done { "Đã sao chép ảnh" } else { "Không sao chép được ảnh" }.into(), cx);
            })
            .ok();
        })
        .detach();
    }

    /// The `@name` the caret is in: where it starts, and what there is of it.
    fn mention_here(&self, cx: &App) -> Option<(usize, String)> {
        let input = self.input.read(cx);
        let value = input.value();
        let (at, query) = value.get(..input.cursor()).and_then(text::mention_query)?;
        Some((at, query.to_owned()))
    }

    fn find_mention(&mut self, cx: &mut Context<Self>) {
        self.suggest.clear();
        if self.thread.kind == Kind::User || self.members.is_empty() {
            return;
        }
        let Some((at, query)) = self.mention_here(cx) else { return };
        let query = text::fold(&query);
        let inner = format!(" {query}");
        let hit = |name: &str| name.starts_with(&query) || name.contains(&inner);
        let hits = self.members.iter().filter(|m| hit(&text::fold(&m.name)));
        self.suggest = hits.take(6).map(|m| (m.id, m.name.clone())).collect();
        self.suggest_at = at;
        self.pick = 0;
    }

    /// Moves through the suggestions; returns false when there are none.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let n = self.suggest.len();
        if n > 0 {
            self.pick = (self.pick as isize + by).rem_euclid(n as isize) as usize;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn accept_mention(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.suggest_at;
        self.suggest.clear();
        if self.mention_here(cx).is_none_or(|(here, _)| here != at) {
            return cx.notify();
        }
        self.input.update(cx, |i, cx| {
            let end = i.cursor();
            i.set_selected_range(at..end, cx);
            i.replace(format!("@{name} "), window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    fn caret_in_code(&self, cx: &App) -> bool {
        let i = self.input.read(cx);
        let at = i.cursor();
        blocks::drafted(&i.value()).iter().any(|d| d.holds(at))
    }

    /// A new line in code starts as far in as the one before.
    fn new_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| {
            let (text, at) = (i.value(), i.cursor());
            let start = text[..at].rfind('\n').map_or(0, |n| n + 1);
            let indent: String = text[start..at].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
            i.replace(format!("\n{indent}"), window, cx);
        });
    }

    /// Colours the code in the field, and notes the lines it takes for the panel behind it.
    fn mark_code(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value();
        let found = blocks::drafted(&text);
        if found.is_empty() && self.code_rows.is_empty() {
            return;
        }
        let c = colors(cx);
        let dark = c.text.l > 0.5;
        let faint = HighlightStyle { color: Some(c.muted), ..Default::default() };
        let row = |at: usize| text.as_bytes()[..at].iter().filter(|b| **b == b'\n').count();
        let (mut marks, mut rows) = (vec![], vec![]);
        for d in &found {
            marks.push(TextDecoration::new(d.open.clone(), faint));
            if let Some(lang) = code::tagged(&text[d.tag.clone()]) {
                let at = d.body.start;
                let parts = code::marks(&text[d.body.clone()], lang).into_iter();
                marks
                    .extend(parts.map(|(r, p)| TextDecoration::new(at + r.start..at + r.end, preview::color(p, dark))));
            }
            marks.extend(d.close.clone().map(|r| TextDecoration::new(r, faint)));
            // Words before the fence on its line are not code.
            let line = text[..d.open.start].rfind('\n').map_or(0, |n| n + 1);
            let first = row(d.open.start) + !text[line..d.open.start].trim().is_empty() as usize;
            let last = row(d.close.as_ref().map_or(text.len(), |r| r.end));
            if first <= last {
                rows.push((first, last));
            }
        }
        let open = found.last().is_some_and(|d| d.close.is_none());
        self.input.update(cx, |i, cx| i.set_decorations(marks, cx));
        if rows != self.code_rows || open != self.in_code {
            (self.code_rows, self.in_code) = (rows, open);
            cx.notify();
        }
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        self.mark_code(cx);
        let value = self.input.read(cx).value();
        let length = text::length(&value);
        if length == 0 {
            self.plain = false;
        }
        // The length bar follows every key once the text is long.
        if length + 40 >= OFFER {
            cx.notify();
        }
        self.keep(cx);
        let before = self.suggest.len();
        self.find_mention(cx);
        if before + self.suggest.len() > 0 {
            cx.notify();
        }
        let due = self.last_typing.is_none_or(|t| t.elapsed() > Duration::from_secs(3));
        if due && !self.input.read(cx).value().is_empty() {
            self.last_typing = Some(Instant::now());
            self.cmd(Cmd::Typing(self.thread), cx);
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.live {
            return;
        }
        if let Some((_, name)) = self.suggest.get(self.pick).cloned() {
            if self.mention_here(cx).is_some_and(|(at, _)| at == self.suggest_at) {
                return self.accept_mention(&name, window, cx);
            }
            // The caret has left the name.
            self.suggest.clear();
        }
        let mut text = self.input.read(cx).value().trim().to_owned();
        // Code left open is closed, or it would arrive as plain text with backticks.
        if blocks::drafted(&text).last().is_some_and(|d| d.close.is_none()) {
            text.push_str("\n```");
        }
        if text::length(&text) > LONG && !self.plain {
            return self.text_to_file(window, cx);
        }
        if self.files.iter().any(|f| matches!(f, Attach::Busy(_))) {
            self.send_when_ready = true;
            return;
        }
        let (mut paths, mut videos) = (vec![], vec![]);
        for f in &self.files {
            match f {
                Attach::File(p, _) | Attach::Video { path: p, plain: true, .. } => paths.push(p.clone()),
                Attach::Video { path, .. } => videos.push(path.clone()),
                Attach::Text { text, name, .. } => {
                    let name = text::file_name(&name.read(cx).value());
                    match write_temp(&name, text.as_bytes()) {
                        Ok(p) => paths.push(p),
                        Err(e) => return self.complain(format!("Không tạo được tệp {name}: {e}"), cx),
                    }
                }
                Attach::Folder(path, _) => self.cmd(Cmd::SendFolder(self.thread, path.clone()), cx),
                Attach::Voice(path, ms) => self.cmd(Cmd::SendVoice(self.thread, path.clone(), *ms), cx),
                Attach::Busy(_) => {}
            }
        }
        self.files.clear();
        if !paths.is_empty() {
            self.cmd(Cmd::SendFiles(self.thread, paths), cx);
        }
        if !videos.is_empty() {
            self.cmd(Cmd::SendVideos(self.thread, videos), cx);
        }
        if !text.is_empty() {
            let names: Vec<_> = self.members.iter().map(|m| (m.id, m.name.clone())).collect();
            let mentions = text::mentions(&text, &names);
            let quote = self.reply.take().map(|m| m.id);
            self.cmd(Cmd::SendText { thread: self.thread, text, quote, mentions }, cx);
            self.clear_input(window, cx);
        }
        self.keep(cx);
        // The caret may be in the name of a file that is gone now.
        self.focus(window, cx);
        self.timeline.update(cx, |t, cx| t.follow_end(cx));
        cx.notify();
    }

    fn complain(&self, text: String, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| m.notify_user(text, cx));
    }

    /// Puts the caret back where messages are written.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |i, cx| i.focus(window, cx));
    }

    fn clear_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.plain = false;
        self.input.update(cx, |i, cx| {
            i.set_value("", window, cx);
            i.focus(window, cx);
        });
    }

    /// Remembers what is being written, for when this conversation is opened again.
    fn keep(&self, cx: &mut Context<Self>) {
        // The field holds another conversation's text by now.
        if !self.live {
            return;
        }
        let files = self.files.iter().filter_map(|f| match f {
            Attach::File(p, _) | Attach::Video { path: p, plain: false, .. } => Some(Kept::File(p.clone())),
            Attach::Video { path, .. } => Some(Kept::Plain(path.clone())),
            Attach::Text { text, name, .. } => Some(Kept::Text { name: name.read(cx).value(), text: text.clone() }),
            Attach::Folder(path, _) => Some(Kept::Folder(path.clone())),
            Attach::Voice(path, ms) => Some(Kept::Voice(path.clone(), *ms)),
            Attach::Busy(_) => None,
        });
        let reply = self.reply.as_ref().map_or(self.want_reply, |m| m.id);
        let draft = Draft { files: files.collect(), text: self.input.read(cx).value(), reply };
        self.model.update(cx, |m, cx| m.keep_draft(self.thread, draft, cx));
    }

    // ---- attachments ----

    /// Moves what is in the composer into a text file.
    fn text_to_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value();
        if !text.trim().is_empty() {
            self.clear_input(window, cx);
            self.attach_text(text, window, cx);
        }
    }

    fn attach_text(&mut self, text: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let others = self.files.iter().filter(|f| matches!(f, Attach::Text { .. })).count();
        let default = if others == 0 { "message.txt".to_owned() } else { format!("message-{}.txt", others + 1) };
        self.files.push(Attach::text(text, default.into(), window, cx));
        self.keep(cx);
        cx.notify();
    }

    /// Puts a text file back into the composer, to go out as a message.
    fn file_to_text(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.files.get(i), Some(Attach::Text { .. })) {
            return;
        }
        let Attach::Text { text, .. } = self.files.remove(i) else { return };
        self.plain = true;
        let before = self.input.read(cx).value();
        let joined: SharedString = if before.trim().is_empty() { text } else { format!("{before}\n{text}").into() };
        self.input.update(cx, |i, cx| {
            i.set_value(joined.clone(), window, cx);
            i.set_selected_range(joined.len()..joined.len(), cx);
            i.focus(window, cx);
        });
        self.keep(cx);
        cx.notify();
    }

    fn add_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let before = self.files.len();
        self.files.extend(paths.iter().cloned().filter_map(Attach::file));
        if self.files.len() - before < paths.len() {
            self.complain("Có tệp không đọc được nên không thêm".into(), cx);
        }
        self.count_folders(cx);
        self.keep(cx);
        cx.notify();
    }

    /// Finds out how much is in attached folders. Large ones take a while.
    fn count_folders(&mut self, cx: &mut Context<Self>) {
        for f in &self.files {
            let Attach::Folder(path, None) = f else { continue };
            let path = path.clone();
            let dir = path.clone();
            let counted = cx.background_spawn(async move { zalo_core::zip::measure(&dir) });
            cx.spawn(async move |this, cx| {
                let found = counted.await;
                this.update(cx, |this, cx| {
                    for f in &mut this.files {
                        if let Attach::Folder(p, count) = f
                            && *p == path
                        {
                            *count = Some(found);
                        }
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// Files or a folder: Windows has no dialog for both.
    fn pick_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.pick_menu {
            return None;
        }
        let c = colors(cx);
        let entry = |id: &'static str, name: &'static str, label: &'static str, folders: bool| {
            div()
                .id(id)
                .px_2()
                .py(px(6.))
                .rounded_md()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, window, cx| this.pick_files(folders, window, cx)))
                .child(icon(name, 16., c.muted))
                .child(label)
        };
        let menu = div()
            .occlude()
            .w(px(200.))
            .p_1()
            .rounded_lg()
            .bg(c.panel)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .text_size(pt(13.))
            .text_color(c.text)
            .child(entry("pick-files", "file", "Chọn tệp, ảnh, video", false))
            .child(entry("pick-folder", "folder", "Chọn thư mục", true))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.pick_menu = false;
                cx.notify();
            }));
        let place = div().absolute().bottom(px(40.)).left_0().child(appear("pick-menu", menu));
        Some(deferred(place).with_priority(1).into_any_element())
    }

    fn pick_files(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_menu = false;
        let options = PathPromptOptions { files: !folders, directories: folders, multiple: true, prompt: None };
        let rx = cx.prompt_for_paths(options);
        let (model, thread) = (self.model.clone(), self.thread);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let here = this.update_in(cx, |this, window, cx| {
                    if this.live {
                        this.add_files(&paths, cx);
                        this.focus(window, cx);
                    }
                    this.live
                });
                // Another conversation was opened meanwhile.
                if !here.unwrap_or(false) {
                    cx.update(|_, cx| {
                        model.update(cx, |m, cx| paths.into_iter().for_each(|p| m.keep_file(thread, Kept::File(p), cx)))
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if cx.read_from_clipboard().is_some_and(|item| self.attach_clipboard(item, window, cx)) {
            cx.stop_propagation();
        }
    }

    /// Pictures, files and long text become attachments; returns false for text that belongs in the input.
    fn attach_clipboard(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut taken = false;
        for entry in item.entries() {
            if let ClipboardEntry::ExternalPaths(p) = entry {
                self.add_files(p.paths(), cx);
                taken = true;
            }
        }
        // Spreadsheets and the like offer their text as a picture too; the text is what was meant.
        let text = item.text().filter(|t| !t.trim().is_empty());
        if !taken {
            match text {
                Some(t) if text::length(&t) > LONG => {
                    self.attach_text(t.into(), window, cx);
                    taken = true;
                }
                Some(_) => {}
                None => {
                    for entry in item.into_entries() {
                        if let ClipboardEntry::Image(image) = entry {
                            self.paste_picture(image, window, cx);
                            taken = true;
                        }
                    }
                }
            }
        }
        taken
    }

    fn paste_picture(&mut self, image: gpui::Image, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::ImageFormat::*;
        let tag = zalo_core::now_ms() + self.files.len() as u64;
        let (model, thread) = (self.model.clone(), self.thread);
        self.files.push(Attach::Busy(tag));
        cx.notify();
        let written = cx.background_spawn(async move {
            let (ext, bytes) = match image.format {
                Png => ("png", image.bytes),
                Jpeg => ("jpg", image.bytes),
                Webp => ("webp", image.bytes),
                Gif => ("gif", image.bytes),
                // Screenshots arrive as a bitmap, which Zalo would deliver as a document.
                _ => ("png", images::to_png(&image.bytes)?),
            };
            write_temp(&format!("anh-{tag}.{ext}"), &bytes).ok()
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = written.await;
            let file = path.clone().and_then(Attach::file);
            let here = this.update_in(cx, |this, window, cx| {
                // Removed by the user in the meantime.
                let at = this.files.iter().position(|f| matches!(f, Attach::Busy(t) if *t == tag));
                let Some(i) = at else { return true };
                match file {
                    Some(f) => this.files[i] = f,
                    None => {
                        this.files.remove(i);
                        this.send_when_ready = false;
                        this.complain("Không đọc được ảnh trong bộ nhớ tạm".into(), cx);
                    }
                }
                this.keep(cx);
                let busy = this.files.iter().any(|f| matches!(f, Attach::Busy(_)));
                if !busy && this.live && std::mem::take(&mut this.send_when_ready) {
                    this.send(window, cx);
                }
                cx.notify();
                this.live
            });
            // Another conversation was opened meanwhile.
            if let Some(path) = path.filter(|_| !here.unwrap_or(false)) {
                cx.update(|_, cx| {
                    model.update(cx, |m, cx| {
                        m.keep_file(thread, Kept::File(path), cx);
                        let name = m.describe(thread).0;
                        m.notify_user(format!("Ảnh vừa dán còn ở phần soạn tin của {name}, chưa gửi"), cx);
                    })
                })
                .ok();
            }
        })
        .detach();
    }

    // ---- rendering ----

    fn button(
        &self,
        id: &'static str,
        name: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let c = colors(cx);
        div()
            .id(id)
            .size(px(34.))
            .flex_none()
            .rounded_md()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(on, |d| d.bg(c.selected))
            .hover(|s| s.bg(c.hover))
            .tooltip(tip(label(id)))
            .on_click(cx.listener(f))
            .child(icon(name, 20., if on { c.accent } else { c.muted }))
            .into_any_element()
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let (title, pic, sub) = self.head(cx);
        let group = self.thread.kind == Kind::Group;
        div()
            .h(px(60.))
            .flex_none()
            .px_4()
            .flex()
            .items_center()
            .gap_3()
            .bg(c.panel)
            .border_b_1()
            .border_color(c.border)
            .child(avatar(&pic, &title, 40., &c, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_size(pt(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .when(!sub.is_empty(), |d| {
                        d.child(div().truncate().text_size(pt(12.)).text_color(c.muted).child(sub))
                    }),
            )
            .child(self.button("find", "search", self.finder.is_some(), cx, |this, _, window, cx| {
                if this.finder.is_some() {
                    this.close_find(cx);
                } else {
                    this.open_find(window, cx);
                }
                cx.notify();
            }))
            .child(self.button("media", "gallery", self.side == Some(Side::Media), cx, |this, _, window, cx| {
                this.toggle_side(Side::Media, window, cx);
            }))
            .when(group, |d| {
                let on = self.side == Some(Side::Members);
                d.child(self.button("members", "people", on, cx, |this, _, window, cx| {
                    this.toggle_side(Side::Members, window, cx);
                }))
            })
            .into_any_element()
    }

    fn menu(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (at, id, cli) = self.menu?;
        let selected = gpui_base::TextSelection::selected_text(window, cx).trim().to_owned();
        let m = self.timeline.read(cx).message(id, cli)?.clone();
        let c = colors(cx);
        let mine = m.from == self.me(cx);
        let failed = m.status == Status::Failed;
        let alive = !matches!(m.body, Body::Recalled);
        let label = if selected.is_empty() { "Sao chép" } else { "Sao chép đoạn đã chọn" };
        let copy = match &m.body {
            // What was chosen is what is meant.
            _ if !selected.is_empty() => Some(selected),
            Body::Text { text } => Some(text.clone()),
            Body::Link { url, .. } => Some(url.clone()),
            Body::Photo { caption, .. } if !caption.is_empty() => Some(caption.clone()),
            _ => None,
        };
        let mut entries: Vec<AnyElement> = vec![];
        let t = self.thread;
        let known = id != 0 && id != m.cli_id;
        if known && alive {
            let row = REACTIONS.iter().enumerate().map(|(i, (code, _, emoji))| {
                div()
                    .id(("react", i))
                    .p_1()
                    .rounded_md()
                    .text_size(pt(20.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let me = this.me(cx);
                        let current = this.timeline.read(cx).message(id, 0);
                        // Picking the same icon again takes it back.
                        let again = current.is_some_and(|m| m.reacts.iter().any(|r| r.0 == me && r.1 == *code));
                        this.cmd(Cmd::React(t, id, if again { "" } else { code }), cx);
                        this.menu = None;
                        cx.notify();
                    }))
                    .child(*emoji)
            });
            entries.push(div().flex().px_1().children(row).into_any_element());
            let target = m.clone();
            entries.push(self.entry("reply", "Trả lời", cx, move |this, window, cx| {
                this.reply = Some(target.clone());
                this.focus(window, cx);
            }));
        }
        if let Some(text) = copy {
            entries.push(self.entry("copy", label, cx, move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }));
        }
        if let Body::Photo { url, thumb, .. } = &m.body {
            let url = if url.is_empty() { thumb.clone() } else { url.clone() };
            let source = url.clone();
            entries
                .push(self.entry("copy", "Sao chép ảnh", cx, move |this, _, cx| this.copy_photo(source.clone(), cx)));
            entries.push(self.entry("down", "Lưu ảnh", cx, move |this, _, cx| {
                let name = text::photo_name(&url, zalo_core::now_ms());
                this.model.update(cx, |m, cx| m.open_file(&url, &name, false, cx));
            }));
        }
        if known && alive && !matches!(m.body, Body::Other { .. }) {
            let source = m.clone();
            entries.push(self.entry("forward-msg", "Chuyển tiếp", cx, move |this, window, cx| {
                this.open_forward(&source, window, cx);
            }));
        }
        if failed {
            let names: Vec<_> = self.members.iter().map(|m| (m.id, m.name.clone())).collect();
            let mentions = match &m.body {
                Body::Text { text } => text::mentions(text, &names),
                _ => vec![],
            };
            entries.push(self.entry("undo", "Gửi lại", cx, move |this, _, cx| {
                this.cmd(Cmd::Retry(t, cli, mentions.clone()), cx);
            }));
            entries.push(self.entry("close", "Xoá", cx, move |this, _, cx| this.cmd(Cmd::Discard(t, cli), cx)));
        } else if mine && known && alive {
            entries.push(self.entry("undo", "Thu hồi", cx, move |this, _, cx| this.cmd(Cmd::Recall(t, id), cx)));
        }
        if entries.is_empty() {
            return None;
        }
        let menu = div()
            .occlude()
            .min_w(px(200.))
            .p_1()
            .rounded_lg()
            .bg(c.panel)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .text_color(c.text)
            .flex()
            .flex_col()
            .children(entries)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        Some(
            deferred(anchored().position(at).snap_to_window().child(appear(("menu", id as usize), menu)))
                .into_any_element(),
        )
    }

    fn entry(
        &self,
        name: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let c = colors(cx);
        div()
            .id(label)
            .px_2()
            .py(px(6.))
            .rounded_md()
            .flex()
            .items_center()
            .gap_2()
            .text_size(pt(13.))
            .cursor_pointer()
            .hover(|s| s.bg(c.hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                f(this, window, cx);
                this.menu = None;
                cx.notify();
            }))
            .child(icon(name, 16., c.muted))
            .child(label)
            .into_any_element()
    }

    fn composer(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let panel = self.panel;
        let value = self.input.read(cx).value();
        let ready = !self.files.is_empty() || !value.trim().is_empty();
        let length = text::length(&value);
        let toggle = |p: Panel| {
            move |this: &mut Self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>| {
                this.panel = if this.panel == Some(p) { None } else { Some(p) };
                if this.panel == Some(Panel::Stickers) {
                    this.open_stickers(window, cx);
                }
                cx.notify();
            }
        };
        let files = self.strip(window, cx);
        div()
            .flex_none()
            .bg(c.panel)
            .border_t_1()
            .border_color(c.border)
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(self.reply.as_ref(), |d, m| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .pl_2()
                        .border_l_2()
                        .border_color(c.accent)
                        .text_size(pt(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::MEDIUM).child(format!("Trả lời {}", m.from_name)))
                                .child(div().truncate().text_color(c.muted).child(m.body.preview())),
                        )
                        .child(self.button("cancel-reply", "close", false, cx, |this, _, _, cx| {
                            this.reply = None;
                            this.want_reply = 0;
                            this.keep(cx);
                            cx.notify();
                        })),
                )
            })
            .when(!files.is_empty(), |d| {
                d.child(
                    div().id("strip").max_h(px(168.)).overflow_y_scroll().flex().flex_wrap().gap_2().children(files),
                )
            })
            .when(length >= OFFER, |d| d.child(self.long_text_bar(length, cx)))
            .when(!self.suggest.is_empty(), |d| d.child(self.mention_panel(cx)))
            .when(self.in_code, |d| {
                d.child(
                    div()
                        .px_3()
                        .text_size(pt(11.5))
                        .text_color(c.muted)
                        .child("Đang viết mã  ·  Enter xuống dòng  ·  Ctrl+Enter gửi"),
                )
            })
            .when(panel == Some(Panel::Emoji), |d| d.child(self.emoji_panel(cx)))
            .children(self.stickers.as_ref().filter(|_| panel == Some(Panel::Stickers)).map(|s| {
                let style = StyleRefinement::default().w_full().h(stickers::height(window));
                s.0.clone().cached(style)
            }))
            .child(match &self.recording {
                Some(r) => self.recording_bar(r, cx),
                None => div()
                    .flex()
                    .items_end()
                    .gap_1()
                    .child(self.button(
                        "sticker",
                        "sticker",
                        panel == Some(Panel::Stickers),
                        cx,
                        toggle(Panel::Stickers),
                    ))
                    .child(self.button("emoji", "smile", panel == Some(Panel::Emoji), cx, toggle(Panel::Emoji)))
                    .child(
                        div()
                            .relative()
                            .child(self.button("attach", "clip", self.pick_menu, cx, |this, _, _, cx| {
                                this.pick_menu = !this.pick_menu;
                                cx.notify();
                            }))
                            .children(self.pick_menu(cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .px_3()
                            .py(px(7.))
                            .rounded(px(17.))
                            .bg(c.bg)
                            .text_size(pt(14.))
                            .when(!self.code_rows.is_empty(), |d| d.child(self.code_panels(cx)))
                            .capture_action(cx.listener(Self::paste))
                            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(-1, cx)))
                            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(1, cx)))
                            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                                if let Some((_, name)) = this.suggest.get(this.pick).cloned() {
                                    cx.stop_propagation();
                                    this.accept_mention(&name, window, cx);
                                }
                            }))
                            .capture_action(cx.listener(|this, _: &MovePageUp, window, cx| {
                                cx.stop_propagation();
                                this.timeline.update(cx, |t, cx| t.page(-0.9, window, cx));
                            }))
                            .capture_action(cx.listener(|this, _: &MovePageDown, window, cx| {
                                cx.stop_propagation();
                                this.timeline.update(cx, |t, cx| t.page(0.9, window, cx));
                            }))
                            .child(Textarea::new(&self.input)),
                    )
                    .when(!ready, |d| {
                        d.child(self.button("record", "mic", false, cx, |this, _, _, cx| this.record(cx)))
                    })
                    .child(self.button("send", "send", ready, cx, |this, _, window, cx| this.send(window, cx)))
                    .into_any_element(),
            })
            .into_any_element()
    }

    /// Panels behind the code in the field. Painted after the field has laid out this frame, so they never lag.
    fn code_panels(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let (input, rows) = (self.input.clone(), self.code_rows.clone());
        let paint = move |area: Bounds<Pixels>, _: (), window: &mut Window, cx: &mut App| {
            let i = input.read(cx);
            let field = i.input_bounds();
            for &(first, last) in &rows {
                let top = (first..=last).find_map(|r| i.row_bounds(r));
                let bottom = (first..=last).rev().find_map(|r| i.row_bounds(r));
                let (Some(top), Some(bottom)) = (top, bottom) else { continue };
                let (y0, y1) = (
                    (top.top() - px(2.)).max(area.top() + px(3.)),
                    (bottom.bottom() + px(2.)).min(area.bottom() - px(3.)),
                );
                if y1 <= y0 {
                    continue;
                }
                let shape = Bounds::from_corners(point(field.left() - px(6.), y0), point(field.right() + px(6.), y1));
                window.paint_quad(gpui::quad(shape, px(8.), c.panel, px(1.), c.border, gpui::BorderStyle::Solid));
            }
        };
        gpui::canvas(|_, _, _| (), paint).absolute().inset_0()
    }

    /// What will be sent along: pictures as tiles, the rest as cards.
    fn strip(&self, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = colors(cx);
        let mut out = vec![];
        for (i, f) in self.files.iter().enumerate() {
            let remove = div()
                .id(("drop-file", i))
                .size(px(20.))
                .flex_none()
                .rounded_full()
                .bg(c.shade)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.files.remove(i);
                    // What waited for it is not to be sent by the next picture.
                    this.send_when_ready &= this.files.iter().any(|f| matches!(f, Attach::Busy(_)));
                    this.keep(cx);
                    this.focus(window, cx);
                    cx.notify();
                }))
                .child(icon("close", 12., gpui::white()));
            let card =
                || div().h(px(72.)).px_3().rounded_lg().bg(c.bg).flex().items_center().gap_3().text_size(pt(12.5));
            let el = match f {
                Attach::Busy(_) => card().child("Đang xử lý ảnh…").child(remove).into_any_element(),
                Attach::File(p, size) => match images::get_file(p, 72., window, cx) {
                    Some(pic) => div()
                        .relative()
                        .size(px(72.))
                        .child(img(pic).size_full().rounded_lg().object_fit(ObjectFit::Cover))
                        .child(div().absolute().top(px(4.)).right(px(4.)).child(remove))
                        .into_any_element(),
                    None => {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        card()
                            .child(icon("file", 24., c.accent))
                            .child(
                                div()
                                    .max_w(px(180.))
                                    .child(div().truncate().child(name))
                                    .child(div().text_color(c.muted).child(text::size(*size))),
                            )
                            .child(remove)
                            .into_any_element()
                    }
                },
                Attach::Folder(path, count) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let about = match count {
                        Some((n, size)) => format!("{n} tệp · {}", text::size(*size)),
                        None => "Đang đếm…".into(),
                    };
                    card()
                        .child(icon("folder", 24., c.accent))
                        .child(
                            div()
                                .max_w(px(180.))
                                .child(div().truncate().child(name))
                                .child(div().text_color(c.muted).child(about)),
                        )
                        .child(remove)
                        .into_any_element()
                }
                Attach::Voice(_, ms) => card()
                    .child(icon("mic", 24., c.accent))
                    .child(format!("Tin thoại {}", text::minutes(Duration::from_millis(*ms as u64))))
                    .child(remove)
                    .into_any_element(),
                Attach::Video { path, size, plain } => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let other = if *plain { "Gửi dạng video" } else { "Gửi dạng tệp" };
                    card()
                        .child(icon(if *plain { "file" } else { "film" }, 24., c.accent))
                        .child(
                            div().max_w(px(200.)).child(div().truncate().child(name)).child(
                                div().flex().gap_2().text_color(c.muted).child(text::size(*size)).child(
                                    div()
                                        .id(("as-file", i))
                                        .text_color(c.accent)
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if let Some(Attach::Video { plain, .. }) = this.files.get_mut(i) {
                                                *plain = !*plain;
                                            }
                                            this.keep(cx);
                                            this.focus(window, cx);
                                            cx.notify();
                                        }))
                                        .child(other),
                                ),
                            ),
                        )
                        .child(remove)
                        .into_any_element()
                }
                Attach::Text { length, lines, name, .. } => {
                    let about = format!("{length} ký tự, {lines} dòng");
                    card()
                        .child(icon("file", 24., c.accent))
                        .child(
                            div()
                                .w(px(200.))
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(2.))
                                        .rounded_md()
                                        .bg(c.panel)
                                        .border_1()
                                        .border_color(c.border)
                                        .child(Input::new(name)),
                                )
                                .child(
                                    div().flex().gap_2().text_size(pt(11.5)).text_color(c.muted).child(about).child(
                                        div()
                                            .id(("as-text", i))
                                            // The composer is not made for more, and Zalo would refuse it.
                                            .when(*length > 20_000, |d| d.invisible())
                                            .text_color(c.accent)
                                            .cursor_pointer()
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.file_to_text(i, window, cx)
                                                }),
                                            )
                                            .child("Gửi dạng chữ"),
                                    ),
                                ),
                        )
                        .child(remove)
                        .into_any_element()
                }
            };
            out.push(el);
        }
        out
    }

    /// Length of a long text, and the way to send it as a file.
    fn long_text_bar(&self, length: usize, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let over = length > LONG;
        let hint = match (over, self.plain) {
            (true, false) => "Tin dài, Enter sẽ chuyển thành tệp",
            (true, true) => "Sẽ gửi dạng chữ, Zalo có thể từ chối tin quá dài",
            _ => "",
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .text_size(pt(11.5))
            .text_color(c.muted)
            .child(div().when(over, |d| d.text_color(c.danger)).child(format!("{length}/{LONG}")))
            .child(div().flex_1().child(hint))
            .child(
                div()
                    .id("as-file")
                    .px_3()
                    .py(px(3.))
                    .rounded_full()
                    .bg(c.selected)
                    .text_color(c.accent)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .on_click(cx.listener(|this, _, window, cx| this.text_to_file(window, cx)))
                    .child("Gửi thành tệp"),
            )
            .into_any_element()
    }

    fn mention_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let rows = self.suggest.iter().enumerate().map(|(i, (_, name))| {
            let pick = name.clone();
            div()
                .id(("mention", i))
                .px_2()
                .py_1()
                .rounded_md()
                .text_size(pt(13.))
                .cursor_pointer()
                .when(i == self.pick, |d| d.bg(c.selected))
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, window, cx| this.accept_mention(&pick, window, cx)))
                .child(format!("@{name}"))
        });
        div().flex().flex_col().children(rows).into_any_element()
    }

    fn emoji_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let cell = |id: (&'static str, usize), e: String, cx: &mut Context<Self>| {
            let insert = e.clone();
            div()
                .id(id)
                .size(px(36.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .text_size(pt(21.))
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.input.update(cx, |i, cx| {
                        i.insert(insert.clone(), window, cx);
                        i.focus(window, cx);
                    });
                    settings::used_emoji(&insert, cx);
                }))
                .child(e)
        };
        let recent = cx.global::<Settings>().emoji.clone();
        let recent: Vec<_> = recent.into_iter().enumerate().map(|(i, e)| cell(("recent", i), e, cx)).collect();
        let all = EMOJI.split_whitespace().enumerate();
        let all: Vec<_> = all.map(|(i, e)| cell(("emoji", i), e.to_owned(), cx)).collect();
        let line = !recent.is_empty();
        let panel = div()
            .id("emoji-panel")
            .max_h(px(236.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .when(line, |d| {
                d.child(div().flex().flex_wrap().pb_1().border_b_1().border_color(c.border).children(recent))
            })
            .child(div().flex().flex_wrap().children(all));
        appear("emoji-in", panel).into_any_element()
    }

    fn open_stickers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stickers.is_none() {
            let model = self.model.clone();
            let view = cx.new(|cx| StickerPanel::new(model, window, cx));
            let sub = cx.subscribe_in(&view, window, |this, _, Pick(s): &Pick, window, cx| {
                this.cmd(Cmd::SendSticker(this.thread, s.clone()), cx);
                this.panel = None;
                this.timeline.update(cx, |t, cx| t.follow_end(cx));
                this.focus(window, cx);
                cx.notify();
            });
            self.stickers = Some((view, sub));
        }
        if let Some((view, _)) = &self.stickers {
            view.update(cx, |v, cx| v.focus(window, cx));
        }
    }

    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(window, cx);
        self.focus(window, cx);
    }

    /// Shows the photo so many places further.
    fn turn(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some(v) = &mut self.viewer
            && let Some(at) = v.at.checked_add_signed(by).filter(|at| *at < v.photos.len())
        {
            (v.at, v.zoom) = (at, false);
            cx.notify();
        }
    }

    fn viewer(&self, v: &Viewer, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        // The title bar stays usable.
        let full = window.viewport_size();
        let view = gpui::size(full.width, full.height - BAR);
        let (url, w, h) = &v.photos[v.at];
        // Sizes in logical pixels; a photo is never drawn larger than it is, unless zoomed.
        let (room_w, room_h) = (view.width.as_f32() * 0.94, view.height.as_f32() * 0.94);
        let s = window.scale_factor();
        let (w, h) = (*w as f32 / s, *h as f32 / s);
        let known = w > 0. && h > 0.;
        let fit = if known { (room_w / w).min(room_h / h).min(1.) } else { 1. };
        let near = (fit * 2.).max(1.);
        let scale = if v.zoom { near } else { fit };
        let (dw, dh) = if known { (w * scale, h * scale) } else { (room_w.min(room_h), room_w.min(room_h)) };
        // The smaller one stands in while the zoomed one loads.
        // Enough to read small print, without a 12 megapixel photo taking 50 MB.
        let side = dw.max(dh).min(2800. / s);
        let pic = images::get(url, side, window, cx)
            .or_else(|| if v.zoom && known { images::get(url, (w * fit).max(h * fit), window, cx) } else { None });
        let lost = pic.is_none() && images::failed(url, side, window, cx);
        let save = url.clone();
        let round = |id: &'static str, name: &'static str| {
            div()
                .id(id)
                .size(px(40.))
                .rounded_full()
                .bg(c.shade)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.opacity(0.8))
                .tooltip(tip(match id {
                    "save" => "Lưu ảnh",
                    "prev" => "Ảnh trước",
                    "next" => "Ảnh sau",
                    _ => "Đóng (Esc)",
                }))
                .child(icon(name, 20., gpui::white()))
        };
        let side = |d: gpui::Div| d.absolute().top_0().bottom_0().flex().items_center();
        let overlay = div()
            .id("viewer")
            .track_focus(&v.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| match e.keystroke.key.as_str() {
                "left" | "up" | "pageup" => this.turn(-1, cx),
                "right" | "down" | "pagedown" => this.turn(1, cx),
                "space" | "enter" => {
                    if let Some(v) = &mut this.viewer {
                        v.zoom = !v.zoom;
                        cx.notify();
                    }
                }
                _ => {}
            }))
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let Some(v) = &mut this.viewer else { return };
                if e.pressed_button != Some(MouseButton::Left) || !v.zoom {
                    return;
                }
                if let Some((from, offset, dragged)) = &mut v.grab {
                    let by = e.position - *from;
                    *dragged |= by.x.abs() + by.y.abs() > px(4.);
                    if *dragged {
                        v.scroll.set_offset(*offset + by);
                        cx.notify();
                    }
                }
            }))
            .occlude()
            .w(view.width)
            .h(view.height)
            .bg(gpui::black().opacity(0.85))
            .flex()
            .items_center()
            .justify_center()
            // Space and Enter zoom; their release is a click on whatever has the keyboard.
            .on_click(cx.listener(|this, e: &ClickEvent, window, cx| {
                if !matches!(e, ClickEvent::Keyboard(_)) {
                    this.close_viewer(window, cx);
                }
            }))
            .map(|d| match pic {
                Some(i) => d.child(
                    div()
                        .id("zoom")
                        .max_w(view.width)
                        .max_h(view.height)
                        .overflow_scroll()
                        .track_scroll(&v.scroll)
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, e: &MouseDownEvent, _, _| {
                                if let Some(v) = &mut this.viewer {
                                    v.grab = Some((e.position, v.scroll.offset(), false));
                                }
                            }),
                        )
                        .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            let Some(v) = &mut this.viewer else { return };
                            if v.grab.take().is_some_and(|g| g.2) {
                                return;
                            }
                            v.zoom = !v.zoom;
                            // What was clicked comes to the middle.
                            let part = |at: Pixels, room: Pixels, shown: f32| {
                                ((at - (room - px(shown)) / 2.) / px(shown)).clamp(0., 1.)
                            };
                            let at = e.position();
                            let (x, y) = (part(at.x, view.width, dw), part(at.y - BAR, view.height, dh));
                            let k = near / fit;
                            let to = |part: f32, shown: f32, room: Pixels| {
                                -(px(shown * k * part) - room / 2.).clamp(px(0.), (px(shown * k) - room).max(px(0.)))
                            };
                            v.scroll.set_offset(gpui::point(to(x, dw, view.width), to(y, dh, view.height)));
                            cx.notify();
                        }))
                        .child(if known {
                            img(i).w(px(dw)).h(px(dh)).flex_none()
                        } else {
                            img(i).max_w(px(room_w)).max_h(px(room_h)).object_fit(ObjectFit::ScaleDown)
                        }),
                ),
                None if lost => d.text_color(gpui::white()).child("Chưa tải được ảnh, đóng rồi mở lại để thử lại"),
                None => d.text_color(gpui::white()).child("Đang tải ảnh…"),
            })
            .when(v.at > 0, |d| {
                d.child(side(div()).left_4().child(round("prev", "back").on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.turn(-1, cx);
                }))))
            })
            .when(v.at + 1 < v.photos.len(), |d| {
                d.child(side(div()).right_4().child(round("next", "forward").on_click(cx.listener(
                    |this, _, _, cx| {
                        cx.stop_propagation();
                        this.turn(1, cx);
                    },
                ))))
            })
            .child(
                div()
                    .absolute()
                    .top_4()
                    .right_4()
                    .flex()
                    .gap_2()
                    .child(round("save", "down").on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let name = text::photo_name(&save, zalo_core::now_ms());
                        this.model.update(cx, |m, cx| m.open_file(&save, &name, false, cx));
                    })))
                    .child(
                        round("close-viewer", "close")
                            .on_click(cx.listener(|this, _, window, cx| this.close_viewer(window, cx))),
                    ),
            );
        let origin = gpui::point(px(0.), BAR);
        deferred(anchored().position(origin).child(appear("viewer-in", overlay))).with_priority(2).into_any_element()
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let viewer = self.viewer.as_ref().map(|v| self.viewer(v, window, cx));
        let video = self.video.as_ref().map(|v| {
            let view = window.viewport_size();
            let bar = if window.is_fullscreen() { px(0.) } else { BAR };
            let cover = div().w(view.width).h(view.height - bar).child(v.0.clone());
            deferred(anchored().position(gpui::point(px(0.), bar)).child(cover)).with_priority(2)
        });
        let menu = self.menu(window, cx);
        let reacts = self.reacts_panel(cx);
        let whole = StyleRefinement::default().size_full();
        let side = match self.side {
            Some(Side::Members) => self.group.clone().map(|g| g.cached(whole).into_any_element()),
            Some(Side::Media) => self.media.as_ref().map(|m| m.0.clone().cached(whole).into_any_element()),
            None => None,
        };
        let finder = self.finder.as_ref().map(|f| self.find_bar(f, cx));
        let forward = self.forward.as_ref().map(|f| {
            let view = window.viewport_size();
            let cover = div().w(view.width).h(view.height).child(f.0.clone());
            deferred(anchored().position(Point::default()).child(cover)).with_priority(2)
        });
        div()
            .size_full()
            .relative()
            .flex()
            .bg(c.bg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .relative()
                    .group("drop")
                    .on_drop(cx.listener(|this, p: &ExternalPaths, window, cx| {
                        this.add_files(p.paths(), cx);
                        this.focus(window, cx);
                    }))
                    .child(self.header(window, cx))
                    .children(finder)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.focus(window, cx)))
                            .child(self.timeline.clone().cached(StyleRefinement::default().size_full())),
                    )
                    .child(self.composer(window, cx))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .invisible()
                            .group_drag_over::<ExternalPaths>("drop", |s| s.visible())
                            .bg(c.panel.opacity(0.88))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .items_center()
                            .justify_center()
                            .text_size(pt(16.))
                            .text_color(c.accent)
                            .child(icon("clip", 34., c.accent))
                            .child("Thả tệp vào đây để gửi"),
                    ),
            )
            .children(side.map(|view| {
                let panel = div().w(px(264.)).flex_none().h_full().child(view);
                // In a narrow window it lies over the chat instead of squeezing it.
                let narrow = window.viewport_size().width < px(900.);
                // Below the buttons that close it.
                panel.when(narrow, |d| d.absolute().right_0().top(px(60.)).bottom_0().h_auto().occlude().shadow_lg())
            }))
            .children(menu)
            .children(reacts)
            .children(viewer)
            .children(video)
            .children(forward)
    }
}
