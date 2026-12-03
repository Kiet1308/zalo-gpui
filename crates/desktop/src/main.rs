#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
#[cfg(all(windows, feature = "bench"))]
mod bench;
mod chat;
mod clipboard;
mod code;
mod doc;
mod emoji;
#[cfg(windows)]
mod film;
mod friend;
mod glide;
mod group;
mod images;
#[cfg(windows)]
mod logo;
mod media;
mod model;
mod picker;
mod pin;
#[cfg(windows)]
mod player;
#[cfg(windows)]
mod popup;
mod preview;
mod settings;
mod shell;
mod sidebar;
mod stickers;
mod text;
mod theme;
mod timeline;
mod tip;
#[cfg(windows)]
mod tray;
mod update;

use gpui::{App, Entity, KeyBinding, QuitMode, TitlebarOptions, WindowOptions, actions, prelude::*, px, size};
use model::{Changed, Login, Model};
use settings::Settings;
use std::{path::PathBuf, rc::Rc};
use zalo_core::Engine;

actions!(zalo, [Dismiss, FocusSearch, Find, NextChat, PreviousChat, ZoomIn, ZoomOut, ZoomReset]);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    match args.get(1).map(String::as_str) {
        Some(film::FLAG) => return film::run(),
        Some(zalo_core::video::FLAG) => return zalo_core::video::work(),
        _ => {}
    }
    zalo_core::video::use_worker();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    // Shows a data folder without touching the network; used to measure and to read old history.
    let offline = args.iter().skip_while(|a| *a != "--offline").nth(1).map(PathBuf::from);

    #[cfg(windows)]
    if offline.is_none() {
        let wait = if has("--handoff") { 10 } else { 0 };
        if !tray::claim(std::time::Duration::from_secs(wait)) {
            return;
        }
    }
    let dir = offline.clone().unwrap_or_else(model::data_dir);
    let engine = match Engine::start(dir, offline.is_some(), has("--handoff")) {
        Ok(e) => Rc::new(e),
        Err(e) => return fatal(&format!("Không mở được dữ liệu: {e}")),
    };

    #[cfg(windows)]
    if has("--tray") {
        if let Some(thread) = tray::background(&engine) {
            // Back to the conversation that was open when the window was closed.
            let thread = thread.or_else(|| tray::open_argument(&args));
            let mut args = vec!["--handoff".to_owned()];
            if let Some(t) = thread {
                args.extend(["--open".to_owned(), model::tag(t)]);
            }
            if !tray::relaunch(&args) {
                fatal("Không mở lại được ứng dụng");
            }
        }
        return;
    }

    #[cfg(windows)]
    let first = tray::open_argument(&args);
    #[cfg(not(windows))]
    let first = None;

    let app = gpui_platform::application().with_assets(theme::Icons).with_quit_mode(QuitMode::Explicit);
    app.run(move |cx: &mut App| {
        cx.set_app_identity("dev.zalo-gpui", "Zalo GPUI");
        gpui_base::init(cx);
        let settings = Settings::load();
        if settings.scale != 0 {
            theme::set_scale(settings.scale);
        }
        #[cfg(windows)]
        gpui_windows::set_zoom(settings.zoom(), None);
        cx.set_global(settings);
        // A chat is typed and clicked at the same time; the pointer stays visible.
        cx.set_cursor_hide_mode(gpui::CursorHideMode::Never);
        cx.background_spawn(async { chat::clean_temp() }).detach();
        cx.bind_keys([
            KeyBinding::new("escape", Dismiss, None),
            KeyBinding::new("ctrl-k", FocusSearch, None),
            KeyBinding::new("ctrl-f", Find, None),
            KeyBinding::new("ctrl-tab", NextChat, None),
            KeyBinding::new("ctrl-shift-tab", PreviousChat, None),
            KeyBinding::new("alt-down", NextChat, None),
            KeyBinding::new("alt-up", PreviousChat, None),
            KeyBinding::new("ctrl-=", ZoomIn, None),
            KeyBinding::new("ctrl-+", ZoomIn, None),
            KeyBinding::new("ctrl-shift-=", ZoomIn, None),
            KeyBinding::new("ctrl-shift-+", ZoomIn, None),
            KeyBinding::new("ctrl--", ZoomOut, None),
            KeyBinding::new("ctrl-0", ZoomReset, None),
        ]);
        theme::apply(cx.global::<Settings>().appearance(cx.window_appearance()), cx);
        images::init(engine.clone(), cx);
        audio::init(engine.clone(), cx);
        preview::init(engine.clone(), cx);
        let drafts = offline.is_none().then(|| model::data_dir().join("drafts.json"));
        let model = cx.new(|_| Model::new(engine.clone(), first, drafts));

        let m = model.clone();
        let audio = cx.global::<audio::AudioHandle>().0.clone();
        cx.subscribe(&audio, move |_, _: &audio::Failed, cx| {
            m.update(cx, |m, cx| m.notify_user("Không phát được tin nhắn thoại này", cx));
        })
        .detach();

        // Application wide, so they work no matter what has the focus.
        let m = model.clone();
        cx.on_action(move |_: &Dismiss, cx| m.update(cx, |_, cx| cx.emit(Changed::Dismiss)));
        let m = model.clone();
        cx.on_action(move |_: &FocusSearch, cx| m.update(cx, |_, cx| cx.emit(Changed::FocusSearch)));

        let m = model.clone();
        cx.on_action(move |_: &Find, cx| {
            let open = m.read(cx).open.is_some();
            m.update(cx, |_, cx| cx.emit(if open { Changed::Find } else { Changed::FocusSearch }));
        });
        let m = model.clone();
        cx.on_action(move |_: &ZoomIn, cx| m.update(cx, |_, cx| cx.emit(Changed::Zoom(1))));
        let m = model.clone();
        cx.on_action(move |_: &ZoomOut, cx| m.update(cx, |_, cx| cx.emit(Changed::Zoom(-1))));
        let m = model.clone();
        cx.on_action(move |_: &ZoomReset, cx| m.update(cx, |_, cx| cx.emit(Changed::Zoom(0))));
        let m = model.clone();
        cx.on_action(move |_: &NextChat, cx| m.update(cx, |m, cx| m.step(1, cx)));
        let m = model.clone();
        cx.on_action(move |_: &PreviousChat, cx| m.update(cx, |m, cx| m.step(-1, cx)));

        let events = engine.events.clone();
        let weak = model.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(e) = events.recv().await {
                // Drain what is queued so a burst becomes one redraw.
                let batch: Vec<_> = std::iter::once(e).chain(std::iter::from_fn(|| events.try_recv().ok())).collect();
                let alive = weak.update(cx, |m, cx| m.apply_all(batch, cx));
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        let m = model.clone();
        cx.on_system_notification_response(move |r, cx| {
            show(cx);
            if let Some(t) = model::thread_of_tag(&r.tag) {
                m.update(cx, |m, cx| m.select(t, cx));
            }
        });

        let m = model.clone();
        let stay = offline.is_none();
        cx.on_window_closed(move |cx, _| {
            // Signed out there is nothing to wait for, so closing ends the program.
            let stay = stay && matches!(m.read(cx).login, Login::In);
            #[cfg(windows)]
            {
                tray::remove_icon();
                if stay {
                    let mut args = vec!["--tray".to_owned(), "--handoff".into()];
                    if let Some(t) = m.read(cx).open {
                        args.extend(["--open".into(), model::tag(t)]);
                    }
                    tray::relaunch(&args);
                }
            }
            #[cfg(not(windows))]
            let _ = stay;
            cx.quit();
        })
        .detach();

        // Runs however the program ends, also when Windows shuts down.
        let m = model.clone();
        cx.on_app_quit(move |cx| {
            m.read(cx).save_drafts();
            if let Some(w) = cx.windows().first().copied() {
                w.update(cx, |_, window, cx| settings::remember_window(window, cx)).ok();
            }
            async {}
        })
        .detach();

        #[cfg(windows)]
        {
            let tray = tray::start();
            let m = model.clone();
            cx.spawn(async move |cx| {
                while let Ok(e) = tray.recv().await {
                    cx.update(|cx| match e {
                        tray::TrayEvent::Open => show(cx),
                        tray::TrayEvent::OpenThread(t) => {
                            show(cx);
                            if let Some(t) = t {
                                m.update(cx, |m, cx| m.select(t, cx));
                            }
                        }
                        tray::TrayEvent::Wake => m.read(cx).send(zalo_core::Cmd::Woke),
                        tray::TrayEvent::Quit => {
                            tray::remove_icon();
                            cx.quit();
                        }
                    });
                }
            })
            .detach();
        }

        // Not on the way to the first frame, and once every few hours after that.
        if offline.is_none() {
            let m = model.downgrade();
            cx.spawn(async move |cx| {
                update::clean();
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(60)).await;
                    if m.update(cx, |m, cx| m.check_update(cx)).is_err() {
                        break;
                    }
                    cx.background_executor().timer(std::time::Duration::from_secs(6 * 3600)).await;
                }
            })
            .detach();
        }

        open_window(&model, cx);
    });
}

/// Ends this process in favour of a new one, which is the new version after an update.
pub fn restart(open: Option<zalo_core::Thread>, cx: &mut App) {
    #[cfg(windows)]
    {
        tray::remove_icon();
        let mut args = vec!["--handoff".to_owned()];
        if let Some(t) = open {
            args.extend(["--open".into(), model::tag(t)]);
        }
        tray::relaunch(&args);
    }
    #[cfg(not(windows))]
    let _ = open;
    cx.quit();
}

/// Brings the window forward.
fn show(cx: &mut App) {
    if let Some(w) = cx.windows().first() {
        w.update(cx, |_, window, _| window.activate_window()).ok();
    }
}

fn open_window(model: &Entity<Model>, cx: &mut App) {
    let bounds = settings::window_bounds(cx);
    let options = WindowOptions {
        display_id: settings::display(&bounds, cx),
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(720.), px(480.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Zalo GPUI".into()),
            appears_transparent: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let m = model.clone();
    let opened = cx.open_window(options, |window, cx| {
        window.on_window_should_close(cx, |window, cx| {
            settings::remember_window(window, cx);
            true
        });
        let shell = cx.new(|cx| shell::Shell::new(m, window, cx));
        #[cfg(all(windows, feature = "bench"))]
        if let Some(out) = std::env::args().skip_while(|a| a != "--bench").nth(1) {
            bench::start(shell.clone(), out.into(), window);
        }
        shell
    });
    if let Err(e) = opened {
        fatal(&format!("Không mở được cửa sổ: {e}"));
        cx.quit();
    }
    model.update(cx, |_, cx| cx.emit(Changed::App));
}

#[cfg(windows)]
fn fatal(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: both strings are NUL terminated and outlive the call.
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), windows_sys::core::w!("Zalo GPUI"), MB_ICONERROR) };
}

#[cfg(not(windows))]
fn fatal(text: &str) {
    eprintln!("{text}");
}
