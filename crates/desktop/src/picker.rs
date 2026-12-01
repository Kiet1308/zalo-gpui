//! Picks people and groups: whom to forward to, who joins a group.

use crate::{
    model::Model,
    sidebar::avatar,
    text,
    theme::{appear, colors, icon, pt},
};
use gpui::{
    App, Context, Entity, EventEmitter, FontWeight, ScrollStrategy, Subscription, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use gpui_base::{
    Scrollbar,
    input::{Input, InputEvent, InputState, MoveDown, MoveUp},
};
use std::collections::HashSet;
use zalo_core::Thread;

pub enum Done {
    /// Who was picked, and the name given.
    Pick(Vec<Thread>, String),
    Cancel,
}

/// What a picker is for.
pub struct Purpose {
    pub title: &'static str,
    pub action: &'static str,
    /// Shown under the title.
    pub about: String,
    pub least: usize,
    pub most: usize,
    /// Friends only, without these.
    pub friends: Option<HashSet<Thread>>,
    /// Asks for a name as well.
    pub named: bool,
}

pub struct Picker {
    model: Entity<Model>,
    purpose: Purpose,
    name: Entity<InputState>,
    query: Entity<InputState>,
    items: Vec<Thread>,
    picked: Vec<Thread>,
    /// The row the keyboard is on.
    at: usize,
    /// Under way; nothing can be changed.
    busy: bool,
    scroll: UniformListScrollHandle,
    _subs: [Subscription; 2],
}

impl EventEmitter<Done> for Picker {}

impl Picker {
    pub fn new(model: Entity<Model>, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Tên nhóm"));
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if purpose.friends.is_some() {
                "Tìm bạn bè"
            } else {
                "Tìm người hoặc nhóm"
            })
        });
        query.update(cx, |q, cx| q.focus(window, cx));
        let sub = cx.subscribe_in(&query, window, |this, _, e: &InputEvent, window, cx| match e {
            InputEvent::Change => {
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                this.rebuild(cx);
            }
            // Enter takes the match and clears the field, so a name and two presses are enough.
            InputEvent::PressEnter { .. } => {
                if this.query.read(cx).value().trim().is_empty() && !this.picked.is_empty() {
                    this.done(cx);
                } else if let Some(t) = this.items.get(this.at).copied() {
                    this.toggle(t, cx);
                    this.query.update(cx, |q, cx| q.set_value("", window, cx));
                    this.rebuild(cx);
                }
            }
            _ => {}
        });
        let next = query.clone();
        let named = cx.subscribe_in(&name, window, move |_, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                next.update(cx, |q, cx| q.focus(window, cx));
            }
        });
        let scroll = UniformListScrollHandle::new();
        let (items, picked) = (vec![], vec![]);
        let subs = [sub, named];
        let mut this = Self { model, purpose, name, query, items, picked, at: 0, busy: false, scroll, _subs: subs };
        this.rebuild(cx);
        this
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = text::fold(self.query.read(cx).value().trim());
        self.items = candidates(self.model.read(cx), &query, self.purpose.friends.as_ref());
        self.at = 0;
        // Who is chosen already comes first, to be seen and taken back.
        if query.is_empty() {
            let picked = &self.picked;
            self.items.retain(|t| !picked.contains(t));
            self.items.splice(0..0, picked.iter().copied());
        }
        cx.notify();
    }

    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        self.at = self.at.saturating_add_signed(by).min(self.items.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.at, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    fn done(&self, cx: &mut Context<Self>) {
        if !self.busy && self.picked.len() >= self.purpose.least {
            cx.emit(Done::Pick(self.picked.clone(), self.name.read(cx).value().trim().to_owned()));
        }
    }

    fn toggle(&mut self, t: Thread, cx: &mut Context<Self>) {
        match self.picked.iter().position(|p| *p == t) {
            Some(i) => drop(self.picked.remove(i)),
            None if self.picked.len() < self.purpose.most => self.picked.push(t),
            None => {}
        }
        cx.notify();
    }

    fn row(&self, ix: usize, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let c = colors(cx);
        let Some(t) = self.items.get(ix).copied() else { return div().into_any_element() };
        let (title, pic) = self.model.read(cx).describe(t);
        let on = self.picked.contains(&t);
        div()
            .id(ix)
            .w_full()
            .h(px(48.))
            .px_2()
            .rounded_lg()
            .flex()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .when(on, |d| d.bg(c.selected))
            .when(!on && ix == self.at, |d| d.bg(c.hover))
            .when(!on, |d| d.hover(|s| s.bg(c.hover)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(t, cx)))
            .child(avatar(&pic, &title, 34., &c, window, cx))
            .child(div().flex_1().min_w_0().truncate().child(title))
            .when(on, |d| d.child(icon("check", 18., c.accent)))
            .into_any_element()
    }
}

/// Conversations first, then friends and groups without one. `query` is folded.
fn candidates(m: &Model, query: &str, friends: Option<&HashSet<Thread>>) -> Vec<Thread> {
    if let Some(without) = friends {
        let list = m.friends.iter().filter(|p| p.key.contains(query) && !without.contains(&p.thread));
        return list.map(|p| p.thread).collect();
    }
    let rows = m.rows.iter().map(|r| (r.conv.thread, r.key.as_str()));
    let people = m.friends.iter().chain(&m.groups).map(|p| (p.thread, p.key.as_str()));
    let mut seen = HashSet::new();
    rows.chain(people).filter(|(t, key)| key.contains(query) && seen.insert(*t)).map(|(t, _)| t).collect()
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let n = self.picked.len();
        let names = |cx: &App| {
            let m = self.model.read(cx);
            self.picked.iter().map(|t| m.describe(*t).0.to_string()).collect::<Vec<_>>().join(", ")
        };
        let (least, most) = (self.purpose.least, self.purpose.most);
        let chosen = match n {
            _ if self.busy => "Đang tạo…".to_owned(),
            _ if n < least && least > 1 => format!("Chọn ít nhất {least} người, đã chọn {n}"),
            0 => format!("Chọn tối đa {most}"),
            _ if n == most => format!("Đã đủ {most}: {}", names(cx)),
            _ => names(cx),
        };
        let enough = n >= least && !self.busy;
        let button =
            |id: &'static str| div().id(id).px_4().py(px(7.)).rounded_lg().cursor_pointer().hover(|s| s.opacity(0.88));
        let card = div()
            .id("forward")
            .occlude()
            .w(px(420.))
            .h((window.viewport_size().height - px(120.)).min(px(560.)))
            .p_4()
            .rounded_xl()
            .bg(c.panel)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_3()
            .text_size(pt(13.5))
            .text_color(c.text)
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().text_size(pt(16.)).font_weight(FontWeight::SEMIBOLD).child(self.purpose.title))
            .when(!self.purpose.about.is_empty(), |d| {
                d.child(div().truncate().text_color(c.muted).child(self.purpose.about.clone()))
            })
            .when(self.purpose.named, |d| {
                let field = div().h(px(34.)).px_3().flex().items_center().rounded_full().bg(c.bg);
                d.child(field.child(Input::new(&self.name)))
            })
            .child(
                div()
                    .h(px(34.))
                    .px_3()
                    .flex()
                    .items_center()
                    .rounded_full()
                    .bg(c.bg)
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(-1, cx)))
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(1, cx)))
                    .child(Input::new(&self.query)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        uniform_list(
                            "forward-list",
                            self.items.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                                range.map(|ix| this.row(ix, window, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .when(self.items.is_empty(), |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_4()
                                .w_full()
                                .flex()
                                .justify_center()
                                .text_color(c.muted)
                                .child("Không có ai"),
                        )
                    })
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_size(pt(12.)).text_color(c.muted).child(chosen))
                    .child(
                        button("forward-no")
                            .bg(c.bg)
                            .child("Huỷ")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Done::Cancel))),
                    )
                    .child(
                        button("forward-yes")
                            .bg(c.accent)
                            .text_color(c.on_accent)
                            .when(!enough, |d| d.opacity(0.5))
                            .child(if n > 1 {
                                format!("{} ({n})", self.purpose.action)
                            } else {
                                self.purpose.action.into()
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.done(cx))),
                    ),
            );
        div()
            .id("forward-back")
            .occlude()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            // A slip of the mouse must not cost what has been chosen.
            .on_click(cx.listener(|this, _, _, cx| {
                if this.picked.is_empty() {
                    cx.emit(Done::Cancel);
                }
            }))
            .child(appear("forward-in", card))
    }
}
