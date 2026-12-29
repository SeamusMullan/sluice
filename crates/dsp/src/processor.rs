//! Runs a chain on the audio thread, and follows changes without clicks.

use crate::{Chain, Change, Frame, MAX_STAGES, clean, peak, smoothing};

/// Frames in one [`Tap`].
pub const TAP_FRAMES: usize = 32;

/// How quickly the gate opens and shuts.
const GATE_SECONDS: f32 = 0.2;
/// How long one chain takes to fade into the next.
const FADE_SECONDS: f32 = 0.02;
/// Loudest sample let in. Far beyond any real sound, but it leaves the effects
/// room to add gain without running out of numbers.
const LOUDEST: f32 = 1e6;

/// A short stretch of the sound between the effects, for the meters.
///
/// Point 0 is what enters the chain. Point `n + 1` is what leaves effect `n`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tap {
    /// The [`Chain::tag`] of the chain this was measured on.
    pub chain: u32,
    /// Effects in the chain.
    pub stages: usize,
    /// Loudest sample at each point.
    pub peaks: [f32; MAX_STAGES + 1],
    /// Most that each effect turned the sound down, in dB.
    pub reductions: [f32; MAX_STAGES],
    /// Left and right mixed together, at each point.
    pub mono: [[f32; TAP_FRAMES]; MAX_STAGES + 1],
}

impl Tap {
    pub const EMPTY: Self = Self {
        chain: 0,
        stages: 0,
        peaks: [0.0; MAX_STAGES + 1],
        reductions: [0.0; MAX_STAGES],
        mono: [[0.0; TAP_FRAMES]; MAX_STAGES + 1],
    };

    fn hear(&mut self, point: usize, at: usize, frame: Frame) {
        self.peaks[point] = self.peaks[point].max(peak(frame));
        self.mono[point][at] = (frame[0] + frame[1]) / 2.0;
    }
}

struct Fade {
    old: Box<Chain>,
    /// Frames until the new chain's delays have filled up.
    wait: usize,
    /// 0 is all old, 1 is all new.
    mix: f32,
}

/// Runs a [`Chain`]. Swapping in another one fades between the two, so
/// reordering, adding and removing effects does not click.
pub struct Processor {
    // Boxed so that chains change hands without being copied or freed here.
    chain: Box<Chain>,
    fade: Option<Fade>,
    /// Where the gate is: 0 shut, 1 open. In single precision the last steps
    /// would be too small to add, and it would never quite open.
    gate: f64,
    tap: Tap,
    tapped: usize,
}

impl Processor {
    pub fn new(chain: Box<Chain>) -> Self {
        let mut processor = Self {
            gate: if chain.switches.open { 1.0 } else { 0.0 },
            chain,
            fade: None,
            tap: Tap::EMPTY,
            tapped: 0,
        };
        processor.restart_tap();
        processor
    }

    /// Whether a swap is still fading. Do not swap again until it is done.
    pub fn is_fading(&self) -> bool {
        self.fade.is_some()
    }

    pub fn chain(&self) -> &Chain {
        &self.chain
    }

    pub fn change(&mut self, change: Change) {
        self.chain.change(change);
        if let Some(fade) = &mut self.fade {
            fade.old.change(change);
        }
    }

    /// Fades to `new`. During an earlier fade, hands `new` back unused.
    pub fn swap(&mut self, mut new: Box<Chain>) -> Result<(), Box<Chain>> {
        if self.is_fading() {
            return Err(new);
        }
        new.resume(&self.chain);
        self.fade = Some(Fade {
            wait: new.latency(),
            old: std::mem::replace(&mut self.chain, new),
            mix: 0.0,
        });
        self.restart_tap();
        Ok(())
    }

    fn restart_tap(&mut self) {
        self.tapped = 0;
        self.tap.chain = self.chain.tag;
        self.tap.stages = self.chain.len();
        self.tap.peaks = [0.0; MAX_STAGES + 1];
        self.tap.reductions = [0.0; MAX_STAGES];
    }

    /// Changes `frames` in place. Calls `on_tap` for every [`TAP_FRAMES`]
    /// frames. Returns the chain that is no longer in use, if a fade ended;
    /// free it on another thread.
    #[must_use = "freeing a chain takes too long for the audio thread"]
    pub fn process(
        &mut self,
        frames: &mut [Frame],
        mut on_tap: impl FnMut(&Tap),
    ) -> Option<Box<Chain>> {
        let sample_rate = self.chain.sample_rate();
        let gate_glide = f64::from(smoothing(GATE_SECONDS, sample_rate));
        let fade_step = 1.0 / (FADE_SECONDS * sample_rate);
        let mut finished = None;

        for frame in frames {
            let target = if self.chain.switches.open { 1.0 } else { 0.0 };
            self.gate += (target - self.gate) * gate_glide;
            if (self.gate - target).abs() < 1e-5 {
                self.gate = target;
            }
            let gate = self.gate as f32;
            let input = frame.map(|x| clean(x).clamp(-LOUDEST, LOUDEST) * gate);

            let (tap, at) = (&mut self.tap, self.tapped);
            tap.hear(0, at, input);
            let mut out = self.chain.tick(input, |index, frame, reduction_db| {
                tap.hear(index + 1, at, frame);
                tap.reductions[index] = tap.reductions[index].max(reduction_db);
            });

            if let Some(fade) = &mut self.fade {
                let old = fade.old.tick(input, |_, _, _| {});
                if fade.wait > 0 {
                    fade.wait -= 1;
                } else {
                    fade.mix = (fade.mix + fade_step).min(1.0);
                }
                // Starts and ends level, so the fade itself has no corners.
                let mix = fade.mix * fade.mix * (3.0 - 2.0 * fade.mix);
                out = [0, 1].map(|side| old[side] + (out[side] - old[side]) * mix);
                if fade.mix == 1.0 {
                    finished = self.fade.take().map(|fade| fade.old);
                }
            }
            *frame = out.map(clean);

            self.tapped += 1;
            if self.tapped == TAP_FRAMES {
                on_tap(&self.tap);
                self.restart_tap();
            }
        }
        finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::{Band, Shape};
    use crate::testing::sine;
    use crate::tune::Tune;
    use crate::{Edit, Kind, Settings, Stage, StageId, Switches, compressor, limiter, to_db};

    use assert_no_alloc::{AllocDisabler, assert_no_alloc};

    #[global_allocator]
    static ALLOCATOR: AllocDisabler = AllocDisabler;

    const FS: f32 = 48_000.0;

    fn stages(kinds: &[Kind]) -> Vec<Stage> {
        let ids = (0..).map(StageId);
        ids.zip(kinds)
            .map(|(id, kind)| Stage::new(id, *kind))
            .collect()
    }

    fn chain(stages: &[Stage], switches: Switches) -> Box<Chain> {
        Box::new(Chain::new(stages, switches, FS))
    }

    /// Runs in small blocks, so that a change lands anywhere.
    fn run(processor: &mut Processor, input: impl Iterator<Item = Frame>) -> Vec<Frame> {
        let mut frames: Vec<Frame> = input.collect();
        for block in frames.chunks_mut(47) {
            drop(processor.process(block, |_| {}));
        }
        frames
    }

    /// Largest change of slope. A sine has little; a click has a lot.
    fn roughness(frames: &[Frame]) -> f32 {
        frames
            .windows(3)
            .map(|w| (w[0][0] - 2.0 * w[1][0] + w[2][0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn matches_running_the_effects_by_hand() {
        let stages = stages(&Kind::ALL);
        let mut slots: Vec<_> = stages.iter().map(|s| s.slot(false, FS)).collect();
        let mut processor = Processor::new(chain(&stages, Switches::default()));
        let mut tune = Tune::new(FS);
        let input: Vec<_> = (0..20_000).map(|_| tune.next_frame()).collect();
        let output = run(&mut processor, input.iter().copied());
        for (input, output) in input.into_iter().zip(output) {
            let expected = slots.iter_mut().fold(input, |frame, slot| slot.tick(frame));
            assert_eq!(output, expected);
        }
    }

    #[test]
    fn no_change_clicks() {
        use Kind::{Compressor as C, Equaliser as E, Limiter as L};
        let loud = |stages: &mut Vec<Stage>| {
            for stage in stages {
                match &mut stage.settings {
                    Settings::Equaliser(bands) => bands[1].gain_db = 9.0,
                    Settings::Compressor(settings) => settings.makeup_db = 6.0,
                    Settings::Limiter(settings) => settings.drive_db = 3.0,
                }
            }
        };
        let mut all = stages(&[E, C, L]);
        loud(&mut all);
        let mut reordered = all.clone();
        reordered.rotate_left(1);
        let mut longer = all.clone();
        longer.insert(1, Stage::new(StageId(9), L));
        loud(&mut longer);
        let none = Vec::new();

        let mut wave = sine(220.0, 0.2, FS);
        let (on, shut, bypassed) = (
            Switches::default(),
            Switches {
                open: false,
                bypass_all: false,
            },
            Switches {
                open: true,
                bypass_all: true,
            },
        );
        for (from, to, switches) in [
            (&all, &reordered, on),
            (&all, &longer, on),
            (&longer, &all, on),
            (&all, &none, on),
            (&none, &all, on),
            (&all, &reordered, bypassed),
            (&all, &reordered, shut),
        ] {
            let mut processor = Processor::new(chain(from, on));
            let steady = roughness(&run(&mut processor, wave.by_ref().take(24_000))[12_000..]);
            // Changes to switches reach the new chain with it.
            assert!(processor.swap(chain(to, switches)).is_ok());
            let changing = run(&mut processor, wave.by_ref().take(48_000));
            assert!(!processor.is_fading());
            let after = roughness(&changing[40_000..]);
            let worst = roughness(&changing);
            let limit = steady.max(after) * 1.25 + 2e-4;
            assert!(worst <= limit, "{worst} is rougher than {limit}");
        }
    }

    #[test]
    fn a_swap_keeps_what_the_effects_remember() {
        let before = stages(&[Kind::Compressor, Kind::Equaliser]);
        let mut processor = Processor::new(chain(&before, Switches::default()));
        run(&mut processor, sine(500.0, 0.9, FS).take(48_000));
        let mut after = before;
        after.reverse();
        assert!(processor.swap(chain(&after, Switches::default())).is_ok());
        // A compressor that forgot would let the first moments through louder.
        let out = run(&mut processor, sine(500.0, 0.9, FS).take(4_800));
        let loudest = |frames: &[Frame]| to_db(frames.iter().map(|f| peak(*f)).fold(0.0, f32::max));
        let (first, last) = (loudest(&out[..960]), loudest(&out[3_840..]));
        assert!((first - last).abs() < 0.5, "{first} dB then {last} dB");
    }

    #[test]
    fn a_second_swap_waits_for_the_first() {
        let mut processor = Processor::new(chain(&[], Switches::default()));
        let next = stages(&[Kind::Limiter]);
        assert!(processor.swap(chain(&next, Switches::default())).is_ok());
        assert!(processor.swap(chain(&[], Switches::default())).is_err());
        let mut frames = [[0.0; 2]; 4_800];
        assert!(processor.process(&mut frames, |_| {}).is_some());
        assert!(processor.swap(chain(&[], Switches::default())).is_ok());
    }

    #[test]
    fn the_gate_ends_in_silence_and_opens_again() {
        let mut processor = Processor::new(chain(&[], Switches::default()));
        let mut switches = Switches {
            open: false,
            ..Switches::default()
        };
        processor.change(Change::Switches(switches));
        let out = run(&mut processor, sine(100.0, 0.5, FS).take(4 * 48_000));
        assert!(out[3 * 48_000..].iter().all(|frame| *frame == [0.0; 2]));
        switches.open = true;
        processor.change(Change::Switches(switches));
        let input: Vec<_> = sine(100.0, 0.5, FS).take(4 * 48_000).collect();
        let out = run(&mut processor, input.iter().copied());
        assert!(out[3 * 48_000..] == input[3 * 48_000..]);
    }

    #[test]
    fn taps_show_every_point_and_name_the_chain() {
        let mut all = stages(&[Kind::Compressor, Kind::Limiter]);
        all[0].settings = Settings::Compressor(compressor::Settings {
            threshold_db: -40.0,
            ..Default::default()
        });
        let mut processor = Processor::new(chain(&all, Switches::default()));
        let mut taps = Vec::new();
        let mut frames: Vec<_> = sine(1_000.0, 0.5, FS).take(9_600).collect();
        for block in frames.chunks_mut(100) {
            drop(processor.process(block, |tap| taps.push(*tap)));
        }
        assert_eq!(taps.len(), 9_600 / TAP_FRAMES);
        let tap = taps.last().unwrap();
        assert_eq!((tap.chain, tap.stages), (0, 2));
        assert!((tap.peaks[0] - 0.5).abs() < 0.01);
        assert!(tap.peaks[1] < 0.2 && tap.reductions[0] > 8.0);
        assert_eq!(tap.mono[2][TAP_FRAMES - 1], frames.last().unwrap()[0]);

        let mut next = chain(&all[1..], Switches::default());
        next.tag = 5;
        assert!(processor.swap(next).is_ok());
        let _ = processor.process(&mut frames[..TAP_FRAMES], |tap| {
            assert_eq!((tap.chain, tap.stages), (5, 1));
        });
    }

    #[test]
    fn never_allocates_or_frees() {
        let all = stages(&[
            Kind::Equaliser,
            Kind::Limiter,
            Kind::Compressor,
            Kind::Limiter,
        ]);
        let mut processor = Processor::new(chain(&all, Switches::default()));
        let mut other = all.clone();
        other.swap(0, 3);
        other.push(Stage::new(StageId(40), Kind::Limiter));
        let mut next = [
            chain(&other, Switches::default()),
            chain(&all[..2], Switches::default()),
        ]
        .into_iter();
        let mut retired = Vec::with_capacity(4);
        let mut tune = Tune::new(FS);
        let mut frames: Vec<Frame> = (0..48_000).map(|_| tune.next_frame()).collect();
        assert_no_alloc(|| {
            for (n, block) in frames.chunks_mut(64).enumerate() {
                if n % 300 == 5
                    && let Some(new) = next.next()
                {
                    assert!(processor.swap(new).is_ok());
                }
                let band = Band::new(Shape::Peak, 100.0 + n as f32, 6.0, 1.0);
                processor.change(Change::Edit(StageId(0), Edit::Band(1, band)));
                processor.change(Change::Edit(
                    StageId(1),
                    Edit::Limiter(limiter::Settings {
                        drive_db: (n % 20) as f32,
                        ..Default::default()
                    }),
                ));
                processor.change(Change::Bypass(StageId(2), n % 7 == 0));
                retired.extend(processor.process(block, |_| {}));
            }
        });
        assert_eq!(retired.len(), 2);
    }

    #[test]
    fn broken_and_huge_input_does_no_lasting_harm() {
        let all = stages(&[
            Kind::Equaliser,
            Kind::Compressor,
            Kind::Limiter,
            Kind::Equaliser,
        ]);
        let mut processor = Processor::new(chain(&all, Switches::default()));
        let mut bad = vec![
            [f32::NAN, f32::INFINITY],
            [f32::NEG_INFINITY, f32::MAX],
            [f32::MIN, f32::MIN_POSITIVE / 8.0],
        ];
        bad.resize(4_800, [0.0; 2]);
        for frame in run(&mut processor, bad.into_iter()) {
            assert!(frame.iter().all(|x| x.is_finite()));
        }
        run(&mut processor, sine(440.0, 0.1, FS).take(96_000));
        let out = run(&mut processor, sine(440.0, 0.1, FS).take(4_800));
        let loudest = out.iter().map(|frame| peak(*frame)).fold(0.0, f32::max);
        assert!((loudest - 0.1).abs() < 0.01, "{loudest}");
    }

    #[test]
    fn silence_after_sound_becomes_exact_silence() {
        let all = stages(&Kind::ALL);
        let mut processor = Processor::new(chain(&all, Switches::default()));
        run(&mut processor, sine(50.0, 0.9, FS).take(48_000));
        let out = run(&mut processor, std::iter::repeat_n([0.0; 2], 10 * 48_000));
        assert!(out[9 * 48_000..].iter().all(|frame| *frame == [0.0; 2]));
        let denormal = f32::MIN_POSITIVE / 2.0;
        let out = run(&mut processor, std::iter::repeat_n([denormal; 2], 4_800));
        assert!(out.iter().all(|frame| *frame == [0.0; 2]));
    }
}
