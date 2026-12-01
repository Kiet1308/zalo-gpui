//! Tray icon, single instance, start with Windows, and the background mode.
//!
//! A process that has opened a window keeps about 50 MB of graphics driver memory even after closing it.
//! So closing the window hands over to a fresh process that never loads the GPU: engine, tray and
//! notifications only. Opening from the tray hands back the same way.

use crate::{
    model::{notification_text, thread_of_tag},
    popup::{self, Note},
    settings::Settings,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    ptr::{null, null_mut},
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicIsize, AtomicU32, Ordering},
    },
    time::Duration,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW},
            Threading::{CreateMutexW, WaitForSingleObject},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Shell::{
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK,
                NOTIFYICONDATAW, Shell_NotifyIconW,
            },
            WindowsAndMessaging::*,
        },
    },
    core::w,
};
use zalo_core::{Cmd, Conv, Engine, Event, Thread, engine::Net};

pub enum TrayEvent {
    Open,
    /// A notification was clicked.
    OpenThread(Option<Thread>),
    /// The computer woke up.
    Wake,
    Quit,
}

const CLASS: *const u16 = w!("ZaloGpuiTray");
const WM_TRAY: u32 = WM_APP + 1;
const WM_SHOW_APP: u32 = WM_APP + 2;
const WM_POPUPS: u32 = WM_APP + 3;
const ID_OPEN: usize = 1;
const ID_QUIT: usize = 2;

type Handler = Box<dyn Fn(TrayEvent)>;

thread_local! {
    static HANDLER: RefCell<Option<Handler>> = const { RefCell::new(None) };
}

/// Set once the hidden window exists, for the thread that shows notifications.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
static LAST: Mutex<Option<Thread>> = Mutex::new(None);
static UNREAD: AtomicU32 = AtomicU32::new(0);
/// Broadcast by Explorer when it starts again and has forgotten every icon.
static TASKBAR: AtomicU32 = AtomicU32::new(0);

/// Becomes the only instance. `wait` covers the previous process during a handover.
/// On failure the running instance is asked to show its window.
pub fn claim(wait: Duration) -> bool {
    // SAFETY: plain Win32 calls with static strings; the mutex is meant to live until the process exits.
    unsafe {
        let mutex = CreateMutexW(null(), 0, w!("Local\\zalo-gpui"));
        if mutex.is_null() {
            return true;
        }
        if matches!(WaitForSingleObject(mutex, wait.as_millis() as u32), WAIT_OBJECT_0 | WAIT_ABANDONED) {
            return true;
        }
        // The other process may just be starting, or on its way out and about to let go.
        for _ in 0..20 {
            let hwnd = FindWindowW(CLASS, null());
            if !hwnd.is_null() {
                AllowSetForegroundWindow(ASFW_ANY);
                PostMessageW(hwnd, WM_SHOW_APP, 0, 0);
                return false;
            }
            if matches!(WaitForSingleObject(mutex, 150), WAIT_OBJECT_0 | WAIT_ABANDONED) {
                return true;
            }
        }
        false
    }
}

/// Starts this program again. The caller exits right after, which releases the instance lock.
pub fn relaunch(args: &[String]) -> bool {
    let child = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn());
    let Ok(child) = child else { return false };
    // SAFETY: only passes on the right to come to the front.
    unsafe { AllowSetForegroundWindow(child.id()) };
    true
}

/// Tray icon next to an open window.
pub fn start() -> async_channel::Receiver<TrayEvent> {
    let (tx, rx) = async_channel::unbounded();
    let spawned = std::thread::Builder::new().name("tray".into()).stack_size(256 << 10).spawn(move || {
        run(Box::new(move |e| {
            let _ = tx.try_send(e);
        }));
    });
    // Without the tray thread the app still works, it only loses the icon.
    drop(spawned);
    rx
}

/// Runs without a window until the user opens the app (`Some`) or quits (`None`).
pub fn background(engine: &Rc<Engine>) -> Option<Option<Thread>> {
    let events = engine.events.clone();
    let fetch = engine.fetcher();
    let plain = |text| notify(Note { thread: None, title: "Zalo GPUI".into(), text, face: None });
    let notifier = std::thread::Builder::new().name("notify".into()).stack_size(256 << 10);
    let spawned = notifier.spawn(move || {
        let mut convs: HashMap<Thread, Conv> = HashMap::new();
        let total = |convs: &HashMap<_, Conv>| unread(convs.values().filter(|c| !c.quiet()).map(|c| c.unread).sum());
        let mut me = 0;
        while let Ok(e) = events.recv_blocking() {
            match e {
                Event::Me(m) => me = m.id,
                Event::Convs(list) => {
                    convs = list.into_iter().map(|c| (c.thread, c)).collect();
                    total(&convs);
                }
                Event::Conv(c) => {
                    convs.insert(c.thread, c);
                    total(&convs);
                }
                Event::Message { thread, msg, live: true } if msg.from != me => {
                    let conv = convs.get(&thread);
                    if conv.is_some_and(|c| c.quiet()) {
                        continue;
                    }
                    let title = conv.map(|c| c.name.clone()).filter(|n| !n.is_empty());
                    let face = conv.map(|c| c.avatar.clone()).filter(|u| !u.is_empty()).and_then(&fetch);
                    notify(Note {
                        thread: Some(thread),
                        title: title.unwrap_or_else(|| msg.from_name.clone()),
                        text: notification_text(thread, &msg),
                        face,
                    });
                }
                Event::Missed(n) => plain(format!("{n} tin nhắn mới trong lúc mất kết nối")),
                Event::Net(Net::Replaced) => plain("Tài khoản vừa được mở ở nơi khác, ở đây tạm dừng nhận tin".into()),
                // Only the window can show the sign-in screen.
                Event::NeedLogin(_) => post(WM_SHOW_APP),
                _ => {}
            }
        }
    });
    if spawned.is_err() {
        return Some(None);
    }
    let outcome = Rc::new(RefCell::new(None));
    let slot = outcome.clone();
    let engine = engine.clone();
    run(Box::new(move |e| {
        *slot.borrow_mut() = match e {
            TrayEvent::Wake => return engine.send(Cmd::Woke),
            TrayEvent::Open => Some(None),
            TrayEvent::OpenThread(t) => Some(t),
            TrayEvent::Quit => None,
        };
        // SAFETY: ends the message loop of this thread.
        unsafe { PostQuitMessage(0) };
    }));
    outcome.take()
}

/// `--open` argument of a relaunch.
pub fn open_argument(args: &[String]) -> Option<Thread> {
    thread_of_tag(args.iter().skip_while(|a| *a != "--open").nth(1)?)
}

fn post(msg: u32) {
    // The window may still be on its way when the first event arrives.
    for _ in 0..50 {
        let hwnd = WINDOW.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: posting to a window that is gone fails harmlessly.
            unsafe { PostMessageW(hwnd as HWND, msg, 0, 0) };
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Shows a notification and plays the sound, unless that is off.
fn notify(note: Note) {
    crate::settings::sound(Settings::load().quiet);
    popup::show(note);
}

/// Has the tray thread look after the notifications.
pub fn wake_popups() {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: posting to a window that is gone fails harmlessly.
        unsafe { PostMessageW(hwnd as HWND, WM_POPUPS, 0, 0) };
    }
}

/// What Windows offers, for when ours cannot be drawn.
fn balloon(title: &str, body: &str) {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    let mut data = icon_data(hwnd as HWND);
    data.uFlags = NIF_INFO;
    copy(&mut data.szInfoTitle, title);
    copy(&mut data.szInfo, body);
    // SAFETY: `data` is fully initialised and outlives the call.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

/// Copies as much as fits, always leaving the final NUL.
fn copy(to: &mut [u16], text: &str) {
    let room = to.len() - 1;
    let mut at = 0;
    for c in text.chars() {
        let mut buf = [0; 2];
        let units = c.encode_utf16(&mut buf);
        if at + units.len() > room {
            break;
        }
        to[at..at + units.len()].copy_from_slice(units);
        at += units.len();
    }
    to[at] = 0;
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

fn run(handler: Handler) {
    HANDLER.with(|h| *h.borrow_mut() = Some(handler));
    // SAFETY: the window class, window and icon are created, used and destroyed on this thread only.
    unsafe {
        // Sharp notifications on large screens. Without the window nobody else has asked for it.
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let module = GetModuleHandleW(null());
        let class =
            WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: module, lpszClassName: CLASS, ..Default::default() };
        if RegisterClassW(&class) == 0 {
            return;
        }
        let hwnd = CreateWindowExW(0, CLASS, null(), 0, 0, 0, 0, 0, null_mut(), null_mut(), module, null());
        if hwnd.is_null() {
            return;
        }
        TASKBAR.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        add_icon(hwnd);
        WINDOW.store(hwnd as isize, Ordering::Release);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
        remove_icon();
        WINDOW.store(0, Ordering::Release);
    }
}

fn add_icon(hwnd: HWND) {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    data.hIcon = make_icon();
    data.szTip = tip(UNREAD.load(Ordering::Relaxed));
    // SAFETY: `data` is fully initialised and outlives the call.
    unsafe { Shell_NotifyIconW(NIM_ADD, &data) };
}

fn tip(unread: u32) -> [u16; 128] {
    let mut text = [0; 128];
    let line = if unread > 0 { format!("Zalo GPUI: {unread} tin chưa đọc") } else { "Zalo GPUI".into() };
    copy(&mut text, &line);
    text
}

/// Shows the number of unread messages when the mouse is over the icon.
pub fn unread(n: u32) {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if UNREAD.swap(n, Ordering::Relaxed) == n || hwnd == 0 {
        return;
    }
    let mut data = icon_data(hwnd as HWND);
    data.uFlags = NIF_TIP;
    data.szTip = tip(n);
    // SAFETY: `data` is fully initialised and outlives the call.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

/// Also called on exit paths that skip the message loop, so no dead icon stays behind.
pub fn remove_icon() {
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: `icon_data` is fully initialised.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd as HWND)) };
    }
}

pub fn emit(e: TrayEvent) {
    HANDLER.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(e);
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => match lp as u32 {
            WM_LBUTTONUP => emit(TrayEvent::Open),
            NIN_BALLOONUSERCLICK => emit(TrayEvent::OpenThread(*LAST.lock().unwrap_or_else(|e| e.into_inner()))),
            WM_RBUTTONUP => menu(hwnd),
            _ => {}
        },
        WM_SHOW_APP => emit(TrayEvent::Open),
        WM_POPUPS => {
            for note in popup::run() {
                *LAST.lock().unwrap_or_else(|e| e.into_inner()) = note.thread;
                balloon(&note.title, &note.text);
            }
        }
        WM_POWERBROADCAST if wp as u32 == PBT_APMRESUMEAUTOMATIC => emit(TrayEvent::Wake),
        _ if msg != 0 && msg == TASKBAR.load(Ordering::Relaxed) => add_icon(hwnd),
        // SAFETY: forwards the unmodified arguments.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    0
}

fn menu(hwnd: HWND) {
    // SAFETY: the menu is owned here and destroyed before returning.
    unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, ID_OPEN, w!("Mở Zalo GPUI"));
        AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Thoát"));
        let mut at = POINT::default();
        GetCursorPos(&mut at);
        // Required for the menu to close when the user clicks elsewhere.
        SetForegroundWindow(hwnd);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, at.x, at.y, 0, hwnd, null());
        DestroyMenu(menu);
        match picked as usize {
            ID_OPEN => emit(TrayEvent::Open),
            ID_QUIT => emit(TrayEvent::Quit),
            _ => {}
        }
    }
}

fn make_icon() -> HICON {
    let bits = crate::logo::pixels(32);
    // SAFETY: both buffers cover 32x32 pixels at the given depths.
    unsafe { CreateIcon(null_mut(), 32, 32, 1, 32, [0u8; 128].as_ptr(), bits.as_ptr()) }
}

// ---- start with Windows ----

const RUN_KEY: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: *const u16 = w!("ZaloGpui");

pub fn autostart() -> bool {
    // SAFETY: asks only whether the value exists.
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut()) == 0
    }
}

pub fn set_autostart(on: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let command: Vec<u16> = format!("\"{}\" --tray", exe.display()).encode_utf16().chain([0]).collect();
    // SAFETY: the buffer is NUL terminated and its size is given in bytes.
    unsafe {
        if on {
            let bytes = (command.len() * 2) as u32;
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ, command.as_ptr().cast(), bytes) == 0
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME) == 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zalo_core::Kind;

    #[test]
    fn icon_has_transparent_corners_and_a_bubble() {
        let p = crate::logo::pixels(32);
        let at = |x: usize, y: usize| &p[(y * 32 + x) * 4..][..4];
        assert_eq!(p.len(), 32 * 32 * 4);
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(16, 14), [255; 4]);
        assert_eq!(at(16, 3)[3], 255);
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let mut buf = [9u16; 4];
        copy(&mut buf, "ab😀");
        // The emoji needs two units and only one is free before the NUL.
        assert_eq!(buf[..3], [97, 98, 0]);
        copy(&mut buf, "");
        assert_eq!(buf[0], 0);
    }

    #[test]
    fn open_argument_roundtrip() {
        let args: Vec<String> = ["x", "--handoff", "--open", "1:77"].map(String::from).to_vec();
        assert_eq!(open_argument(&args), Some(Thread { kind: Kind::Group, id: 77 }));
        assert_eq!(open_argument(&args[..3]), None);
    }
}
