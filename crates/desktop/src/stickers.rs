//! All sticker packs, what was used last, and a search. Only what is in view is loaded.

use crate::{
    images,
    model::{Changed, Model},
    text,
    theme::{colors, icon, pt},
    tip::tip,
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, ObjectFit, Pixels, ScrollStrategy, SharedString,
    Subscription, Task, UniformListScrollHandle, Window, canvas, div, img, prelude::*, px, uniform_list,
};
use gpui_base::{
    Scrollbar,
    input::{Input, InputEvent, InputState},
};
use std::{cell::Cell, rc::Rc, time::Duration};
use zalo_core::{Cmd, Sticker};

/// Pack 0 holds what was used last.
pub const RECENT: u64 = 0;
const CELL: f32 = 84.;
const RAIL: f32 = 56.;
/// As high as it needs, unless the window is small.
pub fn height(window: &Window) -> Pixels {
    (window.viewport_size().height * 0.45).min(px(320.))
}

/// A sticker to send.
pub struct Pick(pub Sticker);

pub struct StickerPanel {
    model: Entity<Model>,
    query: Entity<InputState>,
    pack: u64,
    /// The one under the mouse, which moves.
    hovered: Option<u64>,
    rail: UniformListScrollHandle,
    grid: UniformListScrollHandle,
    wait: Option<Task<()>>,
    /// Room for the grid when it was last drawn.
    room: Rc<Cell<Pixels>>,
    _subs: [Subscription; 2],
}

impl EventEmitter<Pick> for StickerPanel {}

impl StickerPanel {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Tìm nhãn dán, ví dụ: vui, chào"));
        let subs = [
            cx.subscribe(&query, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    this.typed(cx);
                }
            }),
            cx.subscribe(&model, |this, model, e: &Changed, cx| {
                if matches!(e, Changed::Stickers) {
                    // Nothing used yet: the first pack is a better start.
                    let m = model.read(cx);
                    if this.pack == RECENT
                        && m.packs.get(&RECENT).is_some_and(|p| p.is_empty())
                        && let Some(first) = m.pack_list.first()
                    {
                        this.pack = first.id;
                        m.send(Cmd::Pack(first.id));
                    }
                    cx.notify();
                }
            }),
        ];
        model.read(cx).send(Cmd::Packs);
        let (rail, grid) = (UniformListScrollHandle::new(), UniformListScrollHandle::new());
        Self {
            model,
            query,
            pack: RECENT,
            hovered: None,
            rail,
            grid,
            wait: None,
            room: Rc::new(Cell::new(px(CELL * 6.))),
            _subs: subs,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |q, cx| q.focus(window, cx));
    }

    fn searching(&self, cx: &Context<Self>) -> bool {
        !self.query.read(cx).value().trim().is_empty()
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().trim().to_owned();
        self.grid.scroll_to_item(0, ScrollStrategy::Top);
        self.rail.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
        self.wait = (!query.is_empty()).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                this.update(cx, |this, cx| this.model.read(cx).send(Cmd::Stickers(query))).ok();
            })
        });
    }

    fn open(&mut self, pack: u64, cx: &mut Context<Self>) {
        self.pack = pack;
        self.grid.scroll_to_item(0, ScrollStrategy::Top);
        self.model.read(cx).send(Cmd::Pack(pack));
        cx.notify();
    }

    /// Packs whose name matches; all without a query.
    fn packs(&self, cx: &Context<Self>) -> Vec<usize> {
        let query = text::fold(self.query.read(cx).value().trim());
        let list = &self.model.read(cx).pack_list;
        (0..list.len()).filter(|i| query.is_empty() || text::fold(&list[*i].name).contains(&query)).collect()
    }

    fn cell(&self, s: &Sticker, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let id = s.id;
        let still = images::get(&s.url, 76., window, cx);
        let pic = match self.hovered == Some(id) {
            true => images::film(&zalo_core::packs::frames(id), 76., window, cx).or(still),
            false => still,
        };
        let s = s.clone();
        div()
            .id(("sticker", id as usize))
            .size(px(CELL))
            .flex_none()
            .p_1()
            .rounded_md()
            .cursor_pointer()
            .hover(|d| d.bg(c.hover))
            .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                if *on {
                    this.hovered = Some(id);
                } else if this.hovered == Some(id) {
                    this.hovered = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Pick(s.clone()))))
            .when_some(pic, |d, p| d.child(img(p).size_full().object_fit(ObjectFit::Contain)))
            .into_any_element()
    }

    fn rail_row(&self, name: Option<usize>, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let known = name.and_then(|i| self.model.read(cx).pack_list.get(i).cloned());
        let id = known.as_ref().map_or(RECENT, |p| p.id);
        let on = self.pack == id && !self.searching(cx);
        let pic = known.as_ref().and_then(|p| images::get(&p.icon, 34., window, cx));
        let title: SharedString = known.map_or("Đã dùng gần đây".into(), |p| p.name.into());
        div()
            .h(px(46.))
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id(("pack", id as usize))
                    .size(px(42.))
                    .p_1()
                    .rounded_lg()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .when(on, |d| d.bg(c.selected))
                    .when(!on, |d| d.hover(|s| s.bg(c.hover)))
                    .tooltip(tip(title.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.query.update(cx, |q, cx| q.set_value("", window, cx));
                        this.open(id, cx);
                    }))
                    .map(|d| match (id, pic) {
                        (RECENT, _) => d.child(icon("clock", 22., c.muted)),
                        (_, Some(p)) => d.child(img(p).size_full().object_fit(ObjectFit::Contain)),
                        _ => d.text_size(pt(11.)).text_color(c.muted).child(text::initials(&title)),
                    }),
            )
            .into_any_element()
    }
}

impl Render for StickerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let searching = self.searching(cx);
        let m = self.model.read(cx);
        let query = self.query.read(cx).value();
        let shown: Option<&Vec<Sticker>> = match searching {
            true => m.found_stickers.as_ref().filter(|f| f.0 == query.trim()).map(|f| &f.1),
            false => m.packs.get(&self.pack),
        };
        let title: SharedString = match (searching, self.pack) {
            (true, _) => "Kết quả tìm".into(),
            (false, RECENT) => "Đã dùng gần đây".into(),
            (false, id) => {
                m.pack_list.iter().find(|p| p.id == id).map_or(SharedString::default(), |p| p.name.clone().into())
            }
        };
        let empty = match shown {
            None => Some("Đang tải…"),
            Some(list) if list.is_empty() && searching => Some("Không tìm thấy nhãn dán nào"),
            Some(list) if list.is_empty() => Some("Chưa có gì ở đây"),
            Some(_) => None,
        };
        let count = shown.map_or(0, Vec::len);
        let packs = self.packs(cx);
        let columns = ((self.room.get() / px(CELL)) as usize).clamp(1, 16);
        let (room, me) = (self.room.clone(), cx.entity_id());
        let measure = canvas(
            move |b, _, cx| {
                if room.replace(b.size.width) != b.size.width {
                    App::notify(cx, me);
                }
            },
            |_, _, _, _| {},
        );
        let recent = !searching;
        let rail = packs.len() + recent as usize;
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_md()
                    .bg(c.bg)
                    .text_size(pt(13.))
                    .child(icon("search", 15., c.muted))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.query))),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap_2()
                    .child(
                        div()
                            .w(px(RAIL))
                            .h_full()
                            .flex_none()
                            .relative()
                            .border_r_1()
                            .border_color(c.border)
                            .child(
                                uniform_list(
                                    "packs",
                                    rail,
                                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                                        let packs = this.packs(cx);
                                        range
                                            .map(|i| {
                                                let at = match recent {
                                                    true => i.checked_sub(1).and_then(|i| packs.get(i).copied()),
                                                    false => packs.get(i).copied(),
                                                };
                                                this.rail_row(at, window, cx)
                                            })
                                            .collect::<Vec<_>>()
                                    }),
                                )
                                .track_scroll(&self.rail)
                                .size_full(),
                            )
                            .child(Scrollbar::vertical(&self.rail)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(pt(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(c.muted)
                                    .child(title),
                            )
                            .when_some(empty, |d, text| {
                                d.child(
                                    div()
                                        .pt_6()
                                        .flex()
                                        .justify_center()
                                        .text_size(pt(13.))
                                        .text_color(c.muted)
                                        .child(text),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .relative()
                                    .child(measure.absolute().size_full())
                                    .child(
                                        uniform_list(
                                            "stickers",
                                            count.div_ceil(columns),
                                            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                                                let m = this.model.read(cx);
                                                let list = match this.searching(cx) {
                                                    true => m.found_stickers.as_ref().map(|f| &f.1),
                                                    false => m.packs.get(&this.pack),
                                                };
                                                let list = list.map(Vec::as_slice).unwrap_or_default();
                                                let rows: Vec<Vec<Sticker>> = range
                                                    .map(|r| {
                                                        let from = (r * columns).min(list.len());
                                                        list[from..(from + columns).min(list.len())].to_vec()
                                                    })
                                                    .collect();
                                                rows.into_iter()
                                                    .map(|row| {
                                                        let cells: Vec<_> =
                                                            row.iter().map(|s| this.cell(s, window, cx)).collect();
                                                        div().h(px(CELL)).flex().children(cells)
                                                    })
                                                    .collect::<Vec<_>>()
                                            }),
                                        )
                                        .track_scroll(&self.grid)
                                        .size_full(),
                                    )
                                    .child(Scrollbar::vertical(&self.grid)),
                            ),
                    ),
            )
    }
}
