//! Feed-forward compressor with a soft knee.
//!
//! The gain computer and the smooth, decoupled peak detector follow
//! Giannoulis, Massberg and Reiss, "Digital Dynamic Range Compressor Design"
//! (JAES, 2012).

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::{Frame, approach, clean, from_db, peak, smoothing, to_db, within};

pub const THRESHOLD_DB: RangeInclusive<f32> = -60.0..=0.0;
pub const RATIO: RangeInclusive<f32> = 1.0..=20.0;
pub const KNEE_DB: RangeInclusive<f32> = 0.0..=36.0;
pub const ATTACK_MS: RangeInclusive<f32> = 0.1..=200.0;
pub const RELEASE_MS: RangeInclusive<f32> = 10.0..=2_000.0;
pub const MAKEUP_DB: RangeInclusive<f32> = 0.0..=24.0;

const MAKEUP_GLIDE_SECONDS: f32 = 0.02;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub threshold_db: f32,
    pub ratio: f32,
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            threshold_db: -20.0,
            ratio: 3.0,
            knee_db: 9.0,
            attack_ms: 8.0,
            release_ms: 140.0,
            makeup_db: 0.0,
        }
    }
}

impl Settings {
    /// The nearest settings that are in range.
    pub fn clamped(self) -> Self {
        Self {
            threshold_db: within(self.threshold_db, THRESHOLD_DB),
            ratio: within(self.ratio, RATIO),
            knee_db: within(self.knee_db, KNEE_DB),
            attack_ms: within(self.attack_ms, ATTACK_MS),
            release_ms: within(self.release_ms, RELEASE_MS),
            makeup_db: within(self.makeup_db, MAKEUP_DB),
        }
    }

    /// How far a steady level is turned down, in dB. Never negative.
    pub fn reduction_db(&self, input_db: f32) -> f32 {
        let slope = 1.0 - 1.0 / self.ratio;
        let over = input_db - self.threshold_db;
        let half_knee = self.knee_db / 2.0;
        if over <= -half_knee {
            0.0
        } else if over >= half_knee {
            slope * over
        } else {
            slope * (over + half_knee).powi(2) / (2.0 * self.knee_db)
        }
    }

    /// Steady output level for a steady input level, without make-up gain.
    pub fn output_db(&self, input_db: f32) -> f32 {
        input_db - self.reduction_db(input_db)
    }
}

#[derive(Debug, Clone)]
pub struct Compressor {
    pub settings: Settings,
    sample_rate: f32,
    attack: f32,
    release: f32,
    /// Detector memory: the released peak, then that peak with attack applied.
    held_db: f32,
    reduction_db: f32,
    makeup_db: f32,
    makeup_glide: f32,
}

impl Compressor {
    pub fn new(settings: Settings, sample_rate: f32) -> Self {
        let mut compressor = Self {
            settings,
            sample_rate,
            attack: 1.0,
            release: 1.0,
            held_db: 0.0,
            reduction_db: 0.0,
            makeup_db: settings.makeup_db,
            makeup_glide: smoothing(MAKEUP_GLIDE_SECONDS, sample_rate),
        };
        compressor.control();
        compressor
    }

    /// How far the sound is being turned down right now, in dB.
    pub fn reduction_db(&self) -> f32 {
        self.reduction_db
    }

    /// Takes over the detector's memory, but not the settings.
    pub(crate) fn resume(&mut self, old: &Self) {
        self.held_db = old.held_db;
        self.reduction_db = old.reduction_db;
        self.makeup_db = old.makeup_db;
    }

    pub(crate) fn control(&mut self) {
        self.held_db = clean(self.held_db);
        self.reduction_db = clean(self.reduction_db);
        self.makeup_db = clean(self.makeup_db);
        self.attack = smoothing(self.settings.attack_ms / 1_000.0, self.sample_rate);
        self.release = smoothing(self.settings.release_ms / 1_000.0, self.sample_rate);
    }

    pub(crate) fn tick(&mut self, frame: Frame) -> Frame {
        let wanted = self.settings.reduction_db(to_db(peak(frame)));
        self.held_db = wanted.max(self.held_db + (wanted - self.held_db) * self.release);
        self.reduction_db += (self.held_db - self.reduction_db) * self.attack;
        approach(
            &mut self.makeup_db,
            self.settings.makeup_db,
            self.makeup_glide,
        );
        let gain = from_db(self.makeup_db - self.reduction_db);
        frame.map(|x| x * gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::sine;

    const FS: f32 = 48_000.0;

    #[test]
    fn curve_is_flat_below_and_follows_the_ratio_above() {
        let settings = Settings {
            threshold_db: -20.0,
            ratio: 4.0,
            knee_db: 6.0,
            ..Settings::default()
        };
        assert_eq!(settings.output_db(-40.0), -40.0);
        assert!((settings.output_db(0.0) - -15.0).abs() < 1e-4);
        assert!((settings.reduction_db(-20.0) - 0.5625).abs() < 1e-4);
    }

    #[test]
    fn curve_has_no_steps_at_the_knee_and_never_falls() {
        for knee_db in [0.0, 0.5, 12.0, 36.0] {
            let settings = Settings {
                knee_db,
                ratio: 20.0,
                ..Settings::default()
            };
            let mut last = settings.output_db(-80.0);
            for step in -7_999..=600 {
                let out = settings.output_db(step as f32 / 100.0);
                assert!((-1e-4..0.02).contains(&(out - last)), "knee {knee_db}");
                last = out;
            }
        }
    }

    #[test]
    fn settles_near_the_static_curve() {
        let settings = Settings {
            threshold_db: -20.0,
            ratio: 4.0,
            knee_db: 0.0,
            ..Settings::default()
        };
        let mut compressor = Compressor::new(settings, FS);
        for frame in sine(1_000.0, from_db(-8.0), FS).take(48_000) {
            compressor.tick(frame);
        }
        let expected = settings.reduction_db(-8.0);
        assert!((compressor.reduction_db() - expected).abs() < 0.3);
    }

    #[test]
    fn lets_go_after_the_sound_stops() {
        let mut compressor = Compressor::new(Settings::default(), FS);
        for frame in sine(100.0, 0.9, FS).take(24_000) {
            compressor.tick(frame);
        }
        let loud = compressor.reduction_db();
        for _ in 0..48_000 {
            compressor.tick([0.0; 2]);
        }
        assert!(loud > 5.0);
        assert!(compressor.reduction_db() < 0.05);
    }

    #[test]
    fn both_sides_get_the_same_gain() {
        let mut compressor = Compressor::new(Settings::default(), FS);
        for [x, _] in sine(300.0, 0.9, FS).take(4_800) {
            let [left, right] = compressor.tick([x, x * 0.25]);
            assert!((left * 0.25 - right).abs() < 1e-6);
        }
    }
}
