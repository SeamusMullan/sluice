//! Parametric equaliser: biquad designs, their frequency response, and a
//! stereo processor that follows changes without clicks.
//!
//! Filter designs follow Robert Bristow-Johnson's Audio EQ Cookbook.

use std::f64::consts::TAU;

use serde::{Deserialize, Serialize};

use crate::{Frame, NOTHING, smoothing, within};

pub const MIN_FREQ: f32 = 20.0;
pub const MAX_FREQ: f32 = 20_000.0;
pub const MAX_GAIN_DB: f32 = 18.0;
pub const MIN_Q: f32 = 0.2;
pub const MAX_Q: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    LowShelf,
    Peak,
    HighShelf,
}

impl std::fmt::Display for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::LowShelf => "Low shelf",
            Self::Peak => "Peak",
            Self::HighShelf => "High shelf",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Band {
    pub shape: Shape,
    pub freq: f32,
    pub gain_db: f32,
    pub q: f32,
}

impl Band {
    pub const fn new(shape: Shape, freq: f32, gain_db: f32, q: f32) -> Self {
        Self {
            shape,
            freq,
            gain_db,
            q,
        }
    }

    pub fn set_freq(&mut self, freq: f32) {
        self.freq = within(freq, MIN_FREQ..=MAX_FREQ);
    }

    pub fn set_gain(&mut self, gain_db: f32) {
        self.gain_db = within(gain_db, -MAX_GAIN_DB..=MAX_GAIN_DB);
    }

    pub fn set_q(&mut self, q: f32) {
        self.q = within(q, MIN_Q..=MAX_Q);
    }

    /// The nearest band that is in range.
    pub fn clamped(self) -> Self {
        let mut band = self;
        band.set_freq(self.freq);
        band.set_gain(self.gain_db);
        band.set_q(self.q);
        band
    }

    /// Gain of this band at `freq`, in dB.
    pub fn response_db(&self, freq: f32, sample_rate: f32) -> f32 {
        let ([b0, b1, b2], [a0, a1, a2]) = self.coefficients(f64::from(sample_rate));
        let w = TAU * f64::from(freq) / f64::from(sample_rate);
        let power = |c0: f64, c1: f64, c2: f64| {
            let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
            let im = c1 * w.sin() + c2 * (2.0 * w).sin();
            re * re + im * im
        };
        (10.0 * (power(b0, b1, b2) / power(a0, a1, a2)).log10()) as f32
    }

    fn coefficients(&self, sample_rate: f64) -> ([f64; 3], [f64; 3]) {
        let a = 10f64.powf(f64::from(self.gain_db) / 40.0);
        let w0 = TAU * f64::from(self.freq) / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * f64::from(self.q));
        let shelf = 2.0 * a.sqrt() * alpha;

        match self.shape {
            Shape::Peak => (
                [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
                [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a],
            ),
            Shape::LowShelf => (
                [
                    a * ((a + 1.0) - (a - 1.0) * cos + shelf),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - shelf),
                ],
                [
                    (a + 1.0) + (a - 1.0) * cos + shelf,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - shelf,
                ],
            ),
            Shape::HighShelf => (
                [
                    a * ((a + 1.0) + (a - 1.0) * cos + shelf),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - shelf),
                ],
                [
                    (a + 1.0) - (a - 1.0) * cos + shelf,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - shelf,
                ],
            ),
        }
    }
}

/// Time constant for following a control as it moves.
const GLIDE_SECONDS: f32 = 0.015;

/// One band's filter, with separate memory for left and right.
#[derive(Debug, Clone, Copy)]
struct Filter {
    /// Where the band is now, on its way to the setting.
    current: Band,
    b: [f64; 3],
    a: [f64; 2],
    memory: [[f64; 2]; 2],
}

impl Filter {
    fn new(band: Band, sample_rate: f32) -> Self {
        let mut filter = Self {
            current: band,
            b: [0.0; 3],
            a: [0.0; 2],
            memory: [[0.0; 2]; 2],
        };
        filter.design(sample_rate);
        filter
    }

    fn design(&mut self, sample_rate: f32) {
        // Above this the bilinear transform has no room left.
        let mut band = self.current;
        band.freq = band.freq.min(sample_rate * 0.49);
        let (b, [a0, a1, a2]) = band.coefficients(f64::from(sample_rate));
        self.b = b.map(|c| c / a0);
        self.a = [a1 / a0, a2 / a0];
    }

    fn glide(&mut self, target: &Band, amount: f32, sample_rate: f32) {
        if self.current == *target {
            return;
        }
        let octaves = (target.freq / self.current.freq).log2();
        let gain = target.gain_db - self.current.gain_db;
        let q = target.q / self.current.q;
        if self.current.shape != target.shape
            || (octaves.abs() < 1e-4 && gain.abs() < 1e-3 && (q - 1.0).abs() < 1e-4)
        {
            self.current = *target;
        } else {
            self.current.freq *= (octaves * amount).exp2();
            self.current.gain_db += gain * amount;
            self.current.q *= q.powf(amount);
        }
        self.design(sample_rate);
    }

    /// Transposed direct form II.
    fn tick(&mut self, frame: [f64; 2]) -> [f64; 2] {
        let mut out = [0.0; 2];
        for ((x, y), [s1, s2]) in frame.into_iter().zip(&mut out).zip(&mut self.memory) {
            *y = self.b[0] * x + *s1;
            *s1 = self.b[1] * x - self.a[0] * *y + *s2;
            *s2 = self.b[2] * x - self.a[1] * *y;
        }
        out
    }
}

/// Stereo equaliser. Change `bands` at any time; the sound glides to match.
#[derive(Debug, Clone)]
pub struct Equaliser {
    pub bands: Vec<Band>,
    filters: Vec<Filter>,
    sample_rate: f32,
    glide: f32,
}

impl Equaliser {
    pub fn new(bands: Vec<Band>, sample_rate: f32) -> Self {
        Self {
            filters: bands.iter().map(|b| Filter::new(*b, sample_rate)).collect(),
            bands,
            sample_rate,
            glide: smoothing(GLIDE_SECONDS, sample_rate / crate::CONTROL_FRAMES as f32),
        }
    }

    /// Takes over the filters' memory and where they are on their way to the
    /// settings, but not the settings.
    pub(crate) fn resume(&mut self, old: &Self) {
        if self.filters.len() == old.filters.len() {
            self.filters.copy_from_slice(&old.filters);
        }
    }

    pub(crate) fn control(&mut self) {
        // After the sound stops, a filter's memory fades for ever. Tiny values
        // make processors slow, so end it once it is far below hearing.
        for memory in self
            .filters
            .iter_mut()
            .flat_map(|f| f.memory.as_flattened_mut())
        {
            if memory.abs() < f64::from(NOTHING) {
                *memory = 0.0;
            }
        }
        self.filters.truncate(self.bands.len());
        for (i, band) in self.bands.iter().enumerate() {
            match self.filters.get_mut(i) {
                Some(filter) => filter.glide(band, self.glide, self.sample_rate),
                None => self.filters.push(Filter::new(*band, self.sample_rate)),
            }
        }
    }

    pub(crate) fn tick(&mut self, frame: Frame) -> Frame {
        self.filters
            .iter_mut()
            .fold(frame.map(f64::from), |frame, filter| filter.tick(frame))
            .map(|x| x as f32)
    }
}

/// Combined response of every band, in dB.
pub fn total_response_db(bands: &[Band], freq: f32, sample_rate: f32) -> f32 {
    bands.iter().map(|b| b.response_db(freq, sample_rate)).sum()
}

/// Frequency to a 0..=1 position on a logarithmic axis.
pub fn freq_to_x(freq: f32) -> f32 {
    (freq / MIN_FREQ).ln() / (MAX_FREQ / MIN_FREQ).ln()
}

/// Inverse of [`freq_to_x`].
pub fn x_to_freq(x: f32) -> f32 {
    MIN_FREQ * (MAX_FREQ / MIN_FREQ).powf(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FS: f32 = 48_000.0;

    fn close(a: f32, b: f32, tolerance: f32) {
        assert!((a - b).abs() < tolerance, "{a} is not close to {b}");
    }

    #[test]
    fn peak_reaches_its_gain_at_the_centre_and_fades_away() {
        let band = Band::new(Shape::Peak, 1_000.0, 9.0, 2.0);
        close(band.response_db(1_000.0, FS), 9.0, 1e-3);
        close(band.response_db(20.0, FS), 0.0, 0.05);
        close(band.response_db(20_000.0, FS), 0.0, 0.05);
    }

    #[test]
    fn shelves_lift_only_their_own_side() {
        let low = Band::new(Shape::LowShelf, 200.0, 6.0, 0.7);
        close(low.response_db(20.0, FS), 6.0, 0.1);
        close(low.response_db(10_000.0, FS), 0.0, 0.1);

        let high = Band::new(Shape::HighShelf, 4_000.0, -6.0, 0.7);
        close(high.response_db(20_000.0, FS), -6.0, 0.1);
        close(high.response_db(50.0, FS), 0.0, 0.1);
    }

    #[test]
    fn zero_gain_is_flat_for_every_shape() {
        for shape in [Shape::LowShelf, Shape::Peak, Shape::HighShelf] {
            let band = Band::new(shape, 1_000.0, 0.0, 1.0);
            for freq in [20.0, 440.0, 1_000.0, 15_000.0] {
                close(band.response_db(freq, FS), 0.0, 1e-3);
            }
        }
    }

    #[test]
    fn frequency_axis_round_trips() {
        for freq in [20.0, 100.0, 1_000.0, 20_000.0] {
            close(x_to_freq(freq_to_x(freq)) / freq, 1.0, 1e-3);
        }
        close(freq_to_x(MIN_FREQ), 0.0, 1e-6);
        close(freq_to_x(MAX_FREQ), 1.0, 1e-6);
    }

    #[test]
    fn processing_matches_the_drawn_curve() {
        let bands = vec![
            Band::new(Shape::LowShelf, 120.0, 5.0, 0.7),
            Band::new(Shape::Peak, 1_000.0, -9.0, 2.0),
            Band::new(Shape::HighShelf, 8_000.0, 4.0, 0.7),
        ];
        for freq in [50.0, 1_000.0, 3_000.0, 12_000.0] {
            let mut eq = Equaliser::new(bands.clone(), FS);
            let gain = crate::testing::sine_gain_db(freq, FS, |frame| eq.tick(frame));
            close(gain, total_response_db(&bands, freq, FS), 0.05);
        }
    }

    #[test]
    fn moving_a_band_glides_to_the_new_setting() {
        let mut eq = Equaliser::new(vec![Band::new(Shape::Peak, 200.0, -12.0, 1.0)], FS);
        eq.bands[0] = Band::new(Shape::Peak, 2_000.0, 12.0, 4.0);
        eq.control();
        let first = eq.filters[0].current;
        assert!(first.freq < 300.0 && first.gain_db < 0.0, "{first:?}");
        for _ in 0..FS as usize / crate::CONTROL_FRAMES {
            eq.control();
        }
        assert_eq!(eq.filters[0].current, eq.bands[0]);
    }

    #[test]
    fn setters_clamp() {
        let mut band = Band::new(Shape::Peak, 1_000.0, 0.0, 1.0);
        band.set_freq(1.0);
        band.set_gain(99.0);
        band.set_q(0.0);
        assert_eq!(
            (band.freq, band.gain_db, band.q),
            (MIN_FREQ, MAX_GAIN_DB, MIN_Q)
        );
    }
}
