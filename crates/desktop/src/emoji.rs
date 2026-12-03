//! Emoji by name, the way Discord writes them: `:sob:` is 😭. The panel draws only the rows in view.

use crate::{
    settings::Settings,
    text,
    theme::{colors, icon, pt, scaled},
    tip::Tip,
};
use emojis::{Emoji, Group, UnicodeVersion};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, Pixels, ScrollStrategy, SharedString, Subscription,
    UniformListScrollHandle, Window, canvas, div, prelude::*, px, uniform_list,
};
use gpui_base::{
    Scrollbar,
    input::{Input, InputEvent, InputState},
};
use std::{cell::Cell, collections::HashSet, rc::Rc, sync::LazyLock};

/// Discord's names that GitHub's list, the one the crate carries, spells otherwise.
const DISCORD: [(&str, &str); 14] = [
    ("slight_smile", "🙂"),
    ("slight_frown", "🙁"),
    ("upside_down", "🙃"),
    ("hugging", "🤗"),
    ("rolling_eyes", "🙄"),
    ("nerd", "🤓"),
    ("clown", "🤡"),
    ("zipper_mouth", "🤐"),
    ("money_mouth", "🤑"),
    ("head_bandage", "🤕"),
    ("thermometer_face", "🤒"),
    ("cowboy", "🤠"),
    ("face_palm", "🤦"),
    ("skull_crossbones", "☠️"),
];

/// What Windows 11 draws: up to Emoji 15.1, without the flags of England, Scotland and Wales. Its font holds
/// 16.0 as well, yet the text system does not find them there and draws boxes.
/// shortcut: Windows 10 draws fewer and shows the newest as boxes; ask DirectWrite per emoji if that matters.
fn drawn(e: &Emoji) -> bool {
    e.unicode_version() <= UnicodeVersion::new(15, 1) && !e.as_str().contains('\u{E007F}')
}

/// `flag_vn` for 🇻🇳, as Discord names flags.
fn flag(e: &Emoji) -> Option<String> {
    let letter = |c: char| (c as u32).checked_sub(0x1F1E6).filter(|n| *n < 26).map(|n| (b'a' + n as u8) as char);
    let code: String = e.as_str().chars().map(letter).collect::<Option<_>>()?;
    (code.len() == 2).then(|| format!("flag_{code}"))
}

/// The names of an emoji, the one to show first, its Unicode name last: `smiling_face_with_tear`.
fn names(e: &'static Emoji) -> impl Iterator<Item = String> {
    let words = text::fold(e.name());
    let words = words.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty());
    let unicode = words.collect::<Vec<_>>().join("_");
    flag(e).into_iter().chain(e.shortcodes().map(str::to_owned)).chain([unicode])
}

/// The name Discord would show.
pub fn name(e: &'static Emoji) -> String {
    names(e).next().unwrap_or_default()
}

/// Every name with its emoji: those Discord uses first, then Unicode's, each in Unicode's order. So `:umbrella:` is
/// ☔ as in Discord, not ☂️, whose Unicode name it also is.
static NAMES: LazyLock<Vec<(String, &'static Emoji)>> = LazyLock::new(|| {
    let all = || emojis::iter().filter(|e| drawn(e));
    let short = all().flat_map(|e| flag(e).into_iter().chain(e.shortcodes().map(str::to_owned)).map(move |n| (n, e)));
    let discord = DISCORD.iter().filter_map(|(n, e)| Some((n.to_string(), emojis::get(e)?)));
    let unicode = all().filter_map(|e| Some((names(e).last()?, e)));
    short.chain(discord).chain(unicode).collect()
});

static GROUPS: LazyLock<Vec<(Group, Vec<&'static Emoji>)>> =
    LazyLock::new(|| Group::iter().map(|g| (g, g.emojis().filter(|e| drawn(e)).collect())).collect());

/// The emoji called `name`, written without its colons.
pub fn get(name: &str) -> Option<&'static Emoji> {
    NAMES.iter().find(|(n, _)| n == name).map(|(_, e)| *e)
}

/// Emoji with the name that matched: the name itself first, then names that start with `query`, then a word in
/// them that does, then, if `loose`, any that hold it. Among equals the ones used last, then Discord's names and
/// Unicode's order, which has faces first: `woo` is 🥴 before 🪵. Words may be split by spaces.
pub fn search(query: &str, recent: &[String], loose: bool) -> Vec<(&'static Emoji, &'static str)> {
    let query = text::fold(query.trim()).replace(' ', "_");
    if query.is_empty() {
        return vec![];
    }
    let word = format!("_{query}");
    let rank = |n: &str| match () {
        _ if n == query => Some(0),
        _ if n.starts_with(&query) => Some(1),
        _ if n.contains(&word) => Some(2),
        _ if loose && n.contains(&query) => Some(3),
        _ => None,
    };
    let used = |e: &Emoji| recent.iter().position(|r| r == e.as_str()).unwrap_or(usize::MAX);
    let mut hits: Vec<_> = NAMES.iter().filter_map(|(n, e)| Some((rank(n)?, used(e), n.as_str(), *e))).collect();
    // Stable: equals keep Unicode's order.
    hits.sort_by_key(|h| (h.0, h.1));
    let mut seen = HashSet::new();
    hits.into_iter().filter(|h| seen.insert(h.3.as_str())).map(|h| (h.3, h.2)).collect()
}

fn title(g: Group) -> &'static str {
    match g {
        Group::SmileysAndEmotion => "Mặt cười và cảm xúc",
        Group::PeopleAndBody => "Con người",
        Group::AnimalsAndNature => "Động vật và thiên nhiên",
        Group::FoodAndDrink => "Đồ ăn và thức uống",
        Group::TravelAndPlaces => "Du lịch và địa điểm",
        Group::Activities => "Hoạt động",
        Group::Objects => "Đồ vật",
        Group::Symbols => "Ký hiệu",
        Group::Flags => "Cờ",
    }
}

fn mark(g: Group) -> &'static str {
    match g {
        Group::SmileysAndEmotion => "😀",
        Group::PeopleAndBody => "👋",
        Group::AnimalsAndNature => "🐱",
        Group::FoodAndDrink => "🍔",
        Group::TravelAndPlaces => "✈️",
        Group::Activities => "⚽",
        Group::Objects => "💡",
        Group::Symbols => "🔣",
        Group::Flags => "🏁",
    }
}

const RECENT: &str = "Dùng gần đây";

enum Row {
    Title(&'static str),
    Cells(Vec<&'static Emoji>),
}

/// An emoji to put in the message.
pub struct Pick(pub &'static str);

pub struct EmojiPanel {
    query: Entity<InputState>,
    /// What was used last when the panel opened. It stays put while the panel is open.
    recent: Vec<&'static Emoji>,
    found: Vec<&'static Emoji>,
    grid: UniformListScrollHandle,
    /// Room for the grid when it was last drawn.
    room: Rc<Cell<Pixels>>,
    _sub: Subscription,
}

impl EventEmitter<Pick> for EmojiPanel {}

impl EmojiPanel {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Tìm emoji, ví dụ: sob, heart, fire"));
        let sub = cx.subscribe(&query, |this, query, e: &InputEvent, cx| match e {
            InputEvent::Change => {
                let recent = &cx.global::<Settings>().emoji;
                this.found = search(&query.read(cx).value(), recent, true).into_iter().map(|(e, _)| e).collect();
                this.grid.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
            // Type a name, Enter, done. Clearing the field leaves `found` as it was.
            InputEvent::PressEnter { .. } => {
                if let Some(e) = this.found.first().filter(|_| this.searching(cx)) {
                    cx.emit(Pick(e.as_str()));
                }
            }
            _ => {}
        });
        let room = Rc::new(Cell::new(px(scaled(36.) * 9.)));
        let grid = UniformListScrollHandle::new();
        Self { query, recent: vec![], found: vec![], grid, room, _sub: sub }
    }

    /// Starts afresh, at the top, with the search field ready.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recent = cx.global::<Settings>().emoji.iter().filter_map(|e| emojis::get(e)).collect();
        self.query.update(cx, |q, cx| {
            q.set_value("", window, cx);
            q.focus(window, cx);
        });
        self.grid.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn searching(&self, cx: &App) -> bool {
        !self.query.read(cx).value().trim().is_empty()
    }

    fn rows(&self, columns: usize, cx: &App) -> Vec<Row> {
        let mut rows = vec![];
        let mut section = |title, list: &[&'static Emoji]| {
            if !list.is_empty() {
                rows.push(Row::Title(title));
                rows.extend(list.chunks(columns).map(|c| Row::Cells(c.to_vec())));
            }
        };
        if self.searching(cx) {
            section("Kết quả", &self.found);
        } else {
            section(RECENT, &self.recent);
            GROUPS.iter().for_each(|(g, list)| section(title(*g), list));
        }
        rows
    }

    fn columns(&self) -> usize {
        ((self.room.get() / px(scaled(36.))) as usize).clamp(1, 40)
    }

    fn jump(&mut self, to: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.searching(cx) {
            self.query.update(cx, |q, cx| q.set_value("", window, cx));
        }
        if let Some(ix) = self.rows(self.columns(), cx).iter().position(|r| matches!(r, Row::Title(t) if *t == to)) {
            self.grid.scroll_to_item(ix, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn cell(&self, e: &'static Emoji, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let s = e.as_str();
        div()
            .id(SharedString::new_static(s))
            .size(px(scaled(36.)))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_size(pt(21.))
            .cursor_pointer()
            .hover(|d| d.bg(c.hover))
            // Made only when shown, so the name is worked out for one emoji at a time.
            .tooltip(move |_, cx| cx.new(|_| Tip(vec![(s.into(), format!(":{}:", name(e)).into())])).into())
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Pick(s))))
            .child(s)
    }

    fn tab(&self, id: &'static str, face: AnyElement, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        div()
            .id(id)
            .size(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .text_size(pt(16.))
            .cursor_pointer()
            .hover(|d| d.bg(c.hover))
            .tooltip(crate::tip::tip(id))
            .on_click(cx.listener(move |this, _, window, cx| this.jump(id, window, cx)))
            .child(face)
    }
}

impl Render for EmojiPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let columns = self.columns();
        let rows = Rc::new(self.rows(columns, cx));
        let (room, me) = (self.room.clone(), cx.entity_id());
        let measure = canvas(
            move |b, _, cx| {
                if room.replace(b.size.width) != b.size.width {
                    App::notify(cx, me);
                }
            },
            |_, _, _, _| {},
        );
        let recent =
            (!self.recent.is_empty()).then(|| self.tab(RECENT, icon("clock", 17., c.muted).into_any_element(), cx));
        let tabs: Vec<_> = GROUPS.iter().map(|(g, _)| self.tab(title(*g), mark(*g).into_any_element(), cx)).collect();
        let empty = rows.is_empty();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .h(px(32.))
                            .flex_1()
                            .min_w_0()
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
                    .children(recent)
                    .children(tabs),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .pt_6()
                        .flex()
                        .justify_center()
                        .text_size(pt(13.))
                        .text_color(c.muted)
                        .child("Không tìm thấy emoji nào"),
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
                            "emoji",
                            rows.len(),
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                let c = colors(cx);
                                // An emoji can be in two rows: used last, and in its group.
                                let row = |i: usize| div().id(i).h(px(scaled(36.))).flex();
                                range
                                    .map(|i| match &rows[i] {
                                        Row::Title(t) => row(i)
                                            .items_end()
                                            .pb_1()
                                            .px_1()
                                            .text_size(pt(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(c.muted)
                                            .child(*t),
                                        Row::Cells(list) => row(i).children(list.iter().map(|e| this.cell(e, cx))),
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.grid)
                        .size_full(),
                    )
                    .child(Scrollbar::vertical(&self.grid)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_as_discord_writes_them() {
        let e = |n| get(n).map(Emoji::as_str);
        assert_eq!(e("woozy_face"), Some("🥴"));
        assert_eq!(e("sob"), Some("😭"));
        assert_eq!(e("+1"), Some("👍"));
        assert_eq!(e("flag_vn"), Some("🇻🇳"));
        assert_eq!(e("slight_smile"), Some("🙂"));
        assert_eq!(e("slightly_smiling_face"), Some("🙂"));
        assert_eq!(e("nope_not_one"), None);
        assert_eq!(e("umbrella"), Some("☔"));
        assert_eq!(e("snowman"), Some("⛄"));
        assert_eq!(e("pencil"), Some("📝"));
        assert_eq!(name(emojis::get("🇻🇳").unwrap()), "flag_vn");
        assert_eq!(name(emojis::get("😭").unwrap()), "sob");
    }

    #[test]
    fn search_puts_the_best_first() {
        let first = |q, recent: &[String]| search(q, recent, false).first().map(|(e, n)| (e.as_str(), *n));
        assert_eq!(first("woo", &[]), Some(("🥴", "woozy_face")));
        assert_eq!(first("so", &[]), Some(("😭", "sob")));
        assert_eq!(first("heart", &[]), Some(("❤️", "heart")));
        // Used last wins among names that match as well.
        assert_eq!(first("hear", &["💗".into()]), Some(("💗", "heartpulse")));
        assert_eq!(first("hear", &["🐱".into()]).map(|h| h.0), first("hear", &[]).map(|h| h.0));
        assert_eq!(first("woozy face", &[]), Some(("🥴", "woozy_face")));
        // Emoticons find nothing in the composer, where Enter would take it.
        for face in ["dd", "pp", "oo", "33", "xd"] {
            assert_eq!(first(face, &[]), None, "{face}");
        }
        assert!(!search("dd", &[], true).is_empty());
        let hits = search("heart", &[], true);
        let unique: HashSet<_> = hits.iter().map(|(e, _)| e.as_str()).collect();
        assert_eq!(unique.len(), hits.len(), "each emoji once");
        assert!(search("", &[], true).is_empty());
        assert!(search("zzzzqq", &[], true).is_empty());
    }

    #[test]
    fn panel_holds_them_all_once() {
        let n: usize = GROUPS.iter().map(|(_, l)| l.len()).sum();
        assert!(n > 1800, "{n}");
        assert!(GROUPS.iter().all(|(_, l)| l.iter().all(|e| drawn(e))));
    }
}
