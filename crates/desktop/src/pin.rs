//! Makes the PIN that hidden conversations are opened with.

use crate::{
    friend::Close,
    model::Model,
    theme::{appear, colors, pt},
};
use gpui::{Context, Entity, EventEmitter, FontWeight, Subscription, Window, div, prelude::*, px};
use gpui_base::input::{Input, InputEvent, InputState};
use zalo_core::{Cmd, Thread};

pub struct PinDialog {
    model: Entity<Model>,
    /// Hidden as soon as there is a PIN.
    thread: Thread,
    pin: Entity<InputState>,
    again: Entity<InputState>,
    error: &'static str,
    _subs: [Subscription; 2],
}

impl EventEmitter<Close> for PinDialog {}

fn valid(pin: &str) -> bool {
    pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit())
}

impl PinDialog {
    pub fn new(model: Entity<Model>, thread: Thread, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint).masked(true));
        let (pin, again) = (field("4 chữ số"), field("Nhập lại"));
        pin.update(cx, |p, cx| p.focus(window, cx));
        let next = again.clone();
        let subs = [
            cx.subscribe_in(&pin, window, move |_, _, e: &InputEvent, window, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    next.update(cx, |n, cx| n.focus(window, cx));
                }
            }),
            cx.subscribe(&again, |this, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::PressEnter { .. }) {
                    this.done(cx);
                }
            }),
        ];
        Self { model, thread, pin, again, error: "", _subs: subs }
    }

    fn done(&mut self, cx: &mut Context<Self>) {
        let pin = self.pin.read(cx).value();
        self.error = match () {
            _ if !valid(&pin) => "Mã PIN gồm đúng 4 chữ số",
            _ if pin != self.again.read(cx).value() => "Hai lần nhập không giống nhau",
            _ => {
                self.model.read(cx).send(Cmd::SetPin(pin.to_string(), Some(self.thread)));
                return cx.emit(Close);
            }
        };
        cx.notify();
    }
}

impl Render for PinDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let button =
            |id: &'static str| div().id(id).px_4().py(px(7.)).rounded_lg().cursor_pointer().hover(|s| s.opacity(0.88));
        let field = || div().h(px(36.)).px_3().flex().items_center().rounded_full().bg(c.bg);
        let card = div()
            .id("pin")
            .occlude()
            .w(px(360.))
            .p_4()
            .rounded_xl()
            .bg(c.panel)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_3()
            .text_size(pt(13.5))
            .text_color(c.text)
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().text_size(pt(16.)).font_weight(FontWeight::SEMIBOLD).child("Tạo mã PIN"))
            .child(div().text_color(c.muted).child(
                "Trò chuyện ẩn chỉ hiện ra khi gõ mã này vào ô tìm kiếm. Mã dùng chung với Zalo trên điện thoại.",
            ))
            .child(field().child(Input::new(&self.pin)))
            .child(field().child(Input::new(&self.again)))
            .when(!self.error.is_empty(), |d| d.child(div().text_color(c.danger).child(self.error)))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button("pin-no").bg(c.bg).child("Huỷ").on_click(cx.listener(|_, _, _, cx| cx.emit(Close))))
                    .child(
                        button("pin-yes")
                            .bg(c.accent)
                            .text_color(c.on_accent)
                            .child("Tạo và ẩn")
                            .on_click(cx.listener(|this, _, _, cx| this.done(cx))),
                    ),
            );
        div()
            .id("pin-back")
            .occlude()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Close)))
            .child(appear("pin-in", card))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn four_digits() {
        assert!(super::valid("0123"));
        assert!(!super::valid("123") && !super::valid("12a4") && !super::valid("12345") && !super::valid("１２３４"));
    }
}
