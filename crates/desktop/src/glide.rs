//! Eased wheel scrolling. A wheel notch is spread over several frames; touchpads are already smooth and pass through.

use gpui::{ScrollDelta, ScrollEvent};
use std::time::Instant;

/// Pixels per wheel line.
const LINE: f32 = 36.;
/// Time constant of the ease: about 95% of the distance is covered in three of these.
const TAU: f32 = 0.055;

#[derive(Default)]
pub struct Glide {
    left: f32,
    last: Option<Instant>,
}

impl Glide {
    /// Takes a wheel event. `None` for touchpads, which the list should handle itself;
    /// `Some(true)` when the caller has to begin ticking on the next frame.
    pub fn push(&mut self, e: &ScrollEvent) -> Option<bool> {
        let ScrollDelta::Lines(d) = e.delta else {
            // A touch takes over from whatever was still gliding.
            self.stop();
            return None;
        };
        self.add(d.y * LINE);
        Some(self.begin(Instant::now()))
    }

    pub fn add(&mut self, px: f32) {
        // Turning the wheel back stops the old motion at once.
        if self.left * px < 0. {
            self.left = 0.;
        }
        self.left += px;
    }

    /// Distance a frame could not use.
    pub fn put_back(&mut self, px: f32) {
        self.left += px;
    }

    pub fn begin(&mut self, now: Instant) -> bool {
        let idle = self.last.is_none();
        if idle {
            self.last = Some(now);
        }
        idle
    }

    pub fn stop(&mut self) {
        self.left = 0.;
    }

    /// Distance to move this frame, or `None` once at rest.
    pub fn step(&mut self, now: Instant) -> Option<f32> {
        let last = self.last?;
        if self.left.abs() < 0.5 {
            *self = Self::default();
            return None;
        }
        // A long stall must not turn into one big jump.
        let dt = now.duration_since(last).as_secs_f32().min(0.05);
        self.last = Some(now);
        let d = self.left * (1. - (-dt / TAU).exp());
        self.left -= d;
        Some(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn what_a_frame_cannot_use_is_not_lost() {
        let (mut g, start) = (Glide::default(), Instant::now());
        g.add(1000.);
        g.begin(start);
        let (mut moved, mut t) = (0., start);
        for _ in 0..200 {
            t += Duration::from_millis(16);
            let Some(d) = g.step(t) else { break };
            let now = d.clamp(-150., 150.);
            g.put_back(d - now);
            moved += now;
        }
        assert!((moved - 1000.).abs() < 1., "{moved}");
    }

    fn run(g: &mut Glide, hz: f32) -> (f32, usize) {
        let mut now = Instant::now();
        g.begin(now);
        let (mut sum, mut frames) = (0., 0);
        loop {
            now += Duration::from_secs_f32(1. / hz);
            match g.step(now) {
                Some(d) => sum += d,
                None => return (sum, frames),
            }
            frames += 1;
            assert!(frames < 1000);
        }
    }

    #[test]
    fn covers_the_whole_distance_at_any_refresh_rate() {
        for hz in [30., 60., 144., 240.] {
            let mut g = Glide::default();
            g.add(-108.);
            let (sum, frames) = run(&mut g, hz);
            assert!((sum + 108.).abs() < 0.6, "{hz} Hz moved {sum}");
            assert!(frames as f32 / hz < 0.45, "{hz} Hz took {frames} frames");
            assert!(g.step(Instant::now()).is_none());
        }
    }

    #[test]
    fn reversing_drops_the_old_motion() {
        let mut g = Glide::default();
        g.add(300.);
        g.add(-36.);
        assert_eq!(g.left, -36.);
        g.add(-36.);
        assert_eq!(g.left, -72.);
    }

    #[test]
    fn only_the_first_push_starts_the_loop() {
        let mut g = Glide::default();
        assert!(g.begin(Instant::now()));
        assert!(!g.begin(Instant::now()));
    }
}
