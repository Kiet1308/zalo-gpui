use crate::{
    glide::Glide,
    images,
    model::{Changed, Dialog, Model, Update},
    settings::{self, Settings, ThemeChoice},
    text,
    theme::{Colors, appear, colors, icon, pt},
    tip::tip,
};
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, HighlightStyle, MouseButton, MouseDownEvent, ObjectFit, Pixels,
    Point, ScrollEvent, ScrollStrategy, SharedString, StyledText, Subscription, Task, UniformListScrollHandle, Window,
    anchored, deferred, div, img, prelude::*, px, relative, uniform_list,
};
use gpui_base::Scrollbar;
use gpui_base::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use zalo_core::{Cmd, Contact, Kind, Request, Thread};

const ROW: f32 = 64.;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Chats,
    People,
}

/// Index into the model's lists.
#[derive(Clone, Copy)]
enum Item {
    Conv(usize),
    /// Hidden or archived.
    Aside(usize),
    Friend(usize),
    Group(usize),
    Hit(usize),
    Request(usize),
}

pub struct Sidebar {
    model: Entity<Model>,
    pub search: Entity<InputState>,
    tab: Tab,
    /// Which list of the tab: all or unread; friends, groups or requests.
    chip: usize,
    query: String,
    /// Row the keyboard is on while searching.
    pick: usize,
    items: Vec<Item>,
    pub scroll: UniformListScrollHandle,
    glide: Glide,
    confirm_exit: bool,
    show_settings: bool,
    menu: Option<(Point<Pixels>, Thread)>,
    /// The menu shows for how long to mute.
    menu_mute: bool,
    debounce: Option<Task<()>>,
    _subs: [Subscription; 2],
}

/// Round avatar with initials behind it until the picture is in.
pub fn avatar(url: &str, name: &str, size: f32, c: &Colors, window: &Window, cx: &mut App) -> AnyElement {
    let base = div().size(px(size)).flex_none().rounded_full().overflow_hidden();
    match images::get(url, size, window, cx) {
        Some(i) => base.child(img(i).size_full().object_fit(ObjectFit::Cover).rounded_full()).into_any_element(),
        None => base
            .bg(c.accent.opacity(0.22))
            .text_color(c.accent)
            .flex()
            .items_center()
            .justify_center()
            .text_size(pt(size * 0.36))
            .font_weight(FontWeight::SEMIBOLD)
            .child(text::initials(name))
            .into_any_element(),
    }
}

/// Text with the searched part picked out.
fn marked(text: SharedString, query: &str, c: &Colors) -> AnyElement {
    match text::find_folded(&text, query) {
        Some(range) => {
            let style =
                HighlightStyle { color: Some(c.accent), font_weight: Some(FontWeight::BOLD), ..Default::default() };
            StyledText::new(text).with_highlights([(range, style)]).into_any_element()
        }
        None => text.into_any_element(),
    }
}

impl Sidebar {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Tìm kiếm"));
        let subs = [
            cx.subscribe(&model, |this, _, e: &Changed, cx| match e {
                Changed::Lists | Changed::App => this.rebuild(cx),
                Changed::Select(t) => this.reveal(*t, cx),
                _ => {}
            }),
            cx.subscribe_in(&search, window, |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => this.query_changed(cx),
                InputEvent::PressEnter { .. } => this.open_row(this.pick, window, cx),
                _ => {}
            }),
        ];
        let mut this = Self {
            model,
            search,
            tab: Tab::Chats,
            chip: 0,
            query: String::new(),
            pick: 0,
            items: vec![],
            scroll: UniformListScrollHandle::new(),
            glide: Glide::default(),
            confirm_exit: false,
            show_settings: false,
            menu: None,
            menu_mute: false,
            debounce: None,
            _subs: subs,
        };
        this.rebuild(cx);
        this
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        let pin = self.model.read(cx).is_pin(&query);
        let long = query.chars().count() >= 2 && !pin;
        self.model.update(cx, |m, _| {
            m.unlocked = pin || m.open.and_then(|t| m.row(t)).is_some_and(|r| r.conv.hidden);
            m.search(String::new());
            m.searching = long;
        });
        self.pick = 0;
        self.rewind();
        self.rebuild(cx);
        self.debounce = long.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                this.update(cx, |this, cx| this.model.update(cx, |m, _| m.search(query))).ok();
            })
        });
    }

    fn rewind(&mut self) {
        self.glide.stop();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn thread_at(&self, ix: usize, cx: &App) -> Option<(Thread, u64)> {
        let m = self.model.read(cx);
        match *self.items.get(ix)? {
            Item::Conv(i) => Some((m.rows.get(i)?.conv.thread, 0)),
            Item::Aside(i) => Some((m.aside.get(i)?.conv.thread, 0)),
            Item::Friend(i) => Some((m.friends.get(i)?.thread, 0)),
            Item::Group(i) => Some((m.groups.get(i)?.thread, 0)),
            Item::Hit(i) => m.hits.get(i).map(|h| (h.thread, h.id)),
            Item::Request(i) => m.requests.get(i).map(|r| (direct(&r.who), 0)),
        }
    }

    fn open_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((thread, hit)) = self.thread_at(ix, cx) {
            self.model.update(cx, |m, cx| match hit {
                0 => m.select(thread, cx),
                id => m.select_at(thread, id, cx),
            });
            // The PIN need not stay there for everybody to read.
            if self.model.read(cx).row(thread).is_some_and(|r| r.conv.hidden) {
                self.clear_search(window, cx);
            }
        }
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.query_changed(cx);
        if let Some(t) = self.model.read(cx).open {
            self.reveal(t, cx);
        }
    }

    /// Brings a conversation into view in the list of all.
    fn reveal(&mut self, t: Thread, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            return;
        }
        if let Some(ix) = (0..self.items.len()).find(|ix| self.thread_at(*ix, cx).is_some_and(|f| f.0 == t)) {
            self.glide.stop();
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// Up and down in the list while the search box has the keyboard.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let last = self.items.len().saturating_sub(1);
        self.pick = self.pick.saturating_add_signed(by).min(last);
        self.scroll.scroll_to_item(self.pick, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let typed = self.search.read(cx).value();
        let query = text::fold(typed.trim());
        let m = self.model.read(cx);
        self.items.clear();
        let aside = |hidden: bool| (0..m.aside.len()).filter(move |i| m.aside[*i].conv.hidden == hidden);
        if m.is_pin(typed.trim()) {
            self.items.extend(aside(true).map(Item::Aside));
        } else if query.is_empty() {
            match self.tab {
                Tab::Chats if self.chip == 2 => self.items.extend(aside(false).map(Item::Aside)),
                Tab::Chats => {
                    // The open one stays, so the list does not move under the mouse when it is read.
                    let open = |i: &usize| m.open == Some(m.rows[*i].conv.thread);
                    let wanted = |i: &usize| self.chip == 0 || m.rows[*i].conv.unread > 0 || open(i);
                    self.items.extend((0..m.rows.len()).filter(wanted).map(Item::Conv));
                }
                Tab::People if self.chip == 1 => self.items.extend((0..m.groups.len()).map(Item::Group)),
                Tab::People if self.chip == 2 => self.items.extend((0..m.requests.len()).map(Item::Request)),
                Tab::People => self.items.extend((0..m.friends.len()).map(Item::Friend)),
            }
        } else {
            let hit = |key: &str| key.contains(&query);
            self.items.extend((0..m.rows.len()).filter(|i| hit(&m.rows[*i].key)).map(Item::Conv));
            self.items.extend(aside(false).filter(|i| hit(&m.aside[*i].key)).map(Item::Aside));
            // Contacts already listed as a conversation would show up twice.
            let known: HashSet<Thread> = m.rows.iter().chain(&m.aside).map(|r| r.conv.thread).collect();
            let new = |t: Thread| !known.contains(&t);
            let friends = (0..m.friends.len()).filter(|i| hit(&m.friends[*i].key) && new(m.friends[*i].thread));
            self.items.extend(friends.map(Item::Friend));
            let groups = (0..m.groups.len()).filter(|i| hit(&m.groups[*i].key) && new(m.groups[*i].thread));
            self.items.extend(groups.map(Item::Group));
            self.items.extend((0..m.hits.len()).map(Item::Hit));
        }
        self.query = query;
        cx.notify();
    }

    #[cfg(feature = "bench")]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    fn wheel(&mut self, e: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        // With Ctrl it zooms.
        if e.modifiers.control {
            return;
        }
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
                if !this.scroll_by(d, cx) {
                    this.glide.stop();
                }
                this.tick(window, cx);
            })
            .ok();
        });
    }

    /// Returns false once an end is reached.
    pub fn scroll_by(&mut self, by: f32, cx: &mut Context<Self>) -> bool {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let (mut at, max) = (handle.offset(), handle.max_offset());
        let old = at.y;
        at.y = (at.y + px(by)).clamp(-max.y, px(0.));
        handle.set_offset(at);
        cx.notify();
        at.y != old
    }

    fn render_item(&self, ix: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let Some(item) = self.items.get(ix).copied() else { return div().into_any_element() };
        let m = self.model.read(cx);
        // The model can shrink between its change and our rebuild.
        let view = match item {
            Item::Conv(i) | Item::Aside(i) => match item {
                Item::Conv(_) => m.rows.get(i),
                _ => m.aside.get(i),
            }
            .map(|r| View {
                thread: r.conv.thread,
                title: r.title.clone(),
                avatar: r.conv.avatar.clone(),
                sub: match m.drafts.get(&r.conv.thread) {
                    Some(d) if m.open != Some(r.conv.thread) => d.preview(),
                    _ => r.preview.clone(),
                },
                draft: m.open != Some(r.conv.thread) && m.drafts.contains_key(&r.conv.thread),
                hit: 0,
                right: text::short_time(r.conv.last_ts),
                unread: r.conv.unread,
                pinned: r.conv.pinned,
                muted: r.conv.muted,
            }),
            Item::Friend(i) => m.friends.get(i).map(|p| {
                // The first name of each letter carries it, as in a phone book.
                let letter = |p: &crate::model::Person| p.key.chars().next();
                let new = self.query.is_empty()
                    && i.checked_sub(1).and_then(|k| m.friends.get(k)).and_then(letter) != letter(p);
                let mark = if new { letter(p).map(|c| c.to_uppercase().to_string()) } else { None };
                View::plain(p.thread, &p.name, &p.avatar, text::last_seen(p.extra), mark.unwrap_or_default())
            }),
            Item::Group(i) => m
                .groups
                .get(i)
                .map(|p| View::plain(p.thread, &p.name, &p.avatar, format!("{} thành viên", p.extra), "Nhóm".into())),
            Item::Request(i) => {
                let Some(r) = m.requests.get(i).cloned() else { return div().into_any_element() };
                return self.request(ix, r, &c, window, cx);
            }
            Item::Hit(i) => m.hits.get(i).map(|h| {
                let (_, avatar) = m.describe(h.thread);
                let sub = h.preview.to_string();
                View { hit: h.id, ..View::plain(h.thread, &h.title, &avatar, sub, text::short_time(h.ts)) }
            }),
        };
        let Some(v) = view else { return div().into_any_element() };
        let open = m.open == Some(v.thread);
        let (thread, hit) = (v.thread, v.hit);
        let bold = v.unread > 0;
        let badge = if v.unread > 99 { "99+".to_owned() } else { v.unread.to_string() };
        let row = div()
            .id(ix)
            .size_full()
            .px_2()
            .rounded_lg()
            .flex()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .when(open, |d| d.bg(c.selected))
            .when(!open, |d| d.hover(|s| s.bg(c.hover)))
            .when(!open && !self.query.is_empty() && ix == self.pick, |d| d.bg(c.hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_row(ix, window, cx)))
            .when(matches!(item, Item::Conv(_) | Item::Aside(_) | Item::Friend(_) | Item::Group(_)), |d| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        this.menu = Some((e.position, thread));
                        this.menu_mute = false;
                        cx.notify();
                    }),
                )
            })
            .child(avatar(&v.avatar, &v.title, 44., &c, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(pt(14.))
                                    .when(bold, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(marked(v.title, &self.query, &c)),
                            )
                            .when(v.pinned, |d| d.child(icon("pin", 13., c.muted)))
                            .when(v.muted, |d| d.child(icon("muted", 13., c.muted)))
                            .child(div().flex_none().text_size(pt(11.)).text_color(c.muted).child(v.right)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(pt(12.5))
                                    .text_color(if bold { c.text } else { c.muted })
                                    .flex()
                                    .gap_1()
                                    .when(v.draft, |d| d.child(div().flex_none().text_color(c.danger).child("Nháp:")))
                                    .child(div().min_w_0().truncate().child(if hit != 0 {
                                        marked(v.sub, &self.query, &c)
                                    } else {
                                        v.sub.into_any_element()
                                    })),
                            )
                            .when(v.unread > 0, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.))
                                        .rounded_full()
                                        .bg(if v.muted { c.muted } else { c.danger })
                                        .text_color(gpui::white())
                                        .text_size(pt(11.))
                                        .child(badge),
                                )
                            }),
                    ),
            );
        div().w_full().h(pt(ROW)).px_2().child(row).into_any_element()
    }

    /// Closes whatever is open on top of the list.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut closed = self.menu.take().is_some();
        closed |= std::mem::take(&mut self.show_settings);
        closed |= std::mem::take(&mut self.confirm_exit);
        if !closed && !self.search.read(cx).value().is_empty() {
            self.clear_search(window, cx);
            closed = true;
        }
        cx.notify();
        closed
    }

    fn menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (at, thread) = self.menu?;
        let m = self.model.read(cx);
        let conv = m.row(thread).map(|r| &r.conv);
        let on = |f: fn(&zalo_core::Conv) -> bool| conv.is_some_and(f);
        let (pinned, muted, hidden, archived) =
            (on(|c| c.pinned), on(|c| c.muted), on(|c| c.hidden), on(|c| c.archived));
        let (unread, no_pin, listed) = (conv.map_or(0, |c| c.unread), m.pin.is_empty(), conv.is_some());
        let c = colors(cx);
        let entry = |id: &'static str, name: &'static str, label: &'static str| {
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
                .when(!name.is_empty(), |d| d.child(icon(name, 16., c.muted)))
                .when(name.is_empty(), |d| d.pl(px(32.)))
                .child(label)
        };
        let mut rows: Vec<AnyElement> = vec![];
        let mut add = |row: gpui::Stateful<gpui::Div>, cmd: Cmd, cx: &mut Context<Self>| {
            let cmd = std::cell::RefCell::new(Some(cmd));
            let row = row.on_click(cx.listener(move |this, _, _, cx| {
                if let Some(cmd) = cmd.take() {
                    this.model.read(cx).send(cmd);
                }
                this.menu = None;
                cx.notify();
            }));
            rows.push(row.into_any_element());
        };
        if unread > 0 {
            add(entry("read", "checks", "Đánh dấu đã đọc"), Cmd::Seen(thread), cx);
        }
        if !hidden && !archived {
            add(entry("pin", "pin", if pinned { "Bỏ ghim" } else { "Ghim" }), Cmd::Pin(thread, !pinned), cx);
        }
        if muted {
            add(entry("loud", "muted", "Bật thông báo"), Cmd::Mute(thread, 0), cx);
        }
        let label = if archived { "Chuyển sang mục Ưu tiên" } else { "Chuyển sang mục Khác" };
        if !hidden {
            add(entry("archive", "folder", label), Cmd::Archive(thread, !archived), cx);
        }
        if hidden {
            add(entry("show", "eye", "Bỏ ẩn trò chuyện"), Cmd::Hide(thread, false), cx);
        }
        let mut mutes = vec![];
        if !muted && !self.menu_mute {
            mutes.push(
                entry("mute", "muted", "Tắt thông báo…")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.menu_mute = true;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if !muted && self.menu_mute {
            mutes.push(
                div().px_2().py(px(6.)).flex().gap_2().text_color(c.muted).child("Tắt thông báo").into_any_element(),
            );
            let spans = [
                ("Trong 1 giờ", 3600),
                ("Trong 4 giờ", 4 * 3600),
                ("Đến 8:00 sáng", text::until_eight()),
                ("Đến khi bật lại", -1),
            ];
            mutes.extend(spans.map(|(label, secs)| {
                entry(label, "", label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.read(cx).send(Cmd::Mute(thread, secs));
                        this.menu = None;
                        cx.notify();
                    }))
                    .into_any_element()
            }));
        }
        let hide = (!hidden).then(|| {
            entry("hide", "eye-off", "Ẩn trò chuyện").on_click(cx.listener(move |this, _, _, cx| {
                this.model.update(cx, |m, cx| match no_pin {
                    true => cx.emit(Changed::Dialog(Dialog::Pin(thread))),
                    false => m.send(Cmd::Hide(thread, true)),
                });
                this.menu = None;
                cx.notify();
            }))
        });
        let remove = (!hidden && listed).then(|| {
            entry("remove", "close", "Bỏ khỏi danh sách").on_click(cx.listener(move |this, _, _, cx| {
                this.model.read(cx).send(Cmd::Remove(thread));
                this.menu = None;
                cx.notify();
            }))
        });
        let menu = div()
            .occlude()
            .min_w(px(190.))
            .p_1()
            .rounded_lg()
            .bg(c.panel)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .text_size(pt(13.))
            .text_color(c.text)
            .children(rows)
            .children(mutes)
            .children(hide)
            .children(remove)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        Some(deferred(anchored().position(at).snap_to_window().child(appear("conv-menu", menu))).into_any_element())
    }

    /// Somebody who wants to be a friend, or whom we asked.
    fn request(&self, ix: usize, r: Request, c: &Colors, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (who, id) = (r.who.clone(), r.who.id);
        let sub = match (r.sent, r.message.is_empty()) {
            (true, _) => "Đang chờ họ đồng ý".to_owned(),
            (false, true) => "Muốn kết bạn với bạn".into(),
            (false, false) => r.message.replace('\n', " "),
        };
        let face = avatar(&r.who.avatar, &r.who.name, 44., c, window, cx);
        let tool = |tag: &'static str, name: &'static str, color, answer: Option<bool>| {
            div()
                .id((tag, ix))
                .size(px(32.))
                .flex_none()
                .rounded_full()
                .bg(c.bg)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(c.selected))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    // Gone at once; the server's list follows.
                    let cmd = answer.map_or(Cmd::UndoRequest(id), |yes| Cmd::AnswerRequest(id, yes));
                    this.model.update(cx, |m, cx| m.settle_request(id, cmd, cx));
                }))
                .tooltip(tip(match answer {
                    Some(true) => "Đồng ý",
                    Some(false) => "Từ chối",
                    None => "Thu hồi lời mời",
                }))
                .child(icon(name, 17., color))
        };
        let row = div()
            .id(ix)
            .size_full()
            .px_2()
            .rounded_lg()
            .flex()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .hover(|s| s.bg(c.hover))
            .on_click(cx.listener(move |this, _, _, cx| this.model.update(cx, |m, cx| m.write_to(&who, cx))))
            .child(face)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_size(pt(14.)).child(r.who.name))
                    .child(div().line_clamp(2).text_size(pt(12.)).text_color(c.muted).child(sub)),
            )
            .when(!r.sent, |d| d.child(tool("accept", "check", c.accent, Some(true))))
            .child(match r.sent {
                true => tool("undo", "close", c.muted, None),
                false => tool("refuse", "close", c.muted, Some(false)),
            });
        div().w_full().h(pt(ROW)).px_2().child(row).into_any_element()
    }

    /// The lists of the current tab.
    fn chips(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let m = self.model.read(cx);
        let labels = match self.tab {
            Tab::Chats => {
                let unread = m.rows.iter().filter(|r| r.conv.unread > 0).count();
                let second = if unread > 0 { format!("Chưa đọc ({unread})") } else { "Chưa đọc".into() };
                let mut labels = vec!["Tất cả".to_owned(), second];
                let archived = m.archived().count();
                if archived > 0 || self.chip == 2 {
                    labels.push(format!("Khác ({archived})"));
                }
                labels
            }
            Tab::People => {
                let asked = m.asked();
                let requests = if asked > 0 { format!("Lời mời ({asked})") } else { "Lời mời".into() };
                vec![format!("Bạn bè ({})", m.friends.len()), format!("Nhóm ({})", m.groups.len()), requests]
            }
        };
        let chips = labels.into_iter().enumerate().map(|(i, label)| {
            let on = self.chip == i;
            div()
                .id(("chip", i))
                .px_3()
                .py(px(4.))
                .rounded_full()
                .text_size(pt(12.))
                .cursor_pointer()
                .when(on, |d| d.bg(c.selected).text_color(c.accent).font_weight(FontWeight::MEDIUM))
                .when(!on, |d| d.text_color(c.muted).hover(|s| s.bg(c.hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chip = i;
                    this.rewind();
                    this.rebuild(cx);
                }))
                .child(label)
        });
        div().px_3().pb_2().flex().flex_wrap().gap_1().children(chips).into_any_element()
    }

    /// Progress of a running history sync, above the list.
    fn sync_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        let (text, part) = self.model.read(cx).sync_progress()?;
        let bar = div().w_full().h(px(3.)).rounded_full().bg(c.border).overflow_hidden();
        Some(
            div()
                .mx_3()
                .mb_2()
                .p_3()
                .rounded_lg()
                .bg(c.selected)
                .flex()
                .flex_col()
                .gap_2()
                .text_size(pt(12.))
                .child(text)
                .when_some(part, |d, p| d.child(bar.child(div().h_full().w(relative(p)).bg(c.accent))))
                .into_any_element(),
        )
    }

    fn settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let current = cx.global::<Settings>().theme;
        let themes = [("Hệ thống", ThemeChoice::System), ("Sáng", ThemeChoice::Light), ("Tối", ThemeChoice::Dark)];
        let themes = themes.map(|(label, choice)| {
            let on = choice == current;
            div()
                .id(label)
                .flex_1()
                .py(px(5.))
                .rounded_md()
                .flex()
                .justify_center()
                .cursor_pointer()
                .when(on, |d| d.bg(c.accent).text_color(c.on_accent))
                .when(!on, |d| d.hover(|s| s.bg(c.hover)))
                .on_click(cx.listener(move |_, _, window, cx| settings::set_theme(choice, window, cx)))
                .child(label)
        });
        let percent = format!("{}%", cx.global::<Settings>().zoom());
        let zooms = [("zoom-out", "−".to_owned(), -1), ("zoom-reset", percent, 0), ("zoom-in", "+".into(), 1)];
        let zooms = zooms.map(|(id, label, by)| {
            div()
                .id(id)
                .min_w(px(28.))
                .px_1()
                .py(px(2.))
                .rounded_md()
                .flex()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.model.update(cx, |_, cx| cx.emit(Changed::Zoom(by)));
                }))
                .child(label)
        });
        let size = match cx.global::<Settings>().scale {
            0 => 100,
            n => n,
        };
        let sizes = [("Nhỏ", 90), ("Vừa", 100), ("Lớn", 115), ("Rất lớn", 130)].map(|(label, percent)| {
            let on = percent == size;
            div()
                .id(label)
                .flex_1()
                .py(px(5.))
                .rounded_md()
                .flex()
                .justify_center()
                .cursor_pointer()
                .when(on, |d| d.bg(c.accent).text_color(c.on_accent))
                .when(!on, |d| d.hover(|s| s.bg(c.hover)))
                .on_click(cx.listener(move |_, _, _, cx| settings::set_scale(percent, cx)))
                .child(label)
        });
        div()
            .mx_3()
            .mb_2()
            .p_3()
            .rounded_lg()
            .bg(c.bg)
            .flex()
            .flex_col()
            .gap_3()
            .text_size(pt(12.5))
            .child(div().flex().flex_col().gap_1().child("Giao diện").child(div().flex().gap_1().children(themes)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Thu phóng")
                    .child(div().flex().items_center().gap_1().children(zooms)),
            )
            .child(div().flex().flex_col().gap_1().child("Cỡ chữ").child(div().flex().gap_1().children(sizes)))
            .map(|d| self.autostart_row(d, cx))
            .child(switch("sound", "Âm báo tin mới", !cx.global::<Settings>().quiet, &c).on_click(cx.listener(
                |_, _, _, cx| {
                    settings::set_quiet(!cx.global::<Settings>().quiet, cx);
                    cx.notify();
                },
            )))
            .child(switch("popup", "Hiện thông báo tin mới", !cx.global::<Settings>().no_popup, &c).on_click(
                cx.listener(|_, _, _, cx| {
                    settings::set_no_popup(!cx.global::<Settings>().no_popup, cx);
                    cx.notify();
                }),
            ))
            .children(self.update_row(cx))
            .child(
                div()
                    .id("sync")
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_settings = false;
                        this.model.update(cx, |m, cx| m.start_sync(cx));
                    }))
                    .child(icon("sync", 16., c.accent))
                    .child("Đồng bộ tin nhắn từ điện thoại"),
            )
            .child(
                div()
                    .id("exit")
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(c.danger)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_exit = !this.confirm_exit;
                        cx.notify();
                    }))
                    .child(icon("exit", 16., c.danger))
                    .child("Đăng xuất"),
            )
            .into_any_element()
    }

    #[cfg(windows)]
    fn autostart_row(&self, d: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        let c = colors(cx);
        let on = crate::tray::autostart();
        d.child(switch("autostart", "Khởi động cùng Windows", on, &c).on_click(cx.listener(move |this, _, _, cx| {
            if !crate::tray::set_autostart(!on) {
                this.model.update(cx, |m, cx| m.notify_user("Không đổi được cài đặt khởi động", cx));
            }
            cx.notify();
        })))
    }

    #[cfg(not(windows))]
    fn autostart_row(&self, d: gpui::Div, _: &mut Context<Self>) -> gpui::Div {
        d
    }

    fn top_button(&self, id: &'static str, name: &'static str, d: Dialog, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        div()
            .id(id)
            .size(px(34.))
            .flex_none()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(c.hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.model.update(cx, |_, cx| cx.emit(Changed::Dialog(d)));
            }))
            .tooltip(tip(match d {
                Dialog::NewGroup => "Tạo nhóm",
                _ => "Thêm bạn",
            }))
            .child(icon(name, 19., c.muted))
            .into_any_element()
    }

    /// The newer version, and what has become of it.
    fn update_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        let (text, ready) = match &self.model.read(cx).update {
            Update::None => return None,
            Update::Found(r) => (format!("Cập nhật lên {}", r.tag), true),
            Update::Installing => ("Đang tải bản mới…".to_owned(), false),
            Update::Ready => ("Bản mới đã sẵn sàng, bấm để mở lại".to_owned(), true),
        };
        let row = div()
            .id("update")
            .flex()
            .items_center()
            .gap_2()
            .text_color(c.accent)
            .when(ready, |d| d.cursor_pointer())
            .on_click(cx.listener(|this, _, _, cx| {
                if this.model.read(cx).update == Update::Ready {
                    let open = this.model.read(cx).open;
                    return crate::restart(open, cx);
                }
                this.model.update(cx, |m, cx| m.install_update(cx));
            }))
            .child(icon("down", 16., c.accent))
            .child(text);
        Some(row.into_any_element())
    }

    fn rail_button(&self, id: &'static str, name: &'static str, tab: Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let on = self.tab == tab;
        div()
            .id(id)
            .size(px(44.))
            .rounded_lg()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(on, |d| d.bg(c.rail_text.opacity(0.18)))
            .hover(|s| s.bg(c.rail_text.opacity(0.12)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.tab = tab;
                this.chip = 0;
                this.confirm_exit = false;
                this.show_settings = false;
                this.rewind();
                this.rebuild(cx);
            }))
            .relative()
            .tooltip(tip(match tab {
                Tab::Chats => "Tin nhắn",
                Tab::People => "Danh bạ",
            }))
            .child(icon(name, 22., c.rail_text))
            .when(tab == Tab::People && self.model.read(cx).asked() > 0, |d| {
                d.child(div().absolute().top(px(8.)).right(px(8.)).size(px(9.)).rounded_full().bg(c.danger))
            })
    }
}

/// A setting that is on or off.
fn switch(id: &'static str, label: &'static str, on: bool, c: &Colors) -> gpui::Stateful<gpui::Div> {
    let knob = div()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .p(px(2.))
        .rounded_full()
        .flex()
        .when(on, |d| d.justify_end().bg(c.accent))
        .when(!on, |d| d.bg(c.border))
        .child(div().size(px(16.)).rounded_full().bg(gpui::white()));
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .cursor_pointer()
        .gap_2()
        .child(div().flex_1().min_w_0().child(label))
        .child(knob)
}

struct View {
    thread: Thread,
    title: SharedString,
    avatar: String,
    sub: SharedString,
    right: String,
    unread: u32,
    pinned: bool,
    muted: bool,
    /// Message to jump to, for search results.
    hit: u64,
    draft: bool,
}

impl View {
    fn plain(thread: Thread, title: &SharedString, avatar: &str, sub: String, right: String) -> Self {
        Self {
            thread,
            title: title.clone(),
            avatar: avatar.into(),
            sub: sub.into(),
            right,
            unread: 0,
            pinned: false,
            muted: false,
            hit: 0,
            draft: false,
        }
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let me = self.model.read(cx).me.clone().unwrap_or_default();
        let on_rail = Colors { accent: c.rail_text, ..c };
        let searching = !self.search.read(cx).value().is_empty();
        let empty = match (searching, self.tab) {
            (true, _) if self.model.read(cx).searching => "Đang tìm…",
            (true, _) => "Không tìm thấy kết quả",
            (false, Tab::Chats) if self.chip == 1 => "Không có tin chưa đọc",
            (false, Tab::Chats) => "Chưa có cuộc trò chuyện",
            (false, Tab::People) if self.chip == 2 => "Không có lời mời kết bạn",
            (false, Tab::People) => "Danh bạ trống",
        };
        let confirm = self.confirm_exit;
        let prefs = window.viewport_size().height * 0.7;
        let settings = self.show_settings.then(|| self.settings(cx));
        let chips = (!searching).then(|| self.chips(cx));
        let strip = self.sync_strip(cx);
        let menu = self.menu(cx);
        div()
            .size_full()
            .flex()
            .child(
                div()
                    .w(px(64.))
                    .h_full()
                    .flex_none()
                    .bg(c.rail)
                    .py_3()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(div().pb_3().child(avatar(&me.avatar, &me.name, 40., &on_rail, window, cx)))
                    .child(self.rail_button("tab-chats", "chat", Tab::Chats, cx))
                    .child(self.rail_button("tab-people", "people", Tab::People, cx))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("settings")
                            .size(px(44.))
                            .rounded_lg()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(c.rail_text.opacity(0.12)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_settings = !this.show_settings;
                                this.confirm_exit = false;
                                cx.notify();
                            }))
                            .tooltip(tip("Cài đặt"))
                            .child(icon("sliders", 21., c.rail_text)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(c.panel)
                    .border_r_1()
                    .border_color(c.border)
                    .child(
                        div()
                            .p_3()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(34.))
                                    .px_3()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .rounded_full()
                                    .bg(c.bg)
                                    .text_size(pt(13.))
                                    .child(icon("search", 15., c.muted))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(-1, cx)))
                                            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(1, cx)))
                                            .child(Input::new(&self.search)),
                                    )
                                    .when(!self.search.read(cx).value().is_empty(), |d| {
                                        d.child(
                                            div()
                                                .id("clear-search")
                                                .p(px(2.))
                                                .rounded_full()
                                                .cursor_pointer()
                                                .hover(|s| s.bg(c.hover))
                                                .tooltip(tip("Xoá ô tìm kiếm (Esc)"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.clear_search(window, cx);
                                                    this.search.update(cx, |s, cx| s.focus(window, cx));
                                                }))
                                                .child(icon("close", 14., c.muted)),
                                        )
                                    }),
                            )
                            .child(self.top_button("add-friend", "person-add", Dialog::AddFriend, cx))
                            .child(self.top_button("new-group", "group-add", Dialog::NewGroup, cx)),
                    )
                    .children(strip)
                    .child(div().id("prefs").flex_none().max_h(prefs).overflow_y_scroll().children(settings).when(
                        confirm,
                        |d| {
                            d.child(
                                div()
                                    .mx_3()
                                    .mb_2()
                                    .p_3()
                                    .rounded_lg()
                                    .bg(c.bg)
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .text_size(pt(12.5))
                                    .child("Đăng xuất sẽ xoá toàn bộ tin nhắn đã lưu trên máy này.")
                                    .child(
                                        div()
                                            .id("exit-yes")
                                            .py(px(6.))
                                            .rounded_md()
                                            .bg(c.danger)
                                            .text_color(gpui::white())
                                            .flex()
                                            .justify_center()
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.confirm_exit = false;
                                                this.model.read(cx).send(Cmd::Logout);
                                                cx.notify();
                                            }))
                                            .child("Đăng xuất"),
                                    ),
                            )
                        },
                    ))
                    .children(chips)
                    .when(self.items.is_empty(), |d| {
                        d.child(
                            div()
                                .pt_8()
                                .w(relative(1.))
                                .flex()
                                .justify_center()
                                .text_size(pt(13.))
                                .text_color(c.muted)
                                .child(empty),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .child(
                                uniform_list(
                                    "items",
                                    self.items.len(),
                                    cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                                        range.map(|ix| this.render_item(ix, window, cx)).collect::<Vec<_>>()
                                    }),
                                )
                                .track_scroll(&self.scroll)
                                .size_full(),
                            )
                            // Painted above the list, so it sees the wheel first and can ease it.
                            .child(div().absolute().inset_0().on_scroll(cx.listener(Self::wheel)))
                            .child(Scrollbar::vertical(&self.scroll)),
                    ),
            )
            .children(menu)
    }
}

/// Thread for a one-to-one chat with this contact.
pub fn direct(c: &Contact) -> Thread {
    Thread { kind: Kind::User, id: c.id }
}
