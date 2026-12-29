//! Sluice's built-in effects.
//!
//! This crate knows nothing about windows, sound cards or other processes, so
//! the engine and the UI's demo can share it.
//!
//! [`Processor`] runs a whole [`Chain`]. It is meant for a real-time thread: it
//! never allocates, frees, locks or waits, and it hands back what it no longer
//! needs so that another thread can free it.

mod chain;
pub mod compressor;
pub mod eq;
pub mod limiter;
mod model;
mod processor;
mod slot;
pub mod tune;

pub use chain::Chain;
pub use compressor::Compressor;
pub use eq::Equaliser;
pub use limiter::Limiter;
pub use model::{Change, Edit, Kind, MAX_BANDS, MAX_STAGES, Settings, Stage, StageId, Switches};
pub use processor::{Processor, TAP_FRAMES, Tap};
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

/// Clamps to a range, and turns "not a number" into its start.
pub(crate) fn within(value: f32, range: std::ops::RangeInclusive<f32>) -> f32 {
    // `max` returns the other number when one side is not a number.
    value.max(*range.start()).min(*range.end())
}

/// The louder side of a frame.
pub fn peak(frame: Frame) -> f32 {
    frame[0].abs().max(frame[1].abs())
}

/// Quieter than anything anyone could hear, by far.
const NOTHING: f32 = 1e-20;

/// Replaces broken values, and values so small that processors slow down on
/// them, with silence.
pub(crate) fn clean(x: f32) -> f32 {
    if x.is_finite() && x.abs() > NOTHING {
        x
    } else {
        0.0
    }
}

/// Per-step amount for a one-pole filter with the given time constant.
pub(crate) fn smoothing(seconds: f32, steps_per_second: f32) -> f32 {
    1.0 - (-1.0 / (seconds * steps_per_second).max(1e-3)).exp()
}

/// Moves `value` closer to `target`, and lands on it. Rounding alone would stop
/// a little short, with steps too small to make a difference.
pub(crate) fn approach(value: &mut f32, target: f32, amount: f32) {
    let next = *value + (target - *value) * amount;
    *value = if next == *value { target } else { next };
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
