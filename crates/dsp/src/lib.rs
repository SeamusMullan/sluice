//! Sluice's built-in effects.
//!
//! This crate knows nothing about windows, sound cards or other processes, so
//! the UI prototype and the future audio engine can share it.

pub mod compressor;
pub mod eq;
pub mod limiter;
mod slot;
pub mod tune;

pub use compressor::Compressor;
pub use eq::Equaliser;
pub use limiter::Limiter;
pub use slot::{Effect, Slot};

/// One moment of stereo sound: left, right.
pub type Frame = [f32; 2];

/// How often, in frames, effects look at their settings again.
pub(crate) const CONTROL_FRAMES: usize = 32;

/// Quietest level worth reporting.
pub const SILENCE_DB: f32 = -120.0;

pub fn to_db(amplitude: f32) -> f32 {
    20.0 * amplitude.max(1e-6).log10()
}

pub fn from_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// The louder side of a frame.
pub fn peak(frame: Frame) -> f32 {
    frame[0].abs().max(frame[1].abs())
}

/// Per-step amount for a one-pole filter with the given time constant.
pub(crate) fn smoothing(seconds: f32, steps_per_second: f32) -> f32 {
    1.0 - (-1.0 / (seconds * steps_per_second).max(1e-3)).exp()
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub fn sine(freq: f32, amplitude: f32, sample_rate: f32) -> impl Iterator<Item = Frame> {
        let step = std::f64::consts::TAU * f64::from(freq) / f64::from(sample_rate);
        (0..).map(move |n| [((f64::from(n) * step).sin() * f64::from(amplitude)) as f32; 2])
    }

    /// Gain applied to a quiet sine once `process` has settled.
    pub fn sine_gain_db(
        freq: f32,
        sample_rate: f32,
        mut process: impl FnMut(Frame) -> Frame,
    ) -> f32 {
        let second = sample_rate as usize;
        let (mut before, mut after) = (0.0f64, 0.0f64);
        for (n, frame) in sine(freq, 0.1, sample_rate).take(2 * second).enumerate() {
            let out = process(frame);
            if n >= second {
                before += f64::from(frame[0]).powi(2);
                after += f64::from(out[0]).powi(2);
            }
        }
        (10.0 * (after / before).log10()) as f32
    }
}
