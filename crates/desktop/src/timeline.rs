//! The message list. Its own cached view, so typing in the composer never lays it out again.

use crate::{
    audio::AudioHandle,
    code::{self, Part},
    glide::Glide,
    images,
    model::{ChatEvent, Model},
    player::Film,
    preview::{self, Loaded, PreviewsHandle},
    sidebar::avatar,
    text,
    theme::{Colors, colors, icon, pt},
    tip::{Tip, tip},
};
use gpui::{
    AnyElement, AnyView, App, Bounds, ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FollowMode, FontWeight,
    HighlightStyle, InteractiveText, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent, ObjectFit,
    Pixels, Point, ScrollEvent, SharedString, StyledText, Task, UnderlineStyle, Window, canvas, div, img,
    linear_color_stop, linear_gradient, list, prelude::*, px, relative,
};
use gpui_base::{Scrollbar, SelectableText};
use std::{
    cell::Cell,
    collections::HashMap,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};
use zalo_core::{
    Body, Cmd, Kind, Message, Status, Thread,
    blocks::{self, Block},
    packs, reaction_emoji,
};

/// Past this many loaded messages the oldest are dropped again while the user sits at the bottom.
const KEEP: usize = 300;
const PHOTO: f32 = 300.;
/// Rows this far outside the view are laid out as well. More of it makes opening a chat slower.
const AHEAD: f32 = 160.;
/// Most that one frame scrolls: rows further away may not be measured yet, and count as having no height.
const STEP: f32 = AHEAD - 10.;

/// What the surrounding chat has to show on top.
pub enum Ask {
    Menu {
        at: Point<Pixels>,
        id: u64,
        cli: u64,
    },
    Reply {
        id: u64,
        cli: u64,
    },
    Sync,
    View(String),
    /// A video to play.
    Watch(Film),
    /// Who reacted to a message.
    Reacts {
        at: Point<Pixels>,
        id: u64,
    },
}

enum Piece {
    Text(SharedString, Vec<Range<usize>>),
    Code { text: SharedString, label: SharedString, marks: Vec<(Range<usize>, Part)> },
}

fn pieces(text: &str) -> Vec<Piece> {
    let parts = blocks::blocks(text).into_iter().map(|b| match b {
        Block::Text(r) => Piece::Text(text[r.clone()].to_owned().into(), text::links(&text[r])),
        Block::Code { tag, body } => {
            let (label, body) = (&text[tag], text[body].replace('\t', "    "));
            let marks = code::tagged(label).map(|l| code::marks(&body, l)).unwrap_or_default();
            Piece::Code { text: body.into(), label: label.to_owned().into(), marks }
        }
    });
    parts.collect()
}

/// A message with everything a frame needs already worked out.
struct Item {
    m: Message,
    /// Photos sent right after `m`, shown with it as one grid.
    album: Vec<Message>,
    day: i32,
    clock: SharedString,
    name: SharedString,
    text: SharedString,
    links: Vec<Range<usize>>,
    /// The parts of a text with code in it; empty for any other.
    pieces: Vec<Piece>,
    quote: Option<(SharedString, SharedString)>,
    reacts: Option<SharedString>,
}

impl Item {
    fn new(m: Message) -> Self {
        let body = match &m.body {
            Body::Text { text } => text.clone(),
            Body::Photo { caption, .. } => caption.clone(),
            Body::Link { title, url, .. } => if title.is_empty() { url } else { title }.clone(),
            Body::Location { lat, lng, label } if label.is_empty() => format!("{lat:.5}, {lng:.5}"),
            Body::Location { label, .. } => label.clone(),
            Body::File { name, .. } => name.clone(),
            other => other.preview(),
        };
        Self {
            day: text::day_number(m.ts),
            clock: text::clock(m.ts).into(),
            name: m.from_name.clone().into(),
            links: text::links(&body),
            pieces: if matches!(m.body, Body::Text { .. }) { pieces(&body) } else { vec![] },
            text: body.into(),
            quote: m.quote.as_ref().map(|q| (q.name.clone().into(), q.text.clone().into())),
            reacts: (!m.reacts.is_empty()).then(|| reacts(&m).into()),
            album: vec![],
            m,
        }
    }

    fn all(&self) -> impl Iterator<Item = &Message> {
        std::iter::once(&self.m).chain(&self.album)
    }

    fn last_ts(&self) -> i64 {
        self.album.last().map_or(self.m.ts, |m| m.ts)
    }

    /// Whether `m` is shown as a part of this item: a photo in its grid, or one more recalled message.
    fn takes(&self, m: &Message) -> bool {
        if matches!((&self.m.body, &m.body), (Body::Recalled, Body::Recalled)) {
            return self.m.from == m.from
                && self.day == text::day_number(m.ts)
                && self.reacts.is_none()
                && m.reacts.is_empty();
        }
        let plain =
            |m: &Message| matches!(&m.body, Body::Photo { caption, .. } if caption.is_empty()) && m.quote.is_none();
        plain(&self.m)
            && plain(m)
            && self.m.from == m.from
            && self.album.len() < 8
            && (0..20_000).contains(&(m.ts - self.last_ts()))
            && self.reacts.is_none()
            && m.reacts.is_empty()
    }
}

fn build(msgs: Vec<Message>) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::with_capacity(msgs.len());
    for m in msgs {
        match out.last_mut() {
            Some(last) if last.takes(&m) => last.album.push(m),
            _ => out.push(Item::new(m)),
        }
    }
    out
}

fn reacts(m: &Message) -> String {
    let mut kinds: Vec<&'static str> = vec![];
    for (_, code) in &m.reacts {
        let e = reaction_emoji(code);
        if !kinds.contains(&e) {
            kinds.push(e);
        }
    }
    format!("{} {}", kinds.concat(), m.reacts.len())
}

pub struct Timeline {
    model: Entity<Model>,
    thread: Thread,
    items: Vec<Item>,
    pub list: ListState,
    pub loaded: bool,
    loading: bool,
    end: bool,
    glide: Glide,
    /// Showing an older stretch: newer messages exist that are not loaded.
    detached: bool,
    /// Newer messages are on their way to a detached view.
    newer: bool,
    /// Asking for older messages brought nothing; waits for the user to move again.
    paused: bool,
    asked: Instant,
    /// Unread messages when the chat was opened, then the first of them.
    unread: u32,
    unread_at: Option<u64>,
    /// Arrived below the part in view.
    below: u32,
    /// Row under the mouse, the only one that gets its action buttons built.
    hovered: Option<u64>,
    /// What is being searched for here, without case and marks.
    needle: String,
    /// Message to point out after a jump.
    focus: Option<(u64, Task<()>)>,
    /// Members by id, for avatars next to group messages.
    pub faces: HashMap<u64, String>,
    /// Their names, for who reacted.
    pub names: HashMap<u64, String>,
}

impl EventEmitter<Ask> for Timeline {}

impl Timeline {
    pub fn new(model: Entity<Model>, thread: Thread, cx: &mut Context<Self>) -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(AHEAD));
        list.set_follow_mode(FollowMode::Tail);
        let weak = cx.weak_entity();
        list.set_scroll_handler(move |e, _, cx| {
            if e.visible_range.start < 15 {
                weak.update(cx, |this, cx| this.load_older(cx)).ok();
            }
        });
        let unread = model.read(cx).row(thread).map_or(0, |r| r.conv.unread);
        // Only what is being played moves, and only while it does.
        let audio = cx.global::<AudioHandle>().0.clone();
        cx.observe(&audio, |_, _, cx| cx.notify()).detach();
        let previews = cx.global::<PreviewsHandle>().0.clone();
        cx.subscribe(&previews, |this, _, Loaded(url), cx| {
            let of = |i: &Item| matches!(&i.m.body, Body::File { url: u, .. } if u == url);
            if let Some(i) = this.items.iter().position(of) {
                this.remeasure(i);
                cx.notify();
            }
        })
        .detach();
        Self {
            model,
            thread,
            items: vec![],
            list,
            newer: false,
            paused: false,
            asked: Instant::now(),
            unread,
            unread_at: None,
            below: 0,
            loaded: false,
            loading: false,
            end: false,
            glide: Glide::default(),
            detached: false,
            hovered: None,
            needle: String::new(),
            focus: None,
            faces: HashMap::new(),
            names: HashMap::new(),
        }
    }

    pub fn message(&self, id: u64, cli: u64) -> Option<&Message> {
        self.items.iter().flat_map(Item::all).find(|m| if id != 0 { m.id == id } else { m.cli_id == cli })
    }

    pub fn follow_end(&mut self, cx: &mut Context<Self>) {
        self.glide.stop();
        if std::mem::take(&mut self.detached) {
            // Start over from the newest page.
            self.loaded = false;
            self.model.read(cx).send(Cmd::Open(self.thread));
        }
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    fn me(&self, cx: &App) -> u64 {
        self.model.read(cx).me.as_ref().map_or(0, |m| m.id)
    }

    fn load_older(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.end || !self.loaded || self.paused {
            return;
        }
        let Some(i) = self.items.first() else { return };
        self.loading = true;
        self.asked = Instant::now();
        self.model.read(cx).send(Cmd::Older(self.thread, i.m.ts, i.m.id));
    }

    /// Loads what a detached view lacks at its end.
    fn load_newer(&mut self, cx: &mut Context<Self>) {
        let last = self.items.last().and_then(|i| i.all().last());
        if let Some(m) = last.filter(|_| self.detached && !self.newer) {
            self.newer = true;
            self.model.read(cx).send(Cmd::Newer(self.thread, m.ts, m.id));
        }
    }

    /// Photos in order with their size, for the viewer.
    pub fn photos(&self) -> Vec<(String, u32, u32)> {
        let photo = |m: &Message| match &m.body {
            Body::Photo { url, thumb, w, h, .. } => {
                Some((if url.is_empty() { thumb.clone() } else { url.clone() }, *w, *h))
            }
            _ => None,
        };
        self.items.iter().flat_map(Item::all).filter_map(photo).collect()
    }

    /// Moves by a part of the visible height, eased like the wheel. Positive moves towards newer messages.
    pub fn page(&mut self, part: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.glide.add(-part * self.list.viewport_bounds().size.height.as_f32());
        if self.glide.begin(Instant::now()) {
            self.tick(window, cx);
        }
    }

    /// The item holding a message that is still being sent.
    fn position(&self, cli: u64) -> Option<usize> {
        self.items.iter().position(|i| i.all().any(|m| m.cli_id == cli && m.id == 0))
    }

    /// Takes one message out of its item. Returns it, and drops the item when nothing is left.
    fn take_out(&mut self, i: usize, hit: impl Fn(&Message) -> bool) {
        if !hit(&self.items[i].m) {
            self.items[i].album.retain(|m| !hit(m));
        } else if self.items[i].album.is_empty() {
            self.items.remove(i);
            self.list.splice(i..i + 1, 0);
        } else {
            let mut album = std::mem::take(&mut self.items[i].album);
            let head = album.remove(0);
            self.items[i] = Item { album, ..Item::new(head) };
        }
        self.remeasure(i);
    }

    fn insert(&mut self, msg: Message) {
        let same = |m: &Message| (msg.id != 0 && m.id == msg.id) || (msg.id == 0 && m.cli_id == msg.cli_id);
        if self.items.iter().rev().any(|i| i.all().any(same)) {
            return;
        }
        let at = self.items.partition_point(|i| i.m.ts <= msg.ts);
        if at > 0 && self.items[at - 1].takes(&msg) {
            self.items[at - 1].album.push(msg);
            return self.remeasure(at - 1);
        }
        self.items.insert(at, Item::new(msg));
        self.list.splice(at..at, 1);
        // The row below may lose its date header or sender line; the one above its bottom padding.
        self.remeasure(at + 1);
        if at > 0 {
            self.remeasure(at - 1);
        }
    }

    fn remeasure(&self, ix: usize) {
        if ix < self.items.len() {
            self.list.remeasure_items(ix..ix + 1);
        }
    }

    pub fn apply(&mut self, e: ChatEvent, cx: &mut Context<Self>) {
        match e {
            // Asked for by a view that has moved elsewhere since.
            ChatEvent::Page { before: Some(at), .. } if self.oldest() != Some(at) => self.loading = false,
            ChatEvent::Page { msgs, before: Some(_), end } => {
                self.loading = false;
                self.end = end;
                let older = build(msgs);
                let n = older.len();
                self.paused = n == 0;
                self.items.splice(0..0, older);
                self.list.splice(0..0, n);
                self.remeasure(n);
                if n > 0 {
                    self.remeasure(n - 1);
                }
                self.mark_unread(false, cx);
            }
            // The newest messages do not belong in a stretch that ends before them.
            ChatEvent::Page { .. } if self.loaded && self.detached => return,
            // A refresh from the server after what was missed has been fetched.
            ChatEvent::Page { msgs, .. } if self.loaded => self.refresh(msgs),
            ChatEvent::Page { msgs, end, .. } => {
                self.loaded = true;
                self.end = end;
                self.items = build(msgs);
                self.list.reset(self.items.len());
                self.list.set_follow_mode(FollowMode::Tail);
                self.mark_unread(true, cx);
            }
            ChatEvent::Newer { msgs, end } => {
                self.newer = false;
                if !self.detached {
                    return;
                }
                let (from, more) = (self.items.len(), build(msgs));
                self.list.splice(from..from, more.len());
                self.items.extend(more);
                self.detached = !end;
                if from > 0 {
                    self.remeasure(from - 1);
                }
            }
            ChatEvent::Around { msgs, focus, more } => {
                let items = build(msgs);
                let Some(at) = items.iter().position(|i| i.all().any(|m| m.id == focus)) else { return };
                self.glide.stop();
                self.items = items;
                self.loaded = true;
                self.loading = false;
                self.end = false;
                self.detached = more;
                self.list.reset(self.items.len());
                self.list.scroll_to(ListOffset { item_ix: at.saturating_sub(2), offset_in_item: px(0.) });
                let clear = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    this.update(cx, |this, cx| {
                        // While searching it shows which one is meant.
                        if this.needle.is_empty() {
                            this.focus = None;
                            cx.notify();
                        }
                    })
                    .ok();
                });
                self.focus = Some((focus, clear));
            }
            // Its place is past the loaded stretch.
            ChatEvent::Message { msg, live } if self.detached && msg.id != 0 => {
                self.below += (live && msg.from != self.me(cx)) as u32;
            }
            ChatEvent::Message { msg, live } => {
                if self.detached {
                    self.follow_end(cx);
                }
                if live && msg.from != self.me(cx) {
                    // Came while the window was in the background: the line shows where to go on reading.
                    if !self.model.read(cx).window_active {
                        self.unread_at.get_or_insert(msg.id);
                    } else {
                        self.unread_at = None;
                    }
                    if self.list.is_following_tail() {
                        self.read(cx);
                    } else {
                        self.below += 1;
                    }
                }
                self.insert(msg);
                if self.items.len() > KEEP && self.list.is_following_tail() {
                    let drop = self.items.len() - KEEP / 2;
                    self.items.drain(..drop);
                    self.items.shrink_to_fit();
                    self.list.splice(0..drop, 0);
                    self.end = false;
                    self.remeasure(0);
                }
            }
            ChatEvent::Updated(msg) => {
                if let Some(i) = self.items.iter().position(|i| i.all().any(|m| m.id == msg.id)) {
                    if self.items[i].album.is_empty() {
                        if let (Body::File { url: old, .. }, Body::File { url: new, .. }) =
                            (&self.items[i].m.body, &msg.body)
                        {
                            preview::alias(old, new, cx);
                        }
                        self.items[i] = Item::new(msg);
                        self.remeasure(i);
                    } else {
                        // A recalled or reacted photo leaves the grid; an unchanged kind goes straight back in.
                        let id = msg.id;
                        self.take_out(i, |m| m.id == id);
                        self.insert(msg);
                    }
                }
            }
            ChatEvent::Sent { cli, id } => {
                if let Some(i) = self.position(cli) {
                    let item = &mut self.items[i];
                    let mut all = std::iter::once(&mut item.m).chain(&mut item.album);
                    if let Some(m) = all.find(|m| m.cli_id == cli && m.id == 0) {
                        m.id = id;
                        m.status = if id == 0 { Status::Failed } else { Status::Sent };
                    }
                    self.remeasure(i);
                }
            }
            ChatEvent::Discarded(cli) => {
                if let Some(i) = self.position(cli) {
                    self.take_out(i, |m| m.cli_id == cli && m.id == 0);
                }
            }
            ChatEvent::Receipt { id, status } => {
                let me = self.me(cx);
                for m in self.items.iter_mut().flat_map(|i| std::iter::once(&mut i.m).chain(&mut i.album)) {
                    let ours = m.from == me && m.id != 0 && m.id <= id;
                    if ours && m.status != Status::Failed && m.status != Status::Seen {
                        m.status = status;
                    }
                }
            }
            ChatEvent::Typing(_) | ChatEvent::Members { .. } | ChatEvent::Found { .. } | ChatEvent::Media { .. } => {
                return;
            }
        }
        cx.notify();
    }

    /// Position of the oldest message here.
    fn oldest(&self) -> Option<(i64, u64)> {
        self.items.first().map(|i| (i.m.ts, i.m.id))
    }

    /// Takes over the newest messages as they are stored. What is here may end before them, and have holes.
    fn refresh(&mut self, msgs: Vec<Message>) {
        let Some(first) = msgs.first().map(|m| m.ts) else { return };
        let top = self.list.logical_scroll_top();
        let seen = self.items.get(top.item_ix).map(|i| (i.m.ts, i.m.id, i.m.cli_id));
        let following = self.list.is_following_tail();
        if let Some((ts, ..)) = seen.filter(|s| !following && s.0 < first) {
            // Reading further up: that part stays, and the way down leads to the new one.
            let keep = self.items.partition_point(|i| i.m.ts < first);
            let gone = self.items.len() - keep;
            self.items.truncate(keep);
            self.list.splice(keep..keep + gone, 0);
            self.detached = true;
            let _ = ts;
            return;
        }
        let older = self.items.first().is_some_and(|i| i.m.ts < first);
        self.end &= !older;
        self.items = build(msgs);
        self.list.reset(self.items.len());
        if following {
            return self.list.set_follow_mode(FollowMode::Tail);
        }
        let at = seen.and_then(|(_, id, cli)| {
            self.items.iter().position(|i| i.all().any(|m| if id != 0 { m.id == id } else { m.cli_id == cli }))
        });
        if let Some(item_ix) = at {
            self.list.scroll_to(ListOffset { item_ix, ..top });
        }
    }

    /// Marks this in the messages; nothing for an empty text.
    pub fn set_needle(&mut self, text: &str, cx: &mut Context<Self>) {
        self.needle = text::fold(text.trim());
        if self.needle.is_empty() {
            self.focus = None;
        }
        cx.notify();
    }

    /// Finds the first unread message, and starts there when there is a lot to read. With more unread than loaded,
    /// it goes on when older ones arrive.
    fn mark_unread(&mut self, start: bool, cx: &App) {
        let me = self.me(cx);
        let mut left = self.unread;
        if left == 0 {
            return;
        }
        let many = start && left >= 8;
        let mut at = None;
        for (i, item) in self.items.iter().enumerate().rev() {
            let theirs = item.all().filter(|m| m.from != me).count() as u32;
            if theirs > 0 {
                at = Some(i);
                left = left.saturating_sub(theirs);
                if left == 0 {
                    break;
                }
            }
        }
        let Some(at) = at else { return };
        if left == 0 {
            self.unread = 0;
        }
        self.unread_at = Some(self.items[at].m.id);
        if many {
            // Not right at the top, where the date lies over it.
            self.list.scroll_to(ListOffset { item_ix: at.saturating_sub(1), offset_in_item: px(0.) });
        }
    }

    fn read(&self, cx: &App) {
        let m = self.model.read(cx);
        if m.window_active {
            m.seen(self.thread, cx);
        }
    }

    // ---- scrolling ----

    fn wheel(&mut self, e: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.glide.push(e) else { return };
        cx.stop_propagation();
        if start {
            self.tick(window, cx);
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            this.update(cx, |this, cx| {
                let Some(d) = this.glide.step(Instant::now()) else { return };
                let now = d.clamp(-STEP, STEP);
                // The rest of a fast turn of the wheel follows in the next frames.
                this.glide.put_back(d - now);
                this.scroll(-now, cx);
                this.tick(window, cx);
            })
            .ok();
        });
    }

    /// Positive moves towards newer messages.
    pub fn scroll(&mut self, by: f32, cx: &mut Context<Self>) {
        let by = by.clamp(-STEP, STEP);
        let at = self.list.scroll_px_offset_for_scrollbar();
        if by > 0. && !self.list.is_following_tail() {
            // The scrollbar's way ends at the last measured row, which after a jump is not the last one.
            self.list.scroll_by(px(by));
        } else {
            // `scroll_by` counts from past the last row while following the end, and never leaves it.
            self.list.set_offset_from_scrollbar(gpui::point(px(0.), at.y - px(by)));
        }
        let stuck = self.list.scroll_px_offset_for_scrollbar().y == at.y;
        if stuck {
            self.glide.stop();
        }
        self.paused = false;
        cx.notify();
    }

    #[cfg(feature = "bench")]
    pub fn position_text(&self) -> String {
        let top = self.list.logical_scroll_top().item_ix;
        let id = self.items.get(top).map_or(0, |i| i.m.id);
        format!("chat {}, trên cùng là tin {id}, đã nạp {}", self.thread.id, self.items.len())
    }

    // ---- rendering ----

    fn item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let me = self.me(cx);
        let Some(it) = self.items.get(ix) else { return div().into_any_element() };
        let m = &it.m;
        let mine = m.from == me;
        let prev = ix.checked_sub(1).and_then(|i| self.items.get(i));
        let new_day = prev.is_none_or(|p| p.day != it.day);
        let first = new_day || prev.is_none_or(|p| p.m.from != m.from || m.ts - p.last_ts() > 300_000);
        let next = self.items.get(ix + 1);
        let tail = next.is_none_or(|n| n.day != it.day || n.m.from != m.from || n.m.ts - it.last_ts() > 300_000);
        let group = self.thread.kind == Kind::Group;
        let (id, cli) = (m.id, m.cli_id);
        // One photo that did not go out matters more than the others that did.
        let rank = |s: &Status| if *s == Status::Failed { 0 } else { 1 + *s as u8 };
        let state = it.all().map(|m| m.status).min_by_key(rank).unwrap_or(m.status);
        let failed = it.all().find(|m| m.status == Status::Failed).map(|m| (m.id, m.cli_id));
        let muted = if mine { c.mine_muted } else { c.muted };
        // What is readable on our own bubbles.
        let tone = if mine { Colors { muted: c.mine_muted, accent: c.mine_accent, ..c } } else { c };
        let quoted = m.quote.as_ref().map_or(0, |q| q.msg_id);
        let pointed = self.focus.as_ref().is_some_and(|f| it.all().any(|m| m.id == f.0));

        let face = (!mine && group).then(|| {
            if tail {
                let url = self.faces.get(&m.from).map_or("", String::as_str);
                avatar(url, &it.name, 32., &c, window, cx)
            } else {
                div().w(px(32.)).flex_none().into_any_element()
            }
        });
        // A photo with words under it gets a bubble for them.
        let bare = matches!(&m.body, Body::Sticker { .. } | Body::Video { .. })
            || matches!(&m.body, Body::Photo { caption, .. } if caption.is_empty());
        let status = mine.then(|| {
            let mark = match state {
                Status::Sending => icon("clock", 12., muted),
                Status::Sent => icon("check", 12., muted),
                Status::Delivered => icon("checks", 13., muted),
                Status::Seen => icon("checks", 13., if bare { c.accent } else { tone.accent }),
                Status::Failed => icon("alert", 15., c.danger),
            };
            match failed {
                Some((id, cli)) => div()
                    .id(("status", ix))
                    .child(mark)
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, e: &ClickEvent, _, cx| {
                        cx.emit(Ask::Menu { at: e.position(), id, cli });
                    }))
                    .into_any_element(),
                None => mark.into_any_element(),
            }
        });
        let sender = (group && !mine && first && !it.name.is_empty()).then(|| {
            div().text_size(pt(12.)).text_color(c.accent).font_weight(FontWeight::MEDIUM).child(it.name.clone())
        });
        let quote = it.quote.clone().map(|(name, text)| {
            div()
                .pl_2()
                .border_l_2()
                .border_color(tone.accent)
                .text_size(pt(12.))
                .child(div().font_weight(FontWeight::MEDIUM).child(name))
                .child(div().truncate().text_color(muted).child(text))
                .id(("quote", ix))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.read(cx).send(Cmd::Jump(this.thread, quoted));
                }))
        });
        // A run of messages shows its time once, at the end.
        let stamped = tail || matches!(state, Status::Sending | Status::Failed);
        let footer = stamped.then(|| {
            div()
                .flex()
                .justify_end()
                .items_center()
                .gap_1()
                .text_size(pt(10.5))
                .text_color(if bare { c.muted } else { muted })
                .child(it.clock.clone())
                .children(status)
        });
        let badge = it.reacts.clone().map(|text| {
            div()
                .id(("reacts", ix))
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |_, e: &ClickEvent, _, cx| cx.emit(Ask::Reacts { at: e.position(), id })))
                .tooltip_show_delay(Duration::from_millis(350))
                .tooltip(self.who_reacted(id, cx))
                .mt(px(-4.))
                .mx_2()
                .px_2()
                .py(px(1.))
                .rounded_full()
                .bg(c.panel)
                .border_1()
                .border_color(c.border)
                .text_size(pt(12.))
                .child(text)
        });
        let header = new_day.then(|| {
            div().pt_4().pb_1().flex().justify_center().child(
                div()
                    .px_3()
                    .py(px(2.))
                    .rounded_full()
                    .bg(c.border)
                    .text_size(pt(11.))
                    .text_color(c.muted)
                    .child(text::day_label(m.ts)),
            )
        });
        let last = ix + 1 == self.items.len();
        let bubble = div()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .rounded(px(16.))
            // Corners facing a neighbour of the same run are tighter, so the run reads as one block.
            .when(mine && !first, |d| d.rounded_tr(px(5.)))
            .when(mine && !tail, |d| d.rounded_br(px(5.)))
            .when(!mine && !first, |d| d.rounded_tl(px(5.)))
            .when(!mine && !tail, |d| d.rounded_bl(px(5.)))
            .overflow_hidden()
            .when(!bare, |d| d.px_3().py(px(7.)).bg(if mine { c.mine } else { c.theirs }))
            .when(!bare && !mine, |d| d.shadow_xs())
            .children(sender)
            .children(quote)
            .map(|d| {
                if matches!(self.items[ix].m.body, Body::Voice { .. } | Body::Call { .. } | Body::Recalled) {
                    // Low enough for the time to fit beside it.
                    let line = div().flex().flex_wrap().items_end().justify_end().gap_x_3();
                    let body = div().flex_grow(1.).min_w_0().child(self.body(ix, &tone, window, cx));
                    d.child(line.child(body).children(footer))
                } else if matches!(self.items[ix].m.body, Body::Text { .. }) && self.items[ix].pieces.is_empty() {
                    // Short text keeps its time on the same line; long text wraps it below.
                    let text = rich_text(ix, &self.items[ix], &tone, &self.needle).flex_grow(1.).min_w_0().max_w_full();
                    match footer {
                        Some(f) => {
                            let line = div().flex().flex_wrap().items_end().justify_end().gap_x_3();
                            d.child(line.child(text).child(f))
                        }
                        None => d.child(text),
                    }
                } else {
                    d.child(self.body(ix, &tone, window, cx)).children(footer)
                }
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                    cx.emit(Ask::Menu { at: e.position, id, cli });
                }),
            );

        // Without a server id, as on our own older messages from the phone, there is nothing to act on.
        let actions =
            (id != 0 && id != cli && self.hovered == Some(id) && !matches!(m.body, Body::Recalled)).then(|| {
                let button = |tag: &'static str, name: &'static str| {
                    div()
                        .id((tag, ix))
                        .size(px(28.))
                        .rounded_full()
                        .bg(c.panel)
                        .border_1()
                        .border_color(c.border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(c.hover))
                        .child(icon(name, 15., c.text.opacity(0.75)))
                };
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        button("reply", "reply")
                            .tooltip(tip("Trả lời"))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Ask::Reply { id, cli }))),
                    )
                    .child(button("react", "smile").tooltip(tip("Thả cảm xúc")).on_click(cx.listener(
                        move |_, e: &ClickEvent, _, cx| {
                            cx.emit(Ask::Menu { at: e.position(), id, cli });
                        },
                    )))
            });

        let divider = self.unread_at.is_some_and(|u| u == it.m.id).then(|| {
            let line = || div().flex_1().h(px(1.)).bg(c.danger.opacity(0.4));
            div()
                .px_4()
                .pt_3()
                .flex()
                .items_center()
                .gap_3()
                .text_size(pt(11.5))
                .text_color(c.danger)
                .child(line())
                .child("Tin chưa đọc")
                .child(line())
        });

        let row = {
            div()
                .id(("msg", ix))
                .w_full()
                .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                    let now = if *over { Some(id) } else { this.hovered.filter(|h| *h != id) };
                    if now != this.hovered {
                        this.hovered = now;
                        cx.notify();
                    }
                }))
                .when(pointed, |d| d.bg(c.accent.opacity(0.14)))
                .px_4()
                .pt(px(if first { 10. } else { 2. }))
                .flex()
                .gap_2()
                .items_end()
                .when(mine, |d| d.justify_end())
                .children(face)
                .map(|d| {
                    // Only a badge needs a column to sit in.
                    let column = match badge {
                        Some(badge) => div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .max_w(px(540.))
                            .map(|d| if mine { d.items_end() } else { d.items_start() })
                            .child(bubble.max_w_full())
                            .child(badge),
                        None => bubble.max_w(px(540.)),
                    };
                    // Their place is kept, so nothing is wrapped anew under the mouse.
                    let actions = div().w(px(60.)).flex_none().children(actions);
                    if mine { d.child(actions).child(column) } else { d.child(column).child(actions) }
                })
        };
        if header.is_none() && divider.is_none() && !last {
            return row.into_any_element();
        }
        div().w_full().children(header).children(divider).child(row).when(last, |d| d.pb_3()).into_any_element()
    }

    fn body(&self, ix: usize, c: &Colors, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let it = &self.items[ix];
        match &it.m.body {
            Body::Text { .. } if !it.pieces.is_empty() => self.with_code(ix, c, cx),
            Body::Text { .. } => rich_text(ix, it, c, &self.needle).into_any_element(),
            Body::Photo { .. } if !it.album.is_empty() => self.album(ix, c, window, cx),
            Body::Photo { url, thumb, w, h, .. } => {
                let full = if url.is_empty() { thumb.clone() } else { url.clone() };
                let (w, h) = fit(*w, *h, PHOTO);
                let pic = picture(("photo", ix), if thumb.is_empty() { url } else { thumb }, w, h, c, window, cx)
                    .children(self.bar(url, c, cx))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(Ask::View(full.clone()))));
                if it.text.is_empty() {
                    return pic.into_any_element();
                }
                // Four pixels inside the bubble's edge, and the words wrap at the photo's width.
                div()
                    .w(px((w - 16.).max(160.)))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(pic.mx(px(-8.)).mt(px(-3.)))
                    .child(rich_text(ix, it, c, &self.needle))
                    .into_any_element()
            }
            Body::Video { url, thumb, w, h, .. } => {
                let film = Film {
                    url: url.clone(),
                    thumb: thumb.clone(),
                    name: format!("Video, {}", text::day_label(it.m.ts)),
                    w: *w,
                    h: *h,
                };
                let (w, h) = fit(*w, *h, PHOTO);
                let percent = self.model.read(cx).transfers.get(url).map(|t| format!("{:.0}%", t.fraction() * 100.));
                let disc =
                    div().size(px(48.)).rounded_full().bg(c.shade).flex().items_center().justify_center().map(|d| {
                        match percent {
                            Some(p) => d.text_size(pt(13.)).text_color(gpui::white()).child(p),
                            None => d.child(icon("play", 22., gpui::white())),
                        }
                    });
                let play = div().absolute().inset_0().flex().items_center().justify_center().child(disc);
                picture(("video", ix), thumb, w, h, c, window, cx)
                    .child(play)
                    .children(self.bar(url, c, cx))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(Ask::Watch(film.clone()))))
                    .into_any_element()
            }
            Body::Sticker { id, .. } => {
                let still = images::get(&packs::picture(*id), 130., window, cx);
                // Moves while the mouse is on its row.
                let pic = match self.hovered == Some(it.m.id) {
                    true => images::film(&packs::frames(*id), 130., window, cx).or(still),
                    false => still,
                };
                div()
                    .size(px(130.))
                    .when_some(pic, |d, i| d.child(img(i).size_full().object_fit(ObjectFit::Contain)))
                    .into_any_element()
            }
            Body::Voice { url, ms } => self.voice(ix, url, *ms, c, cx),
            Body::File { url, name, size } => {
                let m = self.model.read(cx);
                let (moving, saved) = (m.transfers.get(url), m.saved.get(url).cloned());
                let remote = url.starts_with("https");
                let sub = match moving {
                    Some(t) => t.describe(),
                    None if saved.is_some() => format!("{} · Đã tải", text::size(*size)).into(),
                    None => text::size(*size).into(),
                };
                let (busy, key) = (moving.is_some(), url.clone());
                let model = self.model.clone();
                let side = div().id(("file-side", ix)).p_1().rounded_md().hover(|s| s.bg(c.accent.opacity(0.16)));
                let side = if busy {
                    side.child(icon("close", 16., c.muted)).on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        model.read(cx).send(Cmd::CancelDownload(key.clone()));
                    })
                } else if let Some(path) = saved {
                    side.child(icon("folder", 18., c.muted)).on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.reveal_path(&path);
                    })
                } else {
                    side.child(icon("down", 18., c.muted))
                };
                // Wide enough for the progress line, so the bubble keeps its size.
                let row = card(("file", ix), "file", it.text.clone(), sub, c)
                    .w(px(290.))
                    .max_w_full()
                    .min_w_0()
                    .when(remote, |d| d.child(side).on_click(self.download(url, name.clone(), false)))
                    .children(self.bar(url, c, cx));
                let wanted = preview::wanted(name, *size);
                let peek = if wanted { preview::element(url, name, *size, c, cx) } else { None };
                match peek {
                    None => row.into_any_element(),
                    Some(peek) => div()
                        .w(px(380.))
                        .max_w_full()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(row.w_full())
                        .child(
                            div()
                                .id(("peek", ix))
                                .when(remote, |d| {
                                    d.cursor_pointer()
                                        .on_click(self.download(url, name.clone(), true))
                                        .tooltip(tip("Mở tệp"))
                                })
                                .child(peek),
                        )
                        .into_any_element(),
                }
            }
            Body::Link { url, desc, thumb, .. } => {
                let pic = images::get(thumb, 320., window, cx);
                let href = url.clone();
                let title = div().text_size(pt(14.)).font_weight(FontWeight::MEDIUM).text_color(c.accent);
                div()
                    .id(("link", ix))
                    .w(px(320.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| open_link(&href, cx))
                    .when_some(pic, |d, i| {
                        d.child(img(i).w_full().h(px(150.)).rounded_md().object_fit(ObjectFit::Cover))
                    })
                    .child(title.child(it.text.clone()))
                    .when(!desc.is_empty(), |d| {
                        let desc = SharedString::from(desc);
                        d.child(div().text_size(pt(12.)).text_color(c.muted).line_clamp(3).child(desc))
                    })
                    .into_any_element()
            }
            Body::Location { lat, lng, .. } => {
                let url = format!("https://www.google.com/maps?q={lat},{lng}");
                card(("place", ix), "place", "Vị trí".into(), it.text.clone(), c)
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .into_any_element()
            }
            Body::Recalled if !it.album.is_empty() => {
                let text = format!("{} tin nhắn đã được thu hồi", it.album.len() + 1);
                div().text_size(pt(13.)).text_color(c.muted).italic().child(text).into_any_element()
            }
            Body::Call { missed, .. } => {
                let color = if *missed { c.danger } else { c.accent };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon("phone", 17., color))
                    .child(div().text_size(pt(14.)).when(*missed, |d| d.text_color(color)).child(it.text.clone()))
                    .into_any_element()
            }
            Body::Recalled | Body::Other { .. } => {
                div().text_size(pt(13.)).text_color(c.muted).italic().child(it.text.clone()).into_any_element()
            }
        }
    }

    fn voice(&self, ix: usize, url: &str, ms: u32, c: &Colors, cx: &mut Context<Self>) -> AnyElement {
        let audio = cx.global::<AudioHandle>().0.clone();
        let now = audio.read(cx).status(url);
        let total = now.map_or(Duration::ZERO, |n| n.total).max(Duration::from_millis(ms as u64));
        let at = now.map_or(Duration::ZERO, |n| n.at);
        let part = if total.is_zero() { 0. } else { (at.as_secs_f32() / total.as_secs_f32()).min(1.) };
        let time = match (now, total.is_zero()) {
            (Some(n), _) if n.loading => "Đang tải…".to_owned(),
            (Some(_), _) => format!("{} / {}", text::minutes(at), text::minutes(total)),
            (None, true) => "Tin nhắn thoại".into(),
            (None, false) => text::minutes(total),
        };
        let name = if now.is_some_and(|n| n.playing) { "pause" } else { "play" };
        let (play, seek, rate) = (audio.clone(), audio.clone(), audio);
        let (source, target) = (url.to_owned(), url.to_owned());
        // Where the track ended up, to tell how far along a click is.
        let place = Rc::new(Cell::new(Bounds::default()));
        let seen = place.clone();
        let track = div()
            .id(("voice-track", ix))
            .w(px(150.))
            .relative()
            .h(px(18.))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_click(move |e: &ClickEvent, _, cx| {
                let b: Bounds<Pixels> = place.get();
                let part = (e.position().x - b.left()) / b.size.width;
                seek.update(cx, |a, cx| a.seek(&target, part, cx));
            })
            .child(canvas(move |b, _, _| seen.set(b), |_, _, _, _| {}).absolute().size_full())
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(c.text.opacity(0.18))
                    .child(div().h_full().rounded_full().bg(c.accent).w(relative(part))),
            );
        div()
            .relative()
            .flex()
            .items_center()
            .gap_3()
            .py_1()
            .child(
                div()
                    .id(("voice", ix))
                    .size(px(38.))
                    .flex_none()
                    .rounded_full()
                    .bg(c.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.88))
                    .on_click(move |_, _, cx| play.update(cx, |a, cx| a.toggle(&source, ms, cx)))
                    .child(icon(name, 18., c.on_accent)),
            )
            .child(
                div().flex().flex_col().child(track).child(div().text_size(pt(11.5)).text_color(c.muted).child(time)),
            )
            // Its place is kept free, so nothing moves under the mouse when it plays.
            .map(|d| {
                let speed = now.map_or(1., |n| n.rate);
                d.child(
                    div()
                        .id(("voice-rate", ix))
                        .when(now.is_none(), |d| d.invisible())
                        .w(px(40.))
                        .flex()
                        .justify_center()
                        .px_2()
                        .py(px(2.))
                        .rounded_full()
                        .bg(c.accent.opacity(0.16))
                        .text_size(pt(11.5))
                        .cursor_pointer()
                        .on_click(move |_, _, cx| rate.update(cx, |a, cx| a.next_rate(cx)))
                        .child(format!("{speed}x")),
                )
            })
            .children(self.bar(url, c, cx))
            .into_any_element()
    }

    fn album(&self, ix: usize, c: &Colors, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        const GAP: f32 = 3.;
        let it = &self.items[ix];
        let columns = if matches!(it.album.len(), 1 | 3) { 2. } else { 3. };
        let side = ((PHOTO - GAP * (columns - 1.)) / columns).floor();
        let cells: Vec<_> = it
            .all()
            .enumerate()
            .filter_map(|(k, m)| {
                let Body::Photo { url, thumb, .. } = &m.body else { return None };
                let full = if url.is_empty() { thumb.clone() } else { url.clone() };
                let (id, cli) = (m.id, m.cli_id);
                let failed = m.status == Status::Failed;
                let src = if thumb.is_empty() { url } else { thumb };
                Some(
                    picture(("album", ix * 16 + k), src, side, side, c, window, cx)
                        .when(failed, |d| {
                            let mark = div().p_1().rounded_full().bg(c.panel).child(icon("alert", 14., c.danger));
                            d.child(div().absolute().bottom_1().right_1().child(mark))
                        })
                        .children(self.bar(url, c, cx))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(Ask::View(full.clone()))))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(Ask::Menu { at: e.position, id, cli });
                            }),
                        ),
                )
            })
            .collect();
        div().w(px(PHOTO)).flex().flex_wrap().gap(px(GAP)).children(cells).into_any_element()
    }

    fn download(
        &self,
        url: &str,
        name: String,
        open: bool,
    ) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + use<> {
        let (model, url) = (self.model.clone(), url.to_owned());
        move |_, _, cx| model.update(cx, |m, cx| m.open_file(&url, &name, open, cx))
    }

    /// A text with code in it.
    fn with_code(&self, ix: usize, c: &Colors, cx: &mut Context<Self>) -> AnyElement {
        let dark = c.text.l > 0.5;
        let parts = self.items[ix].pieces.iter().enumerate().map(|(k, p)| {
            // Ids of rows and their parts must not meet.
            let id = ix * 256 + k.min(255);
            match p {
                Piece::Text(text, links) => linked(("piece", id), text, links, c, &self.needle).into_any_element(),
                Piece::Code { text, label, marks } => {
                    let marks: Vec<_> =
                        marks.iter().map(|(r, part)| (r.clone(), preview::color(*part, dark))).collect();
                    let whole = text.clone();
                    let copy = div()
                        .id(("copy-code", id))
                        .p_1()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(c.hover))
                        .tooltip(tip("Sao chép mã"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(whole.to_string()));
                            this.model.update(cx, |m, cx| m.notify_user("Đã sao chép mã", cx));
                        }))
                        .child(icon("copy", 14., c.muted));
                    div()
                        .min_w(px(200.))
                        .rounded_lg()
                        .overflow_hidden()
                        .bg(c.panel)
                        .border_1()
                        .border_color(c.border)
                        .child(
                            div()
                                .pl_3()
                                .pr_1()
                                .py(px(2.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .border_b_1()
                                .border_color(c.border)
                                .text_size(pt(11.))
                                .text_color(if dark { gpui::rgb(0x8a95a3) } else { gpui::rgb(0x6b7683) })
                                .child(if label.is_empty() { "mã".into() } else { label.clone() })
                                .child(copy),
                        )
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .font_family("Consolas")
                                .text_size(pt(12.5))
                                .line_height(relative(1.4))
                                .text_color(c.text)
                                .child(SelectableText::new(("code", id), text.clone()).highlights(marks)),
                        )
                        .into_any_element()
                }
            }
        });
        div().flex().flex_col().gap_2().children(parts.collect::<Vec<_>>()).into_any_element()
    }

    /// Says who reacted, and how, when the mouse rests on it.
    fn who_reacted(&self, id: u64, cx: &Context<Self>) -> impl Fn(&mut Window, &mut App) -> AnyView + use<> {
        let this = cx.weak_entity();
        move |_, cx| {
            let lines = this.update(cx, |this, cx| this.reactions(id, cx)).unwrap_or_default();
            cx.new(|_| Tip(lines)).into()
        }
    }

    /// Each kind of reaction with the names of those who gave it.
    fn reactions(&self, id: u64, cx: &App) -> Vec<(SharedString, SharedString)> {
        const NAMES: usize = 10;
        let Some(m) = self.message(id, 0) else { return vec![] };
        let me = self.me(cx);
        let name = |uid: u64| match self.names.get(&uid) {
            _ if uid == me => "Bạn".to_owned(),
            Some(n) => n.clone(),
            None => self.model.read(cx).describe(Thread { kind: Kind::User, id: uid }).0.to_string(),
        };
        let mut kinds: Vec<(&'static str, Vec<u64>)> = vec![];
        for (uid, code) in &m.reacts {
            let e = reaction_emoji(code);
            match kinds.iter_mut().find(|k| k.0 == e) {
                Some(k) => k.1.push(*uid),
                None => kinds.push((e, vec![*uid])),
            }
        }
        kinds
            .into_iter()
            .map(|(e, who)| {
                let mut line = who.iter().take(NAMES).map(|u| name(*u)).collect::<Vec<_>>().join(", ");
                if who.len() > NAMES {
                    line = format!("{line} và {} người khác", who.len() - NAMES);
                }
                (e.into(), line.into())
            })
            .collect()
    }

    /// Progress along the bottom edge. Laid over the content, so the row keeps its height.
    fn bar(&self, url: &str, c: &Colors, cx: &App) -> Option<gpui::Div> {
        let t = self.model.read(cx).transfers.get(url)?;
        let filled = div().h_full().rounded_full().bg(c.accent).w(relative(t.fraction().max(0.02)));
        Some(div().absolute().left_0().right_0().bottom_0().h(px(4.)).rounded_full().bg(c.border).child(filled))
    }
}

/// Fixed-size frame, so the list does not jump when the picture arrives.
fn picture(
    id: (&'static str, usize),
    url: &str,
    w: f32,
    h: f32,
    c: &Colors,
    window: &Window,
    cx: &mut App,
) -> gpui::Stateful<gpui::Div> {
    let pic = images::get(url, w.max(h), window, cx);
    div().id(id).relative().w(px(w)).h(px(h)).rounded(px(12.)).overflow_hidden().bg(c.border).cursor_pointer().map(
        |d| match pic {
            Some(i) => d.child(img(i).size_full().rounded(px(12.)).object_fit(ObjectFit::Cover)),
            None if images::failed(url, w.max(h), window, cx) => d.child(
                div()
                    .size_full()
                    .p_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_center()
                    .text_size(pt(12.))
                    .text_color(c.muted)
                    .child("Chưa tải được ảnh"),
            ),
            None => d,
        },
    )
}

fn fit(w: u32, h: u32, max: f32) -> (f32, f32) {
    if w == 0 || h == 0 {
        return (240., 180.);
    }
    let (w, h) = (w as f32, h as f32);
    let k = (max / w.max(h)).min(1.);
    ((w * k).max(80.), (h * k).max(60.))
}

pub fn open_link(url: &str, cx: &mut App) {
    let url = text::href(url);
    // Anything but the web could start a local program.
    if url.starts_with("https://") || url.starts_with("http://") {
        cx.open_url(&url);
    }
}

fn rich_text(ix: usize, it: &Item, c: &Colors, needle: &str) -> gpui::Div {
    linked(("sel", ix), &it.text, &it.links, c, needle)
}

/// Text that can be selected, with links that can be clicked.
fn linked(
    id: (&'static str, usize),
    text: &SharedString,
    links: &[Range<usize>],
    c: &Colors,
    needle: &str,
) -> gpui::Div {
    let base = div().text_size(pt(14.)).line_height(relative(1.4));
    let link = HighlightStyle {
        color: Some(c.accent),
        underline: Some(UnderlineStyle { thickness: px(1.), color: Some(c.accent), wavy: false }),
        ..Default::default()
    };
    let found = HighlightStyle { background_color: Some(c.found), ..Default::default() };
    let mut marks: Vec<_> = links.iter().map(|r| (r.clone(), link)).collect();
    // A link that contains it stays a link.
    let hit = text::find_folded(text, needle).filter(|h| links.iter().all(|l| l.end <= h.start || l.start >= h.end));
    if let Some(hit) = hit {
        let at = marks.partition_point(|m| m.0.start < hit.start);
        marks.insert(at, (hit, found));
    }
    let shown = SelectableText::new(id, text.clone()).highlights(marks);
    if links.is_empty() {
        return base.child(shown);
    }
    let (whole, ranges) = (text.clone(), links.to_vec());
    let click = move |i: usize, _: &mut Window, cx: &mut App| open_link(&whole[ranges[i].clone()], cx);
    // The selectable text is what shows; the one on top only takes the clicks on links.
    let taps = InteractiveText::new(("text", id.1), StyledText::new(text.clone())).on_click(links.to_vec(), click);
    base.relative().child(shown).child(div().absolute().inset_0().text_color(gpui::transparent_black()).child(taps))
}

fn card(
    id: (&'static str, usize),
    name: &'static str,
    title: SharedString,
    sub: SharedString,
    c: &Colors,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .min_w(px(160.))
        .pb(px(6.))
        .flex()
        .items_center()
        .gap_3()
        .cursor_pointer()
        .child(
            div()
                .size(px(38.))
                .flex_none()
                .rounded_lg()
                .bg(c.accent.opacity(0.16))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(name, 20., c.accent)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_size(pt(13.5)).font_weight(FontWeight::MEDIUM).child(title))
                .child(div().truncate().text_size(pt(12.)).text_color(c.muted).child(sub)),
        )
}

impl Render for Timeline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let top = self.list.logical_scroll_top().item_ix;
        // Here rather than on the wheel, so the scrollbar and the keyboard load as well.
        if top < 15 {
            self.load_older(cx);
        }
        if self.detached && top + 40 >= self.items.len() {
            self.load_newer(cx);
        }
        if self.below > 0 && !self.detached && self.list.is_following_tail() {
            self.below = 0;
            self.read(cx);
        }
        let below = self.below;
        let waiting = self.loading && top < 4 && self.asked.elapsed() > Duration::from_millis(200);
        let pill =
            || div().px_3().py(px(3.)).rounded_full().bg(c.panel).shadow_sm().text_size(pt(11.)).text_color(c.muted);
        let away = self.detached || (!self.list.is_following_tail() && self.items.len() > 10);
        div()
            .size_full()
            .relative()
            .bg(linear_gradient(155., linear_color_stop(c.bg, 0.), linear_color_stop(c.bg_far, 1.)))
            .when(self.loaded && self.items.is_empty(), |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .text_size(pt(13.))
                        .text_color(c.muted)
                        .child(icon("chat", 40., c.muted.opacity(0.5)))
                        .child("Chưa có tin nhắn nào trên máy này")
                        .child(
                            div()
                                .id("sync-here")
                                .px_4()
                                .py_2()
                                .rounded_full()
                                .bg(c.accent)
                                .text_color(c.on_accent)
                                .cursor_pointer()
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Sync)))
                                .child("Đồng bộ từ điện thoại"),
                        ),
                )
            })
            .child(list(self.list.clone(), cx.processor(Self::item)).size_full())
            // Painted above the list, so it sees the wheel first and can ease it.
            .child(div().absolute().inset_0().on_scroll(cx.listener(Self::wheel)))
            .child(Scrollbar::vertical(&self.list))
            .when(away || waiting, |d| {
                // Where in time the view is, since the date line has scrolled out.
                let label = match self.items.get(top) {
                    _ if waiting => "Đang tải tin cũ hơn…".into(),
                    Some(i) => text::day_label(i.m.ts),
                    None => String::new(),
                };
                let label = (!label.is_empty()).then(|| pill().child(label));
                d.child(div().absolute().top_2().left_0().right_0().flex().justify_center().children(label))
            })
            .when(away, |d| {
                d.child(
                    div()
                        .id("to-end")
                        .absolute()
                        .bottom_4()
                        .right_4()
                        .size(px(38.))
                        .rounded_full()
                        .bg(c.panel)
                        .border_1()
                        .border_color(c.border)
                        .shadow_md()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.follow_end(cx)))
                        .child(icon("arrow", 18., c.muted))
                        .when(below > 0, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .top(px(-8.))
                                    .px(px(6.))
                                    .rounded_full()
                                    .bg(c.danger)
                                    .text_size(pt(11.))
                                    .text_color(gpui::white())
                                    .child(if below > 99 { "99+".to_owned() } else { below.to_string() }),
                            )
                        }),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(id: u64, from: u64, ts: i64) -> Message {
        let body = Body::Photo { url: "u".into(), thumb: "t".into(), w: 1, h: 1, caption: String::new() };
        let msg_type = "chat.photo".into();
        Message {
            id,
            cli_id: id,
            from,
            from_name: "".into(),
            ts,
            msg_type,
            body,
            quote: None,
            status: Status::Sent,
            reacts: vec![],
        }
    }

    #[test]
    fn photos_in_a_row_form_one_grid() {
        let mut text = photo(9, 1, 3_500);
        text.body = Body::Text { text: "x".into() };
        let items = build(vec![
            photo(1, 1, 1_000),
            photo(2, 1, 2_000),
            photo(3, 2, 3_000),
            text,
            photo(4, 1, 4_000),
            photo(5, 1, 90_000),
        ]);
        let sizes: Vec<usize> = items.iter().map(|i| i.all().count()).collect();
        assert_eq!(sizes, [2, 1, 1, 1, 1]);
        let many = build((0..12).map(|i| photo(i + 1, 1, i as i64 * 1_000)).collect());
        assert_eq!(many.iter().map(|i| i.all().count()).collect::<Vec<_>>(), [9, 3]);
    }

    #[test]
    fn recalled_messages_in_a_row_are_one_line() {
        let gone = |id: u64, from: u64, ts: i64| Message { body: Body::Recalled, ..photo(id, from, ts) };
        let day = 86_400_000;
        let items = build(vec![
            gone(1, 1, 0),
            gone(2, 1, 900_000),
            gone(3, 2, 910_000),
            gone(4, 2, 2 * day),
            photo(5, 2, 2 * day + 1),
        ]);
        assert_eq!(items.iter().map(|i| i.all().count()).collect::<Vec<_>>(), [2, 1, 1, 1]);
    }

    #[test]
    fn photo_frames() {
        assert_eq!(fit(0, 10, 300.), (240., 180.));
        assert_eq!(fit(600, 300, 300.), (300., 150.));
        assert_eq!(fit(100, 100, 300.), (100., 100.));
        assert_eq!(fit(10_000, 10, 300.), (300., 60.));
    }
}
