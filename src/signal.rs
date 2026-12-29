//! A made-up audio signal, so the UI can be judged before any real audio exists.

use crate::eq::{self, Band};

/// Spectrum resolution. Must match `BINS` in `water.wgsl`.
pub const BINS: usize = 96;
pub const SAMPLE_RATE: f32 = 48_000.0;

/// Range of levels, in dB, that the full height of the display covers.
const DISPLAY_RANGE_DB: f32 = 60.0;

/// Frequency of a bin on the shared logarithmic axis.
pub fn bin_freq(bin: usize) -> f32 {
    eq::x_to_freq(bin as f32 / (BINS - 1) as f32)
}

/// Smoothed 0..=1 spectrum, with fast attack and slow release like a real meter.
#[derive(Debug, Clone)]
pub struct Analyser {
    levels: [f32; BINS],
}

impl Default for Analyser {
    fn default() -> Self {
        Self {
            levels: [0.0; BINS],
        }
    }
}

impl Analyser {
    pub fn levels(&self) -> &[f32; BINS] {
        &self.levels
    }

    pub fn loudness(&self) -> f32 {
        self.levels.iter().sum::<f32>() / BINS as f32
    }

    /// Advances the demo signal to `time`, as heard through `bands`.
    pub fn advance(&mut self, time: f32, dt: f32, bands: &[Band]) {
        for (bin, level) in self.levels.iter_mut().enumerate() {
            let x = bin as f32 / (BINS - 1) as f32;
            let gain = eq::total_response_db(bands, bin_freq(bin), SAMPLE_RATE);
            let target = (demo_level(x, time) + gain / DISPLAY_RANGE_DB).clamp(0.0, 1.0);
            let speed = if target > *level { 28.0 } else { 6.0 };
            *level += (target - *level) * (1.0 - (-speed * dt).exp());
        }
    }
}

/// Four-on-the-floor kick, wandering bass and mids, off-beat hats.
fn demo_level(x: f32, t: f32) -> f32 {
    let bump = |centre: f32, width: f32| (-((x - centre) / width).powi(2)).exp();
    let hit = |phase: f32, decay: f32| (-phase.fract() * decay).exp();

    let tilt = 0.34 - 0.20 * x;
    let kick = 0.42 * hit(t * 2.0, 6.0) * bump(0.13, 0.07);
    let bass = 0.26 * bump(0.24 + 0.04 * (t * 0.7).sin(), 0.05);
    let mids: f32 = (0..4)
        .map(|i| {
            let i = i as f32;
            let centre = 0.38 + 0.11 * i + 0.03 * (t * (0.5 + 0.21 * i) + i * 1.7).sin();
            0.17 * (0.6 + 0.4 * (t * (1.3 + 0.4 * i) + i).sin()) * bump(centre, 0.03)
        })
        .sum();
    let hats = 0.24 * hit(t * 4.0 + 0.5, 9.0) * bump(0.86, 0.09);
    let shimmer = 0.035 * (x * 91.0 + t * 7.0).sin() * (x * 37.0 - t * 5.0).sin();

    tilt + kick + bass + mids + hats + shimmer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::Shape;

    fn settle(bands: &[Band]) -> Analyser {
        let mut analyser = Analyser::default();
        for frame in 0..240 {
            analyser.advance(frame as f32 / 60.0, 1.0 / 60.0, bands);
        }
        analyser
    }

    #[test]
    fn levels_stay_in_range_under_extreme_eq() {
        for gain in [-eq::MAX_GAIN_DB, 0.0, eq::MAX_GAIN_DB] {
            let bands = [Band::new(Shape::Peak, 1_000.0, gain, eq::MIN_Q); 5];
            let analyser = settle(&bands);
            assert!(analyser.levels().iter().all(|l| (0.0..=1.0).contains(l)));
        }
    }

    #[test]
    fn boosting_a_band_raises_the_display_there() {
        let flat = settle(&[]);
        let boosted = settle(&[Band::new(Shape::Peak, 1_000.0, 12.0, 1.0)]);
        let bin = (eq::freq_to_x(1_000.0) * (BINS - 1) as f32).round() as usize;
        assert!(boosted.levels()[bin] > flat.levels()[bin] + 0.1);
    }
}
