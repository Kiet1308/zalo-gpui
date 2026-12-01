//! Preferences of this machine, kept in a small file next to the data.

use crate::{model::data_dir, theme};
use gpui::{App, Bounds, DisplayId, Global, Pixels, Window, WindowAppearance, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// Left, top, width, height.
    pub bounds: Option<[f32; 4]>,
    pub maximized: bool,
    /// Size of everything in percent; 0 in files from before it existed.
    pub zoom: u32,
    /// Text size in percent; 0 in files from before it existed.
    pub scale: u32,
    /// No sound for new messages.
    pub quiet: bool,
    /// No notifications on the screen.
    pub no_popup: bool,
    /// Emoji used last, newest first.
    pub emoji: Vec<String>,
}

impl Global for Settings {}

impl Settings {
    /// Missing or damaged preferences fall back to the defaults.
    pub fn load() -> Self {
        let text = std::fs::read(data_dir().join("settings.json")).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or_default()
    }

    fn save(&self) {
        if let Ok(text) = serde_json::to_vec(self) {
            // Losing a preference is not worth interrupting anyone.
            let _ = std::fs::write(data_dir().join("settings.json"), text);
        }
    }

    pub fn appearance(&self, system: WindowAppearance) -> WindowAppearance {
        match self.theme {
            ThemeChoice::System => system,
            ThemeChoice::Light => WindowAppearance::Light,
            ThemeChoice::Dark => WindowAppearance::Dark,
        }
    }
}

/// Steps of Ctrl+ and Ctrl-.
const ZOOMS: [u32; 10] = [70, 80, 90, 100, 110, 125, 150, 175, 200, 250];

impl Settings {
    pub fn zoom(&self) -> u32 {
        if self.zoom == 0 { 100 } else { self.zoom }
    }

    /// The next size in a direction; the normal one for 0.
    pub fn zoom_step(&self, by: i32) -> u32 {
        let now = self.zoom();
        match by {
            0 => 100,
            1.. => ZOOMS.iter().copied().find(|z| *z > now).unwrap_or(now),
            _ => ZOOMS.iter().rev().copied().find(|z| *z < now).unwrap_or(now),
        }
    }
}

/// Makes everything in the window that large.
pub fn set_zoom(percent: u32, window: &Window, cx: &mut App) {
    let s = cx.global_mut::<Settings>();
    s.zoom = percent;
    s.save();
    #[cfg(windows)]
    gpui_windows::set_zoom(percent, hwnd(window).map(|h| h as isize));
    #[cfg(not(windows))]
    let _ = window;
}

pub fn set_scale(percent: u32, cx: &mut App) {
    let s = cx.global_mut::<Settings>();
    s.scale = percent;
    s.save();
    theme::set_scale(percent);
    cx.refresh_windows();
}

pub fn set_no_popup(off: bool, cx: &mut App) {
    let s = cx.global_mut::<Settings>();
    s.no_popup = off;
    s.save();
}

pub fn set_quiet(quiet: bool, cx: &mut App) {
    let s = cx.global_mut::<Settings>();
    s.quiet = quiet;
    s.save();
}

/// Remembers an emoji as the one used last.
pub fn used_emoji(e: &str, cx: &mut App) {
    let s = cx.global_mut::<Settings>();
    s.emoji.retain(|x| x != e);
    s.emoji.insert(0, e.to_owned());
    s.emoji.truncate(16);
    s.save();
}

pub fn set_theme(choice: ThemeChoice, window: &Window, cx: &mut App) {
    let s = cx.global_mut::<Settings>();
    s.theme = choice;
    s.save();
    apply_theme(window, cx);
}

pub fn apply_theme(window: &Window, cx: &mut App) {
    let appearance = cx.global::<Settings>().appearance(window.appearance());
    theme::apply(appearance, cx);
    #[cfg(windows)]
    dark_title_bar(window, matches!(appearance, WindowAppearance::Dark | WindowAppearance::VibrantDark));
}

#[cfg(windows)]
pub fn hwnd(window: &Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as _),
        _ => None,
    }
}

/// The system's message sound.
#[cfg(windows)]
pub fn sound(quiet: bool) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
    if !quiet {
        let name = windows_sys::core::w!("Notification.IM");
        // SAFETY: the sound name is a static string.
        unsafe { PlaySoundW(name, std::ptr::null_mut(), SND_ALIAS | SND_ASYNC | SND_NODEFAULT) };
    }
}

/// The sound and a flashing taskbar button.
#[cfg(windows)]
pub fn alert(quiet: bool, window: &Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx};
    sound(quiet);
    let Some(hwnd) = hwnd(window) else { return };
    let flash = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd,
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 3,
        dwTimeout: 0,
    };
    // SAFETY: the window is alive and the structure is complete.
    unsafe { FlashWindowEx(&flash) };
}

/// The system draws the title bar, so it has to be told when the theme is not the system's own.
#[cfg(windows)]
fn dark_title_bar(window: &Window, dark: bool) {
    use windows_sys::Win32::{
        Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
        UI::WindowsAndMessaging::{GetForegroundWindow, PostMessageW, WM_NCACTIVATE},
    };
    let Some(hwnd) = hwnd(window) else { return };
    let on = dark as i32;
    // SAFETY: the window is alive for the duration of the calls and the attribute is a 4 byte BOOL.
    unsafe {
        DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, (&raw const on).cast(), 4);
        // Windows 10 repaints the frame only when its active state flips.
        let active = (GetForegroundWindow() == hwnd) as usize;
        PostMessageW(hwnd, WM_NCACTIVATE, 1 - active, 0);
        PostMessageW(hwnd, WM_NCACTIVATE, active, 0);
    }
}

pub fn remember_window(window: &Window, cx: &mut App) {
    let (b, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(b) => (b, false),
        WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => (b, true),
    };
    // As it would be without zooming, which is how a window is opened.
    let zoom = cx.global::<Settings>().zoom() as f32 / 100.;
    let f = |p: Pixels| p.as_f32() * zoom;
    let s = cx.global_mut::<Settings>();
    s.bounds = Some([f(b.origin.x), f(b.origin.y), f(b.size.width), f(b.size.height)]);
    s.maximized = maximized;
    s.save();
}

/// Where the window was last time, unless that screen is gone.
pub fn window_bounds(cx: &App) -> WindowBounds {
    let s = cx.global::<Settings>();
    let saved = s.bounds.map(|[x, y, w, h]| Bounds::new(point(px(x), px(y)), size(px(w), px(h))));
    let visible = saved.filter(|b| cx.displays().iter().any(|d| on_screen(b, &d.bounds())));
    let b = visible.unwrap_or_else(|| Bounds::centered(None, size(px(1120.), px(740.)), cx));
    if s.maximized { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) }
}

/// The screen that holds the middle of the window; without it the window opens on the main one.
pub fn display(bounds: &WindowBounds, cx: &App) -> Option<DisplayId> {
    let center = bounds.get_bounds().center();
    cx.displays().iter().find(|d| d.bounds().contains(&center)).map(|d| d.id())
}

/// Enough of the title bar has to be reachable to drag the window back.
fn on_screen(window: &Bounds<Pixels>, screen: &Bounds<Pixels>) -> bool {
    let seen = window.intersect(screen);
    seen.size.width > px(120.) && seen.size.height > px(80.) && window.origin.y >= screen.origin.y - px(8.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_goes_in_steps() {
        let at = |zoom, by| Settings { zoom, ..Default::default() }.zoom_step(by);
        assert_eq!((at(0, 1), at(0, -1), at(150, 0)), (110, 90, 100));
        assert_eq!((at(250, 1), at(70, -1), at(120, 1), at(120, -1)), (250, 70, 125, 110));
    }

    #[test]
    fn lost_screens_are_detected() {
        let b = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let screen = b(0., 0., 1920., 1080.);
        assert!(on_screen(&b(100., 100., 800., 600.), &screen));
        assert!(!on_screen(&b(3000., 100., 800., 600.), &screen));
        assert!(!on_screen(&b(1900., 100., 800., 600.), &screen));
        assert!(!on_screen(&b(100., -500., 800., 600.), &screen));
    }

    #[test]
    fn unknown_or_broken_files_keep_defaults() {
        let s: Settings = serde_json::from_str(r#"{"theme":"Dark","later":1}"#).unwrap();
        assert_eq!(s, Settings { theme: ThemeChoice::Dark, ..Default::default() });
        assert_eq!(s.appearance(WindowAppearance::Light), WindowAppearance::Dark);
        assert_eq!(Settings::default().appearance(WindowAppearance::Light), WindowAppearance::Light);
    }
}
