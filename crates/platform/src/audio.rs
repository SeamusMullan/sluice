//! The two ends of the audio thread.
//!
//! [`AudioProcessor`] belongs to the audio thread, and [`Controls`] to the
//! engine. Everything between them passes through queues that never lock,
//! allocate or wait. Chains that are no longer needed come back the same way,
//! so that they are freed on the engine's side.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use rtrb::{Consumer, Producer, RingBuffer};
use sluice_dsp::{Chain, Change, Frame, Processor, Tap};

const COMMANDS: usize = 512;
/// Most chains on their way through the audio thread at once. The queue back
/// has room for all of them, so returning one can never fail.
const CHAINS: usize = 16;
/// About a third of a second at 48 kHz.
const TAPS: usize = 512;

enum Command {
    Change(Change),
    Swap(Box<Chain>),
}

#[derive(Default)]
struct Shared {
    metering: AtomicBool,
    timing: Option<Timing>,
}

/// How long the audio thread takes, for checking performance.
#[derive(Default)]
pub struct Timing {
    calls: AtomicU64,
    frames: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
    /// Calls that took less than 2^n microseconds.
    buckets: [AtomicU32; 16],
}

impl Timing {
    fn add(&self, frames: usize, started: Instant) {
        let ns = started.elapsed().as_nanos() as u64;
        self.calls.fetch_add(1, Relaxed);
        self.frames.fetch_add(frames as u64, Relaxed);
        self.total_ns.fetch_add(ns, Relaxed);
        self.max_ns.fetch_max(ns, Relaxed);
        let bucket = (u64::BITS - (ns / 1_000).leading_zeros()) as usize;
        self.buckets[bucket.min(15)].fetch_add(1, Relaxed);
    }
}

impl std::fmt::Display for Timing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let calls = self.calls.load(Relaxed).max(1);
        write!(
            f,
            "{} calls, {:.1} frames each, mean {:.2} us, max {:.2} us",
            self.calls.load(Relaxed),
            self.frames.load(Relaxed) as f64 / calls as f64,
            self.total_ns.load(Relaxed) as f64 / calls as f64 / 1e3,
            self.max_ns.load(Relaxed) as f64 / 1e3,
        )?;
        for (power, bucket) in self.buckets.iter().enumerate() {
            let count = bucket.load(Relaxed);
            if count > 0 {
                write!(f, ", <{} us: {count}", 1 << power)?;
            }
        }
        Ok(())
    }
}

/// Runs the sound through the effects. For the audio thread.
pub struct AudioProcessor {
    processor: Processor,
    commands: Consumer<Command>,
    /// The next chain, while an earlier one is still fading in.
    waiting: Option<Box<Chain>>,
    retired: Producer<Box<Chain>>,
    taps: Producer<Tap>,
    shared: Arc<Shared>,
}

impl AudioProcessor {
    /// Changes `frames` in place. Never allocates, frees, locks or waits.
    pub fn process(&mut self, frames: &mut [Frame]) {
        let started = self.shared.timing.as_ref().map(|_| Instant::now());
        self.follow();
        let metering = self.shared.metering.load(Relaxed);
        let finished = self.processor.process(frames, |tap| {
            if metering {
                // With nobody reading, the newest sound is dropped.
                let _ = self.taps.push(*tap);
            }
        });
        if let Some(chain) = finished {
            self.retire(chain);
        }
        if let (Some(timing), Some(started)) = (&self.shared.timing, started) {
            timing.add(frames.len(), started);
        }
    }

    /// Takes in what the engine sent since last time.
    fn follow(&mut self) {
        while let Ok(command) = self.commands.pop() {
            match command {
                Command::Change(change) => match &mut self.waiting {
                    // Only the last chain counts, and it already includes
                    // everything sent before it.
                    Some(chain) => chain.change(change),
                    None => self.processor.change(change),
                },
                Command::Swap(chain) => {
                    if let Some(skipped) = self.waiting.replace(chain) {
                        self.retire(skipped);
                    }
                }
            }
        }
        if !self.processor.is_fading()
            && let Some(chain) = self.waiting.take()
            && let Err(chain) = self.processor.swap(chain)
        {
            self.waiting = Some(chain);
        }
    }

    fn retire(&mut self, chain: Box<Chain>) {
        // There is always room: see `CHAINS`. If there were not, leaking would
        // still be better than freeing here.
        if let Err(rtrb::PushError::Full(chain)) = self.retired.push(chain) {
            std::mem::forget(chain);
        }
    }
}

/// Controls an [`AudioProcessor`] from another thread.
pub struct Controls {
    commands: Producer<Command>,
    retired: Consumer<Box<Chain>>,
    taps: Consumer<Tap>,
    shared: Arc<Shared>,
    /// Chains sent that have not come back, apart from the one in use.
    out: usize,
}

impl Controls {
    /// `timed` measures the audio thread, for [`Controls::timing`].
    pub fn new(chain: Box<Chain>, timed: bool) -> (Self, AudioProcessor) {
        let (commands, commands_out) = RingBuffer::new(COMMANDS);
        let (retired_in, retired) = RingBuffer::new(CHAINS);
        let (taps_in, taps) = RingBuffer::new(TAPS);
        let shared = Arc::new(Shared {
            metering: AtomicBool::new(false),
            timing: timed.then(Timing::default),
        });
        (
            Self {
                commands,
                retired,
                taps,
                shared: shared.clone(),
                out: 0,
            },
            AudioProcessor {
                processor: Processor::new(chain),
                commands: commands_out,
                waiting: None,
                retired: retired_in,
                taps: taps_in,
                shared,
            },
        )
    }

    /// Sends a change. Returns false if the queue is full, which happens when
    /// no sound is playing; swap in a whole new chain later instead.
    pub fn change(&mut self, change: Change) -> bool {
        self.commands.push(Command::Change(change)).is_ok()
    }

    /// Fades to another chain. Returns false if there is no room for it yet.
    pub fn swap(&mut self, chain: Box<Chain>) -> bool {
        self.collect();
        if self.out == CHAINS || self.commands.push(Command::Swap(chain)).is_err() {
            return false;
        }
        self.out += 1;
        true
    }

    /// Frees chains that the audio thread is done with.
    pub fn collect(&mut self) {
        while let Ok(chain) = self.retired.pop() {
            drop(chain);
            self.out -= 1;
        }
    }

    /// Whether chains are on their way back that need collecting.
    pub fn is_busy(&self) -> bool {
        self.out > 0
    }

    /// Whether to fill the queue that [`Controls::tap`] reads from.
    pub fn set_metering(&self, on: bool) {
        self.shared.metering.store(on, Relaxed);
    }

    /// The oldest stretch of sound that has not been read.
    pub fn tap(&mut self) -> Option<Tap> {
        self.taps.pop().ok()
    }

    pub fn timing(&self) -> Option<&Timing> {
        self.shared.timing.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::{AllocDisabler, assert_no_alloc};
    use sluice_dsp::{Edit, Kind, Stage, StageId, Switches, TAP_FRAMES, limiter};
    use sluice_protocol::Model;

    #[global_allocator]
    static ALLOCATOR: AllocDisabler = AllocDisabler;

    fn quiet(audio: &mut AudioProcessor, frames: usize) {
        let mut sound = vec![[0.1; 2]; frames];
        assert_no_alloc(|| audio.process(&mut sound));
    }

    #[test]
    fn every_chain_comes_back_however_many_are_sent() {
        let model = Model::neutral();
        let (mut controls, mut audio) = Controls::new(model.chain(48_000.0), true);
        // While nothing plays, chains pile up until there is no more room.
        let sent = (0..100)
            .filter(|_| controls.swap(model.chain(48_000.0)))
            .count();
        assert_eq!(sent, CHAINS);
        quiet(&mut audio, 64);
        controls.collect();
        assert_eq!(controls.out, 1, "only the last is worth fading to");
        quiet(&mut audio, 48_000);
        controls.collect();
        assert_eq!(controls.out, 0);

        for _ in 0..200 {
            assert!(controls.swap(model.chain(48_000.0)));
            quiet(&mut audio, 480);
        }
        for _ in 0..10 {
            quiet(&mut audio, 480);
        }
        controls.collect();
        assert_eq!(controls.out, 0);
        assert!(
            controls
                .timing()
                .unwrap()
                .to_string()
                .starts_with("212 calls")
        );
    }

    #[test]
    fn changes_reach_a_chain_that_is_still_waiting() {
        let mut model = Model::neutral();
        let (mut controls, mut audio) = Controls::new(model.chain(48_000.0), false);
        controls.swap(model.chain(48_000.0));
        quiet(&mut audio, 16);
        model.stages = vec![Stage::new(StageId(9), Kind::Limiter)];
        controls.swap(model.chain(48_000.0));
        let settings = limiter::Settings {
            drive_db: 12.0,
            ..Default::default()
        };
        controls.change(Change::Edit(StageId(9), Edit::Limiter(settings)));
        for _ in 0..10 {
            quiet(&mut audio, 4_800);
        }
        let mut sound = [[0.1; 2]; 4_800];
        audio.process(&mut sound);
        assert!(
            (sound[4_799][0] - 0.398).abs() < 0.001,
            "{:?}",
            sound[4_799]
        );
    }

    #[test]
    fn a_full_queue_is_reported() {
        let model = Model::neutral();
        let (mut controls, mut audio) = Controls::new(model.chain(48_000.0), false);
        let change = Change::Switches(Switches::default());
        assert_eq!(
            (0..1_000).filter(|_| controls.change(change)).count(),
            COMMANDS
        );
        quiet(&mut audio, 1);
        assert!(controls.change(change));
    }

    #[test]
    fn taps_arrive_only_when_asked_for() {
        let model = Model::neutral();
        let (mut controls, mut audio) = Controls::new(model.chain(48_000.0), false);
        quiet(&mut audio, TAP_FRAMES);
        assert!(controls.tap().is_none());
        controls.set_metering(true);
        quiet(&mut audio, 2 * TAP_FRAMES);
        assert_eq!(controls.tap().map(|tap| tap.stages), Some(3));
        assert!(controls.tap().is_some() && controls.tap().is_none());
        // An overflow is harmless.
        quiet(&mut audio, 10 * TAPS * TAP_FRAMES);
    }
}
