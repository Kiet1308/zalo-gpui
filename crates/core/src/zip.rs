//! Packs a folder into one file, the way Zalo sends folders.

use crate::{Error, Result};
use flate2::{Compression, Crc, write::DeflateEncoder};
use std::{
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

/// What is in a folder: how many files, and their size.
pub fn measure(dir: &Path) -> (usize, u64) {
    let mut files = vec![];
    walk(dir, "", &mut files);
    (files.len(), files.iter().map(|f| f.2).sum())
}

/// Files below `dir`, by their name inside the archive. Links are not followed, they could lead in a circle.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<(PathBuf, String, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let (Ok(kind), path) = (e.file_type(), e.path()) else { continue };
        if kind.is_dir() {
            walk(&path, &format!("{prefix}{name}/"), out);
        } else if kind.is_file() && !matches!(name.to_lowercase().as_str(), "desktop.ini" | "thumbs.db") {
            let size = e.metadata().map_or(0, |m| m.len());
            out.push((path, format!("{prefix}{name}"), size));
        }
    }
}

/// Formats that deflate would only spend time on.
fn packed(name: &str) -> bool {
    const KINDS: &str = " jpg jpeg png gif webp heic jxl mp4 mov mkv webm avi mp3 m4a aac ogg zip rar 7z gz xz docx \
                          xlsx pptx apk jar pdf ";
    let ext = name.rsplit_once('.').map_or("", |n| n.1).to_lowercase();
    KINDS.contains(&format!(" {ext} "))
}

struct Counted<W>(W, u64);

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1 += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

fn header(method: u16, crc: u32, small: u32, size: u32, name: &str) -> Vec<u8> {
    // Version 2.0, names in UTF-8, no time.
    let mut h = vec![20, 0, 0, 8];
    h.extend(method.to_le_bytes());
    h.extend([0, 0, 0x21, 0]);
    h.extend(crc.to_le_bytes());
    h.extend(small.to_le_bytes());
    h.extend(size.to_le_bytes());
    h.extend((name.len() as u16).to_le_bytes());
    h.extend([0, 0]);
    h
}

/// Writes everything in `dir` into `out`, below a folder of the same name, and returns the number of files.
pub fn pack(dir: &Path, out: &Path, progress: impl Fn(u64, u64)) -> Result<usize> {
    let root = dir.file_name().map_or("folder".into(), |n| n.to_string_lossy());
    let mut files = vec![];
    walk(dir, &format!("{root}/"), &mut files);
    let total: u64 = files.iter().map(|f| f.2).sum();
    if files.is_empty() {
        return Err(Error::Other("Thư mục trống".into()));
    }
    // Beyond this the format needs extensions, and the server takes less anyway.
    if files.len() > 0xfffe || total > 0xf000_0000 {
        return Err(Error::Other("Thư mục quá lớn để gửi".into()));
    }
    let mut w = BufWriter::with_capacity(1 << 18, File::create(out)?);
    let (mut central, mut done) = (vec![], 0);
    let mut buf = vec![0; 1 << 16];
    for (path, name, _) in &files {
        let start = w.stream_position()?;
        let method = if packed(name) { 0 } else { 8 };
        // The sums follow once they are known.
        w.write_all(b"PK\x03\x04")?;
        w.write_all(&header(method, 0, 0, 0, name))?;
        w.write_all(name.as_bytes())?;
        let mut file = File::open(path)?;
        let (mut crc, mut body) = (Crc::new(), Counted(&mut w, 0));
        let mut pass = |crc: &mut Crc, to: &mut dyn Write| -> Result<()> {
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                crc.update(&buf[..n]);
                to.write_all(&buf[..n])?;
                done += n as u64;
                progress(done, total);
            }
        };
        if method == 0 {
            pass(&mut crc, &mut body)?;
        } else {
            let mut z = DeflateEncoder::new(&mut body, Compression::fast());
            pass(&mut crc, &mut z)?;
            z.finish()?;
        }
        let head = header(method, crc.sum(), body.1 as u32, crc.amount(), name);
        let end = w.stream_position()?;
        w.seek(SeekFrom::Start(start + 4))?;
        w.write_all(&head)?;
        w.seek(SeekFrom::Start(end))?;
        central.extend(b"PK\x01\x02\x14\x00");
        central.extend(&head);
        // No comment, first disk, no attributes.
        central.extend([0; 10]);
        central.extend((start as u32).to_le_bytes());
        central.extend(name.as_bytes());
    }
    let at = w.stream_position()?;
    w.write_all(&central)?;
    w.write_all(b"PK\x05\x06\x00\x00\x00\x00")?;
    for _ in 0..2 {
        w.write_all(&(files.len() as u16).to_le_bytes())?;
    }
    w.write_all(&(central.len() as u32).to_le_bytes())?;
    w.write_all(&(at as u32).to_le_bytes())?;
    w.write_all(&[0, 0])?;
    w.flush()?;
    Ok(files.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_packed_and_can_be_read_back() {
        let dir = std::env::temp_dir().join(format!("zalo-zip-{}", std::process::id()));
        let source = dir.join("Tài liệu");
        std::fs::create_dir_all(source.join("trong/rong")).unwrap();
        std::fs::write(source.join("a.txt"), "xin chào ".repeat(500)).unwrap();
        std::fs::write(source.join("trong/b.jpg"), [7u8; 300]).unwrap();
        std::fs::write(source.join("desktop.ini"), "x").unwrap();
        assert_eq!(measure(&source).0, 2);
        let out = dir.join("out.zip");
        let seen = std::cell::Cell::new((0, 0));
        assert_eq!(pack(&source, &out, |d, t| seen.set((d, t))).unwrap(), 2);
        assert_eq!(seen.get().0, seen.get().1);

        let z = std::fs::read(&out).unwrap();
        let end = z.len() - 22;
        assert_eq!(&z[end..end + 4], b"PK\x05\x06");
        let num = |at: usize| u32::from_le_bytes(z[at..at + 4].try_into().unwrap()) as usize;
        let mut at = num(end + 16);
        let mut names = vec![];
        for _ in 0..2 {
            assert_eq!(&z[at..at + 4], b"PK\x01\x02");
            let (small, size, start) = (num(at + 20), num(at + 24), num(at + 42));
            let n = u16::from_le_bytes([z[at + 28], z[at + 29]]) as usize;
            let name = std::str::from_utf8(&z[at + 46..at + 46 + n]).unwrap();
            let body = &z[start + 30 + n..start + 30 + n + small];
            if z[at + 10] == 8 {
                let mut text = String::new();
                flate2::read::DeflateDecoder::new(body).read_to_string(&mut text).unwrap();
                assert_eq!((text.len(), text.starts_with("xin chào")), (size, true));
            } else {
                assert_eq!(body, [7u8; 300]);
            }
            names.push(name.to_owned());
            at += 46 + n;
        }
        names.sort();
        assert_eq!(names, ["Tài liệu/a.txt", "Tài liệu/trong/b.jpg"]);
        assert!(pack(&source.join("trong/rong"), &out, |_, _| {}).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
