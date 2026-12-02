//! Markdown files, read in the app instead of in whatever Windows opens them with.

use crate::{
    code,
    friend::Close,
    preview, text,
    theme::{appear, colors, icon, pt},
    timeline::open_link,
    tip::tip,
};
use gpui::{Context, EventEmitter, FontWeight, HighlightStyle, SharedString, Window, div, prelude::*, px, relative};
use gpui_base::{TextView, TextViewStyle, text::CodeBlock};
use std::{ops::Range, path::PathBuf, sync::Arc};

/// Larger files are read where they open faster.
const LARGEST: u64 = 4 << 20;

type Highlighter = Arc<dyn Fn(&CodeBlock) -> Vec<(Range<usize>, HighlightStyle)> + Send + Sync>;

/// Whether a file is read here: Markdown that is not too large.
pub fn readable(path: &std::path::Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "md" | "markdown") && path.metadata().is_ok_and(|m| m.len() <= LARGEST)
}

pub struct Reader {
    path: PathBuf,
    name: SharedString,
    size: u64,
    text: SharedString,
    /// Kept, so code is coloured once and not on every frame.
    colours: Option<(bool, Highlighter)>,
}

impl EventEmitter<Close> for Reader {}

impl Reader {
    /// `None` when the file cannot be read.
    pub fn new(path: PathBuf) -> Option<Self> {
        let bytes = std::fs::read(&path).ok()?;
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Some(Self { size: bytes.len() as u64, path, name: name.into(), text: text.into(), colours: None })
    }

    fn highlighter(&mut self, dark: bool) -> Highlighter {
        match &self.colours {
            Some((d, h)) if *d == dark => h.clone(),
            _ => {
                let h: Highlighter = Arc::new(move |block: &CodeBlock| {
                    let Some(lang) = block.lang().and_then(|l| code::tagged(&l)) else { return vec![] };
                    let marks = code::marks(&block.code(), lang).into_iter();
                    marks.map(|(r, part)| (r, preview::color(part, dark))).collect()
                });
                self.colours = Some((dark, h.clone()));
                h
            }
        }
    }
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let dark = c.text.l > 0.5;
        let view = window.viewport_size();
        let button = |id: &'static str, name: &'static str, hint: &'static str| {
            div()
                .id(id)
                .size(px(34.))
                .flex_none()
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .tooltip(tip(hint))
                .child(icon(name, 18., c.muted))
        };
        let (open, folder) = (self.path.clone(), self.path.clone());
        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .pl_5()
            .pr_3()
            .py_3()
            .border_b_1()
            .border_color(c.border)
            .child(
                div()
                    .size(px(38.))
                    .flex_none()
                    .rounded_lg()
                    .bg(c.accent.opacity(0.16))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("file", 20., c.accent)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div().truncate().text_size(pt(14.)).font_weight(FontWeight::SEMIBOLD).child(self.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(pt(12.))
                            .text_color(c.muted)
                            .child(format!("Markdown · {}", text::size(self.size))),
                    ),
            )
            .child(
                button("doc-open", "expand", "Mở bằng ứng dụng khác")
                    .on_click(move |_, _, cx| cx.open_with_system(&open)),
            )
            .child(
                button("doc-folder", "folder", "Mở thư mục chứa tệp").on_click(move |_, _, cx| cx.reveal_path(&folder)),
            )
            .child(button("doc-close", "close", "Đóng (Esc)").on_click(cx.listener(|_, _, _, cx| cx.emit(Close))));
        let style = TextViewStyle::default()
            .with_foreground(c.text)
            .with_muted_foreground(c.muted)
            .with_link(c.accent)
            .with_selection(c.accent.opacity(0.35))
            .with_code_background(c.panel)
            .with_border(c.border)
            .with_dark(dark);
        let page = TextView::markdown(SharedString::from(self.path.to_string_lossy().into_owned()), self.text.clone())
            .style(style)
            .scrollable(true)
            .shared_code_block_highlighter(self.highlighter(dark))
            // Only the web: a link could also name a program on this computer.
            .on_link_click(|url, _, _, cx| open_link(url, cx))
            // Inside what scrolls, so the scrollbar keeps to the edge of the card.
            .size_full()
            .px_8()
            .pt_4()
            .pb_6();
        let page = div().size_full().text_size(pt(14.5)).line_height(relative(1.6)).child(page);
        let card = div()
            .id("doc")
            .occlude()
            .w(px(900.).min(view.width - px(48.)))
            .h(view.height - crate::shell::BAR - px(48.))
            .rounded_xl()
            .overflow_hidden()
            .bg(c.bg)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .text_color(c.text)
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(header)
            .child(div().flex_1().min_h_0().child(page));
        div()
            .id("doc-back")
            .occlude()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Close)))
            .child(appear("doc-in", card))
    }
}
