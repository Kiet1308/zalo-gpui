//! The process that decodes a video. It ends with the video, and takes along everything the decoder and the graphics
//! driver have allocated. Started by `player`, which talks to it over its standard input and output: one line each.

use std::{
    io::{BufRead, Write},
    sync::Mutex,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HMODULE, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
        Media::MediaFoundation::*,
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
            Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE},
        },
    },
    core::{BSTR, Interface, Result, implement},
};

/// Makes this program play a video instead of being the app.
pub const FLAG: &str = "--film";

fn say(line: &str) {
    // Lines from different threads must not mix.
    static OUT: Mutex<()> = Mutex::new(());
    let _turn = OUT.lock();
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

#[implement(IMFMediaEngineNotify)]
struct Listener(std::sync::mpsc::Sender<u32>);

impl IMFMediaEngineNotify_Impl for Listener_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> Result<()> {
        let _ = self.0.send(event);
        Ok(())
    }
}

#[derive(Clone)]
struct Engine(IMFMediaEngineEx);

// SAFETY: the media engine may be used from any thread.
unsafe impl Send for Engine {}

fn device(kind: D3D_DRIVER_TYPE, flags: D3D11_CREATE_DEVICE_FLAG) -> Result<ID3D11Device> {
    let mut device = None;
    // SAFETY: the device is written to a local variable.
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            flags | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
    }
    device.ok_or_else(windows::core::Error::empty)
}

fn start(source: &str, events: std::sync::mpsc::Sender<u32>) -> Result<Engine> {
    // SAFETY: plain object creation; everything handed over is counted.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let d3d = device(D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
            .or_else(|_| device(D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_FLAG(0)))?;
        let _ = d3d.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(windows::core::Error::empty)?;
        manager.ResetDevice(&d3d, token)?;
        let mut how = None;
        MFCreateAttributes(&mut how, 3)?;
        let how = how.ok_or_else(windows::core::Error::empty)?;
        let listener: IMFMediaEngineNotify = Listener(events).into();
        how.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &listener)?;
        how.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
        how.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
        let factory: IMFMediaEngineClassFactory =
            CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
        let engine: IMFMediaEngineEx = factory.CreateInstance(0, &how)?.cast()?;
        engine.SetAutoPlay(false)?;
        engine.SetSource(&BSTR::from(source))?;
        Ok(Engine(engine))
    }
}

/// Hands the surface with the pictures to the process that shows it. There is none before the first picture.
fn surface(engine: &IMFMediaEngineEx, parent: u32) -> Option<isize> {
    // SAFETY: the handles are checked and closed here, except the copy, which belongs to the other process.
    unsafe {
        let handle: HANDLE = engine.GetVideoSwapchainHandle().ok()?;
        if handle.is_invalid() {
            return None;
        }
        let other = OpenProcess(PROCESS_DUP_HANDLE, false, parent).ok()?;
        let mut copy = HANDLE::default();
        let done =
            DuplicateHandle(GetCurrentProcess(), handle, other, &mut copy, 0, false, DUPLICATE_SAME_ACCESS).is_ok();
        let _ = CloseHandle(other);
        done.then_some(copy.0 as isize)
    }
}

fn position(engine: &IMFMediaEngineEx) -> (f64, f64) {
    // SAFETY: plain calls.
    let (at, total) = unsafe { (engine.GetCurrentTime(), engine.GetDuration()) };
    let known = |v: f64| if v.is_finite() && v > 0. { v } else { 0. };
    (known(at), known(total))
}

/// Says what happens, until the video fails or this process is told to end.
fn report(engine: Engine, parent: u32, events: std::sync::mpsc::Receiver<u32>) {
    let engine = engine.0;
    let (mut shown, mut first) = (false, false);
    loop {
        let event = match events.recv_timeout(Duration::from_millis(100)) {
            Ok(e) => Some(MF_MEDIA_ENGINE_EVENT(e as i32)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(_) => return,
        };
        match event {
            Some(MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA) => {
                let (mut w, mut h) = (0, 0);
                // SAFETY: writes to local variables.
                let known = unsafe { engine.GetNativeVideoSize(Some(&mut w), Some(&mut h)) };
                // Before the first picture, or there will be no surface.
                // SAFETY: plain call.
                let _ = unsafe { engine.EnableWindowlessSwapchainMode(true) };
                match known.is_ok() && w > 0 && h > 0 {
                    true => say(&format!("size {w} {h}")),
                    false => say("failed"),
                }
            }
            Some(MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY) => first = true,
            Some(MF_MEDIA_ENGINE_EVENT_PLAYING) => say("playing"),
            Some(MF_MEDIA_ENGINE_EVENT_PAUSE) => say("paused"),
            Some(MF_MEDIA_ENGINE_EVENT_WAITING) => say("waiting"),
            Some(MF_MEDIA_ENGINE_EVENT_ENDED) => say("ended"),
            Some(MF_MEDIA_ENGINE_EVENT_ERROR) => say("failed"),
            _ => {}
        }
        if first
            && !shown
            && let Some(handle) = surface(&engine, parent)
        {
            shown = true;
            say(&format!("surface {handle}"));
        }
        let (at, total) = position(&engine);
        say(&format!("at {at:.3} {total:.3}"));
    }
}

/// Runs until the other end goes away. The first line says what to play and for whom.
pub fn run() {
    let mut lines = std::io::stdin().lock().lines().map_while(std::io::Result::ok);
    let (Some(parent), Some(source)) = (lines.next().and_then(|l| l.parse().ok()), lines.next()) else { return };
    let (tx, rx) = std::sync::mpsc::channel();
    let engine = match start(&source, tx) {
        Ok(e) => e,
        Err(_) => return say("failed"),
    };
    let teller = engine.clone();
    std::thread::spawn(move || report(teller, parent, rx));
    let engine = engine.0;
    for line in lines {
        let mut words = line.split(' ');
        let what = words.next().unwrap_or_default().to_owned();
        let n: Vec<f64> = words.filter_map(|w| w.parse().ok()).collect();
        // SAFETY: plain calls; the rectangle outlives its call.
        let _ = unsafe {
            match (what.as_str(), n.as_slice()) {
                ("play", _) => engine.Play(),
                ("pause", _) => engine.Pause(),
                ("seek", [at]) => engine.SetCurrentTime(*at),
                ("volume", [v, muted]) => engine.SetVolume(*v).and(engine.SetMuted(*muted != 0.)),
                ("rate", [r]) => engine.SetPlaybackRate(*r),
                ("area", [w, h]) => {
                    let area = RECT { left: 0, top: 0, right: *w as i32, bottom: *h as i32 };
                    engine.UpdateVideoStream(None, Some(&area), None)
                }
                _ => Ok(()),
            }
        };
    }
    // Nothing is tidied up: all of it belongs to this process.
    std::process::exit(0);
}
