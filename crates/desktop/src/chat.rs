use crate::{
    images,
    model::{Changed, ChatEvent, Model},
    sidebar::{avatar, direct},
    text,
    theme::{appear, colors, icon},
    timeline::{Ask, Timeline},
};
use gpui::{
    AnyElement, ClickEvent, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, FontWeight, ObjectFit,
    PathPromptOptions, Pixels, Point, StyleRefinement, Subscription, Task, Window, anchored, deferred, div, img,
    prelude::*, px, relative,
};
use gpui_base::input::{Input, InputEvent, InputState, Paste, Textarea, TextareaState};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use zalo_core::{Body, Cmd, Contact, Kind, Message, REACTIONS, Status, Sticker, Thread};

const EMOJI: [&str; 48] = [
    "😀", "😁", "😂", "🤣", "😊", "😍", "😘", "😎", "🤔", "😅", "😭", "😡", "😱", "😴", "🥰", "🤗", "🙄", "😏", "😢",
    "😜", "🤩", "🥳", "😇", "🤯", "👍", "👎", "👌", "🙏", "👏", "💪", "✌️", "🤝", "❤️", "💔", "🔥", "🎉", "🎁", "🌟",
    "☕", "🍻", "🌹", "🌞", "🌙", "⚽", "🚗", "✅", "❌", "💯",
];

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
    sticker_query: Entity<InputState>,
    stickers: Vec<Sticker>,
    files: Vec<PathBuf>,
    reply: Option<Message>,
    menu: Option<(Point<Pixels>, u64, u64)>,
    panel: Option<Panel>,
    viewer: Option<String>,
    members: Vec<Contact>,
    show_members: bool,
    typing: Option<(String, Task<()>)>,
    last_typing: Option<Instant>,
    /// Group members matching the `@name` being typed, and where it starts.
    suggest: Vec<(u64, String)>,
    suggest_at: usize,
    _subs: [Subscription; 4],
}

impl Chat {
    pub fn new(model: Entity<Model>, thread: Thread, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            let draft = model.read(cx).drafts.get(&thread).cloned().unwrap_or_default();
            TextareaState::new(window, cx)
                .default_value(draft)
                .auto_grow(1, 7)
                .submit_on_enter(true)
                .placeholder("Nhập tin nhắn, Shift+Enter để xuống dòng")
        });
        let sticker_query = cx.new(|cx| InputState::new(window, cx).placeholder("Tìm nhãn dán, ví dụ: vui, chào"));
        input.update(cx, |i, cx| i.focus(window, cx));

        let timeline = cx.new(|cx| Timeline::new(model.clone(), thread, cx));
        let subs = [
            cx.subscribe_in(&timeline, window, |this, _, e, window, cx| {
                match e {
                    Ask::Menu { at, id, cli } => this.menu = Some((*at, *id, *cli)),
                    Ask::View(url) => this.viewer = Some(url.clone()),
                    Ask::Sync => this.model.update(cx, |m, cx| m.start_sync(cx)),
                    Ask::Reply { id, cli } => {
                        this.reply = this.timeline.read(cx).message(*id, *cli).cloned();
                        this.input.update(cx, |i, cx| i.focus(window, cx));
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
                Changed::Lists | Changed::App => cx.notify(),
                _ => {}
            }),
            cx.subscribe_in(&input, window, |this, _, e: &InputEvent, window, cx| match e {
                InputEvent::PressEnter { shift: false, .. } => this.send(window, cx),
                InputEvent::Change => this.typed(cx),
                _ => {}
            }),
            cx.subscribe(&sticker_query, |this, input, e: &InputEvent, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    let q = input.read(cx).value().trim().to_owned();
                    if !q.is_empty() {
                        this.model.read(cx).send(Cmd::Stickers(q));
                    }
                }
            }),
        ];
        if thread.kind == Kind::Group {
            model.read(cx).send(Cmd::Members(thread.id));
        }
        Self {
            model,
            thread,
            timeline,
            input,
            sticker_query,
            stickers: vec![],
            files: vec![],
            reply: None,
            menu: None,
            panel: None,
            viewer: None,
            members: vec![],
            show_members: false,
            typing: None,
            last_typing: None,
            suggest: vec![],
            suggest_at: 0,
            _subs: subs,
        }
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
            ChatEvent::Members(list) => {
                let faces = list.iter().map(|c| (c.id, c.avatar.clone())).collect();
                self.timeline.update(cx, |t, cx| {
                    t.faces = faces;
                    cx.notify();
                });
                self.members = list;
            }
            ChatEvent::Stickers(list) => self.stickers = list,
            e => {
                if matches!(&e, ChatEvent::Message { msg, live: true } if msg.from != self.me(cx)) {
                    self.typing = None;
                }
                self.timeline.update(cx, |t, cx| t.apply(e, cx));
            }
        }
        cx.notify();
    }

    /// Closes the topmost thing that is open. Returns false when there was nothing to close.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        let closed = self.viewer.take().is_some()
            || self.menu.take().is_some()
            || !std::mem::take(&mut self.suggest).is_empty()
            || self.panel.take().is_some()
            || self.reply.take().is_some()
            || std::mem::take(&mut self.show_members);
        cx.notify();
        closed
    }

    fn find_mention(&mut self, cx: &mut Context<Self>) {
        self.suggest.clear();
        if self.thread.kind == Kind::User || self.members.is_empty() {
            return;
        }
        let input = self.input.read(cx);
        let (value, cursor) = (input.value(), input.cursor());
        let Some((at, query)) = value.get(..cursor).and_then(text::mention_query) else { return };
        let query = text::fold(query);
        let hits = self.members.iter().filter(|m| text::fold(&m.name).split(' ').any(|w| w.starts_with(&query)));
        self.suggest = hits.take(6).map(|m| (m.id, m.name.clone())).collect();
        self.suggest_at = at;
    }

    fn accept_mention(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.suggest_at;
        self.suggest.clear();
        self.input.update(cx, |i, cx| {
            let end = i.cursor();
            i.set_selected_range(at..end, cx);
            i.replace(format!("@{name} "), window, cx);
            i.focus(window, cx);
        });
        cx.notify();
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value();
        self.model.update(cx, |m, _| {
            if value.trim().is_empty() { m.drafts.remove(&self.thread) } else { m.drafts.insert(self.thread, value) }
        });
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
        if let Some((_, name)) = self.suggest.first().cloned() {
            return self.accept_mention(&name, window, cx);
        }
        let text = self.input.read(cx).value().trim().to_owned();
        if !self.files.is_empty() {
            let files = std::mem::take(&mut self.files);
            self.cmd(Cmd::SendFiles(self.thread, files), cx);
        }
        if !text.is_empty() {
            let names: Vec<_> = self.members.iter().map(|m| (m.id, m.name.clone())).collect();
            let mentions = text::mentions(&text, &names);
            let quote = self.reply.take().map(|m| m.id);
            self.cmd(Cmd::SendText { thread: self.thread, text, quote, mentions }, cx);
            self.input.update(cx, |i, cx| i.set_value("", window, cx));
            self.model.update(cx, |m, _| m.drafts.remove(&self.thread));
        }
        self.timeline.update(cx, |t, cx| t.follow_end(cx));
        cx.notify();
    }

    fn add_files(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        self.files.extend(paths.iter().filter(|p| p.is_file()).cloned());
        cx.notify();
    }

    fn pick_files(&mut self, cx: &mut Context<Self>) {
        let rx =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| this.add_files(&paths, cx)).ok();
            }
        })
        .detach();
    }

    /// Pasted pictures and files become attachments; plain text goes to the input as usual.
    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else { return };
        let mut taken = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    let ext = image.format.mime_type().rsplit('/').next().unwrap_or("png").to_owned();
                    let name = format!("zalo-{}.{ext}", zalo_core::now_ms());
                    let path = std::env::temp_dir().join(name);
                    match std::fs::write(&path, &image.bytes) {
                        Ok(()) => self.add_files(&[path], cx),
                        Err(e) => self.model.update(cx, |m, cx| m.notify_user(format!("Không dán được ảnh: {e}"), cx)),
                    }
                    taken = true;
                }
                ClipboardEntry::ExternalPaths(p) => {
                    self.add_files(p.paths(), cx);
                    taken = true;
                }
                ClipboardEntry::String(_) => {}
            }
        }
        if taken {
            cx.stop_propagation();
        }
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
            .on_click(cx.listener(f))
            .child(icon(name, 20., if on { c.accent } else { c.muted }))
            .into_any_element()
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let m = self.model.read(cx);
        let (title, pic) = m.describe(self.thread);
        let sub = match (&self.typing, m.person(self.thread)) {
            (Some((name, _)), _) if name.is_empty() || self.thread.kind == Kind::User => "Đang soạn tin…".to_owned(),
            (Some((name, _)), _) => format!("{name} đang soạn tin…"),
            (None, Some(p)) if self.thread.kind == Kind::Group => format!("{} thành viên", p.extra),
            (None, Some(p)) => text::last_seen(p.extra),
            (None, None) => String::new(),
        };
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
                    .child(div().truncate().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .when(!sub.is_empty(), |d| d.child(div().text_size(px(12.)).text_color(c.muted).child(sub))),
            )
            .when(group, |d| {
                d.child(self.button("members", "people", self.show_members, cx, |this, _, _, cx| {
                    this.show_members = !this.show_members;
                    cx.notify();
                }))
            })
            .into_any_element()
    }

    fn menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (at, id, cli) = self.menu?;
        let m = self.timeline.read(cx).message(id, cli)?.clone();
        let c = colors(cx);
        let mine = m.from == self.me(cx);
        let failed = m.status == Status::Failed;
        let alive = !matches!(m.body, Body::Recalled);
        let copy = match &m.body {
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
                    .text_size(px(20.))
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
                this.input.update(cx, |i, cx| i.focus(window, cx));
            }));
        }
        if let Some(text) = copy {
            entries.push(self.entry("copy", "Sao chép", cx, move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }));
        }
        if failed {
            entries.push(self.entry("undo", "Gửi lại", cx, move |this, _, cx| this.cmd(Cmd::Retry(t, cli), cx)));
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
            .text_size(px(13.))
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
        let ready = !self.files.is_empty() || !self.input.read(cx).value().trim().is_empty();
        let toggle = |p: Panel| {
            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                this.panel = if this.panel == Some(p) { None } else { Some(p) };
                if this.panel == Some(Panel::Stickers) && this.stickers.is_empty() {
                    this.cmd(Cmd::Stickers("xin chào".into()), cx);
                }
                cx.notify();
            }
        };
        let paths = self.files.clone();
        let files = paths.iter().enumerate().map(|(i, p)| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let pic = images::get_file(p, 44., window, cx);
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_1()
                .pr_2()
                .rounded_lg()
                .bg(c.bg)
                .text_size(px(12.))
                .map(|d| match pic {
                    Some(i) => d.child(img(i).size(px(44.)).rounded_md().object_fit(ObjectFit::Cover)),
                    None => d.child(div().p_2().child(icon("file", 20., c.muted))),
                })
                .child(name)
                .child(
                    div()
                        .id(("drop-file", i))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.files.remove(i);
                            cx.notify();
                        }))
                        .child(icon("close", 14., c.muted)),
                )
        });
        let files: Vec<_> = files.collect();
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
                        .text_size(px(12.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().font_weight(FontWeight::MEDIUM).child(format!("Trả lời {}", m.from_name)))
                                .child(div().truncate().text_color(c.muted).child(m.body.preview())),
                        )
                        .child(self.button("cancel-reply", "close", false, cx, |this, _, _, cx| {
                            this.reply = None;
                            cx.notify();
                        })),
                )
            })
            .when(!files.is_empty(), |d| d.child(div().flex().flex_wrap().gap_2().children(files)))
            .when(!self.suggest.is_empty(), |d| d.child(self.mention_panel(cx)))
            .when(panel == Some(Panel::Emoji), |d| d.child(self.emoji_panel(cx)))
            .when(panel == Some(Panel::Stickers), |d| d.child(self.sticker_panel(window, cx)))
            .child(
                div()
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
                    .child(self.button("attach", "clip", false, cx, |this, _, _, cx| this.pick_files(cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_3()
                            .py(px(7.))
                            .rounded(px(17.))
                            .bg(c.bg)
                            .text_size(px(14.))
                            .capture_action(cx.listener(Self::paste))
                            .child(Textarea::new(&self.input)),
                    )
                    .child(self.button("send", "send", ready, cx, |this, _, window, cx| this.send(window, cx))),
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
                .text_size(px(13.))
                .cursor_pointer()
                // Enter picks the first one.
                .when(i == 0, |d| d.bg(c.selected))
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, window, cx| this.accept_mention(&pick, window, cx)))
                .child(format!("@{name}"))
        });
        div().flex().flex_col().children(rows).into_any_element()
    }

    fn emoji_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let cells = EMOJI.iter().enumerate().map(|(i, e)| {
            div()
                .id(("emoji", i))
                .size(px(36.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .text_size(px(21.))
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.input.update(cx, |i, cx| {
                        i.insert(*e, window, cx);
                        i.focus(window, cx);
                    });
                }))
                .child(*e)
        });
        appear("emoji-in", div().flex().flex_wrap().children(cells)).into_any_element()
    }

    fn sticker_panel(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let cells: Vec<_> = self
            .stickers
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let pic = images::get(&s.url, 72., window, cx);
                let s = s.clone();
                div()
                    .id(("stk", i))
                    .size(px(78.))
                    .p_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|d| d.bg(c.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cmd(Cmd::SendSticker(this.thread, s.clone()), cx);
                        this.panel = None;
                        cx.notify();
                    }))
                    .when_some(pic, |d, p| d.child(img(p).size_full().object_fit(ObjectFit::Contain)))
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .h(px(32.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded_md()
                    .bg(c.bg)
                    .text_size(px(13.))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.sticker_query))),
            )
            .child(div().id("stk-grid").h(px(180.)).overflow_y_scroll().flex().flex_wrap().children(cells))
            .into_any_element()
    }

    fn members_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        div()
            .w(px(250.))
            .flex_none()
            .h_full()
            .bg(c.panel)
            .border_l_1()
            .border_color(c.border)
            .flex()
            .flex_col()
            .child(
                div()
                    .p_3()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("Thành viên ({})", self.members.len())),
            )
            .child(
                gpui::uniform_list(
                    "member-list",
                    self.members.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                        range
                            .filter_map(|i| {
                                let m = this.members.get(i)?.clone();
                                let t = direct(&m);
                                Some(
                                    div()
                                        .id(i)
                                        .w_full()
                                        .h(px(48.))
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(c.hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.model.update(cx, |m, cx| m.select(t, cx))
                                        }))
                                        .child(avatar(&m.avatar, &m.name, 32., &c, window, cx))
                                        .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(m.name)),
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1(),
            )
            .into_any_element()
    }

    fn viewer(&self, url: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let view = window.viewport_size();
        let pic = images::get(url, view.width.as_f32().max(view.height.as_f32()), window, cx);
        let save = url.to_owned();
        let overlay = div()
            .id("viewer")
            .occlude()
            .w(view.width)
            .h(view.height)
            .bg(gpui::black().opacity(0.85))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _, _, cx| {
                this.viewer = None;
                cx.notify();
            }))
            .map(|d| match pic {
                Some(i) => d.child(img(i).max_w(relative(0.94)).max_h(relative(0.94)).object_fit(ObjectFit::ScaleDown)),
                None => d.text_color(c.muted).child("Đang tải ảnh…"),
            })
            .child(
                div()
                    .id("save")
                    .absolute()
                    .top_4()
                    .right_4()
                    .p_2()
                    .rounded_md()
                    .bg(c.shade)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let name = format!("zalo-{}.jpg", zalo_core::now_ms());
                        this.cmd(Cmd::Download { url: save.clone(), name, open: false }, cx);
                    }))
                    .child(icon("down", 20., gpui::white())),
            );
        let origin = Point::default();
        deferred(anchored().position(origin).child(appear("viewer-in", overlay))).with_priority(2).into_any_element()
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let viewer = self.viewer.clone().map(|u| self.viewer(&u, window, cx));
        let menu = self.menu(cx);
        div()
            .size_full()
            .flex()
            .bg(c.bg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .on_drop(cx.listener(|this, p: &ExternalPaths, _, cx| this.add_files(p.paths(), cx)))
                    .child(self.header(window, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(self.timeline.clone().cached(StyleRefinement::default().size_full())),
                    )
                    .child(self.composer(window, cx)),
            )
            .when(self.show_members, |d| d.child(self.members_panel(cx)))
            .children(menu)
            .children(viewer)
    }
}
