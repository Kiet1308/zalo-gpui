//! Voice messages: playing and recording, with the codecs Windows brings along. Nothing is loaded until it is used.

use gpui::{App, Context, Entity, EventEmitter, Global, Task, prelude::*};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};
use zalo_core::{Cmd, Engine};

/// Longest recording.
pub const LONGEST: Duration = Duration::from_secs(300);
const RATES: [f64; 3] = [1., 1.5, 2.];

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Status {
    pub loading: bool,
    pub playing: bool,
    pub at: Duration,
    pub total: Duration,
    pub rate: f64,
}

struct Now {
    url: String,
    /// `None` while the file is on its way.
    player: Option<sys::Player>,
    status: Status,
    /// Since when it should be playing.
    since: Instant,
    _work: Task<()>,
}

/// What is being played, if anything.
pub struct Audio {
    engine: Rc<Engine>,
    now: Option<Now>,
    rate: usize,
}

/// A message that cannot be played.
pub struct Failed;
impl EventEmitter<Failed> for Audio {}

pub struct AudioHandle(pub Entity<Audio>);
impl Global for AudioHandle {}

pub fn init(engine: Rc<Engine>, cx: &mut App) {
    let e = cx.new(|_| Audio { engine, now: None, rate: 0 });
    cx.set_global(AudioHandle(e));
}

impl Audio {
    pub fn status(&self, url: &str) -> Option<Status> {
        self.now.as_ref().filter(|n| n.url == url).map(|n| n.status)
    }

    /// Plays from the start, pauses or goes on. `ms` is the length the message gives.
    pub fn toggle(&mut self, url: &str, ms: u32, cx: &mut Context<Self>) {
        if let Some(n) = self.now.as_mut().filter(|n| n.url == url) {
            if let Some(p) = &n.player {
                n.status.playing = !n.status.playing;
                p.play(n.status.playing);
                if n.status.playing {
                    n._work = Self::watch(cx);
                }
            }
            return cx.notify();
        }
        // Only one at a time.
        self.stop(cx);
        let rx = self.engine.fetch(url.to_owned());
        let work = cx.spawn(async move |this, cx| {
            let player = match rx.await {
                Ok(Some(bytes)) => cx.background_spawn(async move { sys::Player::open(&bytes) }).await,
                _ => None,
            };
            this.update(cx, |this, cx| this.loaded(player, cx)).ok();
        });
        let total = Duration::from_millis(ms as u64);
        let status = Status { loading: true, playing: false, at: Duration::ZERO, total, rate: RATES[self.rate] };
        self.now = Some(Now { url: url.to_owned(), player: None, status, since: Instant::now(), _work: work });
        cx.notify();
    }

    fn loaded(&mut self, player: Option<sys::Player>, cx: &mut Context<Self>) {
        let Some(n) = &mut self.now else { return };
        match player {
            Some(p) => {
                p.set_rate(n.status.rate);
                p.play(true);
                n.player = Some(p);
                n.since = Instant::now();
                (n.status.loading, n.status.playing) = (false, true);
                n._work = Self::watch(cx);
            }
            None => {
                self.now = None;
                cx.emit(Failed);
            }
        }
        cx.notify();
    }

    /// Follows the position for as long as something plays.
    fn watch(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                if !this.update(cx, |this, cx| this.tick(cx)).unwrap_or(false) {
                    break;
                }
            }
        })
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(n) = &mut self.now else { return false };
        let Some(p) = &n.player else { return false };
        let position = p.position();
        (n.status.at, n.status.total) = position.unwrap_or((n.status.at, n.status.total));
        if position.is_none() && n.since.elapsed() > Duration::from_secs(5) {
            // Damaged; the copy on disk would be as well next time.
            self.engine.send(Cmd::Forget(std::mem::take(&mut n.url)));
            self.now = None;
            cx.emit(Failed);
        } else if p.ended() {
            // Lets go of the decoder and its threads.
            self.now = None;
        }
        cx.notify();
        self.now.as_ref().is_some_and(|n| n.status.playing)
    }

    /// Jumps to a part of the whole, 0 to 1.
    pub fn seek(&mut self, url: &str, part: f32, cx: &mut Context<Self>) {
        if let Some(n) = self.now.as_mut().filter(|n| n.url == url)
            && let Some(p) = &n.player
        {
            n.status.at = n.status.total.mul_f32(part.clamp(0., 1.));
            p.seek(n.status.at);
            cx.notify();
        }
    }

    pub fn next_rate(&mut self, cx: &mut Context<Self>) {
        self.rate = (self.rate + 1) % RATES.len();
        if let Some(n) = &mut self.now {
            n.status.rate = RATES[self.rate];
            if let Some(p) = &n.player {
                p.set_rate(n.status.rate);
            }
        }
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.now.take().is_some() {
            cx.notify();
        }
    }
}

pub use sys::Recorder;

#[cfg(windows)]
mod sys {
    use std::{
        path::{Path, PathBuf},
        sync::mpsc::{Receiver, Sender, channel},
        time::{Duration, Instant},
    };
    use windows::{
        Foundation::TimeSpan,
        Media::{
            Capture::{MediaCapture, MediaCaptureInitializationSettings, StreamingCaptureMode},
            Core::MediaSource,
            MediaProperties::{AudioEncodingQuality, MediaEncodingProfile},
            Playback::{MediaPlaybackState, MediaPlayer},
        },
        Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream},
        Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFStartup},
        core::{HSTRING, Result},
    };

    pub struct Player(MediaPlayer);

    /// What Windows has to know to pick a decoder.
    pub fn kind(bytes: &[u8]) -> &'static str {
        match bytes {
            [_, _, _, _, b'f', b't', b'y', b'p', ..] => "audio/mp4",
            [b'#', b'!', b'A', b'M', b'R', ..] => "audio/amr",
            [b'O', b'g', b'g', b'S', ..] => "audio/ogg",
            [b'R', b'I', b'F', b'F', ..] => "audio/wav",
            [b'I', b'D', b'3', ..] => "audio/mpeg",
            [0xff, b, ..] if b & 0xf6 == 0xf0 => "audio/aac",
            [0xff, b, ..] if b & 0xe0 == 0xe0 => "audio/mpeg",
            _ => "audio/mp4",
        }
    }

    impl Player {
        /// Blocks for a moment; not for the main thread.
        pub fn open(bytes: &[u8]) -> Option<Self> {
            // Otherwise every player starts and ends it, which leaks some twenty handles each time.
            static ONCE: std::sync::Once = std::sync::Once::new();
            // SAFETY: plain call.
            ONCE.call_once(|| _ = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) });
            let open = || -> Result<Self> {
                let stream = InMemoryRandomAccessStream::new()?;
                let writer = DataWriter::CreateDataWriter(&stream)?;
                writer.WriteBytes(bytes)?;
                writer.StoreAsync()?.join()?;
                writer.DetachStream()?;
                stream.Seek(0)?;
                let source = MediaSource::CreateFromStream(&stream, &HSTRING::from(kind(bytes)))?;
                let player = MediaPlayer::new()?;
                // A chat message is nothing for the media keys and the lock screen.
                player.CommandManager()?.SetIsEnabled(false)?;
                player.SetSource(&source)?;
                Ok(Self(player))
            };
            open().ok()
        }

        pub fn play(&self, on: bool) {
            let _ = if on { self.0.Play() } else { self.0.Pause() };
        }

        pub fn set_rate(&self, rate: f64) {
            let _ = self.0.PlaybackSession().and_then(|s| s.SetPlaybackRate(rate));
        }

        pub fn seek(&self, at: Duration) {
            let span = TimeSpan { Duration: (at.as_nanos() / 100) as i64 };
            let _ = self.0.PlaybackSession().and_then(|s| s.SetPosition(span));
        }

        /// Position and length.
        pub fn position(&self) -> Option<(Duration, Duration)> {
            let s = self.0.PlaybackSession().ok()?;
            let time = |t: TimeSpan| Duration::from_nanos(t.Duration.max(0) as u64 * 100);
            let total = time(s.NaturalDuration().ok()?);
            (!total.is_zero()).then_some((time(s.Position().ok()?), total))
        }

        pub fn ended(&self) -> bool {
            let end = || -> Result<bool> {
                let s = self.0.PlaybackSession()?;
                let (at, total) = (s.Position()?.Duration, s.NaturalDuration()?.Duration);
                Ok(s.PlaybackState()? == MediaPlaybackState::Paused && total > 0 && at >= total - 500_000)
            };
            end().unwrap_or(true)
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            let _ = self.0.Close();
        }
    }

    /// A running recording. The capture object stays on a thread of its own, as it may not move between threads.
    pub struct Recorder {
        /// Where to save; dropping it throws the recording away and closes the microphone.
        stop: Sender<PathBuf>,
        done: Receiver<std::result::Result<(), String>>,
        pub since: Instant,
    }

    impl Recorder {
        /// Blocks until the microphone is open; not for the main thread.
        pub fn start() -> std::result::Result<Self, String> {
            let (opened, open) = channel();
            let (stop, stopped) = channel::<PathBuf>();
            let (ended, done) = channel();
            let thread = std::thread::Builder::new().name("record".into());
            let spawned = thread.spawn(move || {
                let running = match Capture::start() {
                    Ok(c) => {
                        let _ = opened.send(Ok(()));
                        c
                    }
                    Err(e) => return drop(opened.send(Err(e))),
                };
                if let Ok(path) = stopped.recv() {
                    let _ = ended.send(running.finish(&path));
                }
            });
            spawned.map_err(|e| e.to_string())?;
            // Access denied is the privacy setting; everything else is most likely a missing microphone.
            let failed = |e: windows::core::Error| match e.code().0 as u32 {
                0x8007_0005 => "Windows chưa cho phép ứng dụng dùng micro (Cài đặt, Quyền riêng tư, Micro)".to_owned(),
                _ => "Không mở được micro".to_owned(),
            };
            open.recv().map_err(|_| "Không mở được micro".to_owned())?.map_err(failed)?;
            Ok(Self { stop, done, since: Instant::now() })
        }

        /// Ends the recording and writes it to `path`. Blocks for a moment.
        pub fn finish(self, path: &Path) -> std::result::Result<Duration, String> {
            let length = self.since.elapsed();
            let _ = self.stop.send(path.to_owned());
            self.done.recv().unwrap_or_else(|_| Err("Ghi âm không thành công".into()))?;
            Ok(length)
        }
    }

    struct Capture {
        capture: MediaCapture,
        stream: InMemoryRandomAccessStream,
    }

    impl Capture {
        fn start() -> Result<Self> {
            let settings = MediaCaptureInitializationSettings::new()?;
            settings.SetStreamingCaptureMode(StreamingCaptureMode::Audio)?;
            let capture = MediaCapture::new()?;
            capture.InitializeWithSettingsAsync(&settings)?.join()?;
            let profile = MediaEncodingProfile::CreateM4a(AudioEncodingQuality::Low)?;
            let stream = InMemoryRandomAccessStream::new()?;
            capture.StartRecordToStreamAsync(&profile, &stream)?.join()?;
            Ok(Self { capture, stream })
        }

        fn finish(&self, path: &Path) -> std::result::Result<(), String> {
            let bytes = || -> Result<Vec<u8>> {
                self.capture.StopRecordAsync()?.join()?;
                let size = self.stream.Size()? as u32;
                let reader = DataReader::CreateDataReader(&self.stream.GetInputStreamAt(0)?)?;
                reader.LoadAsync(size)?.join()?;
                let mut bytes = vec![0; size as usize];
                reader.ReadBytes(&mut bytes)?;
                Ok(bytes)
            };
            let bytes = bytes().map_err(|_| "Ghi âm không thành công".to_owned())?;
            std::fs::write(path, bytes).map_err(|e| format!("Không lưu được bản ghi âm: {e}"))
        }
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            // Lets go of the microphone at once.
            let _ = self.capture.Close();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// One second of a tone as a WAV file.
        fn tone() -> Vec<u8> {
            let samples: Vec<u8> =
                (0..8000).flat_map(|i| (((i as f32 * 0.2).sin() * 3000.) as i16).to_le_bytes()).collect();
            let mut out = b"RIFF".to_vec();
            out.extend((36 + samples.len() as u32).to_le_bytes());
            out.extend(b"WAVEfmt ");
            out.extend([16u32].iter().flat_map(|v| v.to_le_bytes()));
            out.extend([1u16, 1].iter().flat_map(|v| v.to_le_bytes()));
            out.extend([8000u32, 16000].iter().flat_map(|v| v.to_le_bytes()));
            out.extend([2u16, 16].iter().flat_map(|v| v.to_le_bytes()));
            out.extend(b"data");
            out.extend((samples.len() as u32).to_le_bytes());
            out.extend(samples);
            out
        }

        #[test]
        fn kinds_are_told_by_content() {
            assert_eq!(kind(b"\0\0\0\x18ftypM4A "), "audio/mp4");
            assert_eq!(kind(&[0xff, 0xf1, 0x50]), "audio/aac");
            assert_eq!(kind(&[0xff, 0xfb, 0x90]), "audio/mpeg");
            assert_eq!(kind(b"#!AMR\n"), "audio/amr");
            assert_eq!(kind(b""), "audio/mp4");
        }

        #[test]
        #[ignore = "plays through the media engine"]
        fn a_tone_plays_to_its_end() {
            let p = Player::open(&tone()).unwrap();
            let _ = p.0.SetVolume(0.);
            p.set_rate(2.);
            p.play(true);
            let start = Instant::now();
            while !p.ended() && start.elapsed() < Duration::from_secs(6) {
                std::thread::sleep(Duration::from_millis(50));
            }
            let (_, total) = p.position().unwrap();
            assert!((950..1100).contains(&total.as_millis()), "{total:?}");
            assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
        }
    }
}

/// No player here yet.
#[cfg(not(windows))]
mod sys {
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    pub struct Player;

    impl Player {
        pub fn open(_: &[u8]) -> Option<Self> {
            None
        }
        pub fn play(&self, _: bool) {}
        pub fn set_rate(&self, _: f64) {}
        pub fn seek(&self, _: Duration) {}
        pub fn position(&self) -> Option<(Duration, Duration)> {
            None
        }
        pub fn ended(&self) -> bool {
            true
        }
    }

    pub struct Recorder {
        pub since: Instant,
    }

    impl Recorder {
        pub fn start() -> Result<Self, String> {
            Err("Chưa ghi âm được trên hệ điều hành này".into())
        }
        pub fn finish(self, _: &Path) -> Result<Duration, String> {
            Err("Chưa ghi âm được trên hệ điều hành này".into())
        }
    }
}
