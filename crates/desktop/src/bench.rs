//! Drives the real window and records what each frame costs. Built only with `--features bench`.
//! Usage: `zalo-gpui --offline <dir> --bench <report file>`

use crate::shell::Shell;
use gpui::{App, Entity, Window};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime};

struct Phase {
    name: &'static str,
    frames: usize,
    step: fn(&Entity<Shell>, usize, &mut Window, &mut App),
    /// State printed before and after, so a phase that did nothing is visible in the report.
    probe: fn(&Entity<Shell>, &App) -> String,
}

const PHASES: &[Phase] = &[
    Phase { name: "khởi động", frames: 120, step: |_, _, _, _| {}, probe: |_, _| String::new() },
    Phase { name: "cuộn danh sách chat", frames: 500, step: scroll_sidebar, probe: sidebar_at },
    Phase { name: "mở chat 20.000 tin", frames: 60, step: open_big, probe: chat_at },
    Phase { name: "cuộn tin nhắn lên", frames: 900, step: |s, _, _, cx| scroll_chat(s, -70., cx), probe: chat_at },
    Phase {
        name: "cuộn tin nhắn xuống", frames: 900, step: |s, _, _, cx| scroll_chat(s, 70., cx), probe: chat_at
    },
    Phase { name: "gõ phím", frames: 400, step: type_text, probe: typed },
    Phase { name: "chuyển chat liên tục", frames: 400, step: switch, probe: chat_at },
    Phase { name: "tìm kiếm", frames: 120, step: search, probe: sidebar_at },
    Phase { name: "cuộn sau khi nghỉ", frames: 60, step: |s, _, _, cx| scroll_chat(s, -70., cx), probe: chat_at },
];

fn scroll_sidebar(s: &Entity<Shell>, i: usize, _: &mut Window, cx: &mut App) {
    let side = s.read(cx).sidebar.clone();
    side.update(cx, |side, cx| side.scroll_by(if i < 250 { -90. } else { 90. }, cx));
}

fn open_big(s: &Entity<Shell>, i: usize, _: &mut Window, cx: &mut App) {
    if i == 0 {
        let model = s.read(cx).model.clone();
        // The seeded chat with the long history.
        let t = zalo_core::Thread { kind: zalo_core::Kind::User, id: 1000 };
        model.update(cx, |m, cx| m.select(t, cx));
    }
}

fn scroll_chat(s: &Entity<Shell>, by: f32, cx: &mut App) {
    if let Some(chat) = s.read(cx).chat.clone() {
        let timeline = chat.read(cx).timeline.clone();
        timeline.update(cx, |t, cx| t.scroll(by, cx));
    }
}

fn type_text(s: &Entity<Shell>, i: usize, window: &mut Window, cx: &mut App) {
    if let Some(chat) = s.read(cx).chat.clone() {
        let input = chat.read(cx).input.clone();
        let text = if i % 60 == 59 { "\n" } else { ["x", "ế", " ", "đ"][i % 4] };
        input.update(cx, |t, cx| t.insert(text, window, cx));
    }
}

fn switch(s: &Entity<Shell>, i: usize, _: &mut Window, cx: &mut App) {
    if i.is_multiple_of(4) {
        let model = s.read(cx).model.clone();
        model.update(cx, |m, cx| {
            if let Some(t) = m.rows.get(i / 4).map(|r| r.conv.thread) {
                m.select(t, cx);
            }
        });
    }
}

fn search(s: &Entity<Shell>, i: usize, window: &mut Window, cx: &mut App) {
    let input = s.read(cx).sidebar.read(cx).search.clone();
    let query = "nguyen an binh chau";
    if i.is_multiple_of(5) && i / 5 < query.len() {
        let c = &query[i / 5..=i / 5];
        input.update(cx, |t, cx| t.insert(c, window, cx));
    }
}

fn sidebar_at(s: &Entity<Shell>, cx: &App) -> String {
    let side = s.read(cx).sidebar.read(cx);
    let y = side.scroll.0.borrow().base_handle.offset().y.as_f32();
    format!("y {y:.0}, {} dòng", side.len())
}

fn chat_at(s: &Entity<Shell>, cx: &App) -> String {
    match &s.read(cx).chat {
        Some(c) => c.read(cx).timeline.read(cx).position_text(),
        None => "chưa mở".into(),
    }
}

fn typed(s: &Entity<Shell>, cx: &App) -> String {
    let chars = s.read(cx).chat.as_ref().map_or(0, |c| c.read(cx).input.read(cx).value().chars().count());
    format!("{chars} ký tự")
}

fn cycles() -> u64 {
    let mut n = 0;
    // SAFETY: the pseudo handle is valid and `n` outlives the call.
    unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) };
    n
}

/// Thread cycles per millisecond, from a short spin.
fn calibrate() -> f64 {
    let (c, t) = (cycles(), Instant::now());
    while t.elapsed() < Duration::from_millis(60) {
        std::hint::spin_loop();
    }
    (cycles() - c) as f64 / t.elapsed().as_secs_f64() / 1000.
}

struct Run {
    shell: Entity<Shell>,
    out: PathBuf,
    per_ms: f64,
    phase: usize,
    frame: usize,
    rested: bool,
    last: (u64, Instant),
    /// (main thread CPU ms, wall ms) of each frame.
    samples: Vec<(f64, f64)>,
    report: String,
    before: String,
}

pub fn start(shell: Entity<Shell>, out: PathBuf, window: &mut Window) {
    let run = Run {
        shell,
        out,
        per_ms: calibrate(),
        phase: 0,
        frame: 0,
        rested: false,
        last: (cycles(), Instant::now()),
        samples: vec![],
        report: String::new(),
        before: String::new(),
    };
    schedule(Rc::new(RefCell::new(run)), window);
}

fn schedule(run: Rc<RefCell<Run>>, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        // Long enough for everything that happens when the program is left alone.
        if run.borrow().rests() {
            run.borrow_mut().rested = true;
            let wait = cx.background_executor().timer(Duration::from_millis(4500));
            return window
                .spawn(cx, async move |cx| {
                    wait.await;
                    cx.update(|window, _| schedule(run, window)).ok();
                })
                .detach();
        }
        let done = run.borrow_mut().frame(window, cx);
        if done {
            cx.quit();
        } else {
            schedule(run, window);
        }
    });
}

impl Run {
    fn rests(&self) -> bool {
        !self.rested && self.frame == 0 && PHASES[self.phase].name.ends_with("nghỉ")
    }

    fn frame(&mut self, window: &mut Window, cx: &mut App) -> bool {
        let now = (cycles(), Instant::now());
        if self.frame > 0 {
            let cpu = (now.0 - self.last.0) as f64 / self.per_ms;
            self.samples.push((cpu, (now.1 - self.last.1).as_secs_f64() * 1000.));
        }
        self.last = now;
        let phase = &PHASES[self.phase];
        if self.frame == 0 {
            self.before = (phase.probe)(&self.shell, cx);
        }
        if self.frame == phase.frames {
            let after = (phase.probe)(&self.shell, cx);
            self.finish(phase.name);
            self.report += &format!("    [{}] -> [{after}]\n", self.before);
            self.phase += 1;
            self.frame = 0;
            if self.phase == PHASES.len() {
                let _ = std::fs::write(&self.out, &self.report);
                return true;
            }
            return false;
        }
        (phase.step)(&self.shell.clone(), self.frame, window, cx);
        self.frame += 1;
        false
    }

    fn finish(&mut self, name: &str) {
        let pick = |v: &mut Vec<f64>, q: f64| {
            v.sort_by(f64::total_cmp);
            v[((v.len() - 1) as f64 * q) as usize]
        };
        let mut cpu: Vec<f64> = self.samples.iter().map(|s| s.0).collect();
        let mut wall: Vec<f64> = self.samples.iter().map(|s| s.1).collect();
        let interval = pick(&mut wall, 0.5);
        let missed = wall.iter().filter(|w| **w > interval * 1.5).count();
        self.report += &format!(
            "{name:<22} CPU/frame p50 {:5.2}  p95 {:5.2}  p99 {:5.2}  max {:6.2} ms | khung {interval:5.2} ms, trễ {missed}/{}\n",
            pick(&mut cpu, 0.5),
            pick(&mut cpu, 0.95),
            pick(&mut cpu, 0.99),
            pick(&mut cpu, 1.),
            wall.len(),
        );
        self.samples.clear();
    }
}
