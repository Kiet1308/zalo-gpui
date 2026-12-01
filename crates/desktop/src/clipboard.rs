//! Puts a picture on the clipboard in the two forms programs look for: PNG, and the bitmap older ones know.

use image::RgbImage;

/// A picture ready to be copied, so that the slow part can happen off the main thread.
pub struct Picture {
    png: Vec<u8>,
    dib: Vec<u8>,
}

impl Picture {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let png = crate::images::to_png(bytes)?;
        let dib = dib(&image::load_from_memory(bytes).ok()?.into_rgb8());
        Some(Self { png, dib })
    }

    #[cfg(windows)]
    pub fn copy(&self) -> bool {
        use windows_sys::{
            Win32::{
                Foundation::GlobalFree,
                System::{
                    DataExchange::{
                        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
                    },
                    Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
                    Ole::CF_DIB,
                },
            },
            core::w,
        };
        /// SAFETY: the clipboard must be open.
        unsafe fn put(format: u32, data: &[u8]) -> bool {
            unsafe {
                let block = GlobalAlloc(GMEM_MOVEABLE, data.len());
                let to = if block.is_null() { std::ptr::null_mut() } else { GlobalLock(block) };
                if to.is_null() {
                    GlobalFree(block);
                    return false;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast(), data.len());
                GlobalUnlock(block);
                // On success the system owns the block.
                let taken = !SetClipboardData(format, block).is_null();
                if !taken {
                    GlobalFree(block);
                }
                taken
            }
        }
        // SAFETY: opened before and closed after the data is handed over, all on this thread.
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return false;
            }
            EmptyClipboard();
            let done = put(RegisterClipboardFormatW(w!("PNG")), &self.png) | put(CF_DIB as u32, &self.dib);
            CloseClipboard();
            done
        }
    }
}

/// 24-bit bitmap without a file header: bottom row first, rows padded to four bytes.
fn dib(img: &RgbImage) -> Vec<u8> {
    let (w, h) = img.dimensions();
    let row = (w * 3).next_multiple_of(4);
    let mut out = Vec::with_capacity(40 + (row * h) as usize);
    out.extend([40u32, w, h].iter().flat_map(|v| v.to_le_bytes()));
    out.extend([1u16, 24].iter().flat_map(|v| v.to_le_bytes()));
    out.extend([0u32, row * h, 0, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()));
    for y in (0..h).rev() {
        for x in 0..w {
            let [r, g, b] = img.get_pixel(x, y).0;
            out.extend([b, g, r]);
        }
        out.resize(out.len() + (row - w * 3) as usize, 0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmap_reads_back() {
        // A width that needs padding.
        let img = RgbImage::from_fn(5, 3, |x, y| image::Rgb([x as u8 * 40, y as u8 * 80, 7]));
        let body = dib(&img);
        let mut bmp = b"BM".to_vec();
        bmp.extend([14 + body.len() as u32, 0, 54].iter().flat_map(|v| v.to_le_bytes()));
        bmp.extend(&body);
        assert_eq!(image::load_from_memory(&bmp).unwrap().into_rgb8(), img);

        let mut jpeg = vec![];
        img.write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg).unwrap();
        let p = Picture::decode(&jpeg).unwrap();
        assert!(p.png.starts_with(b"\x89PNG") && p.dib.len() == body.len());
        assert!(Picture::decode(b"junk").is_none());
    }
}
