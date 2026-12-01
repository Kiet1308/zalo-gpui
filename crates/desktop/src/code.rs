//! Tells the parts of a text file apart, well enough to see at a glance what it is. A few rules per family of
//! languages instead of a grammar for each, as only the first lines are ever shown.

use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Comment,
    Text,
    Number,
    Word,
    /// A name that something is set to: a key, a property, an attribute.
    Key,
    Heading,
    Added,
    Removed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Prose,
    /// Comments with slashes, and braces.
    Braces,
    /// Comments with a number sign.
    Hash,
    Sql,
    /// Comments with two dashes.
    Dashes,
    Json,
    /// `key: value` or `key = value`, with sections.
    Settings,
    Markup,
    Css,
    Markdown,
    Diff,
    Log,
}

/// Every kind of file that is text, by its ending.
const KINDS: [(Lang, &str); 12] = [
    (Lang::Prose, " txt text srt vtt rtx nfo "),
    (
        Lang::Braces,
        " c h cc cpp cxx hpp hxx m mm cs java js mjs cjs jsx ts tsx kt kts swift go rs dart scala groovy gradle php \
         proto glsl hlsl wgsl shader zig v sv ",
    ),
    (
        Lang::Hash,
        " py pyw rb sh bash zsh fish ps1 psm1 r pl pm jl tcl mk cmake dockerfile makefile gitignore nim ex exs ",
    ),
    (Lang::Sql, " sql bat cmd "),
    (Lang::Dashes, " lua luau hs elm ada adb ads vhdl vhd "),
    (Lang::Json, " json jsonc json5 jsonl ndjson ipynb geojson webmanifest har "),
    (Lang::Settings, " yaml yml toml ini cfg conf config env properties editorconfig reg plist desktop service lock "),
    (Lang::Markup, " xml html htm xhtml svg vue svelte xaml csproj vcxproj rss atom xsd xsl xslt wsdl kml gpx "),
    (Lang::Css, " css scss sass less "),
    (Lang::Markdown, " md markdown mdx rst adoc tex "),
    (Lang::Diff, " diff patch "),
    (Lang::Log, " log csv tsv "),
];

/// What a file of this name is, if it is text.
pub fn lang(name: &str) -> Option<Lang> {
    let name = name.to_lowercase();
    let ext = name.rsplit_once('.').map_or(name.as_str(), |n| n.1);
    let is = |list: &str| !ext.is_empty() && !ext.contains(' ') && list.contains(&format!(" {ext} "));
    KINDS.iter().find(|k| is(k.1)).map(|k| k.0)
}

/// What a block of code says it is.
pub fn tagged(tag: &str) -> Option<Lang> {
    let tag = tag.to_lowercase();
    let ext = match tag.as_str() {
        "" => return None,
        "javascript" | "node" => "js",
        "typescript" => "ts",
        "python" | "python3" => "py",
        "rust" => "rs",
        "golang" => "go",
        "kotlin" => "kt",
        "ruby" => "rb",
        "csharp" | "c#" => "cs",
        "c++" => "cpp",
        "objective-c" | "objc" => "m",
        "shell" | "console" | "terminal" => "sh",
        "powershell" => "ps1",
        "batch" => "bat",
        "haskell" => "hs",
        "perl" => "pl",
        "elixir" => "ex",
        "plaintext" | "plain" => "txt",
        "mysql" | "postgresql" | "postgres" | "sqlite" | "plsql" | "tsql" => "sql",
        "asm" | "assembly" | "nasm" => "ini",
        other => other,
    };
    // Anything else is most likely some language with braces.
    Some(lang(ext).unwrap_or(Lang::Braces))
}

const WORDS: &str = " abstract and as assert async await begin bool boolean break byte case catch char class const \
    constructor continue crate def default defer del delete do done double echo elif else elsif end enum esac except \
    export extends extern false fi final finally float fn for foreach from func function go if impl implements import \
    in include instanceof int interface internal is lambda let local long loop match mod module move mut namespace new \
    nil none not null object of or override package param pass private protected pub public raise readonly ref require \
    return self short static str string struct super switch template then this throw throws trait true try type typedef \
    typeof undefined union unless unsafe unsigned until use using val var virtual void volatile when where while with \
    yield ";

const SQL: &str = " select from where insert into values update set delete create table index view drop alter add \
    primary key foreign references join left right inner outer on group by order having limit offset union all as and or \
    not null is in exists between like case when then else end distinct count sum avg min max if begin commit local \
    function return while for do echo off rem goto call ";

/// Marks in order, none of them overlapping.
pub fn marks(text: &str, lang: Lang) -> Vec<(Range<usize>, Part)> {
    match lang {
        Lang::Prose => vec![],
        Lang::Diff => lines(text, |line| match line.as_bytes().first() {
            Some(b'+') => Some((0..line.len(), Part::Added)),
            Some(b'-') => Some((0..line.len(), Part::Removed)),
            Some(b'@') => Some((0..line.len(), Part::Key)),
            _ => None,
        }),
        Lang::Markdown => lines(text, |line| {
            let body = line.trim_start();
            let lead = line.len() - body.len();
            match () {
                _ if body.starts_with('#') || body.starts_with("\\section") => Some((lead..line.len(), Part::Heading)),
                _ if body.starts_with('>') || body.starts_with("```") => Some((lead..line.len(), Part::Comment)),
                _ if body.starts_with("- ") || body.starts_with("* ") => Some((lead..lead + 1, Part::Word)),
                _ => None,
            }
        }),
        _ => scan(text, lang),
    }
}

fn lines(text: &str, f: impl Fn(&str) -> Option<(Range<usize>, Part)>) -> Vec<(Range<usize>, Part)> {
    let mut at = 0;
    let mut out = vec![];
    for line in text.split_inclusive('\n') {
        if let Some((r, part)) = f(line.trim_end_matches('\n')).filter(|m| !m.0.is_empty()) {
            out.push((at + r.start..at + r.end, part));
        }
        at += line.len();
    }
    out
}

fn scan(text: &str, lang: Lang) -> Vec<(Range<usize>, Part)> {
    let b = text.as_bytes();
    let mut out: Vec<(Range<usize>, Part)> = vec![];
    let (mut i, mut line) = (0, 0);
    // Inside a tag of markup.
    let mut tag = false;
    // Where a run of bytes that fit ends.
    let until =
        |from: usize, stop: &dyn Fn(u8) -> bool| b[from..].iter().position(|c| stop(*c)).map_or(b.len(), |n| from + n);
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    while i < b.len() {
        let rest = &text[i..];
        let first = text[line..i].trim().is_empty();
        let eol = until(i, &|c| c == b'\n');
        // Comments.
        let to_end = match lang {
            Lang::Braces => rest.starts_with("//"),
            Lang::Hash => rest.starts_with('#'),
            Lang::Settings => first && (rest.starts_with('#') || rest.starts_with(';') || rest.starts_with("//")),
            Lang::Dashes => rest.starts_with("--"),
            Lang::Sql => {
                rest.starts_with("--") || (first && (rest.starts_with("::") || rest.to_lowercase().starts_with("rem ")))
            }
            Lang::Json => rest.starts_with("//"),
            _ => false,
        };
        let block = match lang {
            Lang::Braces | Lang::Css | Lang::Sql => rest.starts_with("/*").then_some("*/"),
            Lang::Markup => rest.starts_with("<!--").then_some("-->"),
            _ => None,
        };
        if to_end {
            out.push((i..eol, Part::Comment));
            i = eol;
            continue;
        }
        if let Some(close) = block {
            let end = rest.find(close).map_or(b.len(), |n| i + n + close.len());
            out.push((i..end, Part::Comment));
            i = end;
            continue;
        }
        match b[i] {
            b'\n' => {
                i += 1;
                line = i;
            }
            b'[' if lang == Lang::Settings && first => {
                out.push((i..eol, Part::Heading));
                i = eol;
            }
            q @ (b'"' | b'\'' | b'`') if (lang != Lang::Markup || tag) && !(q == b'\'' && lang == Lang::Log) => {
                let mut end = i + 1;
                while end < b.len() && b[end] != q && (b[end] != b'\n' || q == b'`') {
                    end += 1 + (b[end] == b'\\') as usize;
                }
                let end = if end < b.len() && b[end] == q { end + 1 } else { end.min(b.len()) };
                let end = (end..=b.len()).find(|e| text.is_char_boundary(*e)).unwrap_or(b.len());
                // In JSON a text before a colon is a name.
                let key = lang == Lang::Json && text[end..].trim_start().starts_with(':');
                out.push((i..end, if key { Part::Key } else { Part::Text }));
                i = end;
            }
            b'<' if lang == Lang::Markup => {
                let end = until(i + 1, &|c| !(word(c) || matches!(c, b'/' | b'!' | b'?' | b':' | b'-' | b'.')));
                out.push((i..end, Part::Word));
                (i, tag) = (end, true);
            }
            b'>' if lang == Lang::Markup => {
                out.push((i..i + 1, Part::Word));
                (i, tag) = (i + 1, false);
            }
            c if c.is_ascii_digit() && (i == 0 || !word(b[i - 1])) => {
                let end = until(i, &|c| !(c.is_ascii_alphanumeric() || c == b'.' || c == b'_'));
                out.push((i..end, Part::Number));
                i = end;
            }
            c if word(c) || (c == b'-' && lang == Lang::Css) => {
                let dash = matches!(lang, Lang::Css | Lang::Settings | Lang::Markup);
                let end = until(i, &|c| !(word(c) || (dash && matches!(c, b'-' | b'.'))));
                let (w, after) = (&text[i..end], text[end..].trim_start_matches([' ', '\t']));
                let known = |list: &str| list.contains(&format!(" {} ", w.to_lowercase()));
                let part = match lang {
                    Lang::Settings if first && after.starts_with([':', '=']) => Some(Part::Key),
                    Lang::Settings => known(" true false yes no null on off ").then_some(Part::Word),
                    Lang::Json => known(" true false null ").then_some(Part::Word),
                    Lang::Markup => (tag && after.starts_with('=')).then_some(Part::Key),
                    Lang::Css => (first && after.starts_with(':')).then_some(Part::Key),
                    Lang::Sql => known(SQL).then_some(Part::Word),
                    Lang::Log if known(" error fatal panic exception failed ") => Some(Part::Removed),
                    Lang::Log if known(" warn warning ") => Some(Part::Word),
                    Lang::Log => known(" info debug trace ").then_some(Part::Key),
                    _ if WORDS.contains(&format!(" {w} ")) => Some(Part::Word),
                    _ => after.starts_with('(').then_some(Part::Key),
                };
                if let Some(part) = part {
                    out.push((i..end, part));
                }
                i = end;
            }
            _ => i += rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    out.retain(|m| !m.0.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named<'a>(text: &'a str, name: &str) -> Vec<(&'a str, Part)> {
        marks(text, lang(name).unwrap()).into_iter().map(|(r, p)| (&text[r], p)).collect()
    }

    #[test]
    fn text_is_told_by_its_ending() {
        assert_eq!(lang("a.RS"), Some(Lang::Braces));
        assert_eq!(lang("message.txt"), Some(Lang::Prose));
        assert_eq!(lang("Dockerfile"), Some(Lang::Hash));
        for no in ["a.pdf", "a.exe", "ảnh.png", "a.", "", "a.t xt"] {
            assert_eq!(lang(no), None, "{no}");
        }
    }

    #[test]
    fn code_has_words_texts_and_comments() {
        use Part::*;
        assert_eq!(
            named("fn main() { // chào\n  let a = \"x\\\"y\"; 12 }", "a.rs"),
            [("fn", Word), ("main", Key), ("// chào", Comment), ("let", Word), ("\"x\\\"y\"", Text), ("12", Number)]
        );
        assert_eq!(
            named("def f(): # đây\n    return 'ok'", "a.py"),
            [("def", Word), ("f", Key), ("# đây", Comment), ("return", Word), ("'ok'", Text)]
        );
        assert_eq!(named("SELECT a FROM b -- hết", "a.sql"), [("SELECT", Word), ("FROM", Word), ("-- hết", Comment)]);
    }

    #[test]
    fn blocks_say_what_they_are() {
        use Part::*;
        assert_eq!(tagged("Python"), Some(Lang::Hash));
        assert_eq!((tagged(""), tagged("cobol")), (None, Some(Lang::Braces)));
        let text = "local x = 1 -- ừ\nprint(\"hi\")";
        let got: Vec<_> = marks(text, tagged("lua").unwrap()).into_iter().map(|(r, p)| (&text[r], p)).collect();
        assert_eq!(got, [("local", Word), ("1", Number), ("-- ừ", Comment), ("print", Key), ("\"hi\"", Text)]);
    }

    #[test]
    fn data_has_keys() {
        use Part::*;
        assert_eq!(
            named("{\"tên\": \"An\", \"n\": -3, \"x\": null}", "a.json"),
            [("\"tên\"", Key), ("\"An\"", Text), ("\"n\"", Key), ("3", Number), ("\"x\"", Key), ("null", Word)]
        );
        assert_eq!(
            named("[mục]\n# x\nport = 80\nhost: a.b", "a.toml"),
            [("[mục]", Heading), ("# x", Comment), ("port", Key), ("80", Number), ("host", Key)]
        );
        assert_eq!(
            named("<a href=\"x\">1</a><!-- y -->", "a.html"),
            [
                ("<a", Word),
                ("href", Key),
                ("\"x\"", Text),
                (">", Word),
                ("1", Number),
                ("</a", Word),
                (">", Word),
                ("<!-- y -->", Comment)
            ]
        );
    }

    #[test]
    fn lines_have_meaning() {
        use Part::*;
        assert_eq!(named("# Tiêu đề\n- một\nchữ", "a.md"), [("# Tiêu đề", Heading), ("-", Word)]);
        assert_eq!(named("+a\n-b\n c", "a.diff"), [("+a", Added), ("-b", Removed)]);
        assert_eq!(named("10:20 ERROR x", "a.log"), [("10", Number), ("20", Number), ("ERROR", Removed)]);
    }

    /// Whatever the file holds, marks stay in order and between characters.
    #[test]
    fn anything_can_be_marked() {
        let odd = ["\"", "'đ", "`\n\\", "/* ừ", "<!--", "<a \"ế", "\\\\\"\\", "[ă", "0x\u{301}", "\"\\ế\"", "a\r\nb"];
        for (kind, _) in KINDS {
            for text in odd {
                let mut at = 0;
                for (r, _) in marks(text, kind) {
                    assert!(r.start >= at && r.end <= text.len() && text.get(r.clone()).is_some(), "{kind:?} {text:?}");
                    at = r.end;
                }
            }
        }
    }
}
