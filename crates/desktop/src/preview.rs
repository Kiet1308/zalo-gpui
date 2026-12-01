//! The first lines of text files, shown with the file. Only the beginning is fetched, when it comes into view.

use crate::{
    code::{self, Lang, Part},
    theme::{Colors, pt, scaled},
};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, Global, HighlightStyle, Hsla, SharedString, StyledText,
    div, linear_color_stop, linear_gradient, prelude::*, px,
};
use std::{collections::HashMap, ops::Range, rc::Rc};
use zalo_core::Engine;

/// Larger files are mostly data.
const LARGEST: u64 = 1 << 20;
const LINES: usize = 8;
/// Characters of a line, which is as wide as the box or wrapped.
const WIDE: usize = 180;
/// The same for prose, whose lines are paragraphs.
const PARAGRAPH: usize = 700;
const LINE: f32 = 17.;
/// Files remembered. Each is a few lines of text.
const KEPT: usize = 80;

pub struct Preview {
    text: SharedString,
    marks: Vec<(Range<usize>, Part)>,
    lang: Lang,
    /// The file goes on.
    more: bool,
}

enum State {
    Loading,
    Ready(Rc<Preview>),
    /// Not text after all, or not to be had.
    Nothing,
}

/// A preview has arrived, so what shows it has another height.
pub struct Loaded(pub String);

pub struct Previews {
    engine: Rc<Engine>,
    map: HashMap<String, (State, u64)>,
    clock: u64,
}

impl EventEmitter<Loaded> for Previews {}

pub struct PreviewsHandle(pub Entity<Previews>);
impl Global for PreviewsHandle {}

pub fn init(engine: Rc<Engine>, cx: &mut App) {
    let e = cx.new(|_| Previews { engine, map: HashMap::new(), clock: 0 });
    cx.set_global(PreviewsHandle(e));
}

/// Whether a file gets a preview.
pub fn wanted(name: &str, size: u64) -> bool {
    (1..=LARGEST).contains(&size) && code::lang(name).is_some()
}

/// The text of bytes that may have been cut anywhere. `None` when they are not text.
fn decode(bytes: &[u8]) -> Option<String> {
    let wide = |pair: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|p| pair(*p)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xff, 0xfe, ..] => Some(wide(u16::from_le_bytes)),
        [0xfe, 0xff, ..] => Some(wide(u16::from_be_bytes)),
        _ => {
            let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
            // No text has these, most other things do.
            if bytes.contains(&0) {
                return None;
            }
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

fn preview(bytes: &[u8], lang: Lang, size: u64) -> Option<Preview> {
    let text = decode(bytes)?;
    let text = text.trim_end_matches('\u{fffd}').replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ");
    let mut more = (bytes.len() as u64) < size;
    let wide = if matches!(lang, Lang::Prose | Lang::Markdown) { PARAGRAPH } else { WIDE };
    let (mut lines, mut room) = (Vec::<String>::new(), PARAGRAPH);
    let body = text.trim_start_matches(['\n', ' ']);
    // The indentation of the first line stays, blank lines before it do not.
    let lead = text[..text.len() - body.len()].rfind('\n').map_or(0, |n| n + 1);
    for line in text[lead..].lines() {
        if lines.len() == LINES || room == 0 {
            more = true;
            break;
        }
        let line = line.trim_end();
        let limit = wide.min(room);
        let mut chars = line.chars().filter(|c| !c.is_control());
        let mut cut: String = chars.by_ref().take(limit).collect();
        if chars.next().is_some() {
            cut.push('…');
        }
        if matches!(lang, Lang::Prose | Lang::Markdown) {
            room -= cut.chars().count().min(room);
        }
        lines.push(cut);
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    let text = lines.join("\n");
    if text.trim().is_empty() {
        return None;
    }
    // Wrapped, it takes more lines than it has.
    more |= matches!(lang, Lang::Prose | Lang::Markdown) && text.chars().count() > 340;
    Some(Preview { marks: code::marks(&text, lang), text: text.into(), lang, more })
}

impl Previews {
    fn get(&mut self, url: &str, name: &str, size: u64, cx: &mut Context<Self>) -> Option<&State> {
        self.clock += 1;
        if !self.map.contains_key(url) {
            let lang = code::lang(name)?;
            self.map.insert(url.to_owned(), (State::Loading, self.clock));
            let rx = self.engine.peek(url.to_owned());
            let key = url.to_owned();
            cx.spawn(async move |this, cx| {
                let found = match rx.await {
                    Ok(Some(bytes)) => cx.background_spawn(async move { preview(&bytes, lang, size) }).await,
                    _ => None,
                };
                this.update(cx, |this, cx| {
                    if let Some(entry) = this.map.get_mut(&key) {
                        entry.0 = found.map_or(State::Nothing, |p| State::Ready(Rc::new(p)));
                    }
                    cx.emit(Loaded(key));
                })
                .ok();
            })
            .detach();
            self.forget();
        }
        let entry = self.map.get_mut(url)?;
        entry.1 = self.clock;
        Some(&entry.0)
    }

    /// Lets go of those not looked at for the longest time.
    fn forget(&mut self) {
        if self.map.len() > KEPT {
            let mut ages: Vec<u64> = self.map.values().map(|e| e.1).collect();
            ages.sort_unstable();
            let limit = ages[ages.len() - KEPT * 3 / 4];
            self.map.retain(|_, e| e.1 >= limit || matches!(e.0, State::Loading));
        }
    }
}

/// Asks again for what could not be had, after the connection is back.
pub fn retry(cx: &mut App) {
    let previews = cx.global::<PreviewsHandle>().0.clone();
    previews.update(cx, |p, _| p.map.retain(|_, e| !matches!(e.0, State::Nothing)));
}

/// The same file under another address, as after sending it.
pub fn alias(from: &str, to: &str, cx: &mut App) {
    let previews = cx.global::<PreviewsHandle>().0.clone();
    previews.update(cx, |p, _| {
        let clock = p.clock;
        if let Some((State::Ready(known), _)) = p.map.get(from) {
            let known = known.clone();
            p.map.insert(to.to_owned(), (State::Ready(known), clock));
        }
    });
}

pub fn color(part: Part, dark: bool) -> HighlightStyle {
    let rgb = match (part, dark) {
        (Part::Comment, false) => 0x6b7683,
        (Part::Comment, true) => 0x8a95a3,
        (Part::Text, false) | (Part::Added, false) => 0x1a7f37,
        (Part::Text, true) | (Part::Added, true) => 0x8ddb8c,
        (Part::Number, false) => 0x9a5b00,
        (Part::Number, true) => 0xf0b56a,
        (Part::Word, false) => 0x9c27b0,
        (Part::Word, true) => 0xd6a6ff,
        (Part::Key, false) | (Part::Heading, false) => 0x0b5cad,
        (Part::Key, true) | (Part::Heading, true) => 0x7cc0ff,
        (Part::Removed, false) => 0xc62828,
        (Part::Removed, true) => 0xff8a80,
    };
    HighlightStyle {
        color: Some(gpui::rgb(rgb).into()),
        font_weight: (part == Part::Heading).then_some(FontWeight::BOLD),
        ..Default::default()
    }
}

/// The box below a file. `None` when there is nothing to show.
pub fn element(url: &str, name: &str, size: u64, c: &Colors, cx: &mut App) -> Option<AnyElement> {
    let previews = cx.global::<PreviewsHandle>().0.clone();
    let shown = previews.update(cx, |p, cx| match p.get(url, name, size, cx)? {
        State::Ready(p) => Some(Some(p.clone())),
        // Holds the place, so little moves when it arrives.
        State::Loading => Some(None),
        State::Nothing => None,
    })?;
    let line = px(scaled(LINE));
    let frame = div()
        .relative()
        .w_full()
        .px_3()
        .py_2()
        .rounded_lg()
        .overflow_hidden()
        .bg(c.panel)
        .border_1()
        .border_color(c.border)
        .font_family("Consolas")
        .text_size(pt(12.))
        .line_height(line)
        .text_color(c.text);
    let Some(p) = shown else {
        let guess = (size as usize / 40).clamp(1, LINES);
        return Some(frame.h(line * guess as f32 + px(18.)).into_any_element());
    };
    let dark = c.text.l > 0.5;
    let marks = p.marks.iter().map(|(r, part)| (r.clone(), color(*part, dark)));
    let text = StyledText::new(p.text.clone()).with_highlights(marks.collect::<Vec<_>>());
    let prose = matches!(p.lang, Lang::Prose | Lang::Markdown | Lang::Log);
    let clear = Hsla { a: 0., ..c.panel };
    Some(
        frame
            .max_h(line * LINES as f32 + px(18.))
            // Lines of code keep to themselves; prose reads better wrapped.
            .when(!prose, |d| d.whitespace_nowrap())
            .child(text)
            .when(p.more, |d| {
                let fade = linear_gradient(180., linear_color_stop(clear, 0.), linear_color_stop(c.panel, 1.));
                d.child(div().absolute().left_0().right_0().bottom_0().h(line * 1.6).bg(fade))
            })
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_small_text_files() {
        assert!(wanted("message.txt", 5000) && wanted("a.json", 1 << 20));
        assert!(!wanted("a.txt", 0) && !wanted("a.txt", 2 << 20) && !wanted("a.pdf", 100));
    }

    #[test]
    fn the_first_lines() {
        let p = preview("\n\n  một\r\n\thai\n\n".as_bytes(), Lang::Prose, 16).unwrap();
        assert_eq!((p.text.as_ref(), p.more), ("  một\n    hai", false));
        let many: String = (0..30).map(|i| format!("dòng {i}\n")).collect();
        let p = preview(many.as_bytes(), Lang::Prose, many.len() as u64).unwrap();
        assert_eq!((p.text.lines().count(), p.more), (LINES, true));
        // Cut in the middle of a character, and of one long line.
        let p = preview("ế".repeat(400).as_bytes()[..601].as_ref(), Lang::Json, 1200).unwrap();
        assert_eq!((p.text.chars().count(), p.text.contains('\u{fffd}'), p.more), (WIDE + 1, false, true));
    }

    #[test]
    fn paragraphs_are_not_cut_like_code() {
        let long = "chữ ".repeat(400);
        let p = preview(long.as_bytes(), Lang::Prose, long.len() as u64).unwrap();
        assert!(p.text.chars().count() > 600 && p.text.ends_with('…'));
    }

    #[test]
    fn what_is_not_text() {
        assert!(preview(b"MZ\x00\x01", Lang::Prose, 4).is_none());
        assert!(preview(b"  \n ", Lang::Prose, 4).is_none());
        let wide: Vec<u8> =
            [0xfeff_u16].into_iter().chain("xin chào".encode_utf16()).flat_map(u16::to_le_bytes).collect();
        assert_eq!(preview(&wide, Lang::Prose, 18).unwrap().text.as_ref(), "xin chào");
    }
}
