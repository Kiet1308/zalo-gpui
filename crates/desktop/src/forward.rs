//! Picks the conversations a message is forwarded to.

use crate::{
    model::Model,
    sidebar::avatar,
    text,
    theme::{appear, colors, icon},
};
use gpui::{
    App, Context, Entity, EventEmitter, FontWeight, ScrollStrategy, Subscription, UniformListScrollHandle, Window, div,
    prelude::*, px, uniform_list,
};
use gpui_base::{
    Scrollbar,
    input::{Input, InputEvent, InputState},
};
use std::collections::HashSet;
use zalo_core::Thread;

/// More at once looks like spam to Zalo.
const MOST: usize = 10;

pub enum Done {
    Send(Vec<Thread>),
    Cancel,
}

pub struct Forward {
    model: Entity<Model>,
    /// What is being forwarded, in short.
    what: String,
    query: Entity<InputState>,
    items: Vec<Thread>,
    picked: Vec<Thread>,
    scroll: UniformListScrollHandle,
    _sub: Subscription,
}

impl EventEmitter<Done> for Forward {}

impl Forward {
    pub fn new(model: Entity<Model>, what: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Tìm người hoặc nhóm"));
        query.update(cx, |q, cx| q.focus(window, cx));
        let sub = cx.subscribe(&query, |this, _, e: &InputEvent, cx| match e {
            InputEvent::Change => {
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                this.rebuild(cx);
            }
            // Enter takes the first match, so a name and two presses are enough.
            InputEvent::PressEnter { .. } => {
                if this.query.read(cx).value().trim().is_empty() && !this.picked.is_empty() {
                    cx.emit(Done::Send(this.picked.clone()));
                } else if let Some(t) = this.items.first().copied() {
                    this.toggle(t, cx);
                }
            }
            _ => {}
        });
        let scroll = UniformListScrollHandle::new();
        let mut this = Self { model, what, query, items: vec![], picked: vec![], scroll, _sub: sub };
        this.rebuild(cx);
        this
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = text::fold(self.query.read(cx).value().trim());
        self.items = candidates(self.model.read(cx), &query);
        cx.notify();
    }

    fn toggle(&mut self, t: Thread, cx: &mut Context<Self>) {
        match self.picked.iter().position(|p| *p == t) {
            Some(i) => drop(self.picked.remove(i)),
            None if self.picked.len() < MOST => self.picked.push(t),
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
            .when(!on, |d| d.hover(|s| s.bg(c.hover)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(t, cx)))
            .child(avatar(&pic, &title, 34., &c, window, cx))
            .child(div().flex_1().min_w_0().truncate().child(title))
            .when(on, |d| d.child(icon("check", 18., c.accent)))
            .into_any_element()
    }
}

/// Conversations first, then friends and groups without one. `query` is folded.
fn candidates(m: &Model, query: &str) -> Vec<Thread> {
    let rows = m.rows.iter().map(|r| (r.conv.thread, r.key.as_str()));
    let people = m.friends.iter().chain(&m.groups).map(|p| (p.thread, p.key.as_str()));
    let mut seen = HashSet::new();
    rows.chain(people).filter(|(t, key)| key.contains(query) && seen.insert(*t)).map(|(t, _)| t).collect()
}

impl Render for Forward {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let n = self.picked.len();
        let names = |cx: &App| {
            let m = self.model.read(cx);
            self.picked.iter().map(|t| m.describe(*t).0.to_string()).collect::<Vec<_>>().join(", ")
        };
        let chosen = if n == 0 { format!("Chọn tối đa {MOST} nơi") } else { names(cx) };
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
            .text_size(px(13.5))
            .text_color(c.text)
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Chuyển tiếp"))
            .child(div().truncate().text_color(c.muted).child(self.what.clone()))
            .child(div().h(px(34.)).px_3().flex().items_center().rounded_full().bg(c.bg).child(Input::new(&self.query)))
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
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(c.muted).child(chosen))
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
                            .when(n == 0, |d| d.opacity(0.5))
                            .child(if n > 1 { format!("Gửi ({n})") } else { "Gửi".into() })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.picked.is_empty() {
                                    cx.emit(Done::Send(this.picked.clone()));
                                }
                            })),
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
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Done::Cancel)))
            .child(appear("forward-in", card))
    }
}
