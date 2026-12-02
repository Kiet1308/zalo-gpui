//! Code inside messages, between lines of three backticks.

use std::ops::Range;

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Text(Range<usize>),
    /// `tag` is the language given, if any.
    Code {
        tag: Range<usize>,
        body: Range<usize>,
    },
}

const FENCE: &str = "```";

/// Characters a language name after a fence is made of.
fn tagged(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '_' | '.')
}

/// The parts of a message that has code in it. Empty when it has none, so most messages cost one search.
pub fn blocks(text: &str) -> Vec<Block> {
    let (mut out, mut at) = (vec![], 0);
    while let Some(open) = text[at..].find(FENCE).map(|n| at + n) {
        let start = open + FENCE.len();
        // One that is not closed is just three characters.
        let Some(close) = text[start..].find(FENCE).map(|n| start + n) else { break };
        let inner = &text[start..close];
        let tag = match inner.split_once('\n') {
            Some((first, _)) if first.trim_end().chars().all(tagged) => start..start + first.trim_end().len(),
            _ => start..start,
        };
        let lead = inner.find('\n').filter(|n| start + n >= tag.end && inner[..*n].trim().len() == tag.len());
        let from = lead.map_or(start, |n| start + n + 1);
        let body = from..from + text[from..close].trim_end().len();
        if text[body.clone()].trim().is_empty() {
            // Nothing between them. A fourth backtick belongs to what comes next.
            at = close;
            if !out.is_empty() {
                continue;
            }
            return vec![];
        }
        push(&mut out, text, at..open);
        out.push(Block::Code { tag, body });
        at = close + FENCE.len();
    }
    if !out.is_empty() {
        push(&mut out, text, at..text.len());
    }
    out
}

/// Code in a message being written, where a fence not closed yet runs to the end.
#[derive(Clone, Debug, PartialEq)]
pub struct Drafted {
    /// The opening fence with the language after it.
    pub open: Range<usize>,
    pub tag: Range<usize>,
    pub body: Range<usize>,
    pub close: Option<Range<usize>>,
}

impl Drafted {
    /// Whether a caret here is in the code, where a new line belongs to it.
    pub fn holds(&self, at: usize) -> bool {
        self.open.end <= at && at <= self.body.end
    }
}

pub fn drafted(text: &str) -> Vec<Drafted> {
    let (mut out, mut at) = (vec![], 0);
    while let Some(open) = text[at..].find(FENCE).map(|n| at + n) {
        let start = open + FENCE.len();
        let line = &text[start..text[start..].find('\n').map_or(text.len(), |n| start + n)];
        let name = line.trim_end();
        let tag = if name.chars().all(tagged) { start..start + name.len() } else { start..start };
        let close = text[start..].find(FENCE).map(|n| start + n..start + n + FENCE.len());
        let body = tag.end..close.as_ref().map_or(text.len(), |c| c.start);
        at = close.as_ref().map_or(text.len(), |c| c.end);
        out.push(Drafted { open: open..tag.end, tag, body, close });
    }
    out
}

/// Text between code, without the line ends next to it.
fn push(out: &mut Vec<Block>, text: &str, r: Range<usize>) {
    let part = &text[r.clone()];
    let start = r.start + (part.len() - part.trim_start_matches(['\n', '\r']).len());
    let end =
        (start..=r.end).rev().find(|e| text.is_char_boundary(*e) && !text[start..*e].ends_with(['\n', '\r', ' ']));
    let r = start..end.unwrap_or(start);
    if !r.is_empty() {
        out.push(Block::Text(r));
    }
}

/// A message without the marks around code, for one line of a list.
pub fn plain(text: &str) -> String {
    let parts = blocks(text);
    if parts.is_empty() {
        return text.to_owned();
    }
    let parts = parts.into_iter().map(|b| match b {
        Block::Text(r) => &text[r],
        Block::Code { body, .. } => text[body].trim_start(),
    });
    parts.collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(text: &str) -> Vec<(&str, &str)> {
        let part = |b| match b {
            Block::Text(r) => ("", &text[r]),
            Block::Code { tag, body } => (if tag.is_empty() { "-" } else { &text[tag] }, &text[body]),
        };
        blocks(text).into_iter().map(part).collect()
    }

    #[test]
    fn code_is_found() {
        assert_eq!(
            seen("Ví dụ\n```lua\nprint(\"hi\")\n```\nhết"),
            [("", "Ví dụ"), ("lua", "print(\"hi\")"), ("", "hết")]
        );
        // Indentation stays, also on the first line.
        assert_eq!(seen("```\n  a\n    b\n```"), [("-", "  a\n    b")]);
        assert_eq!(seen("```x = 1```"), [("-", "x = 1")]);
        assert_eq!(seen("```c++\nint a;```"), [("c++", "int a;")]);
        assert_eq!(seen("```hai từ\nb```"), [("-", "hai từ\nb")]);
        assert_eq!(seen("```js\na``` và ```py\nb```"), [("js", "a"), ("", " và"), ("py", "b")]);
        assert_eq!(seen("```js\r\na\r\n```"), [("js", "a")]);
    }

    #[test]
    fn what_is_not_code() {
        for none in ["", "không", "`một`", "```", "```lua\nchưa đóng", "``````", "``` ```", "a ``` b"] {
            assert!(blocks(none).is_empty(), "{none:?}");
        }
    }

    #[test]
    fn a_list_shows_it_without_marks() {
        assert_eq!(plain("xem ```lua\n  print(1)\n``` nhé"), "xem print(1)  nhé");
        assert_eq!(plain("bình thường"), "bình thường");
    }

    #[test]
    fn code_being_written() {
        let text = "xem ```lua\nlocal a\n``` và ```py\nx";
        let d = drafted(text);
        assert_eq!(d.len(), 2);
        let part = |r: &Range<usize>| &text[r.clone()];
        assert_eq!((part(&d[0].open), part(&d[0].tag), part(&d[0].body)), ("```lua", "lua", "\nlocal a\n"));
        assert_eq!((part(&d[1].tag), part(&d[1].body), d[1].close.clone()), ("py", "\nx", None));
        assert!(!d[0].holds(4) && d[0].holds(10) && d[0].holds(19) && !d[0].holds(22) && d[1].holds(text.len()));
        // Words after a fence are code, not a language.
        let d = drafted("```x = 1```");
        assert_eq!((d[0].tag.clone(), d[0].body.clone(), d[0].close.clone()), (3..3, 3..8, Some(8..11)));
        assert!(drafted("không").is_empty());
        for odd in ["```", "``````", "````ế", "ế```\r\n```ế`"] {
            for d in drafted(odd) {
                assert!(odd.get(d.open).is_some() && odd.get(d.body).is_some(), "{odd:?}");
            }
        }
    }

    #[test]
    fn nothing_breaks_it() {
        for odd in ["```ế```", "```\n\n```a```", "````a````", "```a\n```b```c```", "ế```\n```ế", "```\r```"] {
            for b in blocks(odd) {
                let (Block::Text(r) | Block::Code { body: r, .. }) = b;
                assert!(odd.get(r).is_some_and(|s| !s.is_empty()), "{odd:?}");
            }
        }
    }
}
