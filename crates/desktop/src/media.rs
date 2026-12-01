//! Photos, files and links of one conversation. A cached view of its own that only loads what is scrolled to.

use crate::{
    images,
    model::{Changed, Model},
    player::Film,
    text,
    theme::{colors, icon, pt},
};
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, ObjectFit, UniformListScrollHandle, Window, div, img,
    prelude::*, px, uniform_list,
};
use gpui_base::Scrollbar;
use zalo_core::{Body, Cmd, Media, Message, Thread};

const COLUMNS: usize = 3;
const CELL: f32 = 80.;
const GAP: f32 = 4.;

/// Photos for the viewer, and which one to start with.
pub struct Show(pub Vec<(String, u32, u32)>, pub usize);

#[derive(Default)]
struct List {
    items: Vec<Message>,
    asked: bool,
    end: bool,
}

pub struct MediaPanel {
    model: Entity<Model>,
    thread: Thread,
    tab: Media,
    lists: [List; 3],
    scroll: UniformListScrollHandle,
}

impl EventEmitter<Show> for MediaPanel {}
impl EventEmitter<Film> for MediaPanel {}

impl MediaPanel {
    pub fn new(model: Entity<Model>, thread: Thread, cx: &mut Context<Self>) -> Self {
        let scroll = UniformListScrollHandle::new();
        cx.subscribe(&model, |_, _, e: &Changed, cx| {
            if matches!(e, Changed::Transfers) {
                cx.notify();
            }
        })
        .detach();
        let mut this = Self { model, thread, tab: Media::Photos, lists: Default::default(), scroll };
        this.more(cx);
        this
    }

    fn list(&self) -> &List {
        &self.lists[self.tab as usize]
    }

    fn more(&mut self, cx: &mut Context<Self>) {
        let list = &mut self.lists[self.tab as usize];
        if list.asked || list.end {
            return;
        }
        list.asked = true;
        let before = list.items.last().map(|m| (m.ts, m.id));
        self.model.read(cx).send(Cmd::Media(self.thread, self.tab, before));
    }

    pub fn add(&mut self, what: Media, msgs: Vec<Message>, end: bool, cx: &mut Context<Self>) {
        let list = &mut self.lists[what as usize];
        (list.asked, list.end) = (false, end);
        list.items.extend(msgs);
        cx.notify();
    }

    fn rows(&self) -> usize {
        let n = self.list().items.len();
        if self.tab == Media::Photos { n.div_ceil(COLUMNS) } else { n }
    }

    /// Opens the viewer on a photo.
    fn show(&self, id: u64, cx: &mut Context<Self>) {
        // The viewer goes forward in time, the list here goes back.
        let photos = self.list().items.iter().rev().filter_map(|m| match &m.body {
            Body::Photo { url, thumb, w, h, .. } => {
                Some((m.id, (if url.is_empty() { thumb } else { url }.clone(), *w, *h)))
            }
            _ => None,
        });
        let photos: Vec<_> = photos.collect();
        if let Some(at) = photos.iter().position(|p| p.0 == id) {
            cx.emit(Show(photos.into_iter().map(|p| p.1).collect(), at));
        }
    }

    fn cell(&self, m: &Message, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let (src, video) = match &m.body {
            Body::Photo { url, thumb, .. } => (if thumb.is_empty() { url } else { thumb }.clone(), None),
            Body::Video { url, thumb, w, h, .. } => {
                let name = format!("Video, {}", text::day_label(m.ts));
                let film = Film { url: url.clone(), thumb: thumb.clone(), name, w: *w, h: *h };
                (thumb.clone(), Some(film))
            }
            _ => return div().into_any_element(),
        };
        let pic = images::get(&src, CELL, window, cx);
        let id = m.id;
        let film = video.is_some();
        div()
            .id(("cell", id as usize))
            .relative()
            .size(px(CELL))
            .flex_none()
            .rounded_md()
            .overflow_hidden()
            .bg(c.border)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| match &video {
                Some(film) => cx.emit(film.clone()),
                None => this.show(id, cx),
            }))
            .when_some(pic, |d, i| d.child(img(i).size_full().object_fit(ObjectFit::Cover)))
            .when(film, |d| {
                let mark = div().size(px(26.)).rounded_full().bg(c.shade).flex().items_center().justify_center();
                let mark = mark.child(icon("play", 13., gpui::white()));
                d.child(div().absolute().inset_0().flex().items_center().justify_center().child(mark))
            })
            .into_any_element()
    }

    fn row(&self, ix: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let items = &self.list().items;
        if self.tab == Media::Photos {
            let from = ix * COLUMNS;
            let cells: Vec<_> =
                items[from..(from + COLUMNS).min(items.len())].iter().map(|m| self.cell(m, window, cx)).collect();
            return div().h(px(CELL + GAP)).px_2().flex().gap(px(GAP)).children(cells).into_any_element();
        }
        let Some(m) = items.get(ix) else { return div().into_any_element() };
        let day = text::day_label(m.ts);
        let (name, title, sub) = match &m.body {
            Body::File { name, size, url } => {
                let about = match self.model.read(cx).transfers.get(url) {
                    Some(t) => t.describe().to_string(),
                    None => format!("{} · {day}", text::size(*size)),
                };
                ("file", name.clone(), about)
            }
            Body::Link { title, url, .. } => ("link", if title.is_empty() { url } else { title }.clone(), day),
            Body::Text { text } => {
                let first = text::links(text).into_iter().next().map(|r| text[r].to_owned());
                ("link", first.unwrap_or_else(|| text.clone()), day)
            }
            _ => return div().h(px(54.)).into_any_element(),
        };
        let body = m.body.clone();
        div()
            .id(ix)
            .h(px(54.))
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .hover(|s| s.bg(c.hover))
            .on_click(cx.listener(move |this, _, _, cx| match &body {
                Body::File { url, name, .. } => this.model.update(cx, |m, cx| m.open_file(url, name, false, cx)),
                Body::Link { url, .. } => crate::timeline::open_link(url, cx),
                Body::Text { text } => {
                    if let Some(r) = text::links(text).into_iter().next() {
                        crate::timeline::open_link(&text[r], cx);
                    }
                }
                _ => {}
            }))
            .child(icon(name, 20., c.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_size(pt(13.)).child(title))
                    .child(div().truncate().text_size(pt(11.5)).text_color(c.muted).child(sub)),
            )
            .into_any_element()
    }
}

impl Render for MediaPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let tabs = [("Ảnh, video", Media::Photos), ("Tệp", Media::Files), ("Liên kết", Media::Links)];
        let tabs = tabs.map(|(label, tab)| {
            let on = self.tab == tab;
            div()
                .id(label)
                .px_3()
                .py(px(4.))
                .rounded_full()
                .cursor_pointer()
                .when(on, |d| d.bg(c.selected).text_color(c.accent).font_weight(FontWeight::MEDIUM))
                .when(!on, |d| d.text_color(c.muted).hover(|s| s.bg(c.hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    this.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
                    this.more(cx);
                    cx.notify();
                }))
                .child(label)
        });
        let rows = self.rows();
        let empty = (rows == 0).then(|| if self.list().end { "Chưa có gì ở đây" } else { "Đang tải…" });
        div()
            .size_full()
            .bg(c.panel)
            .border_l_1()
            .border_color(c.border)
            .flex()
            .flex_col()
            .child(div().p_2().flex().gap_1().text_size(pt(12.)).children(tabs))
            .when_some(empty, |d, text| {
                d.child(div().pt_6().flex().justify_center().text_size(pt(13.)).text_color(c.muted).child(text))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        uniform_list(
                            "media",
                            rows,
                            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                                if range.end + 8 >= rows {
                                    this.more(cx);
                                }
                                range.map(|ix| this.row(ix, window, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .child(Scrollbar::vertical(&self.scroll)),
            )
    }
}
