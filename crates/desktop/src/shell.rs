//! Root view: sign-in screen, or the sidebar next to the open chat.

use crate::{
    audio::AudioHandle,
    chat::Chat,
    doc::Reader,
    friend::{AddFriend, Close},
    model::{Changed, Dialog, Login, Model},
    picker::{Done, Picker, Purpose},
    pin::PinDialog,
    settings,
    sidebar::Sidebar,
    theme::{Colors, appear, colors, icon, pt},
};
use gpui::{
    AnyElement, AnyView, App, ClipboardItem, Context, DispatchPhase, Entity, Focusable, FontWeight, ObjectFit, Pixels,
    ScrollDelta, ScrollEvent, SharedString, StyleRefinement, Subscription, Window, WindowControlArea, anchored, canvas,
    deferred, div, img, point, prelude::*, px, relative,
};
use gpui_base::{
    TextSelection, TextSelectionLayer,
    input::{Copy, TextareaState},
};
use std::collections::HashSet;
use zalo_core::{
    Cmd, Thread,
    engine::{Net, SyncState},
};

/// Height of the title bar, which nothing covers.
pub const BAR: Pixels = px(34.);

pub struct Shell {
    pub model: Entity<Model>,
    pub sidebar: Entity<Sidebar>,
    pub chat: Option<Entity<Chat>>,
    composer: Entity<TextareaState>,
    /// Waiting for its first page; the previous chat stays on screen so switching does not flash.
    next: Option<(Entity<Chat>, Subscription)>,
    dialog: Option<(AnyView, Subscription)>,
    /// The group being made.
    making: Option<Entity<Picker>>,
    /// How far the wheel has gone towards the next step of zooming.
    turned: f32,
    _subs: [Subscription; 4],
}

impl Shell {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sidebar = cx.new(|cx| Sidebar::new(model.clone(), window, cx));
        let subs = [
            cx.subscribe_in(&model, window, |this, model, e, window, cx| match e {
                Changed::Select(t) => {
                    cx.global::<AudioHandle>().0.clone().update(cx, |a, cx| a.stop(cx));
                    let input = this.composer.clone();
                    let chat = cx.new(|cx| Chat::new(model.clone(), input, *t, window, cx));
                    let ready = cx.observe_in(&chat, window, |this, chat, window, cx| {
                        if chat.read(cx).timeline.read(cx).loaded {
                            // The field changes hands at the moment the conversation on screen does.
                            if let Some(old) = this.chat.take() {
                                old.update(cx, |c, cx| c.leave(cx));
                            }
                            chat.update(cx, |c, cx| c.enter(window, cx));
                            this.chat = Some(chat);
                            this.next = None;
                            cx.notify();
                        }
                    });
                    this.next = Some((chat, ready));
                }
                Changed::App => {
                    if model.read(cx).open.is_none() {
                        this.chat = None;
                        this.next = None;
                    }
                    let unread = model.read(cx).unread();
                    title(unread, window);
                    cx.notify();
                }
                Changed::Lists => {
                    let unread = model.read(cx).unread();
                    title(unread, window);
                }
                Changed::Dismiss => {
                    if this.dialog.is_some() {
                        return this.close_dialog(window, cx);
                    }
                    let chat = this.chat.clone();
                    let searching = this.sidebar.read(cx).search.focus_handle(cx).is_focused(window);
                    let done = searching && this.sidebar.update(cx, |s, cx| s.dismiss(window, cx));
                    let done = done || chat.as_ref().is_some_and(|c| c.update(cx, |c, cx| c.dismiss(window, cx)));
                    if !done && !searching {
                        this.sidebar.update(cx, |s, cx| s.dismiss(window, cx));
                    }
                    if let Some(chat) = chat {
                        chat.update(cx, |chat, cx| chat.focus(window, cx));
                    }
                }
                Changed::FocusSearch => {
                    let search = this.sidebar.read(cx).search.clone();
                    search.update(cx, |s, cx| {
                        s.focus(window, cx);
                        // What is typed next is a new search.
                        let end = s.value().len();
                        s.set_selected_range(0..end, cx);
                    });
                }
                Changed::Alert => alert(window, cx),
                Changed::Zoom(by) => this.zoom(*by, window, cx),
                Changed::Find => {
                    if let Some(chat) = this.chat.clone() {
                        chat.update(cx, |c, cx| c.open_find(window, cx));
                    }
                }
                Changed::Dialog(d) => this.open_dialog(*d, window, cx),
                Changed::Created(made) => this.created(*made, window, cx),
                Changed::Chat(..) | Changed::Transfers | Changed::FoundPhone | Changed::Stickers => {}
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                this.model.update(cx, |m, cx| {
                    m.window_active = active;
                    if let Some(t) = m.open.filter(|t| active && m.row(*t).is_some_and(|r| r.conv.unread > 0)) {
                        m.seen(t, cx);
                    }
                });
            }),
            cx.observe_window_appearance(window, |_, window, cx| settings::apply_theme(window, cx)),
            // Whatever had the keyboard is gone: what is typed next belongs into the message.
            cx.on_focus_lost(window, |this, window, cx| {
                if this.dialog.is_none()
                    && let Some(chat) = this.chat.clone()
                {
                    chat.update(cx, |c, cx| c.focus(window, cx));
                }
            }),
        ];
        settings::apply_theme(window, cx);
        // The taskbar button may not have been there when the number was first put on it.
        #[cfg(windows)]
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
            this.update_in(cx, |this, window, cx| {
                crate::tray::renew_overlay();
                title(this.model.read(cx).unread(), window);
            })
            .ok();
        })
        .detach();
        let active = window.is_window_active();
        model.update(cx, |m, _| m.window_active = active);
        let composer = cx.new(|cx| Chat::field(window, cx));
        Self { model, sidebar, chat: None, composer, next: None, dialog: None, making: None, turned: 0., _subs: subs }
    }

    fn zoom(&mut self, by: i32, window: &mut Window, cx: &mut Context<Self>) {
        let s = cx.global::<settings::Settings>();
        let (now, percent) = (s.zoom(), s.zoom_step(by));
        // Five sixths of the smallest window, which the platform keeps to as well.
        let room = window.viewport_size().map(|p| p * (now as f32 / percent as f32));
        if percent > now && (room.width < px(600.) || room.height < px(400.)) {
            self.model.update(cx, |m, cx| m.notify_user("Mở rộng cửa sổ để phóng to thêm", cx));
            return;
        }
        settings::set_zoom(percent, window, cx);
        self.model.update(cx, |m, cx| m.notify_user(format!("Thu phóng {percent}%"), cx));
    }

    /// Ctrl and the wheel, as in a browser.
    fn wheel(&mut self, e: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let up = match e.delta {
            ScrollDelta::Lines(l) => l.y,
            ScrollDelta::Pixels(p) => p.y.as_f32() / 60.,
        };
        self.turned += up;
        if self.turned.abs() >= 1. {
            let by = if self.turned > 0. { 1 } else { -1 };
            self.turned = 0.;
            self.zoom(by, window, cx);
        }
    }

    fn open_dialog(&mut self, which: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.clone();
        self.dialog = Some(match which {
            Dialog::NewGroup => {
                let purpose = Purpose {
                    title: "Tạo nhóm",
                    action: "Tạo nhóm",
                    about: String::new(),
                    least: 2,
                    most: 100,
                    friends: Some(HashSet::new()),
                    named: true,
                };
                let view = cx.new(|cx| Picker::new(model, purpose, window, cx));
                let sub = cx.subscribe_in(&view, window, |this, view, e: &Done, window, cx| match e {
                    // Stays until the group is there, so a failure costs nothing.
                    Done::Pick(list, name) => {
                        let people = list.iter().map(|t| t.id).collect();
                        this.model.read(cx).send(Cmd::CreateGroup(name.clone(), people));
                        view.update(cx, |v, cx| v.set_busy(true, cx));
                        this.making = Some(view.clone());
                    }
                    Done::Cancel => this.close_dialog(window, cx),
                });
                (view.into(), sub)
            }
            Dialog::AddFriend => {
                let view = cx.new(|cx| AddFriend::new(model, window, cx));
                let sub =
                    cx.subscribe_in(&view, window, |this, _, _: &Close, window, cx| this.close_dialog(window, cx));
                (view.into(), sub)
            }
            Dialog::Read => {
                let path = model.update(cx, |m, _| m.reading.take());
                let Some(reader) = path.and_then(Reader::new) else {
                    return model.update(cx, |m, cx| m.notify_user("Không đọc được tệp này", cx));
                };
                let view = cx.new(|_| reader);
                let sub =
                    cx.subscribe_in(&view, window, |this, _, _: &Close, window, cx| this.close_dialog(window, cx));
                (view.into(), sub)
            }
            Dialog::Pin(t) => {
                let view = cx.new(|cx| PinDialog::new(model, t, window, cx));
                let sub =
                    cx.subscribe_in(&view, window, |this, _, _: &Close, window, cx| this.close_dialog(window, cx));
                (view.into(), sub)
            }
        });
        cx.notify();
    }

    fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        self.making = None;
        if let Some(chat) = self.chat.clone() {
            chat.update(cx, |c, cx| c.focus(window, cx));
        }
        cx.notify();
    }

    /// A group was made, or could not be.
    fn created(&mut self, made: Option<Thread>, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = self.making.take();
        match (made, waiting) {
            (Some(t), Some(_)) => {
                self.close_dialog(window, cx);
                self.model.update(cx, |m, cx| m.select(t, cx));
            }
            // Meanwhile something else is being written; that must not end up in the new group.
            (Some(t), None) => self.model.update(cx, |m, cx| {
                let name = m.describe(t).0;
                m.notify_user(format!("Đã tạo nhóm {name}"), cx);
            }),
            (None, Some(picker)) => picker.update(cx, |p, cx| p.set_busy(false, cx)),
            (None, None) => {}
        }
    }

    fn sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let m = self.model.read(cx);
        let (picture, line, error) = match &m.login {
            Login::Out { error } => {
                (None, "Quét mã QR bằng Zalo trên điện thoại để đăng nhập".to_owned(), error.clone())
            }
            Login::Loading => (None, "Đang lấy mã QR…".to_owned(), None),
            Login::Qr(img) => (Some(img.clone()), "Mở Zalo trên điện thoại, chọn quét mã QR".to_owned(), None),
            Login::Scanned(name) => (None, format!("Xin chào {name}, hãy xác nhận trên điện thoại"), None),
            Login::In => (None, String::new(), None),
        };
        let waiting = !matches!(m.login, Login::Out { .. });
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(c.bg)
            .child(
                div()
                    .w(px(380.))
                    .p_8()
                    .rounded_xl()
                    .bg(c.panel)
                    .border_1()
                    .border_color(c.border)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_4()
                    .child(
                        div()
                            .size(px(56.))
                            .rounded(px(16.))
                            .bg(c.accent)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("chat", 32., c.on_accent)),
                    )
                    .child(div().text_size(pt(22.)).font_weight(FontWeight::BOLD).child("Đăng nhập Zalo"))
                    .when_some(picture, |d, p| {
                        d.child(
                            div()
                                .p_2()
                                .bg(gpui::white())
                                .rounded_lg()
                                .child(img(p).size(px(240.)).object_fit(ObjectFit::Contain)),
                        )
                    })
                    .child(div().text_size(pt(14.)).text_center().child(line))
                    .when_some(error, |d, e| {
                        d.child(div().text_size(pt(13.)).text_color(c.danger).text_center().child(e))
                    })
                    .child(
                        div()
                            .id("qr")
                            .w_full()
                            .py_2()
                            .rounded_lg()
                            .flex()
                            .justify_center()
                            .cursor_pointer()
                            .when(!waiting, |d| d.bg(c.accent).text_color(c.on_accent))
                            .when(waiting, |d| d.bg(c.hover).text_color(c.text))
                            .on_click(cx.listener(|this, _, _, cx| this.model.update(cx, |m, cx| m.start_qr(cx))))
                            .child(if waiting { "Tạo mã mới" } else { "Lấy mã QR" }),
                    )
                    .child(
                        div().text_size(pt(11.5)).text_color(c.muted).text_center().child(
                            "Ứng dụng không chính thức. Đăng nhập ở đây sẽ thoát Zalo ở máy tính khác, và Zalo có thể khoá tài khoản dùng ứng dụng bên thứ ba.",
                        ),
                    ),
            )
            .into_any_element()
    }

    /// Our own title bar; the system still handles dragging, snapping and the three buttons.
    fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let unread = self.model.read(cx).unread();
        let text: SharedString =
            if unread > 0 { format!("Zalo GPUI  ·  {unread} tin chưa đọc").into() } else { "Zalo GPUI".into() };
        let control = |id: &'static str, name: &'static str, area, danger: bool| {
            div()
                .id(id)
                .occlude()
                .w(px(46.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .window_control_area(area)
                .hover(|s| s.bg(if danger { c.danger } else { c.rail_text.opacity(0.16) }))
                .child(icon(name, 16., c.rail_text))
        };
        let max = if window.is_maximized() { "win-restore" } else { "win-max" };
        div()
            .h(BAR)
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .bg(c.rail)
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .pl_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(pt(12.))
                    .text_color(c.rail_text)
                    .window_control_area(WindowControlArea::Drag)
                    .child(icon("chat", 15., c.rail_text))
                    .child(text),
            )
            .child(control("min", "win-min", WindowControlArea::Min, false))
            .child(control("max", max, WindowControlArea::Max, false))
            .child(control("close", "close", WindowControlArea::Close, true))
            .into_any_element()
    }

    /// Shown while no chat is open: what to do next.
    fn welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = colors(cx);
        let m = self.model.read(cx);
        let empty = m.rows.is_empty() || m.sync == Some(SyncState::Never);
        let busy = m.sync_progress();
        let (title, text, action) = match (&m.sync, &busy) {
            (_, Some((text, _))) => ("Đang đồng bộ", text.clone(), None),
            (Some(SyncState::Failed(e)), _) => ("Chưa đồng bộ được", e.clone(), Some("Thử lại")),
            (Some(SyncState::Done { conversations, messages }), _) => {
                ("Đồng bộ xong", format!("{conversations} cuộc trò chuyện, {messages} tin nhắn mới"), None)
            }
            _ if empty => (
                "Lấy tin nhắn về máy này",
                "Zalo giữ tin nhắn trên điện thoại. Bấm đồng bộ rồi đồng ý trên điện thoại để tải 14 ngày gần nhất."
                    .into(),
                Some("Đồng bộ từ điện thoại"),
            ),
            _ => ("Chọn một cuộc trò chuyện", "Nhấn Ctrl+K để tìm nhanh".into(), None),
        };
        let part = busy.and_then(|b| b.1);
        // The warm-up text sits under an opaque cover.
        div()
            .size_full()
            .relative()
            .child(warm_up(&c))
            .child(
                div().absolute().inset_0().bg(c.bg).flex().items_center().justify_center().child(
                    div()
                        .w(px(360.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .size(px(72.))
                                .rounded_full()
                                .bg(c.accent.opacity(0.14))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(
                                    if action.is_some() || part.is_some() { "sync" } else { "chat" },
                                    34.,
                                    c.accent,
                                )),
                        )
                        .child(div().text_size(pt(17.)).font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(div().text_size(pt(13.)).text_color(c.muted).text_center().child(text))
                        .when_some(part, |d, p| {
                            let bar = div().w_full().h(px(5.)).rounded_full().bg(c.border).overflow_hidden();
                            d.child(bar.child(div().h_full().w(relative(p)).rounded_full().bg(c.accent)))
                        })
                        .when_some(action, |d, label| {
                            d.child(
                                div()
                                    .id("sync-now")
                                    .px_5()
                                    .py_2()
                                    .rounded_full()
                                    .bg(c.accent)
                                    .text_color(c.on_accent)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.model.update(cx, |m, cx| m.start_sync(cx))),
                                    )
                                    .child(label),
                            )
                        }),
                ),
            )
            .into_any_element()
    }

    fn banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        let (text, action) = match self.model.read(cx).net {
            Net::Online => return None,
            Net::Offline => ("Chế độ ngoại tuyến: chỉ xem dữ liệu trên máy", None),
            Net::Connecting => ("Đang kết nối…", Some("Thử lại ngay")),
            Net::Replaced => ("Tài khoản đang mở ở máy tính khác.", Some("Dùng ở đây")),
        };
        Some(
            div()
                .flex_none()
                .px_4()
                .py_1()
                .flex()
                .items_center()
                .justify_center()
                .gap_3()
                .bg(c.accent.opacity(0.14))
                .text_size(pt(12.))
                .child(text)
                .when_some(action, |d, label| {
                    d.child(
                        div()
                            .id("reconnect")
                            .text_color(c.accent)
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.model.read(cx).send(Cmd::Reconnect)))
                            .child(label),
                    )
                })
                .into_any_element(),
        )
    }
}

/// Practically invisible text and icons that a chat needs, so the first one opens without a hitch.
fn warm_up(c: &Colors) -> AnyElement {
    let icons = [("sticker", 20.), ("smile", 20.), ("clip", 20.), ("send", 20.), ("people", 20.), ("file", 20.)];
    let marks = [("check", 12.), ("checks", 13.), ("clock", 12.), ("down", 18.), ("arrow", 18.)];
    let line = "Chào 😀😂👍❤️😮😭😡 12:34";
    div()
        .absolute()
        .opacity(0.004)
        .child(div().text_size(pt(14.)).child(line))
        .child(div().text_size(pt(12.)).child(line))
        .child(div().text_size(pt(10.5)).child("0123456789:"))
        .child(div().text_size(pt(15.)).font_weight(FontWeight::SEMIBOLD).child("Chào"))
        .child(div().text_size(pt(13.5)).font_weight(FontWeight::MEDIUM).child("Chào"))
        .child(div().text_size(pt(13.)).italic().child("Chào"))
        .children(icons.into_iter().chain(marks).map(|(name, size)| icon(name, size, c.muted)))
        .into_any_element()
}

fn title(unread: u32, window: &mut Window) {
    let t = if unread > 0 { format!("({unread}) Zalo GPUI") } else { "Zalo GPUI".into() };
    window.set_window_title(&t);
    #[cfg(windows)]
    {
        crate::tray::unread(unread);
        if let Some(hwnd) = settings::hwnd(window) {
            crate::tray::overlay(hwnd, unread);
        }
    }
}

fn alert(window: &Window, cx: &gpui::App) {
    let quiet = cx.global::<settings::Settings>().quiet;
    #[cfg(windows)]
    settings::alert(quiet, window);
    #[cfg(not(windows))]
    let _ = (quiet, window);
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let bar = self.title_bar(window, cx);
        let m = self.model.read(cx);
        let signed_in = matches!(m.login, Login::In);
        let notice = m.notice.clone();
        // Before any list can scroll.
        let me = cx.entity();
        let wheel = move |e: &ScrollEvent, phase: DispatchPhase, window: &mut Window, cx: &mut App| {
            if phase.capture() && e.modifiers.control {
                me.update(cx, |this, cx| this.wheel(e, window, cx));
                cx.stop_propagation();
            }
        };
        let zoom = canvas(|_, _, _| {}, move |_, _, window, _| window.on_mouse_event(wheel)).absolute();
        let base = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(c.bg)
            .text_color(c.text)
            .text_size(pt(14.))
            // Ctrl+C reaches this when no input has anything selected.
            .on_action(|_: &Copy, window, cx| {
                let text = TextSelection::selected_text(window, cx).trim().to_owned();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            })
            .child(TextSelectionLayer)
            .child(zoom)
            .child(bar);
        let base = if signed_in {
            // The sidebar and the timeline are cached, so typing repaints neither. The chat around the timeline
            // must not be: a cached view that redraws forces every cached view inside it to redraw as well.
            let list = (window.viewport_size().width * 0.36).clamp(px(300.), px(364.));
            let side = self.sidebar.clone().cached(StyleRefinement::default().size_full());
            let body = match &self.chat {
                Some(chat) => chat.clone().into_any_element(),
                None => self.welcome(cx),
            };
            base.children(self.banner(cx)).child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w(relative(1.))
                    .flex()
                    .child(div().w(list).h_full().flex_none().child(side))
                    .child(div().flex_1().min_w_0().h_full().child(body)),
            )
        } else {
            base.child(self.sign_in(cx))
        };
        let dialog = self.dialog.as_ref().map(|d| {
            let view = window.viewport_size();
            let cover = div().w(view.width).h(view.height - BAR).child(d.0.clone());
            deferred(anchored().position(point(px(0.), BAR)).child(cover)).with_priority(2)
        });
        // A playing video lies above everything else.
        let watching = self.chat.as_ref().is_some_and(|c| c.read(cx).watching());
        let top = if watching { px(40.) } else { px(112.) };
        base.children(dialog).when_some(notice, |d, text| {
            // Above dialogs and photos, which are often what it is about.
            d.child(
                deferred(
                    div().absolute().top(top).left_0().w_full().flex().justify_center().child(appear(
                        ("notice", text.len()),
                        div()
                            .max_w(px(520.))
                            .px_4()
                            .py_2()
                            .rounded_lg()
                            .bg(c.text)
                            .text_color(c.panel)
                            .text_size(pt(13.))
                            .shadow_lg()
                            .child(text),
                    )),
                )
                .with_priority(3),
            )
        })
    }
}
