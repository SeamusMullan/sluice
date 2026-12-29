//! A small generated tune: drums, bass, chords and hats, with a quiet break.
//!
//! It gives effects something realistic to work on before real audio exists.

use std::f32::consts::TAU;

use crate::Frame;

const BEATS_PER_SECOND: f32 = 104.0 / 60.0;
const BEATS_PER_BAR: usize = 4;
/// The arrangement repeats after this many bars.
const BARS: usize = 8;
/// The bar with no drums or bass.
const BREAK_BAR: usize = 6;

/// Leaves a few dB before clipping, so effects have room to work.
const HEADROOM: f32 = 0.68;

/// Am7, Fmaj7, Cmaj7, G6, as semitones from A2 (110 Hz).
const CHORDS: [[f32; 4]; 4] = [
    [0.0, 3.0, 7.0, 10.0],
    [-4.0, 0.0, 3.0, 7.0],
    [3.0, 7.0, 10.0, 14.0],
    [-2.0, 2.0, 5.0, 7.0],
];

fn pitch(semitones: f32) -> f32 {
    110.0 * (semitones / 12.0).exp2()
}

#[derive(Debug, Clone)]
pub struct Tune {
    sample_rate: f32,
    frame: u64,
    kick_phase: f32,
    bass_phase: f32,
    chord_phases: [f32; 8],
    noise: u32,
    last_noise: f32,
}

impl Tune {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sample_rate,
            frame: 0,
            kick_phase: 0.0,
            bass_phase: 0.0,
            chord_phases: [0.0; 8],
            noise: 0x9e37_79b9,
            last_noise: 0.0,
        }
    }

    fn noise(&mut self) -> f32 {
        // Xorshift: repeatable, and good enough to sound like hiss.
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 17;
        self.noise ^= self.noise << 5;
        self.noise as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    pub fn next_frame(&mut self) -> Frame {
        let loop_frames =
            f64::from(self.sample_rate / BEATS_PER_SECOND) * (BARS * BEATS_PER_BAR) as f64;
        let time = (self.frame as f64 % loop_frames) as f32 / self.sample_rate;
        self.frame += 1;

        let beat = time * BEATS_PER_SECOND;
        let bar = (beat as usize / BEATS_PER_BAR).min(BARS - 1);
        let beat_in_bar = beat as usize % BEATS_PER_BAR;
        let since_beat = beat.fract() / BEATS_PER_SECOND;
        let since_half = (beat * 2.0).fract() / (2.0 * BEATS_PER_SECOND);
        let playing = if bar == BREAK_BAR { 0.0 } else { 1.0 };
        let chord = CHORDS[bar % CHORDS.len()];
        let step = 1.0 / self.sample_rate;
        // Short fades in keep note starts free of clicks.
        let start = |since: f32, rise: f32| (since / rise).min(1.0);

        // Kick: a sine that drops in pitch. The phase restarts with each beat.
        if since_beat < step {
            self.kick_phase = 0.0;
        }
        self.kick_phase =
            (self.kick_phase + (48.0 + 150.0 * (-since_beat * 32.0).exp()) * step).fract();
        let kick = 0.62
            * playing
            * (self.kick_phase * TAU).sin()
            * (-since_beat * 7.5).exp()
            * start(since_beat, 0.002);

        // Bass: off-beat notes with a few harmonics.
        self.bass_phase = (self.bass_phase + pitch(chord[0] - 12.0) * step).fract();
        let bass_wave: f32 = (1..=4)
            .map(|h| (self.bass_phase * TAU * h as f32).sin() / (h * h) as f32)
            .sum();
        let off_beat = if (beat * 2.0) as usize % 2 == 1 {
            1.0
        } else {
            0.45
        };
        let bass = 0.20
            * playing
            * off_beat
            * bass_wave
            * (-since_half * 5.0).exp()
            * start(since_half, 0.006);

        // Chords: two slightly detuned voices per note, spread left and right.
        let since_bar = (beat / BEATS_PER_BAR as f32).fract() * BEATS_PER_BAR as f32;
        let swell = start(since_bar, 0.08) * start(BEATS_PER_BAR as f32 - since_bar, 0.08);
        let mut chords = [0.0f32; 2];
        for (voice, phase) in self.chord_phases.iter_mut().enumerate() {
            let side = voice % 2;
            let detune = if side == 0 { 0.997 } else { 1.003 };
            *phase = (*phase + pitch(chord[voice / 2] + 12.0) * detune * step).fract();
            chords[side] += (1..=5)
                .map(|h| (*phase * TAU * h as f32).sin() / (h as f32).powf(1.6))
                .sum::<f32>();
        }

        // Snare on two and four, hats between the beats.
        let noise = self.noise();
        let bright = noise - self.last_noise;
        self.last_noise = noise;
        let snare = if beat_in_bar % 2 == 1 { 0.26 } else { 0.0 }
            * playing
            * (0.7 * noise + 0.5 * (since_beat * 190.0 * TAU).sin())
            * (-since_beat * 17.0).exp()
            * start(since_beat, 0.001);
        let hats =
            0.075 * playing * bright * (-since_half * 38.0).exp() * start(since_half, 0.0005);

        let centre = kick + bass + snare;
        [
            centre + 0.045 * swell * chords[0] + hats * 0.8,
            centre + 0.045 * swell * chords[1] + hats * 1.2,
        ]
        .map(|x| x * HEADROOM)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{peak, to_db};

    #[test]
    fn has_headroom_and_both_loud_and_quiet_parts() {
        let fs = 48_000.0;
        let mut tune = Tune::new(fs);
        let bar = (fs / BEATS_PER_SECOND) as usize * BEATS_PER_BAR;
        let peaks: Vec<f32> = (0..BARS)
            .map(|_| {
                let loudest = (0..bar)
                    .map(|_| peak(tune.next_frame()))
                    .fold(0.0, f32::max);
                to_db(loudest)
            })
            .collect();
        assert!(peaks.iter().all(|p| *p < 0.0), "{peaks:?}");
        assert!(peaks[0] > -6.0, "{peaks:?}");
        assert!(peaks[BREAK_BAR] < peaks[0] - 5.0, "{peaks:?}");
    }
}
