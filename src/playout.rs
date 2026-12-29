//! Evens out the arrival of meters, so that pictures move as smoothly as the
//! screen does.
//!
//! Meters come in clumps: once per audio cycle at best, whenever the engine
//! gets round to it, and rarely in step with the screen. So a little is kept
//! back, and each picture takes as much sound as time has passed.

use std::collections::VecDeque;

use sluice_dsp::TAP_FRAMES;
use sluice_protocol::Meters;

use crate::rack::Rack;

/// Seconds to keep back, on top of the largest clump.
const SPARE: f32 = 0.012;
/// Further behind than this, for instance after the window was hidden, skip.
const MOST: f32 = 0.5;
/// Without meters for this long, there is no sound.
const SILENT_AFTER: f32 = 0.15;

#[derive(Default)]
pub struct Playout {
    waiting: VecDeque<Meters>,
    /// Blocks already shown from the first of them.
    shown: usize,
    /// Seconds of sound waiting.
    backlog: f32,
    /// The largest clump lately, in seconds.
    clump: f32,
    /// Seconds of sound that are due to be shown.
    owed: f32,
    /// Seconds without anything to show.
    dry: f32,
    /// Keeping back enough before showing the first.
    filling: bool,
}

fn block_seconds(sample_rate: f32) -> f32 {
    TAP_FRAMES as f32 / sample_rate.max(1.0)
}

impl Playout {
    pub fn advance(&mut self, dt: f32, new: impl Iterator<Item = Meters>, rack: &mut Rack) {
        let before = self.backlog;
        for meters in new {
            self.backlog += meters.len() as f32 * block_seconds(meters.sample_rate as f32);
            self.waiting.push_back(meters);
        }
        let clump = self.backlog - before;
        self.clump = clump.max(self.clump * (-dt / 2.0).exp());
        let target = SPARE + self.clump.min(MOST / 2.0);
        if self.backlog > MOST {
            self.skip(self.backlog - target);
        }

        if self.filling && self.backlog < target && self.dry < SILENT_AFTER {
            self.dry += dt;
            return;
        }
        self.filling = false;
        // Gently faster or slower, to stay near the target.
        let drift = ((self.backlog - target) / target).clamp(-1.0, 1.0);
        self.owed += dt * (1.0 + 0.1 * drift);
        while self.owed > 0.0 {
            let Some(meters) = self.waiting.front() else {
                break;
            };
            let Some(block) = meters.block(self.shown) else {
                self.waiting.pop_front();
                self.shown = 0;
                continue;
            };
            rack.hear(meters, &block);
            let seconds = block_seconds(meters.sample_rate as f32);
            self.shown += 1;
            self.owed -= seconds;
            self.backlog -= seconds;
            self.dry = 0.0;
        }
        if self.waiting.is_empty() {
            self.backlog = 0.0;
        }
        if self.owed > 0.0 {
            self.dry += dt;
            if self.dry > SILENT_AFTER {
                while self.owed > 0.0 {
                    rack.hear_nothing();
                    self.owed -= block_seconds(rack.sample_rate);
                }
                self.filling = true;
            } else {
                // Late, not silent. Wait for it.
                self.owed = 0.0;
            }
        }
    }

    fn skip(&mut self, mut seconds: f32) {
        while seconds > 0.0
            && let Some(meters) = self.waiting.pop_front()
        {
            let left = meters.len().saturating_sub(std::mem::take(&mut self.shown));
            let gone = left as f32 * block_seconds(meters.sample_rate as f32);
            seconds -= gone;
            self.backlog -= gone;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meter::Picture;
    use sluice_protocol::Model;

    const FRAME: f32 = 1.0 / 60.0;

    fn sound(blocks: usize) -> Meters {
        let model = Model::neutral();
        let ids: Vec<_> = model.stages.iter().map(|stage| stage.id).collect();
        let mut tap = sluice_dsp::Tap::EMPTY;
        tap.peaks = [0.5; 9];
        Meters::measured(&vec![tap; blocks], &ids, &model, 48_000)
    }

    fn rack() -> Rack {
        let mut rack = Rack::default();
        rack.show(&Model::neutral());
        rack
    }

    fn phase(rack: &Rack) -> f32 {
        let Picture::Levels(levels) = &rack.stages[2].meter.picture else {
            panic!("a limiter shows levels");
        };
        levels.phase()
    }

    #[test]
    fn clumps_come_out_evenly() {
        let (mut rack, mut playout) = (rack(), Playout::default());
        // 100 ms at a time, as with a very long audio cycle.
        for frame in 0..600 {
            let new = (frame % 6 == 0).then(|| sound(150));
            let before = phase(&rack);
            playout.advance(FRAME, new.into_iter(), &mut rack);
            let moved = (phase(&rack) - before).rem_euclid(1.0);
            // A column takes 25 ms, so a picture moves on by two thirds.
            if frame > 60 {
                assert!((moved - 0.667).abs() < 0.12, "{moved} in frame {frame}");
            }
        }
        assert!(playout.backlog < 0.25);
    }

    #[test]
    fn silence_scrolls_on_and_a_long_absence_is_skipped() {
        let (mut rack, mut playout) = (rack(), Playout::default());
        for _ in 0..60 {
            playout.advance(FRAME, std::iter::empty(), &mut rack);
        }
        let before = phase(&rack);
        playout.advance(FRAME, std::iter::empty(), &mut rack);
        assert_ne!(phase(&rack), before);
        playout.advance(FRAME, (0..500).map(|_| sound(15)), &mut rack);
        assert!(playout.backlog < MOST, "{}", playout.backlog);
    }
}
