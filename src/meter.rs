//! Turns sound into the curves the water is drawn from.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};
use sluice_dsp::{SILENCE_DB, TAP_FRAMES, eq, to_db};

/// Points along each curve. Must match `COLUMNS` in `water.wgsl`.
pub const COLUMNS: usize = 160;
pub type Curve = [f32; COLUMNS];

/// Level axis shared by every dynamics view, bottom to top.
pub const BOTTOM_DB: f32 = -60.0;
pub const TOP_DB: f32 = 12.0;

/// How much time a level history shows.
pub const HISTORY_SECONDS: f32 = 4.0;
const COLUMN_SECONDS: f32 = HISTORY_SECONDS / COLUMNS as f32;

const FFT_SIZE: usize = 4_096;
/// Quietest and loudest spectrum levels drawn, after the tilt.
const SPECTRUM_DB: (f32, f32) = (-78.0, -12.0);
/// Lifts highs so that typical music looks roughly level.
const TILT_DB_PER_OCTAVE: f32 = 4.5;

/// Position of a level on the dynamics axis: 0 at the bottom, 1 at the top.
pub fn db_to_unit(db: f32) -> f32 {
    (db - BOTTOM_DB) / (TOP_DB - BOTTOM_DB)
}

/// Inverse of [`db_to_unit`].
pub fn unit_to_db(unit: f32) -> f32 {
    BOTTOM_DB + unit * (TOP_DB - BOTTOM_DB)
}

/// Moves `value` towards `target` at `speed` per second, whatever the frame rate.
pub fn ease(value: &mut f32, target: f32, speed: f32, dt: f32) {
    *value += (target - *value) * (1.0 - (-speed * dt).exp());
}

/// A live spectrum with fast attack and slow release.
pub struct Spectrum {
    recent: Vec<f32>,
    next: usize,
    levels: Curve,
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
}

impl Default for Spectrum {
    fn default() -> Self {
        let fft = RealFftPlanner::new().plan_fft_forward(FFT_SIZE);
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / FFT_SIZE as f32).cos())
            .collect();
        Self {
            recent: vec![0.0; FFT_SIZE],
            next: 0,
            levels: [0.0; COLUMNS],
            input: fft.make_input_vec(),
            output: fft.make_output_vec(),
            fft,
            window,
        }
    }
}

impl Spectrum {
    fn push(&mut self, sound: &[f32]) {
        for sample in sound {
            self.recent[self.next] = *sample;
            self.next = (self.next + 1) % FFT_SIZE;
        }
    }

    fn refresh(&mut self, sample_rate: f32, dt: f32) {
        let (newer, older) = self.recent.split_at(self.next);
        let ordered = older.iter().chain(newer);
        for ((x, sample), window) in self.input.iter_mut().zip(ordered).zip(&self.window) {
            *x = sample * window;
        }
        self.fft
            .process(&mut self.input, &mut self.output)
            .expect("buffers come from this plan");

        for (column, level) in self.levels.iter_mut().enumerate() {
            let at = |offset: f32| {
                let x = (column as f32 + offset) / (COLUMNS - 1) as f32;
                eq::x_to_freq(x) * FFT_SIZE as f32 / sample_rate
            };
            let db = loudest_db(&self.output, at(-0.5), at(0.5));
            let octaves = (at(0.0) * sample_rate / FFT_SIZE as f32 / 1_000.0).log2();
            let (low, high) = SPECTRUM_DB;
            let target = (db + octaves * TILT_DB_PER_OCTAVE - low) / (high - low);
            let target = target.clamp(0.0, 1.0);
            let speed = if target > *level { 34.0 } else { 7.0 };
            ease(level, target, speed, dt);
        }
    }

    pub fn levels(&self) -> &Curve {
        &self.levels
    }
}

/// Loudest level between two fractional FFT bins. A sine at full scale is 0 dB.
fn loudest_db(bins: &[Complex<f32>], from: f32, to: f32) -> f32 {
    let last = bins.len() - 1;
    // A Hann window halves the peak, and a real FFT splits it in two again.
    let db = |bin: usize| to_db(bins[bin.min(last)].norm() * 4.0 / FFT_SIZE as f32);
    let between = |position: f32| {
        let bin = position as usize;
        let (a, b) = (db(bin), db(bin + 1));
        a + (b - a) * position.fract()
    };
    (from.ceil() as usize..=to as usize)
        .map(db)
        .fold(between(from).max(between(to)), f32::max)
}

/// The last few seconds of a value, oldest first. Keeps the highest in each column.
pub struct History {
    columns: Curve,
    current: f32,
}

impl History {
    fn new(empty: f32) -> Self {
        Self {
            columns: [empty; COLUMNS],
            current: f32::MIN,
        }
    }

    fn push(&mut self, value: f32) {
        self.current = self.current.max(value);
    }

    fn end_column(&mut self) {
        self.columns.rotate_left(1);
        self.columns[COLUMNS - 1] = self.current;
        self.current = f32::MIN;
    }

    pub fn columns(&self) -> &Curve {
        &self.columns
    }
}

/// Level over time, before and after an effect, in dB.
pub struct Levels {
    pub before: History,
    pub after: History,
    pub reduction: History,
    /// Seconds of sound in the newest column.
    filled: f32,
}

impl Levels {
    /// How far the newest column has got, 0..1. Lets the picture scroll smoothly.
    pub fn phase(&self) -> f32 {
        self.filled / COLUMN_SECONDS
    }
}

pub enum Picture {
    Spectra {
        before: Box<Spectrum>,
        after: Box<Spectrum>,
    },
    Levels(Box<Levels>),
}

/// One side of an effect, for [`TAP_FRAMES`] frames.
#[derive(Debug, Clone, Copy)]
pub struct Side<'a> {
    pub peak: f32,
    /// Left and right mixed together. Only needed for a spectrum.
    pub sound: Option<&'a [f32]>,
}

/// Watches the sound on both sides of one effect.
pub struct Meter {
    pub picture: Picture,
    /// Recent peak going in, in dB, falling slowly enough to read.
    pub input_db: f32,
    /// Recent turn-down in dB, falling slowly enough to read.
    pub reduction_db: f32,
    peak_in: f32,
    peak_reduction: f32,
}

impl Meter {
    fn new(picture: Picture) -> Self {
        Self {
            picture,
            input_db: SILENCE_DB,
            reduction_db: 0.0,
            peak_in: 0.0,
            peak_reduction: 0.0,
        }
    }

    pub fn spectra() -> Self {
        Self::new(Picture::Spectra {
            before: Box::default(),
            after: Box::default(),
        })
    }

    pub fn levels() -> Self {
        Self::new(Picture::Levels(Box::new(Levels {
            before: History::new(SILENCE_DB),
            after: History::new(SILENCE_DB),
            reduction: History::new(0.0),
            filled: 0.0,
        })))
    }

    pub fn push(&mut self, sample_rate: f32, before: Side, after: Side, reduction_db: f32) {
        self.peak_in = self.peak_in.max(before.peak);
        self.peak_reduction = self.peak_reduction.max(reduction_db);
        match &mut self.picture {
            Picture::Spectra {
                before: input,
                after: output,
            } => {
                input.push(before.sound.unwrap_or(&[0.0; TAP_FRAMES]));
                output.push(after.sound.unwrap_or(&[0.0; TAP_FRAMES]));
            }
            Picture::Levels(levels) => {
                levels.before.push(before.peak);
                levels.after.push(after.peak);
                levels.reduction.push(reduction_db);
                levels.filled += TAP_FRAMES as f32 / sample_rate;
                if levels.filled >= COLUMN_SECONDS {
                    levels.filled -= COLUMN_SECONDS;
                    // Peaks are gathered as amplitudes: one logarithm per column.
                    levels.before.current = to_db(levels.before.current);
                    levels.after.current = to_db(levels.after.current);
                    levels.before.end_column();
                    levels.after.end_column();
                    levels.reduction.end_column();
                }
            }
        }
    }

    /// Once per drawn frame, after the frame's sound has been pushed.
    pub fn refresh(&mut self, sample_rate: f32, dt: f32) {
        fall(&mut self.input_db, to_db(self.peak_in), 24.0, dt);
        fall(&mut self.reduction_db, self.peak_reduction, 12.0, dt);
        self.peak_in = 0.0;
        self.peak_reduction = 0.0;
        if let Picture::Spectra { before, after } = &mut self.picture {
            before.refresh(sample_rate, dt);
            after.refresh(sample_rate, dt);
        }
    }
}

/// Jumps up to a new peak, and falls back at a steady rate in dB per second.
pub fn fall(shown: &mut f32, now: f32, rate: f32, dt: f32) {
    *shown = now.max(*shown - rate * dt);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amplitude: f32, sample_rate: f32) -> Vec<f32> {
        let step = f64::from(freq / sample_rate) * std::f64::consts::TAU;
        (0..FFT_SIZE)
            .map(|n| (n as f64 * step).sin() as f32 * amplitude)
            .collect()
    }

    #[test]
    fn spectrum_peaks_at_the_right_place_and_level() {
        for (freq, rate) in [(60.0, 48_000.0), (1_000.0, 44_100.0), (9_000.0, 96_000.0)] {
            let mut spectrum = Spectrum::default();
            spectrum.push(&sine(freq, 1.0, rate));
            spectrum.refresh(rate, 1.0);
            let bin = freq * FFT_SIZE as f32 / rate;
            let db = loudest_db(&spectrum.output, bin - 1.0, bin + 1.0);
            assert!(db.abs() < 1.5, "{freq} Hz reads {db} dB");

            let mut quiet = Spectrum::default();
            quiet.push(&sine(freq, 0.05, rate));
            quiet.refresh(rate, 10.0);
            let loudest = (0..COLUMNS)
                .max_by(|a, b| quiet.levels[*a].total_cmp(&quiet.levels[*b]))
                .unwrap();
            let expected = eq::freq_to_x(freq) * (COLUMNS - 1) as f32;
            assert!((loudest as f32 - expected).abs() < 5.0, "{freq} Hz");
        }
    }

    #[test]
    fn history_scrolls_and_keeps_peaks() {
        // Exactly 40 blocks to a column.
        let rate = 40.0 * TAP_FRAMES as f32 / COLUMN_SECONDS;
        let side = |peak| Side { peak, sound: None };
        let mut meter = Meter::levels();
        for block in 0..40 {
            let level = if block == 7 { 1.0 } else { 0.1 };
            let reduction = if block == 9 { 6.0 } else { 0.0 };
            meter.push(rate, side(level), side(0.1), reduction);
        }
        for _ in 0..100 {
            meter.push(rate, side(0.1), side(0.1), 0.0);
        }
        let Picture::Levels(levels) = &meter.picture else {
            panic!("asked for levels");
        };
        let at = COLUMNS - 3;
        assert!(levels.before.columns()[at].abs() < 0.01);
        assert!((levels.after.columns()[at] - -20.0).abs() < 0.01);
        assert_eq!(levels.reduction.columns()[at], 6.0);
        assert!((levels.before.columns()[at + 1] - -20.0).abs() < 0.01);
        assert_eq!(levels.before.columns()[at - 1], SILENCE_DB);
        assert!((levels.phase() - 0.5).abs() < 0.05);
    }

    #[test]
    fn level_axis_round_trips() {
        for db in [-60.0, -20.0, 0.0, 12.0] {
            assert!((unit_to_db(db_to_unit(db)) - db).abs() < 1e-3);
        }
    }
}
