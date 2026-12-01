//! Decoded images, scaled to the size they are drawn at and bounded by bytes.

use gpui::{App, Context, Entity, EntityId, Global, RenderImage, Window, prelude::*};
use image::{Delay, DynamicImage, Frame, ImageReader, Limits};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    io::Cursor,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use zalo_core::{Cmd, Engine};

/// Decoded pixels kept in RAM. A screen of chat needs a small part of this.
const BUDGET: usize = 20 << 20;
/// Larger ones are only ever on screen in the viewer. Counted with the rest, one would push out everything else and
/// then be pushed out itself, over and over.
const LARGE: usize = 4 << 20;
/// The photo in the viewer, as shown and zoomed.
const LARGE_KEPT: usize = 2;
/// Loads under way, from disk or the network.
const PARALLEL: usize = 10;
/// A full-size photo can take 40 MB while decoding, so this bounds the peak.
const DECODES: usize = 3;
/// Waiting loads past this are for rows already scrolled away.
const QUEUE: usize = 48;

/// A picture that failed is asked for again after this.
const RETRY: Duration = Duration::from_secs(15);

/// Url and pixel size.
type Key = u64;

enum State {
    Waiting(Vec<EntityId>),
    Ready(Arc<RenderImage>, usize),
    Failed(Instant),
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
    /// A slot per decode: filled to take one, emptied to give it back.
    slots: (async_channel::Sender<()>, async_channel::Receiver<()>),
    bytes: usize,
    clock: u64,
}

pub struct ImagesHandle(pub Entity<Images>);
impl Global for ImagesHandle {}

pub fn init(engine: Rc<Engine>, cx: &mut App) {
    let e = cx.new(|_| Images {
        engine,
        map: HashMap::new(),
        queue: vec![],
        running: 0,
        slots: async_channel::bounded(DECODES),
        bytes: 0,
        clock: 0,
    });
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

/// Marks a strip of square frames.
const FILM: u32 = 1 << 31;

/// A moving picture from a strip of frames. It plays by itself for as long as it is drawn.
pub fn film(url: &str, px: f32, window: &Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    let side = (px * window.scale_factor()).ceil() as u32 | FILM;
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
            let read = async move {
                // Any file can be attached, and most are no pictures.
                let ext = path.extension()?.to_string_lossy().to_lowercase();
                let picture = matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp");
                if !picture || std::fs::metadata(&path).ok()?.len() > 32 << 20 {
                    return None;
                }
                decode(&std::fs::read(path).ok()?, side)
            };
            let decoded = cx.background_spawn(read).await;
            this.update(cx, |this, cx| this.loaded(key, decoded, cx)).ok();
        })
        .detach();
        None
    })
}

/// Gives back what the viewer took, once it is closed.
pub fn trim(cx: &mut App) {
    let images = cx.global::<ImagesHandle>().0.clone();
    images.update(cx, |this, cx| this.trim(0, cx));
}

/// Forgets failures, so the next view that needs the picture asks again.
pub fn retry(cx: &mut App) {
    let images = cx.global::<ImagesHandle>().0.clone();
    images.update(cx, |this, _| this.map.retain(|_, e| !matches!(e.state, State::Failed(_))));
}

/// Whether the last attempt at this picture failed.
pub fn failed(url: &str, px: f32, window: &Window, cx: &App) -> bool {
    let key = key(url, (px * window.scale_factor()).ceil() as u32);
    let images = cx.global::<ImagesHandle>().0.read(cx);
    matches!(images.map.get(&key), Some(Entry { state: State::Failed(_), .. }))
}

fn key(url: &str, side: u32) -> Key {
    let mut h = DefaultHasher::new();
    (url, side).hash(&mut h);
    h.finish()
}

impl Images {
    fn get(&mut self, url: &str, side: u32, view: EntityId, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        self.clock += 1;
        let key = key(url, side);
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
                State::Failed(at) if at.elapsed() < RETRY => None,
                State::Failed(_) => {
                    self.map.remove(&key);
                    return self.get(url, side, view, cx);
                }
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
            let rx = self.engine.fetch(url.clone());
            let (take, give) = self.slots.clone();
            cx.spawn(async move |this, cx| {
                let image = match rx.await {
                    Ok(Some(bytes)) => {
                        take.send(()).await.ok();
                        let image = cx.background_spawn(async move { decode(&bytes, side) }).await;
                        give.try_recv().ok();
                        if image.is_none() {
                            // An error page or a damaged file: the next attempt asks the server.
                            this.update(cx, |this, _| this.engine.send(Cmd::Forget(url))).ok();
                        }
                        image
                    }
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
        let State::Waiting(views) = std::mem::replace(&mut e.state, State::Failed(Instant::now())) else { return };
        let Some((img, bytes)) = image else { return };
        e.state = State::Ready(Arc::new(img), bytes);
        for v in views {
            App::notify(cx, v);
        }
        if bytes > LARGE {
            return self.trim(LARGE_KEPT, cx);
        }
        self.bytes += bytes;
        if self.bytes > BUDGET {
            self.evict(cx);
        }
    }

    fn evict(&mut self, cx: &mut Context<Self>) {
        let mut ready = self.ready(|bytes| bytes <= LARGE);
        ready.sort_unstable();
        for (_, key) in ready {
            if self.bytes <= BUDGET * 3 / 4 {
                break;
            }
            self.remove(key, cx);
        }
        // Cached views replay old draw calls, which may point at the atlas tiles just freed.
        cx.refresh_windows();
    }

    /// Drops all but the last `keep` large pictures.
    fn trim(&mut self, keep: usize, cx: &mut Context<Self>) {
        let mut large = self.ready(|bytes| bytes > LARGE);
        if large.len() > keep {
            large.sort_unstable();
            large.truncate(large.len() - keep);
            large.into_iter().for_each(|(_, key)| self.remove(key, cx));
            cx.refresh_windows();
        }
    }

    fn ready(&self, wanted: impl Fn(usize) -> bool) -> Vec<(u64, Key)> {
        let hit = |e: &Entry| matches!(e.state, State::Ready(_, bytes) if wanted(bytes));
        self.map.iter().filter(|(_, e)| hit(e)).map(|(k, e)| (e.used, *k)).collect()
    }

    fn remove(&mut self, key: Key, cx: &mut Context<Self>) {
        if let Some(Entry { state: State::Ready(img, bytes), .. }) = self.map.remove(&key) {
            if bytes <= LARGE {
                self.bytes -= bytes;
            }
            cx.drop_image(img, None);
        }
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
    if side & FILM != 0 {
        return frames(img, side & !FILM);
    }
    let img = if img.width().max(img.height()) > side { img.thumbnail(side, side) } else { img };
    Some(to_render(img))
}

/// Cuts a strip into its frames. Few enough of them to stay small.
fn frames(img: DynamicImage, side: u32) -> Option<(RenderImage, usize)> {
    let (w, h) = (img.width(), img.height());
    let n = w / h.max(1);
    if n < 2 {
        return Some(to_render(img.thumbnail(side, side)));
    }
    let step = n.div_ceil(32);
    let delay = Delay::from_numer_denom_ms(90 * step, 1);
    let mut bytes = 0;
    let frames = (0..n).step_by(step as usize).map(|i| {
        let one = img.crop_imm(i * h, 0, h, h);
        let one = if h > side { one.thumbnail(side, side) } else { one };
        let mut rgba = one.into_rgba8();
        rgba.pixels_mut().for_each(|p| p.0.swap(0, 2));
        bytes += rgba.as_raw().len();
        Frame::from_parts(rgba, 0, 0, delay)
    });
    let frames: Vec<Frame> = frames.collect();
    Some((RenderImage::new(frames), bytes))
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

        // Four square frames side by side.
        let (img, bytes) = decode(&png, 50 | FILM).unwrap();
        assert_eq!((img.frame_count(), bytes), (4, 4 * 50 * 50 * 4));
    }
}
