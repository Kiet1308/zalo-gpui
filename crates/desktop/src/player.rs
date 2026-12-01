//! Plays a video inside the window. Windows decodes it on the graphics card and shows it on a layer of its own above
//! what gpui draws, so a playing video costs no frames of the rest. Nothing is loaded until one is opened.

use crate::{
    images,
    model::Model,
    settings, text,
    theme::{colors, icon, pt},
};
use gpui::{
    Bounds, Context, Entity, EventEmitter, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    ObjectFit, Pixels, Task, Window, canvas, div, img, prelude::*, px, relative,
};
use std::{cell::Cell, path::PathBuf, rc::Rc, time::Duration};
use zalo_core::Cmd;

/// The video was closed.
pub struct Closed;

/// What is to be played.
#[derive(Clone)]
pub struct Film {
    pub url: String,
    pub thumb: String,
    pub name: String,
    pub w: u32,
    pub h: u32,
}

#[derive(PartialEq)]
enum Stage {
    Opening,
    /// Playing straight from the network did not work out.
    Loading,
    Running,
    Failed,
}

pub struct VideoView {
    model: Entity<Model>,
    film: Film,
    focus: FocusHandle,
    stage: Stage,
    player: Option<sys::Player>,
    /// The first picture is on the screen.
    shown: bool,
    playing: bool,
    waiting: bool,
    ended: bool,
    size: (u32, u32),
    volume: f32,
    muted: bool,
    rate: usize,
    /// Part of the whole while the mouse is dragging the position.
    drag: Option<f32>,
    track: Rc<Cell<Bounds<Pixels>>>,
    loudness: Rc<Cell<Bounds<Pixels>>>,
    loud_drag: bool,
    fullscreen: bool,
    _work: Task<()>,
    _tick: Task<()>,
}

const RATES: [f64; 4] = [1., 1.25, 1.5, 2.];
/// Height of the strips above and below the picture, which must not lie under it.
const TOP: f32 = 52.;
const BOTTOM: f32 = 66.;

impl EventEmitter<Closed> for VideoView {}

impl VideoView {
    pub fn new(model: Entity<Model>, film: Film, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let tick = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let alive = this.update_in(cx, |this, window, cx| {
                    if this.playing {
                        this.attach(window);
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let size = (film.w, film.h);
        let mut this = Self {
            model,
            film,
            focus,
            stage: Stage::Opening,
            player: None,
            shown: false,
            playing: false,
            waiting: true,
            ended: false,
            size,
            volume: 1.,
            muted: false,
            rate: 0,
            drag: None,
            track: Default::default(),
            loudness: Default::default(),
            loud_drag: false,
            fullscreen: false,
            _work: Task::ready(()),
            _tick: tick,
        };
        let m = this.model.read(cx);
        let here = m.saved.get(&this.film.url).filter(|p| p.is_file()).cloned();
        match here {
            Some(path) => this.open(path.to_string_lossy().into_owned(), window, cx),
            None if zalo_core::engine::playable_url(&this.film.url) => this.open(this.film.url.clone(), window, cx),
            None => this.fetch(window, cx),
        }
        this
    }

    /// Opens a file or an address and follows what becomes of it.
    fn open(&mut self, source: String, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = async_channel::unbounded();
        let opened = cx.background_spawn(async move { sys::Player::open(&source, tx) });
        self._work = cx.spawn_in(window, async move |this, cx| {
            let player = opened.await;
            let ok = this.update_in(cx, |this, window, cx| match player {
                Some(p) => {
                    p.play(true);
                    this.player = Some(p);
                    cx.notify();
                    true
                }
                None => {
                    this.broken(window, cx);
                    false
                }
            });
            if !ok.unwrap_or(false) {
                return;
            }
            while let Ok(e) = rx.recv().await {
                if this.update_in(cx, |this, window, cx| this.event(e, window, cx)).is_err() {
                    break;
                }
            }
        });
    }

    /// Brings the file here first.
    fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stage = Stage::Loading;
        self.player = None;
        let (tx, rx) = async_channel::bounded::<Option<PathBuf>>(1);
        let name = format!("video-{}.mp4", zalo_core::now_ms());
        self.model.read(cx).send(Cmd::LocalCopy { url: self.film.url.clone(), name, done: tx });
        self._work = cx.spawn_in(window, async move |this, cx| {
            let path = rx.recv().await.ok().flatten();
            this.update_in(cx, |this, window, cx| match path {
                Some(p) => this.open(p.to_string_lossy().into_owned(), window, cx),
                None => {
                    this.stage = Stage::Failed;
                    cx.notify();
                }
            })
            .ok();
        });
        cx.notify();
    }

    fn broken(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.stage {
            Stage::Opening => self.fetch(window, cx),
            _ => {
                self.player = None;
                self.stage = Stage::Failed;
                cx.notify();
            }
        }
    }

    fn event(&mut self, e: sys::Event, window: &mut Window, cx: &mut Context<Self>) {
        match e {
            sys::Event::Known => match self.player.as_ref().and_then(|p| p.size()) {
                Some(size) => self.size = size,
                None => return self.broken(window, cx),
            },
            sys::Event::Shown => {
                self.stage = Stage::Running;
                self.waiting = false;
            }
            sys::Event::Playing => (self.playing, self.waiting, self.ended) = (true, false, false),
            sys::Event::Paused => self.playing = false,
            sys::Event::Waiting => self.waiting = true,
            sys::Event::Ended => (self.playing, self.ended) = (false, true),
            sys::Event::Failed => return self.broken(window, cx),
        }
        self.attach(window);
        cx.notify();
    }

    /// Puts the picture into the window as soon as there is one.
    fn attach(&mut self, window: &Window) {
        if let (false, Some(p), Some(hwnd)) = (self.shown, &mut self.player, settings::hwnd(window)) {
            self.shown = p.attach(hwnd);
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.player {
            if self.ended {
                p.seek(0.);
            }
            p.play(!self.playing);
        }
        cx.notify();
    }

    fn seek_by(&mut self, secs: f64, cx: &mut Context<Self>) {
        if let Some(p) = &self.player {
            let (at, total) = p.position();
            p.seek((at + secs).clamp(0., total));
            self.ended = false;
        }
        cx.notify();
    }

    fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        self.volume = volume.clamp(0., 1.);
        self.muted = self.volume == 0.;
        if let Some(p) = &self.player {
            p.volume(self.volume, self.muted);
        }
        cx.notify();
    }

    fn mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        if let Some(p) = &self.player {
            p.volume(self.volume, self.muted);
        }
        cx.notify();
    }

    fn next_rate(&mut self, cx: &mut Context<Self>) {
        self.rate = (self.rate + 1) % RATES.len();
        if let Some(p) = &self.player {
            p.rate(RATES[self.rate]);
        }
        cx.notify();
    }

    fn full(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fullscreen = !self.fullscreen;
        window.toggle_fullscreen();
        cx.notify();
    }

    /// Takes the picture off the screen, before this view goes away.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut p) = self.player.take() {
            p.hide();
            // Shutting everything down takes a moment.
            cx.background_spawn(async move { drop(p) }).detach();
        }
        if self.fullscreen {
            self.fullscreen = false;
            window.toggle_fullscreen();
        }
    }

    fn part(at: Pixels, b: Bounds<Pixels>) -> f32 {
        ((at - b.left()) / b.size.width.max(px(1.))).clamp(0., 1.)
    }

    fn pointer(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if e.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if self.drag.is_some() {
            self.drag = Some(Self::part(e.position.x, self.track.get()));
            cx.notify();
        } else if self.loud_drag {
            self.set_volume(Self::part(e.position.x, self.loudness.get()), cx);
        }
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        self.loud_drag = false;
        if let (Some(part), Some(p)) = (self.drag.take(), &self.player) {
            p.seek(p.position().1 * part as f64);
            self.ended = false;
        }
        cx.notify();
    }
}

impl Render for VideoView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let white = gpui::white();
        let view = window.viewport_size();
        let (at, total) = self.player.as_ref().map_or((0., 0.), |p| p.position());
        let part = self.drag.unwrap_or(if total > 0. { (at / total) as f32 } else { 0. });
        let at = if self.drag.is_some() { total * part as f64 } else { at };
        let time = |s: f64| text::minutes(Duration::from_secs_f64(s.max(0.)));
        let round = |id: &'static str, name: &'static str| {
            div()
                .id(id)
                .size(px(38.))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(white.opacity(0.14)))
                .child(icon(name, 20., white))
        };
        // Room for the picture, and the picture in the middle of it.
        let bar = if self.fullscreen { px(0.) } else { crate::shell::BAR };
        let (room_w, room_h) = (view.width.as_f32() - 24., (view.height - bar).as_f32() - TOP - BOTTOM);
        let (w, h) = (self.size.0.max(1) as f32, self.size.1.max(1) as f32);
        let k = (room_w / w).min(room_h / h);
        let (pw, ph) = ((w * k).max(1.), (h * k).max(1.));
        let scale = window.scale_factor();
        let this = cx.weak_entity();
        let place = canvas(
            |_, _, _| {},
            move |b, _, _, cx| {
                this.update(cx, |this, _| {
                    if let Some(p) = &mut this.player {
                        p.place(b, scale);
                    }
                })
                .ok();
            },
        )
        .absolute()
        .size_full();
        let still = if self.shown { None } else { images::get(&self.film.thumb, pw.max(ph), window, cx) };
        let percent = self.model.read(cx).transfers.get(&self.film.url).map(|t| t.describe());
        let note = match self.stage {
            Stage::Failed => Some("Windows không phát được video này".to_owned()),
            Stage::Loading => Some(format!("Đang tải video… {}", percent.unwrap_or_default())),
            Stage::Opening => Some("Đang mở video…".into()),
            Stage::Running if self.waiting => Some("Đang tải tiếp…".into()),
            Stage::Running => None,
        };
        let failed = self.stage == Stage::Failed;
        let track = self.track.clone();
        let loudness = self.loudness.clone();
        let loud = if self.muted { 0. } else { self.volume };
        let slider = |part: f32| {
            div()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(white.opacity(0.28))
                .child(div().h_full().rounded_full().bg(white).w(relative(part)))
        };
        div()
            .id("video")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| match e.keystroke.key.as_str() {
                "space" | "k" => this.toggle(cx),
                "left" => this.seek_by(-5., cx),
                "right" => this.seek_by(5., cx),
                "up" => this.set_volume(this.volume + 0.1, cx),
                "down" => this.set_volume(this.volume - 0.1, cx),
                "m" => this.mute(cx),
                "f" | "f11" => this.full(window, cx),
                _ => {}
            }))
            .on_mouse_move(cx.listener(Self::pointer))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.release(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.release(cx)))
            .occlude()
            .size_full()
            .bg(gpui::black())
            .text_color(white)
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(TOP))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().text_size(pt(13.5)).child(self.film.name.clone()))
                    .child(round("video-save", "down").on_click(cx.listener(|this, _, _, cx| {
                        let (url, name) = (this.film.url.clone(), format!("zalo-{}.mp4", zalo_core::now_ms()));
                        this.model.update(cx, |m, cx| m.open_file(&url, &name, false, cx));
                    })))
                    .child(round("video-close", "close").on_click(cx.listener(|_, _, _, cx| cx.emit(Closed)))),
            )
            .child(
                div().flex_1().min_h_0().flex().items_center().justify_center().child(
                    div()
                        .id("picture")
                        .relative()
                        .w(px(pw))
                        .h(px(ph))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, e: &gpui::ClickEvent, window, cx| {
                            if e.click_count() == 2 {
                                this.full(window, cx);
                            }
                            this.toggle(cx);
                        }))
                        .when_some(still, |d, i| d.child(img(i).size_full().object_fit(ObjectFit::Contain)))
                        .child(place)
                        .when_some(note, |d, text| {
                            let label = div().px_4().py_2().rounded_full().bg(c.shade).text_size(pt(13.)).child(text);
                            d.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .child(label)
                                    .when(failed, |d| {
                                        d.child(
                                            div()
                                                .id("video-outside")
                                                .px_4()
                                                .py_2()
                                                .rounded_lg()
                                                .bg(c.accent)
                                                .text_size(pt(13.))
                                                .child("Mở bằng trình phát của Windows")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    let url = this.film.url.clone();
                                                    let name = format!("zalo-{}.mp4", zalo_core::now_ms());
                                                    this.model.update(cx, |m, cx| m.open_file(&url, &name, true, cx));
                                                })),
                                        )
                                    }),
                            )
                        }),
                ),
            )
            .child(
                div()
                    .h(px(BOTTOM))
                    .flex_none()
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(pt(12.5))
                    .child(
                        round("video-play", if self.playing { "pause" } else { "play" })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
                    )
                    .child(div().flex_none().w(px(96.)).child(format!("{} / {}", time(at), time(total))))
                    .child(
                        div()
                            .id("video-track")
                            .flex_1()
                            .h(px(24.))
                            .relative()
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                    this.drag = Some(Self::part(e.position.x, this.track.get()));
                                    cx.notify();
                                }),
                            )
                            .child(canvas(move |b, _, _| track.set(b), |_, _, _, _| {}).absolute().size_full())
                            .child(slider(part)),
                    )
                    .child(
                        round("video-mute", if loud == 0. { "no-sound" } else { "sound" })
                            .on_click(cx.listener(|this, _, _, cx| this.mute(cx))),
                    )
                    .child(
                        div()
                            .id("video-volume")
                            .w(px(80.))
                            .h(px(24.))
                            .flex_none()
                            .relative()
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                    this.loud_drag = true;
                                    this.set_volume(Self::part(e.position.x, this.loudness.get()), cx);
                                }),
                            )
                            .child(canvas(move |b, _, _| loudness.set(b), |_, _, _, _| {}).absolute().size_full())
                            .child(slider(loud)),
                    )
                    .child(
                        div()
                            .id("video-rate")
                            .w(px(48.))
                            .py(px(4.))
                            .flex_none()
                            .flex()
                            .justify_center()
                            .rounded_full()
                            .bg(white.opacity(0.14))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.next_rate(cx)))
                            .child(format!("{}x", RATES[self.rate])),
                    )
                    .child(
                        round("video-full", "expand")
                            .on_click(cx.listener(|this, _, window, cx| this.full(window, cx))),
                    ),
            )
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use windows::{
        Win32::{
            Foundation::{HANDLE, HMODULE, HWND, RECT},
            Graphics::{
                Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
                Direct3D11::*,
                DirectComposition::*,
                Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice, IDXGIDevice3},
            },
            Media::MediaFoundation::*,
            System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
        },
        core::{BSTR, Interface, Result, implement},
    };

    pub enum Event {
        /// Size and length are there.
        Known,
        Shown,
        Playing,
        Paused,
        Waiting,
        Ended,
        Failed,
    }

    #[implement(IMFMediaEngineNotify)]
    struct Listener(async_channel::Sender<Event>);

    impl IMFMediaEngineNotify_Impl for Listener_Impl {
        fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
            let said = match MF_MEDIA_ENGINE_EVENT(event as i32) {
                MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA => Event::Known,
                MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY => Event::Shown,
                MF_MEDIA_ENGINE_EVENT_PLAYING => Event::Playing,
                MF_MEDIA_ENGINE_EVENT_PAUSE => Event::Paused,
                MF_MEDIA_ENGINE_EVENT_WAITING => Event::Waiting,
                MF_MEDIA_ENGINE_EVENT_ENDED => Event::Ended,
                MF_MEDIA_ENGINE_EVENT_ERROR => Event::Failed,
                _ => return Ok(()),
            };
            let _ = self.0.try_send(said);
            Ok(())
        }
    }

    struct Screen {
        device: IDCompositionDevice,
        target: IDCompositionTarget,
        visual: IDCompositionVisual,
    }

    pub struct Player {
        engine: IMFMediaEngineEx,
        // The engine draws with it.
        d3d: ID3D11Device,
        _manager: IMFDXGIDeviceManager,
        screen: Option<Screen>,
        at: RECT,
    }

    // SAFETY: the media engine, Direct3D (with its lock on) and DirectComposition may be used from any thread.
    unsafe impl Send for Player {}

    fn device(kind: D3D_DRIVER_TYPE, flags: D3D11_CREATE_DEVICE_FLAG) -> Result<ID3D11Device> {
        let mut device = None;
        // SAFETY: the device is written to a local variable.
        unsafe {
            D3D11CreateDevice(
                None,
                kind,
                HMODULE::default(),
                flags | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
        }
        device.ok_or_else(windows::core::Error::empty)
    }

    impl Player {
        /// Blocks for a moment; not for the main thread. `source` is a path or an address.
        pub fn open(source: &str, events: async_channel::Sender<Event>) -> Option<Self> {
            Self::start(source, events).ok()
        }

        fn start(source: &str, events: async_channel::Sender<Event>) -> Result<Self> {
            // SAFETY: plain object creation; everything handed over is counted.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| _ = MFStartup(MF_VERSION, MFSTARTUP_FULL));
                let d3d = device(D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
                    .or_else(|_| device(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_FLAG(0)))?;
                let _ = d3d.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
                let (mut token, mut manager) = (0, None);
                MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
                let manager = manager.ok_or_else(windows::core::Error::empty)?;
                manager.ResetDevice(&d3d, token)?;
                let mut how = None;
                MFCreateAttributes(&mut how, 3)?;
                let how = how.ok_or_else(windows::core::Error::empty)?;
                let listener: IMFMediaEngineNotify = Listener(events).into();
                how.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &listener)?;
                how.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
                how.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
                let factory: IMFMediaEngineClassFactory =
                    CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
                let engine: IMFMediaEngineEx = factory.CreateInstance(0, &how)?.cast()?;
                engine.SetAutoPlay(false)?;
                engine.SetSource(&BSTR::from(source))?;
                Ok(Self { engine, d3d, _manager: manager, screen: None, at: RECT::default() })
            }
        }

        /// Puts the picture on a layer of the window, above everything else in it.
        pub fn attach(&mut self, hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
            let attach = || -> Result<Screen> {
                // SAFETY: the window belongs to this program and outlives the layer.
                unsafe {
                    // Only possible once the size is known.
                    self.engine.EnableWindowlessSwapchainMode(true)?;
                    let handle: HANDLE = self.engine.GetVideoSwapchainHandle()?;
                    if handle.is_invalid() {
                        return Err(windows::core::Error::empty());
                    }
                    let dxgi: IDXGIDevice = self.d3d.cast()?;
                    let device: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
                    let target = device.CreateTargetForHwnd(HWND(hwnd), true)?;
                    let visual = device.CreateVisual()?;
                    let surface = device.CreateSurfaceFromHandle(handle)?;
                    visual.SetContent(&surface)?;
                    target.SetRoot(&visual)?;
                    Ok(Screen { device, target, visual })
                }
            };
            if self.screen.is_none() {
                self.screen = attach().ok();
            }
            self.screen.is_some()
        }

        /// Takes the picture off the window.
        pub fn hide(&mut self) {
            self.play(false);
            if let Some(s) = self.screen.take() {
                // SAFETY: plain calls.
                unsafe {
                    let _ = s.target.SetRoot(None);
                    let _ = s.device.Commit();
                }
            }
        }

        /// Where the picture goes, in logical pixels.
        pub fn place(&mut self, b: Bounds<Pixels>, scale: f32) {
            let Some(s) = &self.screen else { return };
            let px = |v: Pixels| (v.as_f32() * scale).round() as i32;
            let at = RECT { left: px(b.left()), top: px(b.top()), right: px(b.right()), bottom: px(b.bottom()) };
            if at == self.at {
                return;
            }
            self.at = at;
            let inner = RECT { left: 0, top: 0, right: at.right - at.left, bottom: at.bottom - at.top };
            // SAFETY: the rectangles outlive the calls.
            unsafe {
                let _ = self.engine.UpdateVideoStream(None, Some(&inner), None);
                let _ = s.visual.SetOffsetX2(at.left as f32);
                let _ = s.visual.SetOffsetY2(at.top as f32);
                let _ = s.device.Commit();
            }
        }

        pub fn size(&self) -> Option<(u32, u32)> {
            let (mut w, mut h) = (0, 0);
            // SAFETY: writes to local variables.
            unsafe { self.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h)) }.ok()?;
            (w > 0 && h > 0).then_some((w, h))
        }

        pub fn play(&self, on: bool) {
            // SAFETY: plain call.
            let _ = unsafe { if on { self.engine.Play() } else { self.engine.Pause() } };
        }

        pub fn seek(&self, secs: f64) {
            // SAFETY: plain call.
            let _ = unsafe { self.engine.SetCurrentTime(secs) };
        }

        pub fn volume(&self, volume: f32, muted: bool) {
            // SAFETY: plain calls.
            unsafe {
                let _ = self.engine.SetVolume(volume as f64);
                let _ = self.engine.SetMuted(muted);
            }
        }

        pub fn rate(&self, rate: f64) {
            // SAFETY: plain call.
            let _ = unsafe { self.engine.SetPlaybackRate(rate) };
        }

        /// Seconds played, and in all. 0 while unknown.
        pub fn position(&self) -> (f64, f64) {
            // SAFETY: plain calls.
            let (at, total) = unsafe { (self.engine.GetCurrentTime(), self.engine.GetDuration()) };
            let known = |v: f64| if v.is_finite() && v > 0. { v } else { 0. };
            (known(at), known(total))
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            self.hide();
            // SAFETY: last use of all of them.
            unsafe {
                let _ = self.engine.SetSource(&BSTR::new());
                let _ = self.engine.Shutdown();
                // Without these the driver holds on to what it allocated for the pictures.
                if let Ok(context) = self.d3d.GetImmediateContext() {
                    context.ClearState();
                    context.Flush();
                }
                if let Ok(dxgi) = self.d3d.cast::<IDXGIDevice3>() {
                    dxgi.Trim();
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Instant;

        /// `ZALO_VIDEO=<file or address> cargo test -p zalo-desktop player -- --ignored --nocapture`
        #[test]
        #[ignore]
        fn plays() {
            let source = std::env::var("ZALO_VIDEO").expect("ZALO_VIDEO");
            let (tx, rx) = async_channel::unbounded();
            let start = Instant::now();
            let p = Player::open(&source, tx).expect("opens");
            p.volume(0., true);
            p.play(true);
            let mut shown = false;
            while start.elapsed() < Duration::from_secs(12) {
                match rx.try_recv() {
                    Ok(Event::Known) => println!("{:?} after {:?}", p.size(), start.elapsed()),
                    Ok(Event::Shown) => {
                        println!("first picture after {:?}", start.elapsed());
                        shown = true;
                    }
                    Ok(Event::Failed) => panic!("failed after {:?}", start.elapsed()),
                    Ok(_) => {}
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
                if shown && p.position().0 > 1. {
                    break;
                }
            }
            println!("{:?} after {:?}", p.position(), start.elapsed());
            assert!(shown && p.position().0 > 0.5);
        }
    }
}
