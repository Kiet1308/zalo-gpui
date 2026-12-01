//! What shows up when the mouse rests on something.

use crate::theme::{colors, pt};
use gpui::{AnyView, App, Context, SharedString, Window, div, prelude::*, px};

/// Lines of a tip, each with a picture before it or nothing.
pub struct Tip(pub Vec<(SharedString, SharedString)>);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let lines = self.0.iter().map(|(mark, text)| {
            div()
                .flex()
                .gap_2()
                .when(!mark.is_empty(), |d| d.child(div().flex_none().text_size(pt(15.)).child(mark.clone())))
                .child(div().min_w_0().child(text.clone()))
        });
        // Clear of the pointer.
        div().pt(px(10.)).pl(px(6.)).child(
            div()
                .max_w(px(280.))
                .px_3()
                .py(px(6.))
                .rounded_lg()
                .bg(c.panel)
                .border_1()
                .border_color(c.border)
                .shadow_lg()
                .flex()
                .flex_col()
                .gap_1()
                .text_size(pt(12.5))
                .text_color(c.text)
                .children(lines),
        )
    }
}

/// A tip of one line, for `tooltip`.
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| cx.new(|_| Tip(vec![(SharedString::default(), text.clone())])).into()
}
