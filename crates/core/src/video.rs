//! Makes a video file into one that plays on every phone, with the encoder of the graphics card.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// What a video message says about the video.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub w: u32,
    pub h: u32,
    pub ms: u32,
    /// A JPEG of one of its pictures.
    pub thumb: PathBuf,
    /// Phones can play it, but this computer cannot.
    pub blind: bool,
}

/// Longest side and data rate up to which a video goes out as it is.
const FINE_SIDE: u32 = 1920;
const FINE_RATE: u64 = 8_000_000;
/// What a larger one is made into, as phones do it.
const SIDE: u32 = 1280;
const RATE: u64 = 2_500_000;

/// Whether a file can be sent as a video message.
pub fn is_video(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    cfg!(windows)
        && matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "3gp" | "ts" | "mts")
}

/// Size to encode at: no side over `SIDE`, both even, the shape kept.
fn fit(w: u32, h: u32) -> (u32, u32) {
    let k = (SIDE as f64 / w.max(h).max(1) as f64).min(1.);
    let even = |v: u32| ((v as f64 * k / 2.).round() as u32 * 2).max(2);
    (even(w), even(h))
}

/// What becomes of a video that is encoded.
pub fn encoded(v: &Info) -> Info {
    let (w, h) = fit(v.w, v.h);
    Info { w, h, ..v.clone() }
}

fn rate(w: u32, h: u32) -> u32 {
    (RATE * w as u64 * h as u64 / (1280 * 720)).clamp(600_000, RATE) as u32
}

#[cfg(windows)]
mod sys {
    use super::*;
    use windows::{
        Foundation::TimeSpan,
        Graphics::Imaging::{BitmapDecoder, BitmapEncoder, BitmapPixelFormat, SoftwareBitmap},
        Media::{
            Editing::{MediaClip, MediaComposition, VideoFramePrecision},
            MediaProperties::{MediaEncodingProfile, VideoEncodingQuality},
            Transcoding::MediaTranscoder,
        },
        Storage::{
            CreationCollisionOption,
            FileProperties::VideoOrientation,
            StorageFile, StorageFolder,
            Streams::{DataReader, InMemoryRandomAccessStream},
        },
        core::HSTRING,
    };

    fn other(e: windows::core::Error) -> Error {
        Error::Other(format!("Không đọc được video ({:#010x})", e.code().0))
    }

    fn open(path: &Path) -> windows::core::Result<StorageFile> {
        // Only whole paths with backslashes are taken.
        let path = path.to_string_lossy().replace('/', "\\");
        StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.join()
    }

    pub fn look(path: &Path, thumb: &Path) -> Result<Info> {
        let look = || -> windows::core::Result<(u32, u32, u32, Vec<u8>)> {
            // Knows more formats than the shell does, and turns upright what was filmed upright.
            let clip = MediaClip::CreateFromFileAsync(&open(path)?)?.join()?;
            let video = clip.GetVideoEncodingProperties()?;
            let (w, h, long) = (video.Width()?, video.Height()?, clip.OriginalDuration()?.Duration);
            let ms = (long / 10_000).clamp(0, u32::MAX as i64) as u32;
            let film = MediaComposition::new()?;
            film.Clips()?.Append(&clip)?;
            // The first picture is often black.
            let at = TimeSpan { Duration: (long / 10).min(10_000_000) };
            let (tw, th) = if w > h { (720.min(w) as i32, 0) } else { (0, 720.min(h) as i32) };
            let pic = film.GetThumbnailAsync(at, tw, th, VideoFramePrecision::NearestKeyFrame)?.join()?;
            let bitmap = BitmapDecoder::CreateAsync(&pic)?.join()?.GetSoftwareBitmapAsync()?.join()?;
            Ok((w, h, ms, jpeg(&bitmap)?))
        };
        let ((w, h, ms, jpeg), blind) = match look() {
            Ok(seen) => (seen, false),
            Err(e) => (unseen(path).ok_or_else(|| other(e))?, true),
        };
        if w == 0 || h == 0 || jpeg.is_empty() {
            return Err(Error::Other("Windows không đọc được video này".into()));
        }
        std::fs::write(thumb, jpeg)?;
        Ok(Info { w, h, ms, thumb: thumb.to_owned(), blind })
    }

    /// What iPhones make, on a computer that did not come with the decoder for it: what can be said without one, and
    /// a black picture.
    fn unseen(path: &Path) -> Option<(u32, u32, u32, Vec<u8>)> {
        let ext = path.extension()?.to_string_lossy().to_lowercase();
        let look = || -> windows::core::Result<(u32, u32, u32, Vec<u8>)> {
            let file = open(path)?;
            let codec = MediaEncodingProfile::CreateFromFileAsync(&file)?.join()?.Video()?.Subtype()?.to_string_lossy();
            if !codec.eq_ignore_ascii_case("HEVC") || !matches!(ext.as_str(), "mp4" | "m4v" | "mov") {
                return Err(windows::core::Error::empty());
            }
            let p = file.Properties()?.GetVideoPropertiesAsync()?.join()?;
            let turned = matches!(p.Orientation()?, VideoOrientation::Rotate90 | VideoOrientation::Rotate270);
            let (w, h) = if turned { (p.Height()?, p.Width()?) } else { (p.Width()?, p.Height()?) };
            let ms = (p.Duration()?.Duration / 10_000).clamp(0, u32::MAX as i64) as u32;
            let (tw, th) = fit(w / 2, h / 2);
            let black = SoftwareBitmap::Create(BitmapPixelFormat::Bgra8, tw as i32, th as i32)?;
            Ok((w, h, ms, jpeg(&black)?))
        };
        look().ok()
    }

    fn jpeg(bitmap: &SoftwareBitmap) -> windows::core::Result<Vec<u8>> {
        let out = InMemoryRandomAccessStream::new()?;
        let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::JpegEncoderId()?, &out)?.join()?;
        encoder.SetSoftwareBitmap(bitmap)?;
        encoder.FlushAsync()?.join()?;
        let size = out.Size()? as u32;
        let reader = DataReader::CreateDataReader(&out.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.join()?;
        let mut jpeg = vec![0; size as usize];
        reader.ReadBytes(&mut jpeg)?;
        Ok(jpeg)
    }

    /// Whether phones play the file as it is, without taking long to load it.
    fn fine(path: &Path, info: &Info) -> windows::core::Result<bool> {
        let profile = MediaEncodingProfile::CreateFromFileAsync(&open(path)?)?.join()?;
        let container = profile.Container()?.Subtype()?.to_string_lossy();
        let codec = profile.Video()?.Subtype()?.to_string_lossy();
        let sound = profile.Audio().and_then(|a| a.Subtype()).map(|s| s.to_string_lossy()).unwrap_or_default();
        let size = std::fs::metadata(path).map_or(u64::MAX, |m| m.len());
        let rate = size.saturating_mul(8_000) / (info.ms as u64).max(1);
        Ok(container.eq_ignore_ascii_case("MPEG4")
            && codec.eq_ignore_ascii_case("H264")
            && (sound.is_empty() || sound.eq_ignore_ascii_case("AAC"))
            && info.w.max(info.h) <= FINE_SIDE
            && rate <= FINE_RATE)
    }

    pub fn playable(path: &Path, info: &Info, dir: &Path, progress: impl Fn(f64) + Send + 'static) -> Result<PathBuf> {
        if info.blind || fine(path, info).unwrap_or(false) {
            return Ok(path.to_owned());
        }
        let encode = || -> windows::core::Result<PathBuf> {
            let source = open(path)?;
            // The size as stored: a phone held upright stores it lying, and says how to turn it.
            let (w, h) = match MediaEncodingProfile::CreateFromFileAsync(&source)?.join().and_then(|p| p.Video()) {
                Ok(v) if v.Width()? > 0 => (v.Width()?, v.Height()?),
                _ => (info.w, info.h),
            };
            let (w, h) = fit(w, h);
            let profile = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD720p)?;
            let video = profile.Video()?;
            video.SetWidth(w)?;
            video.SetHeight(h)?;
            video.SetBitrate(rate(w, h))?;
            let folder = dir.to_string_lossy().replace('/', "\\");
            let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(folder))?.join()?;
            let name = HSTRING::from("video.mp4");
            let target = folder.CreateFileAsync(&name, CreationCollisionOption::ReplaceExisting)?.join()?;
            let coder = MediaTranscoder::new()?;
            coder.SetHardwareAccelerationEnabled(true)?;
            coder.SetAlwaysReencode(true)?;
            let ready = coder.PrepareFileTranscodeAsync(&source, &target, &profile)?.join()?;
            if !ready.CanTranscode()? {
                return Err(windows::core::Error::from_hresult(windows::core::HRESULT(ready.FailureReason()?.0)));
            }
            let work = ready.TranscodeAsync()?;
            work.SetProgress(&windows_future::AsyncActionProgressHandler::new(move |_, p| {
                progress(*p / 100.);
                Ok(())
            }))?;
            work.join()?;
            Ok(dir.join("video.mp4"))
        };
        encode().map_err(other)
    }
}

/// Makes a program that calls `work` early on do the work instead of sending anything.
pub const FLAG: &str = "--video";

/// Whether this program has been told to call `work` when started with `FLAG`.
static WORKER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// From now on videos are handled by another process of this program, which gives back all memory when it ends.
pub fn use_worker() {
    WORKER.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[derive(Serialize, Deserialize)]
enum Job {
    Look { path: PathBuf, thumb: PathBuf },
    Make { path: PathBuf, info: Info, dir: PathBuf },
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Info(Info),
    Made(PathBuf),
    Part(f64),
    Failed(String),
}

/// What a process started with `FLAG` does: one job from its input, answers on its output.
#[cfg(windows)]
pub fn work() {
    use std::io::Write;
    fn say(r: &Reply) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{}", serde_json::to_string(r).unwrap_or_default());
        let _ = out.flush();
    }
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    let done = match serde_json::from_str(&line) {
        Ok(Job::Look { path, thumb }) => sys::look(&path, &thumb).map(Reply::Info),
        Ok(Job::Make { path, info, dir }) => {
            sys::playable(&path, &info, &dir, |p| say(&Reply::Part(p))).map(Reply::Made)
        }
        Err(e) => Err(e.into()),
    };
    say(&done.unwrap_or_else(|e| Reply::Failed(e.to_string())));
}

#[cfg(windows)]
fn ask(job: &Job, progress: impl Fn(f64)) -> Result<Reply> {
    use std::{
        io::{BufRead, BufReader, Write},
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    // CREATE_NO_WINDOW
    let mut child = Command::new(std::env::current_exe()?)
        .arg(FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(0x0800_0000)
        .spawn()?;
    let mut last = Err(Error::Other("Không đọc được video".into()));
    if let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) {
        writeln!(input, "{}", serde_json::to_string(job)?)?;
        for line in BufReader::new(output).lines().map_while(std::io::Result::ok) {
            match serde_json::from_str(&line) {
                Ok(Reply::Part(p)) => progress(p),
                Ok(Reply::Failed(e)) => last = Err(Error::Other(e)),
                Ok(reply) => last = Ok(reply),
                Err(_) => {}
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    last
}

/// Size, length and a picture of a video. Blocks for a moment.
#[cfg(windows)]
pub fn look(path: &Path, thumb: &Path) -> Result<Info> {
    if !WORKER.load(std::sync::atomic::Ordering::Relaxed) {
        return sys::look(path, thumb);
    }
    match ask(&Job::Look { path: path.to_owned(), thumb: thumb.to_owned() }, |_| {})? {
        Reply::Info(i) => Ok(i),
        _ => Err(Error::Other("Không đọc được video".into())),
    }
}

/// The file itself when phones can play it, else a smaller one in `dir`. Blocks for as long as encoding takes;
/// `progress` goes from 0 to 1.
#[cfg(windows)]
pub fn playable(path: &Path, info: &Info, dir: &Path, progress: impl Fn(f64) + Send + 'static) -> Result<PathBuf> {
    if !WORKER.load(std::sync::atomic::Ordering::Relaxed) {
        return sys::playable(path, info, dir, progress);
    }
    let job = Job::Make { path: path.to_owned(), info: info.clone(), dir: dir.to_owned() };
    match ask(&job, progress)? {
        Reply::Made(p) => Ok(p),
        _ => Err(Error::Other("Không nén được video".into())),
    }
}

#[cfg(not(windows))]
pub fn look(_: &Path, _: &Path) -> Result<Info> {
    Err(Error::Other("Chưa gửi được video trên hệ điều hành này".into()))
}

#[cfg(not(windows))]
pub fn playable(_: &Path, _: &Info, _: &Path, _: impl Fn(f64) + Send + 'static) -> Result<PathBuf> {
    Err(Error::Other("Chưa gửi được video trên hệ điều hành này".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_videos_shrink_and_keep_their_shape() {
        assert_eq!(fit(3840, 2160), (1280, 720));
        assert_eq!(fit(1080, 1920), (720, 1280));
        assert_eq!(fit(640, 361), (640, 362));
        assert_eq!(fit(1, 1), (2, 2));
        assert_eq!((rate(1280, 720), rate(320, 240)), (2_500_000, 600_000));
    }

    #[test]
    fn videos_are_told_by_name() {
        assert!(is_video(Path::new("a.MP4")) == cfg!(windows));
        assert!(!is_video(Path::new("a.mp3")) && !is_video(Path::new("mp4")));
    }
}
