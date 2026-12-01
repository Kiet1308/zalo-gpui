//! Notifications drawn by this program itself, so they look the same on every Windows and do not depend on its
//! notification settings. Runs on the thread of the tray icon, with or without the main window. Nothing is loaded
//! before the first one shows up, and everything is let go of after the last one.

use crate::{
    settings::{Settings, ThemeChoice},
    text,
    tray::{self, TrayEvent},
};
use std::{cell::RefCell, sync::Mutex, time::Instant};
use windows::{
    Win32::{
        Foundation::{
            COLORREF, D2DERR_RECREATE_TARGET, ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
        },
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::*,
            Imaging::*,
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx},
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
            Threading::{GetCurrentProcess, SetProcessWorkingSetSize},
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            Shell::{
                QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHCreateMemStream,
                SHQueryUserNotificationState,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{Result, w},
};
use windows_numerics::Vector2;
use zalo_core::Thread;

pub struct Note {
    /// What a click opens.
    pub thread: Option<Thread>,
    pub title: String,
    pub text: String,
    /// Avatar, as an encoded picture.
    pub face: Option<Vec<u8>>,
}

enum Job {
    Show(Note),
    Dismiss(Thread),
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(vec![]);

/// Shows a notification. May be called from any thread.
pub fn show(note: Note) {
    push(Job::Show(note));
}

/// The conversation is being read, so its notification has served its purpose.
pub fn dismiss(t: Thread) {
    push(Job::Dismiss(t));
}

fn push(job: Job) {
    JOBS.lock().unwrap_or_else(|e| e.into_inner()).push(job);
    tray::wake_popups();
}

const CLASS: windows::core::PCWSTR = w!("ZaloGpuiPopup");
/// Logical pixels.
const WIDTH: f32 = 348.;
const HEIGHT: f32 = 86.;
const SHADOW: f32 = 16.;
const GAP: f32 = 10.;
const FACE: f32 = 50.;
const MOST: usize = 3;
const STAY: u32 = 6000;
const ENTER: f32 = 220.;
const LEAVE: f32 = 140.;
const MOVE: f32 = 180.;
const ANIMATE: usize = 1;
const EXPIRE: usize = 2;

struct Card {
    hwnd: HWND,
    note: Note,
    /// Messages this one stands for.
    count: u32,
    canvas: Canvas,
    scale: f32,
    born: Instant,
    leaving: Option<Instant>,
    hover: bool,
    over_close: bool,
    /// Where it was and where it goes, in physical pixels, and since when.
    from: f32,
    to: f32,
    moved: Instant,
}

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: the window belongs to this thread and is not used after this.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// A bitmap that GDI and Direct2D both draw on.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    w: i32,
    h: i32,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Result<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: both objects are freed together in `drop`.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).inspect_err(|_| {
                let _ = DeleteDC(dc);
            })?;
            SelectObject(dc, bitmap.into());
            Ok(Self { dc, bitmap, w, h })
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: created in `new` and used by nobody else.
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

struct Gfx {
    target: ID2D1DCRenderTarget,
    dwrite: IDWriteFactory,
    wic: Option<IWICImagingFactory>,
}

thread_local! {
    static CARDS: RefCell<Vec<Card>> = const { RefCell::new(vec![]) };
    static GFX: RefCell<Option<Gfx>> = const { RefCell::new(None) };
}

impl Gfx {
    fn new() -> Result<Self> {
        // SAFETY: plain object creation on this thread.
        unsafe {
            // Already done differently is fine as well.
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let kind = D2D1_RENDER_TARGET_PROPERTIES {
                // Not through the graphics driver, which would cost 50 MB for a few rounded corners.
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                ..Default::default()
            };
            Ok(Self {
                target: d2d.CreateDCRenderTarget(&kind)?,
                dwrite: DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?,
                wic: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok(),
            })
        }
    }

    fn brush(&self, rgb: u32, alpha: f32) -> Result<ID2D1SolidColorBrush> {
        let part = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.;
        let color = D2D1_COLOR_F { r: part(16), g: part(8), b: part(0), a: alpha };
        // SAFETY: the target is alive.
        unsafe { self.target.CreateSolidColorBrush(&color, None) }
    }

    fn layout(&self, text: &str, size: f32, bold: bool, w: f32, lines: u32) -> Result<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let weight = if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL };
        // SAFETY: plain calls; `wide` outlives the call that copies it.
        unsafe {
            let format = self.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("vi-vn"),
            )?;
            if lines == 1 {
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            }
            let dots = self.dwrite.CreateEllipsisTrimmingSign(&format)?;
            let cut = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            format.SetTrimming(&cut, &dots)?;
            self.dwrite.CreateTextLayout(&wide, &format, w, size * 1.36 * lines as f32)
        }
    }

    fn face(&self, bytes: &[u8]) -> Result<ID2D1Bitmap> {
        let wic = self.wic.as_ref().ok_or_else(windows::core::Error::empty)?;
        // SAFETY: the stream holds a copy of the bytes.
        unsafe {
            let stream = SHCreateMemStream(Some(bytes)).ok_or_else(windows::core::Error::empty)?;
            let decoder = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            let frame = decoder.GetFrame(0)?;
            let convert = wic.CreateFormatConverter()?;
            convert.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.,
                WICBitmapPaletteTypeCustom,
            )?;
            self.target.CreateBitmapFromWicBitmap(&convert, None)
        }
    }

    /// Draws a card in logical pixels.
    fn draw(&self, card: &Card, dark: bool) -> Result<()> {
        let t = &self.target;
        let (panel, line, ink, muted, accent) = match dark {
            true => (0x252b33, 0x3a424d, 0xeef2f6, 0xa7b2be, 0x4a9dff),
            false => (0xffffff, 0xdfe5ec, 0x1b2430, 0x5f6b7a, 0x1b6fe0),
        };
        let canvas = &card.canvas;
        let dpi = 96. * card.scale;
        let all = RECT { left: 0, top: 0, right: canvas.w, bottom: canvas.h };
        let round = |inset: f32, dy: f32, radius: f32| D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: SHADOW + inset,
                top: SHADOW + inset + dy,
                right: SHADOW + WIDTH - inset,
                bottom: SHADOW + HEIGHT - inset + dy,
            },
            radiusX: radius,
            radiusY: radius,
        };
        // SAFETY: everything drawn with lives until `EndDraw`.
        unsafe {
            t.BindDC(canvas.dc, &all)?;
            t.SetDpi(dpi, dpi);
            t.BeginDraw();
            t.Clear(Some(&D2D1_COLOR_F::default()));
            let shade = self.brush(0, if dark { 0.04 } else { 0.011 })?;
            for i in 0..12 {
                let grow = 12. - i as f32;
                t.FillRoundedRectangle(&round(-grow, 3., 14. + grow), &shade);
            }
            t.FillRoundedRectangle(&round(0., 0., 14.), &self.brush(panel, 1.)?);
            t.DrawRoundedRectangle(&round(0.5, 0., 13.5), &self.brush(line, 1.)?, 1., None);

            // Avatar, or the first letters of the name.
            let (x, y) = (SHADOW + 16., SHADOW + (HEIGHT - FACE) / 2.);
            let disc = D2D1_ELLIPSE {
                point: Vector2 { X: x + FACE / 2., Y: y + FACE / 2. },
                radiusX: FACE / 2.,
                radiusY: FACE / 2.,
            };
            let face = card.note.face.as_deref().and_then(|b| self.face(b).ok());
            match face {
                Some(bitmap) => {
                    let size = bitmap.GetSize();
                    let k = FACE / size.width.min(size.height).max(1.);
                    let brush = t.CreateBitmapBrush(
                        &bitmap,
                        Some(&D2D1_BITMAP_BRUSH_PROPERTIES {
                            interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            ..Default::default()
                        }),
                        None,
                    )?;
                    brush.SetTransform(&windows_numerics::Matrix3x2 {
                        M11: k,
                        M12: 0.,
                        M21: 0.,
                        M22: k,
                        M31: x + (FACE - size.width * k) / 2.,
                        M32: y + (FACE - size.height * k) / 2.,
                    });
                    t.FillEllipse(&disc, &brush);
                }
                None => {
                    t.FillEllipse(&disc, &self.brush(accent, 0.2)?);
                    let letters = self.layout(&text::initials(&card.note.title), 18., true, FACE, 1)?;
                    letters.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    let top = y + (FACE - 24.) / 2.;
                    t.DrawTextLayout(
                        Vector2 { X: x, Y: top },
                        &letters,
                        &self.brush(accent, 1.)?,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }

            let left = x + FACE + 14.;
            let right = SHADOW + WIDTH - 16.;
            let options = D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT;
            let mut room = right - left - 24.;
            if card.count > 1 {
                let label = if card.count > 99 { "99+".into() } else { card.count.to_string() };
                let n = self.layout(&label, 11., true, 34., 1)?;
                n.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                let w = 16. + 6. * label.len() as f32;
                let (l, top) = (right - 24. - w, SHADOW + 14.);
                let pill = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: l, top, right: l + w, bottom: top + 18. },
                    radiusX: 9.,
                    radiusY: 9.,
                };
                t.FillRoundedRectangle(&pill, &self.brush(accent, 1.)?);
                let white = self.brush(0xffffff, 1.)?;
                t.DrawTextLayout(Vector2 { X: l + w / 2. - 17., Y: top + 1.2 }, &n, &white, options);
                room -= w + 6.;
            }
            let title = self.layout(&card.note.title, 14.5, true, room, 1)?;
            t.DrawTextLayout(Vector2 { X: left, Y: SHADOW + 12. }, &title, &self.brush(ink, 1.)?, options);
            let body = self.layout(&card.note.text, 13., false, right - left, 2)?;
            t.DrawTextLayout(Vector2 { X: left, Y: SHADOW + 35. }, &body, &self.brush(muted, 1.)?, options);

            if card.hover {
                let (cx, cy, r) = (right - 4., SHADOW + 21., 11.);
                let ring = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r };
                t.FillEllipse(&ring, &self.brush(ink, if card.over_close { 0.16 } else { 0.07 })?);
                let pen = self.brush(if card.over_close { ink } else { muted }, 1.)?;
                for (a, b) in [(-3.6, 3.6), (3.6, -3.6)] {
                    let from = Vector2 { X: cx - 3.6, Y: cy + a };
                    t.DrawLine(from, Vector2 { X: cx + 3.6, Y: cy + b }, &pen, 1.5, None);
                }
            }
            let done = t.EndDraw(None, None);
            done.map_err(|e| if e.code() == D2DERR_RECREATE_TARGET { windows::core::Error::empty() } else { e })
        }
    }
}

/// Follows the choice in the settings, or Windows.
fn dark(settings: &Settings) -> bool {
    match settings.theme {
        ThemeChoice::Dark => true,
        ThemeChoice::Light => false,
        ThemeChoice::System => {
            let (mut light, mut size) = (1u32, 4u32);
            // SAFETY: reads one number into `light`.
            let found = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                    w!("AppsUseLightTheme"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some((&raw mut light).cast()),
                    Some(&mut size),
                )
            };
            found == ERROR_SUCCESS && light == 0
        }
    }
}

/// Games, films and presentations are not interrupted.
fn busy() -> bool {
    // SAFETY: plain query.
    let state = unsafe { SHQueryUserNotificationState() };
    state.is_ok_and(|s| [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE].contains(&s))
}

/// The part of the main screen that is not taken by the taskbar, and the size of a logical pixel there.
fn screen() -> (RECT, f32) {
    // SAFETY: plain queries into local variables.
    unsafe {
        let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let (mut x, mut y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        (info.rcWork, x as f32 / 96.)
    }
}

/// Works off what other threads asked for. Returns a note that could not be drawn.
pub fn run() -> Vec<Note> {
    let jobs = std::mem::take(&mut *JOBS.lock().unwrap_or_else(|e| e.into_inner()));
    let mut failed = vec![];
    for job in jobs {
        match job {
            Job::Dismiss(t) => close(|c| c.note.thread == Some(t)),
            Job::Show(_) if Settings::load().no_popup || busy() => {}
            Job::Show(note) => {
                if let Err(note) = add(note) {
                    failed.push(*note);
                }
            }
        }
    }
    failed
}

fn add(note: Note) -> std::result::Result<(), Box<Note>> {
    let same = CARDS.with_borrow_mut(|cards| {
        let found = cards.iter_mut().find(|c| c.leaving.is_none() && c.note.thread == note.thread)?;
        found.count += 1;
        found.note.text = note.text.clone();
        found.note.title = note.title.clone();
        found.born = Instant::now() - std::time::Duration::from_millis(ENTER as u64);
        Some(found.hwnd)
    });
    if let Some(hwnd) = same {
        paint(hwnd);
        expire(hwnd, STAY);
        return Ok(());
    }
    let (area, scale) = screen();
    let (w, h) = (((WIDTH + SHADOW * 2.) * scale) as i32, ((HEIGHT + SHADOW * 2.) * scale) as i32);
    let Ok(canvas) = Canvas::new(w, h) else { return Err(Box::new(note)) };
    let Some(hwnd) = window() else { return Err(Box::new(note)) };
    let at = area.bottom as f32 - (HEIGHT + SHADOW + GAP) * scale;
    let now = Instant::now();
    let card = Card {
        hwnd,
        note,
        count: 1,
        canvas,
        scale,
        born: now,
        leaving: None,
        hover: false,
        over_close: false,
        from: at,
        to: at,
        moved: now,
    };
    CARDS.with_borrow_mut(|c| c.push(card));
    if !paint(hwnd) {
        let card = CARDS.with_borrow_mut(|c| c.pop());
        GFX.with_borrow_mut(Option::take);
        return card.map_or(Ok(()), |mut c| {
            let empty = Note { thread: None, title: String::new(), text: String::new(), face: None };
            Err(Box::new(std::mem::replace(&mut c.note, empty)))
        });
    }
    // SAFETY: shows without taking the focus.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    expire(hwnd, STAY);
    // The oldest makes room.
    let over = CARDS.with_borrow(|c| {
        let open: Vec<_> = c.iter().filter(|c| c.leaving.is_none()).map(|c| c.hwnd).collect();
        open[..open.len().saturating_sub(MOST)].to_vec()
    });
    close(|c| over.contains(&c.hwnd));
    arrange();
    Ok(())
}

fn window() -> Option<HWND> {
    // SAFETY: the class and the window belong to this thread.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            ..Default::default()
        };
        // Fails when it exists already.
        RegisterClassW(&class);
        let style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        CreateWindowExW(style, CLASS, w!("Zalo GPUI"), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None).ok()
    }
}

fn ease(since: Instant, ms: f32) -> f32 {
    let t = (since.elapsed().as_secs_f32() * 1000. / ms).min(1.);
    1. - (1. - t).powi(3)
}

/// Redraws a card and puts it where it belongs.
fn paint(hwnd: HWND) -> bool {
    let drawn = CARDS.with_borrow(|cards| {
        let Some(card) = cards.iter().find(|c| c.hwnd == hwnd) else { return true };
        GFX.with_borrow_mut(|g| {
            if g.is_none() {
                *g = Gfx::new().ok();
            }
            let dark = dark(&Settings::load());
            g.as_ref().is_some_and(|g| g.draw(card, dark).is_ok())
        })
    });
    drawn && place(hwnd)
}

/// Moves and fades a card. Returns false when it cannot be shown.
fn place(hwnd: HWND) -> bool {
    CARDS.with_borrow(|cards| {
        let Some(c) = cards.iter().find(|c| c.hwnd == hwnd) else { return true };
        let (area, _) = screen();
        let enter = ease(c.born, ENTER);
        let leave = c.leaving.map_or(0., |l| ease(l, LEAVE));
        let alpha = (enter * (1. - leave)).clamp(0., 1.);
        let slide = (1. - enter) * 48. * c.scale;
        let x = area.right as f32 - (WIDTH + SHADOW + 14.) * c.scale + slide;
        let y = c.from + (c.to - c.from) * ease(c.moved, MOVE) - SHADOW * c.scale;
        let at = POINT { x: x as i32, y: y as i32 };
        let size = SIZE { cx: c.canvas.w, cy: c.canvas.h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: (alpha * 255.) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        // SAFETY: all pointers are to local variables.
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&at),
                Some(&size),
                Some(c.canvas.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok()
        }
    })
}

/// Stacks the cards from the bottom up, newest lowest, and starts moving them there.
fn arrange() {
    let (area, _) = screen();
    CARDS.with_borrow_mut(|cards| {
        let mut bottom = area.bottom as f32;
        for c in cards.iter_mut().rev().filter(|c| c.leaving.is_none()) {
            bottom -= (HEIGHT + GAP) * c.scale;
            if c.to != bottom {
                c.from += (c.to - c.from) * ease(c.moved, MOVE);
                (c.to, c.moved) = (bottom, Instant::now());
            }
        }
        for c in cards.iter() {
            // SAFETY: a timer of our own window.
            unsafe { SetTimer(Some(c.hwnd), ANIMATE, 10, None) };
        }
    });
}

fn expire(hwnd: HWND, ms: u32) {
    // SAFETY: a timer of our own window.
    unsafe { SetTimer(Some(hwnd), EXPIRE, ms, None) };
}

fn close(which: impl Fn(&Card) -> bool) {
    let any = CARDS.with_borrow_mut(|cards| {
        let mut any = false;
        for c in cards.iter_mut().filter(|c| c.leaving.is_none() && which(c)) {
            c.leaving = Some(Instant::now());
            any = true;
        }
        any
    });
    if any {
        arrange();
    }
}

/// One step of whatever is moving. Cards that have faded away are dropped.
fn animate(hwnd: HWND) {
    place(hwnd);
    let (gone, still) = CARDS.with_borrow_mut(|cards| {
        let Some(i) = cards.iter().position(|c| c.hwnd == hwnd) else { return (None, true) };
        let c = &cards[i];
        if c.leaving.is_some_and(|l| ease(l, LEAVE) >= 1.) {
            return (Some(cards.remove(i)), true);
        }
        (None, ease(c.born, ENTER) >= 1. && ease(c.moved, MOVE) >= 1. && c.leaving.is_none())
    });
    if still && gone.is_none() {
        // SAFETY: a timer of our own window.
        unsafe {
            let _ = KillTimer(Some(hwnd), ANIMATE);
        }
    }
    // Destroying the window calls back into this module, so nothing may be borrowed.
    drop(gone);
    if CARDS.with_borrow(Vec::is_empty) && GFX.with_borrow_mut(Option::take).is_some() {
        // SAFETY: only hands back memory that is not in use.
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
}

/// Whether a point, in physical pixels of the window, is on the card and on its close button.
fn hit(hwnd: HWND, lp: LPARAM) -> (bool, bool) {
    let scale = CARDS.with_borrow(|c| c.iter().find(|c| c.hwnd == hwnd).map_or(1., |c| c.scale));
    let x = (lp.0 & 0xffff) as i16 as f32 / scale - SHADOW;
    let y = (lp.0 >> 16 & 0xffff) as i16 as f32 / scale - SHADOW;
    let on = (0. ..WIDTH).contains(&x) && (0. ..HEIGHT).contains(&y);
    (on, on && x > WIDTH - 36. && y < 38.)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == ANIMATE => animate(hwnd),
        WM_TIMER if wp.0 == EXPIRE => close(|c| c.hwnd == hwnd),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let (on, over_close) = hit(hwnd, lp);
            let changed = CARDS.with_borrow_mut(|cards| {
                let Some(c) = cards.iter_mut().find(|c| c.hwnd == hwnd) else { return false };
                let changed = (c.hover, c.over_close) != (on, over_close);
                (c.hover, c.over_close) = (on, over_close);
                changed
            });
            if changed {
                // SAFETY: plain calls on our own window.
                unsafe {
                    let _ = KillTimer(Some(hwnd), EXPIRE);
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        ..Default::default()
                    };
                    let _ = TrackMouseEvent(&mut track);
                }
                paint(hwnd);
            }
        }
        // WM_MOUSELEAVE
        0x02a3 => {
            CARDS.with_borrow_mut(|cards| {
                if let Some(c) = cards.iter_mut().find(|c| c.hwnd == hwnd) {
                    (c.hover, c.over_close) = (false, false);
                }
            });
            paint(hwnd);
            expire(hwnd, STAY / 2);
        }
        WM_LBUTTONUP => {
            let (on, over_close) = hit(hwnd, lp);
            let thread = CARDS.with_borrow(|c| c.iter().find(|c| c.hwnd == hwnd).and_then(|c| c.note.thread));
            if on {
                close(|c| c.hwnd == hwnd);
            }
            if on && !over_close {
                tray::emit(TrayEvent::OpenThread(thread));
            }
        }
        WM_RBUTTONUP => close(|c| c.hwnd == hwnd),
        // SAFETY: forwards the unmodified arguments.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shows some for a few seconds: `cargo test -p zalo-desktop shows -- --ignored`.
    #[test]
    #[ignore]
    fn shows() {
        let _events = tray::start();
        std::thread::sleep(std::time::Duration::from_millis(400));
        for (i, (title, text)) in [
            ("Nguyễn An", "Mai mình họp lúc 9 giờ nhé"),
            ("Nhóm gia đình", "Mẹ: Cuối tuần về ăn cơm nha con 😘 nhớ mua thêm trái cây và sữa cho bà"),
            ("Trần Bình", "[Hình ảnh]"),
            ("Nhóm gia đình", "Ba: Ok 👍"),
            ("Lê Châu", "Gửi bạn tài liệu"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = if i == 3 { 1 } else { i as u64 };
            let thread = Some(Thread { kind: zalo_core::Kind::User, id });
            show(Note { thread, title: title.into(), text: text.into(), face: None });
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        std::thread::sleep(std::time::Duration::from_secs(9));
        tray::remove_icon();
    }

    /// Writes pictures to look at: `cargo test -p zalo-desktop popup -- --ignored`.
    #[test]
    #[ignore]
    fn draws_cards() {
        let gfx = Gfx::new().unwrap();
        let dir = std::env::temp_dir();
        let long = "Mai mình họp lúc 9 giờ nhé, nhớ mang theo tài liệu và báo cho mọi người trong nhóm biết 👍😂❤️";
        for (i, (dark, scale, count, hover)) in
            [(false, 1.5, 1, false), (true, 1.5, 3, true), (false, 1., 12, true)].into_iter().enumerate()
        {
            let (w, h) = (((WIDTH + SHADOW * 2.) * scale) as i32, ((HEIGHT + SHADOW * 2.) * scale) as i32);
            let now = Instant::now();
            let card = Card {
                hwnd: HWND::default(),
                note: Note {
                    thread: None,
                    title: if i == 0 {
                        "Nguyễn Thị Hồng Nhung có tên rất là dài luôn"
                    } else {
                        "Nhóm gia đình"
                    }
                    .into(),
                    text: if i == 2 { "Ok nhé 👍".into() } else { long.into() },
                    face: None,
                },
                count,
                canvas: Canvas::new(w, h).unwrap(),
                scale,
                born: now,
                leaving: None,
                hover,
                over_close: i == 2,
                from: 0.,
                to: 0.,
                moved: now,
            };
            gfx.draw(&card, dark).unwrap();
            let mut px = vec![0u8; (w * h * 4) as usize];
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: the buffer covers the bitmap.
            unsafe {
                let _ = GdiFlush();
                let out = Some(px.as_mut_ptr().cast());
                GetDIBits(card.canvas.dc, card.canvas.bitmap, 0, h as u32, out, &mut info, DIB_RGB_COLORS);
            }
            assert!(px.iter().any(|b| *b != 0));
            // On grey, as it would look over a window.
            let back = if dark { 0x10 } else { 0xb0 };
            for p in px.as_chunks_mut::<4>().0 {
                let a = p[3] as u32;
                p.iter_mut().for_each(|v| *v = (*v as u32 + back * (255 - a) / 255).min(255) as u8);
                p.swap(0, 2);
                p[3] = 255;
            }
            image::save_buffer(
                dir.join(format!("popup-{i}.png")),
                &px,
                w as u32,
                h as u32,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
        }
    }
}
