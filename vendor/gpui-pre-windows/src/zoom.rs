//! zalo-gpui: draws everything larger or smaller, on top of what the display asks for.

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::PostMessageW,
};

use crate::WM_GPUI_ZOOM_CHANGED;

static PERCENT: AtomicU32 = AtomicU32::new(100);

pub(crate) fn zoom() -> f32 {
    PERCENT.load(Ordering::Relaxed) as f32 / 100.
}

/// Applies to windows opened from now on, and to `window` if one is given by its handle.
pub fn set_zoom(percent: u32, window: Option<isize>) {
    PERCENT.store(percent.clamp(50, 300), Ordering::Relaxed);
    if let Some(window) = window {
        let hwnd = HWND(window as _);
        // Not at once: the caller is most likely in the middle of updating that window.
        unsafe { PostMessageW(Some(hwnd), WM_GPUI_ZOOM_CHANGED, WPARAM(0), LPARAM(0)) }.ok();
    }
}
