//! Finds somebody by phone number and asks to be friends.

use crate::{
    model::{Changed, Model},
    sidebar::{avatar, direct},
    theme::{appear, colors, icon, pt},
};
use gpui::{Context, Entity, EventEmitter, FontWeight, Subscription, Window, div, prelude::*, px};
use gpui_base::input::{Input, InputEvent, InputState};
use zalo_core::{Cmd, Contact};

pub struct Close;

enum Found {
    Nothing,
    Short,
    Searching,
    Nobody,
    Person(Contact),
}

pub struct AddFriend {
    model: Entity<Model>,
    phone: Entity<InputState>,
    message: Entity<InputState>,
    found: Found,
    /// What is being looked up, to tell its answer from an earlier one.
    asked: String,
    _subs: [Subscription; 2],
}

impl EventEmitter<Close> for AddFriend {}

impl AddFriend {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let phone = cx.new(|cx| InputState::new(window, cx).placeholder("Số điện thoại, ví dụ 0912345678"));
        phone.update(cx, |p, cx| p.focus(window, cx));
        let me = model.read(cx).me.as_ref().map_or(String::new(), |m| m.name.clone());
        let hello =
            if me.is_empty() { "Xin chào, kết bạn nhé!".into() } else { format!("Xin chào, mình là {me}.") };
        let message = cx.new(|cx| InputState::new(window, cx).default_value(hello));
        let subs = [
            cx.subscribe(&phone, |this, _, e: &InputEvent, cx| {
                match e {
                    InputEvent::PressEnter { .. } => this.search(cx),
                    // Nobody must get asked because of a number that is no longer there.
                    InputEvent::Change => {
                        this.found = Found::Nothing;
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            cx.subscribe(&model, |this, model, e: &Changed, cx| {
                if let Changed::Lists = e {
                    cx.notify();
                }
                let Changed::FoundPhone = e else { return };
                if let Some((phone, who)) = &model.read(cx).found
                    && *phone == this.asked
                {
                    this.found = who.clone().map_or(Found::Nobody, Found::Person);
                    cx.notify();
                }
            }),
        ];
        Self { model, phone, message, found: Found::Nothing, asked: String::new(), _subs: subs }
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let phone = self.phone.read(cx).value().trim().to_owned();
        if phone.chars().filter(char::is_ascii_digit).count() < 8 {
            self.found = Found::Short;
            return cx.notify();
        }
        self.found = Found::Searching;
        self.asked = phone.clone();
        self.model.read(cx).send(Cmd::FindPhone(phone));
        cx.notify();
    }
}

impl Render for AddFriend {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let button =
            |id: &'static str| div().id(id).px_4().py(px(7.)).rounded_lg().cursor_pointer().hover(|s| s.opacity(0.88));
        let field = || div().h(px(36.)).px_3().flex().items_center().rounded_full().bg(c.bg);
        let result = match &self.found {
            Found::Nothing => div(),
            Found::Short => div().text_color(c.muted).child("Số điện thoại còn thiếu chữ số."),
            Found::Searching => div().text_color(c.muted).child("Đang tìm…"),
            Found::Nobody => div().text_color(c.muted).child("Không có tài khoản nào, hoặc họ không cho tìm bằng số."),
            Found::Person(who) => {
                let (t, id) = (direct(who), who.id);
                let friend = self.model.read(cx).person(t).is_some();
                let me = self.model.read(cx).me.as_ref().is_some_and(|m| m.id == id);
                let pending = self.model.read(cx).requests.iter().find(|r| r.who.id == id).map(|r| r.sent);
                let about = match pending {
                    _ if friend => "Đã là bạn bè",
                    Some(true) => "Đã gửi lời mời, đang chờ họ đồng ý",
                    Some(false) => "Đã gửi lời mời cho bạn, xem trong mục Lời mời",
                    None => "",
                };
                let ask = !friend && !me && pending.is_none();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(avatar(&who.avatar, &who.name, 48., &c, window, cx))
                            .child(
                                div()
                                    .min_w_0()
                                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(who.name.clone()))
                                    .when(!about.is_empty(), |d| {
                                        d.child(div().text_size(pt(12.)).text_color(c.muted).child(about))
                                    }),
                            ),
                    )
                    .when(ask, |d| d.child(field().child(Input::new(&self.message))))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("friend-chat").bg(c.bg).child("Nhắn tin").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Found::Person(who) = &this.found {
                                        this.model.update(cx, |m, cx| m.write_to(who, cx));
                                    }
                                    cx.emit(Close);
                                },
                            )))
                            .when(ask, |d| {
                                d.child(
                                    button("friend-ask")
                                        .bg(c.accent)
                                        .text_color(c.on_accent)
                                        .child("Kết bạn")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let text = this.message.read(cx).value().trim().to_owned();
                                            // Stays open: it says so once the request is out.
                                            this.model.read(cx).send(Cmd::AddFriend(id, text));
                                        })),
                                )
                            }),
                    )
            }
        };
        let card = div()
            .id("friend")
            .occlude()
            .w(px(400.))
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
            .child(div().text_size(pt(16.)).font_weight(FontWeight::SEMIBOLD).child("Thêm bạn"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(field().flex_1().min_w_0().child(Input::new(&self.phone)))
                    .child(
                        button("friend-find")
                            .bg(c.selected)
                            .child(icon("search", 17., c.accent))
                            .on_click(cx.listener(|this, _, _, cx| this.search(cx))),
                    ),
            )
            .child(result);
        div()
            .id("friend-back")
            .occlude()
            .size_full()
            .bg(gpui::black().opacity(0.45))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Close)))
            .child(appear("friend-in", card))
    }
}
