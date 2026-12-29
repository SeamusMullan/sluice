//! Look-ahead limiter. Its samples never pass the ceiling.
//!
//! For each frame it works out the gain that would keep the peak at the
//! ceiling, holds the lowest gain across the look-ahead window, then averages
//! over the same window. Every average that reaches a peak is made only of
//! gains low enough for it, so the turn-down is both smooth and in time.
//!
//! It limits samples, not the peaks between them (true peak).

use std::collections::VecDeque;
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::{Frame, approach, from_db, peak, smoothing, to_db, within};

pub const DRIVE_DB: RangeInclusive<f32> = 0.0..=24.0;
pub const CEILING_DB: RangeInclusive<f32> = -24.0..=0.0;
pub const RELEASE_MS: RangeInclusive<f32> = 10.0..=1_000.0;

const LOOK_AHEAD_SECONDS: f32 = 0.002;
const GLIDE_SECONDS: f32 = 0.02;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub drive_db: f32,
    pub ceiling_db: f32,
    pub release_ms: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            drive_db: 0.0,
            ceiling_db: -1.0,
            release_ms: 90.0,
        }
    }
}

impl Settings {
    /// The nearest settings that are in range.
    pub fn clamped(self) -> Self {
        Self {
            drive_db: within(self.drive_db, DRIVE_DB),
            ceiling_db: within(self.ceiling_db, CEILING_DB),
            release_ms: within(self.release_ms, RELEASE_MS),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Limiter {
    pub settings: Settings,
    sample_rate: f32,
    glide: f32,
    release: f32,
    drive: f32,
    ceiling: f32,
    clock: u64,
    /// Candidates for the lowest gain in the window: (time, gain), rising.
    lowest: VecDeque<(u64, f32)>,
    released: f32,
    /// The last window of held gains, and their sum.
    gains: VecDeque<f32>,
    sum: f64,
    gain: f32,
    /// Input on its way out: untouched, and scaled so the ceiling is 1.
    delay: VecDeque<(Frame, Frame)>,
}

impl Limiter {
    pub fn new(settings: Settings, sample_rate: f32) -> Self {
        let window = ((LOOK_AHEAD_SECONDS * sample_rate) as usize).max(1);
        let drive = from_db(settings.drive_db);
        let ceiling = from_db(settings.ceiling_db);
        // Each tick adds a value before it takes one away. Without the extra
        // room, the first tick would allocate on the audio thread.
        let mut gains = VecDeque::with_capacity(window + 1);
        gains.resize(window, 1.0);
        let mut delay = VecDeque::with_capacity(window + 1);
        delay.resize(window - 1, ([0.0; 2], [0.0; 2]));
        let mut limiter = Self {
            settings,
            sample_rate,
            glide: smoothing(GLIDE_SECONDS, sample_rate),
            release: 1.0,
            drive,
            ceiling,
            clock: 0,
            lowest: VecDeque::with_capacity(window + 2),
            released: 1.0,
            gains,
            sum: window as f64,
            gain: 1.0,
            delay,
        };
        limiter.control();
        limiter
    }

    /// Frames between a sound going in and coming out.
    pub fn latency(&self) -> usize {
        self.gains.len() - 1
    }

    /// How far the sound is being turned down right now, in dB.
    pub fn reduction_db(&self) -> f32 {
        (-to_db(self.gain)).max(0.0)
    }

    /// Takes over the sound in flight and the gain, but not the settings.
    pub(crate) fn resume(&mut self, old: &Self) {
        if self.gains.len() != old.gains.len() {
            return;
        }
        // The windows are the same size, so everything fits without allocating.
        fn refill<T: Copy>(queue: &mut VecDeque<T>, old: &VecDeque<T>) {
            queue.clear();
            queue.extend(old.iter().copied());
        }
        refill(&mut self.lowest, &old.lowest);
        refill(&mut self.gains, &old.gains);
        refill(&mut self.delay, &old.delay);
        self.drive = old.drive;
        self.ceiling = old.ceiling;
        self.clock = old.clock;
        self.released = old.released;
        self.sum = old.sum;
        self.gain = old.gain;
    }

    pub(crate) fn control(&mut self) {
        self.release = smoothing(self.settings.release_ms / 1_000.0, self.sample_rate);
    }

    /// Returns the input delayed to line up with the output, then the output.
    pub(crate) fn tick(&mut self, frame: Frame) -> (Frame, Frame) {
        approach(&mut self.drive, from_db(self.settings.drive_db), self.glide);
        approach(
            &mut self.ceiling,
            from_db(self.settings.ceiling_db),
            self.glide,
        );

        // Scale before looking for peaks. Moving a control then never looks
        // like a peak, and cannot let one through.
        let push = self.drive / self.ceiling;
        let scaled = frame.map(|x| x * push);
        let wanted = 1.0 / peak(scaled).max(1.0);

        while self.lowest.back().is_some_and(|(_, gain)| *gain >= wanted) {
            self.lowest.pop_back();
        }
        self.lowest.push_back((self.clock, wanted));
        let window = self.gains.len() as u64;
        if self.lowest[0].0 + window <= self.clock {
            self.lowest.pop_front();
        }
        self.clock += 1;

        let held = self.lowest[0].1;
        self.released = held.min(self.released + (held - self.released) * self.release);

        self.sum += f64::from(self.released);
        self.gains.push_back(self.released);
        self.sum -= f64::from(self.gains.pop_front().unwrap_or(0.0));
        self.gain = (self.sum / self.gains.len() as f64) as f32;

        self.delay.push_back((frame, scaled));
        let (dry, scaled) = self.delay.pop_front().unwrap_or((frame, scaled));
        // The clamp only trims rounding.
        let wet = scaled.map(|x| (x * self.gain).clamp(-1.0, 1.0) * self.ceiling);
        (dry, wet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::sine;
    use crate::tune::Tune;

    const FS: f32 = 48_000.0;

    #[test]
    fn nothing_passes_the_ceiling_even_while_controls_move() {
        let mut limiter = Limiter::new(Settings::default(), FS);
        let mut tune = Tune::new(FS);
        let mut worst = 0.0f32;
        for n in 0..10 * FS as usize {
            if n % 1_000 == 0 {
                let step = (n / 1_000) as f32;
                limiter.settings.drive_db = (step * 7.0) % 24.0;
                limiter.settings.ceiling_db = -((step * 5.0) % 12.0);
            }
            limiter.control();
            // Single loud frames are the hardest case.
            let mut frame = tune.next_frame();
            if n % 7_001 == 0 {
                frame = [1.0, -8.0];
            }
            let (_, wet) = limiter.tick(frame);
            worst = worst.max(peak(wet) / limiter.ceiling);
        }
        assert!(worst <= 1.0 + 1e-6, "{worst}");
        assert!(worst > 0.9, "the test should actually hit the limiter");
    }

    #[test]
    fn quiet_sound_only_gets_the_drive_and_a_delay() {
        let settings = Settings {
            drive_db: 6.0,
            ..Settings::default()
        };
        let mut limiter = Limiter::new(settings, FS);
        let latency = limiter.latency();
        let input: Vec<_> = sine(440.0, 0.1, FS).take(5_000).collect();
        for (n, frame) in input.iter().enumerate() {
            let (dry, wet) = limiter.tick(*frame);
            if n >= latency {
                assert_eq!(dry, input[n - latency]);
                assert!((wet[0] - dry[0] * from_db(6.0)).abs() < 1e-5);
            }
        }
        assert!(limiter.reduction_db() < 1e-3);
    }

    #[test]
    fn moving_the_controls_on_quiet_sound_is_not_limiting() {
        let mut limiter = Limiter::new(Settings::default(), FS);
        for (n, frame) in sine(1_000.0, 0.02, FS).take(24_000).enumerate() {
            if n == 5_000 {
                limiter.settings.drive_db = 12.0;
            }
            if n == 12_000 {
                limiter.settings.ceiling_db = -12.0;
            }
            limiter.tick(frame);
            assert_eq!(limiter.reduction_db(), 0.0);
        }
    }

    #[test]
    fn reports_how_far_it_turns_down() {
        let settings = Settings {
            drive_db: 9.0,
            ceiling_db: -3.0,
            release_ms: 1_000.0,
        };
        let mut limiter = Limiter::new(settings, FS);
        for frame in sine(1_000.0, 1.0, FS).take(48_000) {
            limiter.tick(frame);
        }
        assert!((limiter.reduction_db() - 12.0).abs() < 0.1);
    }
}
