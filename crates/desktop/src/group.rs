//! Who is in a group, and what may be changed about it. A view of its own, so typing a message does not lay it out.

use crate::{
    model::{Changed, Model},
    picker::{Done, Picker, Purpose},
    shell::BAR,
    sidebar::{avatar, direct},
    theme::{appear, colors, icon, pt},
    tip::tip,
};
use gpui::{
    AnyElement, Context, Entity, FontWeight, MouseButton, MouseDownEvent, Pixels, Point, SharedString, Subscription,
    Window, anchored, deferred, div, point, prelude::*, px, uniform_list,
};
use gpui_base::input::{Input, InputEvent, InputState};
use zalo_core::{Cmd, Contact, GroupChange, Thread};

/// A step that needs a second click.
struct Ask {
    text: String,
    action: &'static str,
    change: GroupChange,
}

pub struct GroupPanel {
    model: Entity<Model>,
    id: u64,
    pub members: Vec<Contact>,
    /// The list has arrived at least once.
    loaded: bool,
    owner: u64,
    deputies: Vec<u64>,
    menu: Option<(Point<Pixels>, u64)>,
    ask: Option<Ask>,
    rename: Option<(Entity<InputState>, Subscription)>,
    /// The name in the field has been sent.
    asked: bool,
    picker: Option<(Entity<Picker>, Subscription)>,
}

impl GroupPanel {
    pub fn new(model: Entity<Model>, id: u64, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&model, |this, _, e: &Changed, cx| {
            let renamed = |this: &Self| {
                this.rename.as_ref().is_some_and(|r| r.0.read(cx).value().trim() == this.title(cx).as_ref())
            };
            if matches!(e, Changed::Lists) && this.rename.is_some() && this.asked && renamed(this) {
                this.rename = None;
                cx.notify();
            }
        })
        .detach();
        Self {
            model,
            id,
            members: vec![],
            loaded: false,
            owner: 0,
            deputies: vec![],
            menu: None,
            ask: None,
            rename: None,
            asked: false,
            picker: None,
        }
    }

    pub fn set(&mut self, mut list: Vec<Contact>, owner: u64, deputies: Vec<u64>, cx: &mut Context<Self>) {
        // Who runs the group comes first.
        list.sort_by_key(|c| (c.id != owner, !deputies.contains(&c.id)));
        (self.members, self.owner, self.deputies, self.loaded) = (list, owner, deputies, true);
        cx.notify();
    }

    /// Closes the topmost thing that is open.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        self.picker.take().is_some()
            || self.menu.take().is_some()
            || self.ask.take().is_some()
            || self.rename.take().is_some()
    }

    fn me(&self, cx: &Context<Self>) -> u64 {
        self.model.read(cx).me.as_ref().map_or(0, |m| m.id)
    }

    fn title(&self, cx: &Context<Self>) -> SharedString {
        self.model.read(cx).describe(Thread { kind: zalo_core::Kind::Group, id: self.id }).0
    }

    fn manages(&self, id: u64) -> bool {
        id != 0 && (id == self.owner || self.deputies.contains(&id))
    }

    fn change(&self, change: GroupChange, cx: &mut Context<Self>) {
        self.model.read(cx).send(Cmd::ChangeGroup(self.id, change));
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let purpose = Purpose {
            title: "Thêm vào nhóm",
            action: "Thêm",
            about: String::new(),
            least: 1,
            most: 50,
            friends: Some(self.members.iter().map(direct).collect()),
            named: false,
        };
        let picker = cx.new(|cx| Picker::new(self.model.clone(), purpose, window, cx));
        let sub = cx.subscribe(&picker, |this, _, e: &Done, cx| {
            if let Done::Pick(list, _) = e {
                this.change(GroupChange::Add(list.iter().map(|t| t.id).collect()), cx);
            }
            this.picker = None;
            cx.notify();
        });
        self.picker = Some((picker, sub));
        cx.notify();
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.title(cx);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |i, cx| {
            let end = i.value().len();
            i.set_selected_range(0..end, cx);
            i.focus(window, cx);
        });
        let sub = cx.subscribe(&input, |this, input, e: &InputEvent, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                let name = input.read(cx).value().trim().to_owned();
                if name.is_empty() || name == this.title(cx).as_ref() {
                    this.rename = None;
                } else {
                    // Open until the group is called that, so a failure costs nothing.
                    this.change(GroupChange::Rename(name), cx);
                    this.asked = true;
                }
                cx.notify();
            }
        });
        self.asked = false;
        self.rename = Some((input, sub));
        cx.notify();
    }

    fn member_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (at, id) = self.menu?;
        let c = colors(cx);
        let me = self.me(cx);
        let name = self.members.iter().find(|m| m.id == id)?.name.clone();
        let deputy = self.deputies.contains(&id);
        let mut entries: Vec<(&'static str, &'static str, Option<Ask>, GroupChange)> = vec![];
        if me == self.owner {
            let label = if deputy { "Bỏ quyền phó nhóm" } else { "Đặt làm phó nhóm" };
            entries.push(("people", label, None, GroupChange::Deputy(id, !deputy)));
            let ask = Ask {
                text: format!("Chuyển quyền trưởng nhóm cho {name}? Bạn sẽ không còn là trưởng nhóm."),
                action: "Chuyển",
                change: GroupChange::Owner(id),
            };
            entries.push(("pin", "Chuyển trưởng nhóm", Some(ask), GroupChange::Owner(id)));
        }
        if me == self.owner || (self.manages(me) && !self.manages(id)) {
            let ask = Ask { text: format!("Xoá {name} khỏi nhóm?"), action: "Xoá", change: GroupChange::Kick(id) };
            entries.push(("close", "Xoá khỏi nhóm", Some(ask), GroupChange::Kick(id)));
        }
        let rows = entries.into_iter().map(|(pic, label, ask, change)| {
            let ask = std::cell::RefCell::new(ask);
            div()
                .id(label)
                .px_2()
                .py(px(6.))
                .rounded_md()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    match ask.take() {
                        Some(ask) => this.ask = Some(ask),
                        None => this.change(change.clone(), cx),
                    }
                    this.menu = None;
                    cx.notify();
                }))
                .child(icon(pic, 16., c.muted))
                .child(label)
        });
        let menu = div()
            .occlude()
            .min_w(px(190.))
            .p_1()
            .rounded_lg()
            .bg(c.panel)
            .border_1()
            .border_color(c.border)
            .shadow_lg()
            .text_size(pt(13.))
            .text_color(c.text)
            .children(rows)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        Some(deferred(anchored().position(at).snap_to_window().child(appear("member-menu", menu))).into_any_element())
    }

    fn row(&self, i: usize, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        let me = self.me(cx);
        let m = self.members.get(i)?.clone();
        let (who, id) = (m.clone(), m.id);
        let role = match id {
            _ if id == self.owner => "Trưởng nhóm",
            _ if self.deputies.contains(&id) => "Phó nhóm",
            _ => "",
        };
        let can = id != me && (me == self.owner || (self.manages(me) && !self.manages(id)));
        Some(
            div()
                .id(i)
                .w_full()
                .h(px(48.))
                .px_3()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if id != this.me(cx) {
                        this.model.update(cx, |m, cx| m.write_to(&who, cx));
                    }
                }))
                .when(can, |d| {
                    d.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            this.menu = Some((e.position, id));
                            cx.notify();
                        }),
                    )
                })
                .child(avatar(&m.avatar, &m.name, 32., &c, window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().text_size(pt(13.)).child(m.name))
                        .when(!role.is_empty(), |d| d.child(div().text_size(pt(11.)).text_color(c.accent).child(role))),
                )
                .into_any_element(),
        )
    }
}

impl Render for GroupPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let me = self.me(cx);
        let menu = self.member_menu(cx);
        let tool = |id: &'static str, name: &'static str| {
            div()
                .id(id)
                .size(px(30.))
                .flex_none()
                .rounded_md()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(c.hover))
                .tooltip(tip(if id == "group-add" { "Thêm người" } else { "Đổi tên nhóm" }))
                .child(icon(name, 17., c.muted))
        };
        let button =
            |id: &'static str| div().id(id).px_3().py(px(5.)).rounded_md().cursor_pointer().hover(|s| s.opacity(0.85));
        let picker = self.picker.as_ref().map(|p| {
            let view = window.viewport_size();
            // The title bar stays usable.
            let cover = div().w(view.width).h(view.height - BAR).child(p.0.clone());
            deferred(anchored().position(point(px(0.), BAR)).child(cover)).with_priority(2)
        });
        div()
            .size_full()
            .bg(c.panel)
            .border_l_1()
            .border_color(c.border)
            .flex()
            .flex_col()
            .child(
                div()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().text_size(pt(14.)).font_weight(FontWeight::SEMIBOLD).child(
                        match self.loaded {
                            true => format!("Thành viên ({})", self.members.len()),
                            false => "Đang tải thành viên…".into(),
                        },
                    ))
                    .child(
                        tool("group-rename", "edit")
                            .on_click(cx.listener(|this, _, window, cx| this.start_rename(window, cx))),
                    )
                    .child(tool("group-add", "add").on_click(cx.listener(|this, _, window, cx| this.add(window, cx)))),
            )
            .children(self.rename.as_ref().map(|(input, _)| {
                div()
                    .mx_3()
                    .mb_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(c.accent)
                    .text_size(pt(13.))
                    .child(Input::new(input))
            }))
            .child(
                uniform_list(
                    "member-list",
                    self.members.len(),
                    cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                        range.filter_map(|i| this.row(i, window, cx)).collect::<Vec<_>>()
                    }),
                )
                .flex_1(),
            )
            .child(match &self.ask {
                Some(ask) => div()
                    .p_3()
                    .border_t_1()
                    .border_color(c.border)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_size(pt(12.5))
                    .child(ask.text.clone())
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(button("ask-no").bg(c.bg).child("Huỷ").on_click(cx.listener(|this, _, _, cx| {
                                this.ask = None;
                                cx.notify();
                            })))
                            .child(
                                button("ask-yes").bg(c.danger).text_color(gpui::white()).child(ask.action).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(ask) = this.ask.take() {
                                            this.change(ask.change, cx);
                                        }
                                        cx.notify();
                                    }),
                                ),
                            ),
                    ),
                None => div()
                    .p_3()
                    .border_t_1()
                    .border_color(c.border)
                    .flex()
                    .gap_2()
                    .text_size(pt(12.5))
                    .text_color(c.danger)
                    .child(button("leave").hover(|s| s.bg(c.hover)).child("Rời nhóm").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.ask = Some(Ask {
                                text: "Rời nhóm? Bạn sẽ không nhận tin của nhóm nữa.".into(),
                                action: "Rời nhóm",
                                change: GroupChange::Leave,
                            });
                            cx.notify();
                        },
                    )))
                    .when(me != 0 && me == self.owner, |d| {
                        d.child(button("disband").hover(|s| s.bg(c.hover)).child("Giải tán").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.ask = Some(Ask {
                                    text: "Giải tán nhóm? Nhóm biến mất với mọi thành viên và không khôi phục được."
                                        .into(),
                                    action: "Giải tán",
                                    change: GroupChange::Disband,
                                });
                                cx.notify();
                            },
                        )))
                    }),
            })
            .children(menu)
            .children(picker)
    }
}
