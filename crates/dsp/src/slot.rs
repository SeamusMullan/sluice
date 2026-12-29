//! A place in the chain: one effect, and whether it is bypassed.

use crate::{CONTROL_FRAMES, Compressor, Equaliser, Frame, Limiter, clean, smoothing};

const BYPASS_GLIDE_SECONDS: f32 = 0.01;

#[derive(Debug, Clone)]
pub enum Effect {
    Equaliser(Equaliser),
    Compressor(Compressor),
    Limiter(Limiter),
}

impl Effect {
    /// Frames between a sound going in and coming out.
    pub fn latency(&self) -> usize {
        match self {
            Self::Equaliser(_) | Self::Compressor(_) => 0,
            Self::Limiter(effect) => effect.latency(),
        }
    }

    /// Carries on from where `old` got to, with this effect's settings.
    fn resume(&mut self, old: &Self) {
        match (self, old) {
            (Self::Equaliser(new), Self::Equaliser(old)) => new.resume(old),
            (Self::Compressor(new), Self::Compressor(old)) => new.resume(old),
            (Self::Limiter(new), Self::Limiter(old)) => new.resume(old),
            _ => {}
        }
    }

    fn control(&mut self) {
        match self {
            Self::Equaliser(effect) => effect.control(),
            Self::Compressor(effect) => effect.control(),
            Self::Limiter(effect) => effect.control(),
        }
    }

    /// Returns the input, delayed to line up with the output, then the output.
    fn tick(&mut self, frame: Frame) -> (Frame, Frame) {
        match self {
            Self::Equaliser(effect) => (frame, effect.tick(frame)),
            Self::Compressor(effect) => (frame, effect.tick(frame)),
            Self::Limiter(effect) => effect.tick(frame),
        }
    }

    fn reduction_db(&self) -> f32 {
        match self {
            Self::Equaliser(_) => 0.0,
            Self::Compressor(effect) => effect.reduction_db(),
            Self::Limiter(effect) => effect.reduction_db(),
        }
    }
}

/// Runs an effect, and fades between its input and output when bypassed.
#[derive(Debug, Clone)]
pub struct Slot {
    pub effect: Effect,
    pub bypassed: bool,
    /// 0 is bypassed, 1 is fully on.
    mix: f32,
    mix_glide: f32,
    until_control: usize,
}

impl Slot {
    pub fn new(effect: Effect, sample_rate: f32) -> Self {
        Self {
            effect,
            bypassed: false,
            mix: 1.0,
            mix_glide: smoothing(BYPASS_GLIDE_SECONDS, sample_rate),
            until_control: 0,
        }
    }

    /// Starts out bypassed or not, without fading to it.
    pub fn starting(effect: Effect, bypassed: bool, sample_rate: f32) -> Self {
        Self {
            bypassed,
            mix: if bypassed { 0.0 } else { 1.0 },
            ..Self::new(effect, sample_rate)
        }
    }

    /// Carries on from where `old` got to, with this slot's settings. Never
    /// allocates. Both must be the same kind and run at the same sample rate.
    pub(crate) fn resume(&mut self, old: &Self) {
        self.effect.resume(&old.effect);
        self.mix = old.mix;
        self.until_control = old.until_control;
    }

    pub fn tick(&mut self, frame: Frame) -> Frame {
        if self.until_control == 0 {
            self.effect.control();
            self.until_control = CONTROL_FRAMES;
        }
        self.until_control -= 1;

        // One bad value from another program would otherwise stay in the
        // filters' memory for good.
        let frame = frame.map(clean);

        let target = if self.bypassed { 0.0 } else { 1.0 };
        self.mix += (target - self.mix) * self.mix_glide;
        if (self.mix - target).abs() < 1e-4 {
            self.mix = target;
        }
        let (dry, wet) = self.effect.tick(frame);
        [0, 1].map(|side| dry[side] * (1.0 - self.mix) + wet[side] * self.mix)
    }

    /// How far the sound is being turned down right now, in dB.
    pub fn reduction_db(&self) -> f32 {
        self.effect.reduction_db() * self.mix
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::{Band, Shape};
    use crate::tune::Tune;
    use crate::{compressor, limiter};

    const FS: f32 = 48_000.0;

    fn every_effect() -> [Slot; 3] {
        [
            Effect::Equaliser(Equaliser::new(
                vec![Band::new(Shape::Peak, 100.0, 12.0, 1.0)],
                FS,
            )),
            Effect::Compressor(Compressor::new(compressor::Settings::default(), FS)),
            Effect::Limiter(Limiter::new(
                limiter::Settings {
                    drive_db: 12.0,
                    ..Default::default()
                },
                FS,
            )),
        ]
        .map(|effect| Slot::new(effect, FS))
    }

    #[test]
    fn bypass_ends_up_passing_the_sound_untouched() {
        for mut slot in every_effect() {
            let latency = slot.effect.latency();
            slot.bypassed = true;
            let mut tune = Tune::new(FS);
            let input: Vec<_> = (0..20_000).map(|_| tune.next_frame()).collect();
            let output: Vec<_> = input.iter().map(|frame| slot.tick(*frame)).collect();
            assert_eq!(output[10_000..], input[10_000 - latency..20_000 - latency]);
            assert_eq!(slot.reduction_db(), 0.0);
        }
    }

    #[test]
    fn toggling_bypass_does_not_click() {
        for mut slot in every_effect() {
            // A constant level makes any jump come from the switch alone.
            for _ in 0..20_000 {
                slot.tick([0.5; 2]);
            }
            let mut last = slot.tick([0.5; 2])[0];
            slot.bypassed = true;
            for _ in 0..5_000 {
                let now = slot.tick([0.5; 2])[0];
                assert!((now - last).abs() < 0.005);
                last = now;
            }
            assert!((last - 0.5).abs() < 1e-3);
        }
    }

    #[test]
    fn recovers_from_broken_input() {
        for mut slot in every_effect() {
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                slot.tick([bad, 0.1]);
            }
            for _ in 0..1_000 {
                let out = slot.tick([0.1; 2]);
                assert!(out.iter().all(|x| x.is_finite()));
            }
        }
    }
}
