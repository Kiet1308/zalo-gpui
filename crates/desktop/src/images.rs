//! Decoded images, scaled to the size they are drawn at and bounded by bytes.

use gpui::{App, Context, Entity, EntityId, Global, RenderImage, Window, prelude::*};
use image::{DynamicImage, Frame, ImageReader, Limits};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    io::Cursor,
    rc::Rc,
    sync::Arc,
};
use zalo_core::Engine;

/// Decoded pixels kept in RAM. A screen of chat needs a small part of this.
const BUDGET: usize = 20 << 20;
/// Parallel loads. A full-size photo can take 40 MB while decoding, so this bounds the peak.
const PARALLEL: usize = 4;
/// Waiting loads past this are for rows already scrolled away.
const QUEUE: usize = 48;

/// Url and pixel size.
type Key = u64;

enum State {
    Waiting(Vec<EntityId>),
    Ready(Arc<RenderImage>, usize),
    Failed,
}

struct Entry {
    state: State,
    used: u64,
}

pub struct Images {
    engine: Rc<Engine>,
    map: HashMap<Key, Entry>,
    /// Newest last: what the user is looking at now loads first.
    queue: Vec<(Key, String, u32)>,
    running: usize,
    bytes: usize,
    clock: u64,
}

pub struct ImagesHandle(pub Entity<Images>);
impl Global for ImagesHandle {}

pub fn init(engine: Rc<Engine>, cx: &mut App) {
    let e = cx.new(|_| Images { engine, map: HashMap::new(), queue: vec![], running: 0, bytes: 0, clock: 0 });
    cx.set_global(ImagesHandle(e));
}

/// The image at `url`, at most `px` logical pixels on its longer side. `None` while loading or if unavailable.
pub fn get(url: &str, px: f32, window: &Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    if url.is_empty() {
        return None;
    }
    let side = (px * window.scale_factor()).ceil() as u32;
    let view = window.current_view();
    let images = cx.global::<ImagesHandle>().0.clone();
    images.update(cx, |this, cx| this.get(url, side, view, cx))
}

/// A picture on this computer, for the attachment strip. Never called with an address from a message.
pub fn get_file(path: &std::path::Path, px: f32, window: &Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    let side = (px * window.scale_factor()).ceil() as u32;
    let view = window.current_view();
    let images = cx.global::<ImagesHandle>().0.clone();
    images.update(cx, |this, cx| {
        let mut h = DefaultHasher::new();
        (path, side).hash(&mut h);
        let key = h.finish();
        this.clock += 1;
        if let Some(e) = this.map.get_mut(&key) {
            e.used = this.clock;
            return if let State::Ready(img, _) = &e.state { Some(img.clone()) } else { None };
        }
        this.map.insert(key, Entry { state: State::Waiting(vec![view]), used: this.clock });
        let path = path.to_owned();
        cx.spawn(async move |this, cx| {
            let decoded = cx.background_spawn(async move { decode(&std::fs::read(path).ok()?, side) }).await;
            this.update(cx, |this, cx| this.loaded(key, decoded, cx)).ok();
        })
        .detach();
        None
    })
}

impl Images {
    fn get(&mut self, url: &str, side: u32, view: EntityId, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        self.clock += 1;
        let mut h = DefaultHasher::new();
        (url, side).hash(&mut h);
        let key = h.finish();
        if let Some(e) = self.map.get_mut(&key) {
            e.used = self.clock;
            return match &mut e.state {
                State::Ready(img, _) => Some(img.clone()),
                State::Waiting(views) => {
                    if !views.contains(&view) {
                        views.push(view);
                    }
                    None
                }
                State::Failed => None,
            };
        }
        self.map.insert(key, Entry { state: State::Waiting(vec![view]), used: self.clock });
        self.queue.push((key, url.to_owned(), side));
        if self.queue.len() > QUEUE {
            // Forgotten, so it is asked for again if it scrolls back into view.
            let (stale, ..) = self.queue.remove(0);
            self.map.remove(&stale);
        }
        self.pump(cx);
        None
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.running < PARALLEL {
            let Some((key, url, side)) = self.queue.pop() else { return };
            self.running += 1;
            let rx = self.engine.fetch(url);
            cx.spawn(async move |this, cx| {
                let image = match rx.await {
                    Ok(Some(bytes)) => cx.background_spawn(async move { decode(&bytes, side) }).await,
                    _ => None,
                };
                this.update(cx, |this, cx| {
                    this.running -= 1;
                    this.loaded(key, image, cx);
                    this.pump(cx);
                })
                .ok();
            })
            .detach();
        }
    }

    fn loaded(&mut self, key: Key, image: Option<(RenderImage, usize)>, cx: &mut Context<Self>) {
        // Dropped from the queue while it was loading.
        let Some(e) = self.map.get_mut(&key) else { return };
        let State::Waiting(views) = std::mem::replace(&mut e.state, State::Failed) else { return };
        let Some((img, bytes)) = image else { return };
        e.state = State::Ready(Arc::new(img), bytes);
        self.bytes += bytes;
        for v in views {
            App::notify(cx, v);
        }
        if self.bytes > BUDGET {
            self.evict(cx);
        }
    }

    fn evict(&mut self, cx: &mut Context<Self>) {
        let ready = self.map.iter().filter(|(_, e)| matches!(e.state, State::Ready(..)));
        let mut ready: Vec<_> = ready.map(|(k, e)| (e.used, *k)).collect();
        ready.sort_unstable();
        for (_, key) in ready {
            if self.bytes <= BUDGET * 3 / 4 {
                break;
            }
            if let Some(Entry { state: State::Ready(img, bytes), .. }) = self.map.remove(&key) {
                self.bytes -= bytes;
                cx.drop_image(img, None);
            }
        }
        // Cached views replay old draw calls, which may point at the atlas tiles just freed.
        cx.refresh_windows();
    }
}

/// Decodes, scales down to `side` and converts to the BGRA layout the GPU atlas wants.
fn decode(bytes: &[u8], side: u32) -> Option<(RenderImage, usize)> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let img = if img.width().max(img.height()) > side { img.thumbnail(side, side) } else { img };
    Some(to_render(img))
}

fn to_render(img: DynamicImage) -> (RenderImage, usize) {
    let mut rgba = img.into_rgba8();
    for p in rgba.pixels_mut() {
        p.0.swap(0, 2);
    }
    let bytes = rgba.as_raw().len();
    (RenderImage::new(vec![Frame::new(rgba)]), bytes)
}

/// Any picture as PNG, for formats Zalo would deliver as a document, such as the bitmap of a screenshot.
pub fn to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let img = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?.decode().ok()?;
    let mut out = vec![];
    let encoder = PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub);
    // Screenshots carry an alpha channel that is either unused or zero.
    img.into_rgb8().write_with_encoder(encoder).ok()?;
    Some(out)
}

/// Decodes bytes that are already in memory, such as the login QR.
pub fn from_bytes(bytes: &[u8], side: u32) -> Option<Arc<RenderImage>> {
    decode(bytes, side).map(|(img, _)| Arc::new(img))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshots_become_png() {
        let src = image::RgbImage::from_pixel(40, 20, image::Rgb([10, 20, 30]));
        let mut bmp = vec![];
        src.write_to(&mut Cursor::new(&mut bmp), image::ImageFormat::Bmp).unwrap();
        let png = to_png(&bmp).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        let back = image::load_from_memory(&png).unwrap().into_rgb8();
        assert_eq!((back.dimensions(), back.get_pixel(0, 0).0), ((40, 20), [10, 20, 30]));
        assert!(to_png(b"junk").is_none());

        // What the clipboard holds after a screenshot: 32 bits, bottom row first, alpha left at zero.
        let pixels = [[3u8, 2, 1, 0], [6, 5, 4, 0], [9, 8, 7, 0], [12, 11, 10, 0]].concat();
        for masks in [&[][..], &[0x00ff_0000u32, 0xff00, 0xff][..]] {
            let start = 54 + masks.len() as u32 * 4;
            let mut bmp = b"BM".to_vec();
            bmp.extend([start + 16, 0, start, 40, 2, 2].iter().flat_map(|v: &u32| v.to_le_bytes()));
            bmp.extend([1u16, 32].iter().flat_map(|v| v.to_le_bytes()));
            let compression = if masks.is_empty() { 0 } else { 3 };
            bmp.extend([compression, 16, 0, 0, 0, 0].iter().flat_map(|v: &u32| v.to_le_bytes()));
            bmp.extend(masks.iter().flat_map(|v| v.to_le_bytes()));
            bmp.extend(&pixels);
            let back = image::load_from_memory(&to_png(&bmp).unwrap()).unwrap().into_rgb8();
            assert_eq!(back.into_raw(), [7, 8, 9, 10, 11, 12, 1, 2, 3, 4, 5, 6]);
        }
    }

    #[test]
    fn decode_scales_and_swaps_channels() {
        let src = image::RgbaImage::from_pixel(400, 100, image::Rgba([10, 20, 30, 255]));
        let mut png = vec![];
        src.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let (img, bytes) = decode(&png, 200).unwrap();
        assert_eq!(bytes, 200 * 50 * 4);
        assert_eq!(&img.as_bytes(0).unwrap()[..4], [30, 20, 10, 255]);
        assert!(decode(b"not an image", 10).is_none());
    }
}
