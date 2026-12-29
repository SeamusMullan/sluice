//! Parametric EQ maths: biquad designs and their frequency response.
//!
//! Filter designs follow Robert Bristow-Johnson's Audio EQ Cookbook.

use std::f64::consts::TAU;

pub const MIN_FREQ: f32 = 20.0;
pub const MAX_FREQ: f32 = 20_000.0;
pub const MAX_GAIN_DB: f32 = 18.0;
pub const MIN_Q: f32 = 0.2;
pub const MAX_Q: f32 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq)]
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
        self.freq = freq.clamp(MIN_FREQ, MAX_FREQ);
    }

    pub fn set_gain(&mut self, gain_db: f32) {
        self.gain_db = gain_db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB);
    }

    pub fn set_q(&mut self, q: f32) {
        self.q = q.clamp(MIN_Q, MAX_Q);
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
