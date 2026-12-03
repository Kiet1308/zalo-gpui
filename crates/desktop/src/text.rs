//! Small text helpers: search folding, link detection and time labels.

use chrono::{DateTime, Datelike, FixedOffset, Local, Offset, TimeZone, Utc};
use std::{cell::Cell, ops::Range};

pub use zalo_core::fold;
use zalo_core::fold_char;

/// Where `query` (already folded) occurs in `text`, ignoring case and marks.
pub fn find_folded(text: &str, query: &str) -> Option<Range<usize>> {
    if query.is_empty() {
        return None;
    }
    // Folded characters with the byte range of the original they came from.
    let chars: Vec<(char, usize, usize)> = text
        .char_indices()
        .flat_map(|(i, c)| c.to_lowercase().filter_map(fold_char).map(move |f| (f, i, i + c.len_utf8())))
        .collect();
    let query: Vec<char> = query.chars().collect();
    let at = chars.windows(query.len()).position(|w| w.iter().map(|x| x.0).eq(query.iter().copied()))?;
    Some(chars[at].1..chars[at + query.len() - 1].2)
}

/// Byte ranges of web links.
pub fn links(s: &str) -> Vec<Range<usize>> {
    let mut out = vec![];
    let mut at = 0;
    for word in s.split_inclusive(char::is_whitespace) {
        let start = at;
        at += word.len();
        let found = ["https://", "http://", "www."].iter().filter_map(|p| word.find(p)).min();
        let Some(offset) = found else { continue };
        let link = word[offset..].trim_end().trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '"', '\'', '>']);
        // A bare scheme is not a link.
        if link.len() > 10 {
            out.push(start + offset..start + offset + link.len());
        }
    }
    out
}

pub fn href(link: &str) -> String {
    if link.starts_with("www.") { format!("https://{link}") } else { link.to_owned() }
}

/// Local time of a timestamp. Asking the system for the offset is slow and neighbouring messages share it,
/// so the last answer is kept per quarter hour, the finest step at which time zones change.
fn local(ms: i64) -> DateTime<FixedOffset> {
    const QUARTER: i64 = 15 * 60_000;
    thread_local!(static LAST: Cell<Option<(i64, FixedOffset)>> = const { Cell::new(None) });
    let utc = Utc.timestamp_millis_opt(ms).single().unwrap_or_else(Utc::now);
    let slot = ms.div_euclid(QUARTER);
    let offset = match LAST.get() {
        Some((s, o)) if s == slot => o,
        _ => {
            let o = Local.offset_from_utc_datetime(&utc.naive_utc()).fix();
            LAST.set(Some((slot, o)));
            o
        }
    };
    utc.with_timezone(&offset)
}

pub fn clock(ms: i64) -> String {
    local(ms).format("%H:%M").to_string()
}

/// Local calendar day, comparable across messages.
pub fn day_number(ms: i64) -> i32 {
    local(ms).num_days_from_ce()
}

fn weekday(d: &DateTime<FixedOffset>) -> &'static str {
    ["T2", "T3", "T4", "T5", "T6", "T7", "CN"][d.weekday().num_days_from_monday() as usize]
}

/// Label for the conversation list.
pub fn short_time(ms: i64) -> String {
    if ms == 0 {
        return String::new();
    }
    let (d, now) = (local(ms), Local::now());
    let days = (now.date_naive() - d.date_naive()).num_days();
    match days {
        ..=0 => d.format("%H:%M").to_string(),
        1 => "Hôm qua".into(),
        2..=6 => weekday(&d).into(),
        _ if d.year() == now.year() => d.format("%d/%m").to_string(),
        _ => d.format("%d/%m/%y").to_string(),
    }
}

/// Separator between days in a chat.
pub fn day_label(ms: i64) -> String {
    let (d, now) = (local(ms), Local::now());
    match (now.date_naive() - d.date_naive()).num_days() {
        0 => "Hôm nay".into(),
        1 => "Hôm qua".into(),
        _ => format!("{} {}", weekday(&d), d.format("%d/%m/%Y")),
    }
}

pub fn last_seen(ms: i64) -> String {
    let mins = (Utc::now() - local(ms).to_utc()).num_minutes();
    match mins {
        _ if ms <= 0 => String::new(),
        ..=1 => "Vừa mới truy cập".into(),
        2..=59 => format!("Truy cập {mins} phút trước"),
        60..=1439 => format!("Truy cập {} giờ trước", mins / 60),
        _ => format!("Truy cập {} ngày trước", mins / 1440),
    }
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.0} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.),
    }
}

pub fn initials(name: &str) -> String {
    let mut words = name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric()));
    let first = words.next();
    let last = words.next_back();
    first.into_iter().chain(last).flat_map(char::to_uppercase).collect()
}

/// The text from shortly before its first match on, so the match is in view.
pub fn excerpt(text: &str, query: &str) -> String {
    let text = text.replace('\n', " ");
    let at = find_folded(&text, &fold(query)).map_or(0, |r| r.start);
    let before = text[..at].chars().count();
    if before <= 20 {
        return text;
    }
    format!("…{}", text.chars().skip(before - 12).collect::<String>())
}

/// Name for a saved photo, with the kind its address tells.
pub fn photo_name(url: &str, id: u64) -> String {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let ext = path.rsplit('.').next().unwrap_or_default().to_lowercase();
    // JPEG XL is fetched as JPEG.
    let ext = if ["png", "gif", "webp"].contains(&ext.as_str()) { &ext } else { "jpg" };
    format!("zalo-{id}.{ext}")
}

/// `1:05`
pub fn minutes(d: std::time::Duration) -> String {
    let secs = (d.as_millis() as f64 / 1000.).round() as u64;
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Length as the server counts it.
pub fn length(s: &str) -> usize {
    s.encode_utf16().count()
}

/// File name for text sent as a file. An empty name or a missing extension gets the usual one.
pub fn file_name(typed: &str) -> String {
    let typed = typed.trim();
    let (stem, ext) = match typed.rsplit_once('.') {
        Some((stem, ext)) if !ext.trim().is_empty() => (stem.trim(), ext.trim()),
        _ => (typed.trim_end_matches('.'), "txt"),
    };
    let stem = if stem.is_empty() { "message" } else { stem };
    zalo_core::engine::safe_name(&format!("{stem}.{ext}"))
}

/// The `@name` the text ends with: where the `@` is and what follows it.
pub fn mention_query(before_cursor: &str) -> Option<(usize, &str)> {
    let at = before_cursor.rfind('@')?;
    let query = &before_cursor[at + 1..];
    let starts_word = before_cursor[..at].chars().next_back().is_none_or(char::is_whitespace);
    let plausible = query.chars().count() <= 24 && !query.contains(['\n', '@']) && query.split(' ').count() <= 3;
    (starts_word && plausible && !query.ends_with(' ')).then_some((at, query))
}

/// The `:name` the text ends with, from two letters on as Discord does: where the colon is and what follows.
pub fn emoji_query(before_cursor: &str) -> Option<(usize, &str)> {
    let at = before_cursor.rfind(':')?;
    let query = &before_cursor[at + 1..];
    let named = query.len() >= 2 && query.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'));
    (named && colon_starts(before_cursor, at)).then_some((at, query))
}

/// A `:name:` that was just closed: where its first colon is, and the name.
pub fn emoji_typed(before_cursor: &str) -> Option<(usize, &str)> {
    let open = before_cursor.strip_suffix(':')?;
    let at = open.rfind(':')?;
    let name = &open[at + 1..];
    (!name.is_empty() && colon_starts(open, at)).then_some((at, name))
}

/// Not inside a word, a time or a path, like `a:b`, `10:30` or `Vec::new`.
fn colon_starts(s: &str, at: usize) -> bool {
    s[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric() && c != ':')
}

/// Whether `new` is `old` with one `:` typed just before the caret. Only that turns a `:name:` into its emoji, so
/// undoing it, pasting or deleting leave the text as it is.
pub fn typed_colon(old: &str, new: &str, caret: usize) -> bool {
    let Some(before) = caret.checked_sub(1) else { return false };
    new.len() == old.len() + 1
        && new.get(before..caret) == Some(":")
        && new.get(..before) == old.get(..before)
        && new.get(caret..) == old.get(before..)
}

/// `@Name` mentions as (user, position, length) in UTF-16 units, which is what the server counts in.
pub fn mentions(text: &str, people: &[(u64, String)]) -> Vec<(u64, usize, usize)> {
    let mut out = vec![];
    for (i, _) in text.match_indices('@') {
        let rest = &text[i + 1..];
        let hit =
            people.iter().filter(|(_, n)| !n.is_empty() && rest.starts_with(n.as_str())).max_by_key(|(_, n)| n.len());
        if let Some((id, name)) = hit {
            out.push((*id, text[..i].encode_utf16().count(), name.encode_utf16().count() + 1));
        }
    }
    out
}

/// Seconds until the next eight in the morning.
pub fn until_eight() -> i64 {
    use chrono::{Duration, Local, NaiveTime};
    let now = Local::now().naive_local();
    let eight = NaiveTime::from_hms_opt(8, 0, 0).unwrap_or_default();
    let day = if now.time() < eight { now.date() } else { now.date() + Duration::days(1) };
    (day.and_time(eight) - now).num_seconds().max(60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding() {
        assert_eq!(fold("Đặng Thị HƯỜNG"), "dang thi huong");
        assert_eq!(fold("Nguye\u{302}\u{303}n"), "nguyen");
    }

    #[test]
    fn folded_search_points_into_the_original() {
        let s = "Chị Đặng Hường";
        assert_eq!(&s[find_folded(s, "dang").unwrap()], "Đặng");
        assert_eq!(&s[find_folded(s, "huo").unwrap()], "Hườ");
        assert_eq!(find_folded(s, "zz"), None);
        assert_eq!(find_folded(s, ""), None);
        assert_eq!(find_folded("a", "abc"), None);
    }

    #[test]
    fn link_ranges() {
        let s = "xem https://a.vn/x?y=1, hoặc (www.example.com). http:// thôi";
        let got: Vec<_> = links(s).into_iter().map(|r| &s[r]).collect();
        assert_eq!(got, ["https://a.vn/x?y=1", "www.example.com"]);
        assert_eq!(href("www.example.com"), "https://www.example.com");
        assert!(links("không có gì").is_empty());
    }

    #[test]
    fn lengths_of_recordings() {
        let t = |ms| minutes(std::time::Duration::from_millis(ms));
        assert_eq!((t(0), t(65_400), t(59_600)), ("0:00".into(), "1:05".into(), "1:00".into()));
    }

    #[test]
    fn photo_names() {
        assert_eq!(photo_name("https://a/b/c.PNG?x=1.gif", 5), "zalo-5.png");
        assert_eq!(photo_name("https://a/jxl/c.jxl", 5), "zalo-5.jpg");
        assert_eq!(photo_name("https://a/b", 5), "zalo-5.jpg");
    }

    #[test]
    fn excerpts_show_the_match() {
        assert_eq!(excerpt("ngắn\ngọn", "gọn"), "ngắn gọn");
        let long = format!("{} tài liệu cuối", "chữ ".repeat(30));
        let cut = excerpt(&long, "LIEU");
        assert!(cut.starts_with('…') && cut.contains("tài liệu cuối") && cut.chars().count() < 40, "{cut}");
        assert_eq!(excerpt("không có", "xyz"), "không có");
    }

    #[test]
    fn names_for_text_files() {
        assert_eq!(file_name(""), "message.txt");
        assert_eq!(file_name("  ghi chú  "), "ghi chú.txt");
        assert_eq!(file_name("main.rs"), "main.rs");
        assert_eq!(file_name(".rs"), "message.rs");
        assert_eq!(file_name("a."), "a.txt");
        assert_eq!(file_name("a.b.json"), "a.b.json");
        assert_eq!(file_name("..\\x.txt"), "_x.txt");
        assert_eq!(length("a😀"), 3);
    }

    #[test]
    fn mention_being_typed() {
        assert_eq!(mention_query("chào @ng"), Some((6, "ng")));
        assert_eq!(mention_query("@"), Some((0, "")));
        assert_eq!(mention_query("@an bì"), Some((0, "an bì")));
        assert_eq!(mention_query("a@b"), None);
        assert_eq!(mention_query("@an "), None);
        assert_eq!(mention_query("@an\nx"), None);
        assert_eq!(mention_query("không có"), None);
    }

    #[test]
    fn emoji_being_typed() {
        assert_eq!(emoji_query("hi :woo"), Some((3, "woo")));
        assert_eq!(emoji_query("😭:jo"), Some((4, "jo")));
        assert_eq!(emoji_query(":+1"), Some((0, "+1")));
        assert_eq!(emoji_query(":w"), None);
        assert_eq!(emoji_query("10:30"), None);
        assert_eq!(emoji_query("a:bc"), None);
        assert_eq!(emoji_query(":so b"), None);
        assert_eq!(emoji_query("http://x"), None);
        assert_eq!(emoji_typed("ok :sob:"), Some((3, "sob")));
        assert_eq!(emoji_typed(":x:"), Some((0, "x")));
        assert_eq!(emoji_typed("::"), None);
        assert_eq!(emoji_typed("a:sob:"), None);
        assert_eq!(emoji_typed("lúc 10:30:"), None);
        assert_eq!(emoji_typed("Vec::new:"), None);
        assert_eq!(emoji_query("Vec::ne"), None);
        assert_eq!(emoji_typed("a::b:"), None);
    }

    #[test]
    fn only_a_typed_colon_closes_a_name() {
        assert!(typed_colon("hi :sob", "hi :sob:", 8));
        assert!(typed_colon("😭 :sob x", "😭 :sob: x", 10));
        assert!(typed_colon("ạ", "ạ:", 4));
        // Undoing 😭 back to `:sob:`, pasting, deleting.
        assert!(!typed_colon("hi 😭", "hi :sob:", 8));
        assert!(!typed_colon("", ":sob:", 5));
        assert!(!typed_colon(":sob: x", ":sob:", 5));
        assert!(!typed_colon("", "", 0));
        // Never a panic in the middle of a character.
        assert!(!typed_colon("ạ", "ạ:", 2));
    }

    #[test]
    fn mention_offsets_are_utf16() {
        let people = [(1, "An".to_string()), (2, "An Bình".to_string())];
        assert_eq!(mentions("😀 @An Bình ơi @An", &people), [(2, 3, 8), (1, 15, 3)]);
        assert!(mentions("a@b", &people).is_empty());
    }

    #[test]
    fn cached_local_time_matches_the_system() {
        // Crosses quarter hours, days, years and, where they exist, daylight saving changes.
        for i in 0..3000i64 {
            let ms = 1_600_000_000_000 + i * 97 * 60_000 * 13;
            let real = Local.timestamp_millis_opt(ms).unwrap();
            assert_eq!(local(ms).naive_local(), real.naive_local());
            assert_eq!(clock(ms), real.format("%H:%M").to_string());
        }
    }

    #[test]
    fn labels() {
        assert_eq!(initials("nguyễn văn an"), "NA");
        assert_eq!(initials("Bình"), "B");
        assert_eq!(initials("  "), "");
        assert_eq!(size(2048), "2 KB");
        assert_eq!(short_time(0), "");
        assert_eq!(last_seen(0), "");
    }
}
