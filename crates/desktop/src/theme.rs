use gpui::{
    Animation, AnimationElement, AnimationExt, App, ElementId, Global, Hsla, Pixels, SharedString, Svg,
    WindowAppearance, ease_out_quint, prelude::*, px, rgb, svg,
};
use std::{
    borrow::Cow,
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

#[derive(Clone, Copy)]
pub struct Colors {
    pub bg: Hsla,
    /// Far end of the chat background.
    pub bg_far: Hsla,
    pub panel: Hsla,
    pub rail: Hsla,
    pub rail_text: Hsla,
    pub hover: Hsla,
    pub selected: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub mine: Hsla,
    /// Small print on our own bubbles.
    pub mine_muted: Hsla,
    /// Links and marks on our own bubbles.
    pub mine_accent: Hsla,
    pub theirs: Hsla,
    pub danger: Hsla,
    /// Behind what a search found.
    pub found: Hsla,
    pub shade: Hsla,
}

impl Global for Colors {}

fn c(v: u32) -> Hsla {
    rgb(v).into()
}

impl Colors {
    pub fn of(appearance: WindowAppearance) -> Self {
        let shade = Hsla { a: 0.55, ..c(0x000000) };
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                bg: c(0x15181d),
                bg_far: c(0x161d27),
                panel: c(0x1b1f26),
                rail: c(0x101318),
                rail_text: c(0xb9c2cf),
                hover: c(0x252b34),
                selected: c(0x26384f),
                border: c(0x2b313b),
                text: c(0xe7ebf0),
                muted: c(0x8b95a3),
                accent: c(0x4c9bf5),
                on_accent: c(0x0b1420),
                mine: c(0x1f4468),
                mine_muted: c(0xb4c6da),
                found: c(0x7a5c00),
                mine_accent: c(0x8fc4ff),
                theirs: c(0x262c35),
                danger: c(0xef6a6a),
                shade,
            },
            _ => Self {
                bg: c(0xeef1f5),
                bg_far: c(0xe3ecf8),
                panel: c(0xffffff),
                rail: c(0x1d3b66),
                rail_text: c(0xd5e0f0),
                hover: c(0xf1f4f8),
                selected: c(0xe2edfb),
                border: c(0xdfe4ea),
                text: c(0x1a2230),
                muted: c(0x6b7685),
                accent: c(0x1f6fd6),
                on_accent: c(0xffffff),
                mine: c(0xd9eaff),
                mine_muted: c(0x51607a),
                found: c(0xffe08a),
                mine_accent: c(0x1b62bd),
                theirs: c(0xffffff),
                danger: c(0xd14343),
                shade,
            },
        }
    }
}

pub fn colors(cx: &App) -> Colors {
    *cx.global::<Colors>()
}

/// Installs our palette and projects it onto the text inputs.
pub fn apply(appearance: WindowAppearance, cx: &mut App) {
    let c = Colors::of(appearance);
    cx.set_global(c);
    let t = &mut gpui_base::Theme::global_mut(cx).tokens.colors;
    t.background = c.panel;
    // Behind tables in Markdown, among others.
    t.surface = c.bg;
    t.surface_foreground = c.text;
    t.foreground = c.text;
    t.muted_foreground = c.muted;
    t.primary = c.accent;
    t.accent = c.accent;
    t.selection = Hsla { a: 0.35, ..c.accent };
    cx.refresh_windows();
}

pub struct Icons;

macro_rules! icons {
    ($($name:literal => $body:literal),* $(,)?) => {
        fn icon_source(name: &str) -> Option<&'static str> {
            match name {
                $($name => Some(concat!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" "#,
                    r#"stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">"#,
                    $body,
                    "</svg>"
                )),)*
                _ => None,
            }
        }
    };
}

icons! {
    "chat" => r#"<path d="M4 5h16v11H11l-5 4v-4H4z"/><path d="M8 9.5h8M8 12.5h5"/>"#,
    "people" => r#"<circle cx="9" cy="8" r="3.2"/><path d="M3 19c.6-3.4 3-5 6-5s5.400 1.600 6 5"/><path d="M15.500 5.200a3 3 0 0 1 0 5.700M17 14.300c2.200.6 3.500 2.200 4 4.700"/>"#,
    "search" => r#"<circle cx="10.500" cy="10.500" r="5.800"/><path d="m15 15 5 5"/>"#,
    "send" => r#"<path d="M4 12 20 4l-5 16-3.500-6.500z"/><path d="M11.500 13.500 20 4"/>"#,
    "clip" => r#"<path d="m8 12.500 6-6a3 3 0 0 1 4.300 4.200l-7.800 7.800a4.800 4.800 0 0 1-6.800-6.800L11 4.500"/>"#,
    "smile" => r#"<circle cx="12" cy="12" r="8.500"/><path d="M8.500 14c1.800 2.400 5.200 2.400 7 0M9 9.500v.6M15 9.500v.6"/>"#,
    "sticker" => r#"<path d="M5 4h14v10l-6 6H5z"/><path d="M13 20v-6h6"/><path d="M9 9v.5M14 9v.5"/>"#,
    "reply" => r#"<path d="M9.500 6 4 11.500 9.500 17"/><path d="M4.500 11.500H14c3.500 0 5.500 2 6 6"/>"#,
    "copy" => r#"<rect x="8" y="8" width="11" height="12" rx="1.500"/><path d="M16 8V4.500H5V16h3"/>"#,
    "undo" => r#"<path d="M5 5v5h5"/><path d="M5.500 10a7.500 7.500 0 1 1 .3 5.500"/>"#,
    "file" => r#"<path d="M6 3h8l4 4v14H6z"/><path d="M14 3v4h4M9 12h6M9 16h6"/>"#,
    "play" => r#"<path d="M8 5.500v13l10-6.500z" fill="black"/>"#,
    "mic" => r#"<rect x="9" y="3.500" width="6" height="10" rx="3"/><path d="M5.500 11.500a6.500 6.500 0 0 0 13 0M12 18v3"/>"#,
    "pin" => r#"<path d="m14 4 6 6-4 1-4 4-1 4-6-6 4-1 4-4z"/><path d="m8 16-4 4"/>"#,
    "muted" => r#"<path d="M5 10v4h3l5 4V6L8 10z"/><path d="m17 10 4 4M21 10l-4 4"/>"#,
    "sliders" => r#"<path d="M4 7h9M17 7h3M4 17h3M11 17h9M4 12h3M11 12h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/><circle cx="9" cy="12" r="2"/>"#,
    "sync" => r#"<path d="M5 12a7 7 0 0 1 12-5l2 2M19 12a7 7 0 0 1-12 5l-2-2"/><path d="M19 5v4h-4M5 19v-4h4"/>"#,
    "win-min" => r#"<path d="M6 12h12"/>"#,
    "win-max" => r#"<rect x="6.500" y="6.500" width="11" height="11"/>"#,
    "win-restore" => r#"<rect x="6" y="8.500" width="9.500" height="9.500"/><path d="M9 8.500V6h9v9h-2.500"/>"#,
    "gear" => r#"<circle cx="12" cy="12" r="3"/><path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.600 5.600l2.100 2.100M16.300 16.300l2.100 2.100M18.400 5.600l-2.100 2.100M7.700 16.300l-2.100 2.100"/>"#,
    "close" => r#"<path d="m6 6 12 12M18 6 6 18"/>"#,
    "down" => r#"<path d="M12 4v11M7 11l5 5 5-5M5 20h14"/>"#,
    "back" => r#"<path d="M14.500 5 8 12l6.500 7"/>"#,
    "forward" => r#"<path d="M9.500 5 16 12l-6.500 7"/>"#,
    "up" => r#"<path d="m6 14.500 6-6 6 6"/>"#,
    "below" => r#"<path d="m6 9.500 6 6 6-6"/>"#,
    "forward-msg" => r#"<path d="M14.500 6 20 11.500 14.500 17"/><path d="M19.500 11.500H10c-3.500 0-5.500 2-6 6"/>"#,
    "add" => r#"<path d="M12 5v14M5 12h14"/>"#,
    "edit" => r#"<path d="M5 19h4L19.500 8.500l-4-4L5 15z"/><path d="m13 7 4 4"/>"#,
    "pause" => r#"<path d="M9 6v12M15 6v12" stroke-width="2.600"/>"#,
    "person-add" => r#"<circle cx="10" cy="8" r="3.200"/><path d="M3.500 19c.6-3.400 3.200-5 6.500-5s5.900 1.600 6.500 5"/><path d="M18.500 7v6M15.500 10h6"/>"#,
    "group-add" => r#"<circle cx="8" cy="9" r="2.700"/><circle cx="15" cy="7.500" r="2.300"/><path d="M2.500 19c.5-3 2.600-4.500 5.500-4.500s5 1.500 5.500 4.500M14 12.800c2 .1 3.400.8 4.300 2"/><path d="M18.500 16v5M16 18.500h5"/>"#,
    "phone" => r#"<path d="M6 4h3l1.500 4.500L8.500 10a11 11 0 0 0 5.500 5.500l1.500-2L20 15v3c0 1.100-.9 2-2 2C10.800 20 4 13.200 4 6c0-1.100.9-2 2-2z"/>"#,
    "link" => r#"<path d="M10 14a4 4 0 0 0 6 .400l3-3a4 4 0 0 0-5.700-5.700L12 7"/><path d="M14 10a4 4 0 0 0-6-.400l-3 3a4 4 0 0 0 5.700 5.700L12 17"/>"#,
    "eye" => r#"<path d="M3 12s3.500-6 9-6 9 6 9 6-3.500 6-9 6-9-6-9-6z"/><circle cx="12" cy="12" r="2.500"/>"#,
    "eye-off" => r#"<path d="M4 4l16 16"/><path d="M9.500 6.400A9 9 0 0 1 12 6c5.500 0 9 6 9 6a16 16 0 0 1-2.500 3.200M6 8a16 16 0 0 0-3 4s3.500 6 9 6a9 9 0 0 0 3.500-.700"/>"#,
    "sound" => r#"<path d="M4 10v4h3l5 4V6l-5 4z"/><path d="M16 9a4 4 0 0 1 0 6M18.500 6.500a8 8 0 0 1 0 11"/>"#,
    "no-sound" => r#"<path d="M4 10v4h3l5 4V6l-5 4z"/><path d="m16 10 5 5M21 10l-5 5"/>"#,
    "expand" => r#"<path d="M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5"/>"#,
    "film" => r#"<rect x="3" y="6" width="12" height="12" rx="2"/><path d="m15 10.500 5-3v9l-5-3z"/>"#,
    "gallery" => r#"<rect x="4" y="5" width="16" height="14" rx="2"/><circle cx="9" cy="10" r="1.500"/><path d="m5 17 4.500-4 3 2.500L16 11l4 4.500"/>"#,
    "folder" => r#"<path d="M3.500 6h6l2 2.500h9V19h-17z"/>"#,
    "exit" => r#"<path d="M13 4H5v16h8"/><path d="M10 12h10M16.500 8 20.500 12l-4 4"/>"#,
    "place" => r#"<path d="M12 21c4.500-5 6.500-8.300 6.500-11a6.500 6.500 0 0 0-13 0c0 2.700 2 6 6.500 11z"/><circle cx="12" cy="10" r="2.300"/>"#,
    "check" => r#"<path d="m5 12.500 4.500 4.500L19 7.500"/>"#,
    "checks" => r#"<path d="m2.500 12.500 4.500 4.500 9-9.500"/><path d="m12.500 16 1 1 9-9.500"/>"#,
    "clock" => r#"<circle cx="12" cy="12" r="8"/><path d="M12 8v4.500l3 2"/>"#,
    "alert" => r#"<circle cx="12" cy="12" r="8.500"/><path d="M12 7.500v5.500M12 16v.3"/>"#,
    "arrow" => r#"<path d="M12 5v14M6 13l6 6 6-6"/>"#,
}

impl gpui::AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(icon_source(path).map(|s| Cow::Borrowed(s.as_bytes())))
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

/// Short fade in. Runs once, when the element first appears.
pub fn appear<E: Styled + IntoElement + 'static>(id: impl Into<ElementId>, el: E) -> AnimationElement<E> {
    let motion = Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint());
    el.with_animation(id, motion, |el, t| el.opacity(t))
}

/// Text size in percent of normal.
static SCALE: AtomicU32 = AtomicU32::new(100);

pub fn set_scale(percent: u32) {
    SCALE.store(percent.clamp(80, 150), Ordering::Relaxed);
}

/// A size for text, following the setting.
pub fn pt(size: f32) -> Pixels {
    px(scaled(size))
}

/// The same for rows that hold text.
pub fn scaled(size: f32) -> f32 {
    size * SCALE.load(Ordering::Relaxed) as f32 / 100.
}

pub fn icon(name: &'static str, size: f32, color: Hsla) -> Svg {
    svg().path(name).size(px(size)).flex_none().text_color(color)
}
