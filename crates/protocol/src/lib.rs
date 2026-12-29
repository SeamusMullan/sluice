//! What Sluice's interface and engine say to each other.
//!
//! The interface connects to a socket that only its user can open. Both sides
//! first exchange a fixed [`wire::Hello`], which stays the same in every
//! version so that mismatched programs can at least tell. After that the
//! interface sends [`Request`]s and the engine sends [`Event`]s.
//!
//! The engine owns the truth. It sends its whole [`State`] after every change,
//! which keeps this simple: there is nothing to miss and nothing to replay.

mod model;
pub mod wire;

#[cfg(unix)]
pub mod client;
#[cfg(unix)]
pub mod socket;

use serde::{Deserialize, Serialize};
use sluice_dsp::{Edit, Kind, MAX_STAGES, Stage, StageId, TAP_FRAMES, Tap};

pub use model::{Model, Outcome};

/// Goes up whenever a message changes shape.
pub const VERSION: u16 = 1;

/// Longest name of an output device that is accepted.
pub const MAX_NAME: usize = 512;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    /// Adds an effect so that it ends up at this position.
    Insert(u8, Stage),
    Remove(StageId),
    /// Moves an effect to this position.
    Move(StageId, u8),
    Edit(StageId, Edit),
    Bypass(StageId, bool),
    BypassAll(bool),
    /// Opens or shuts the gate.
    Open(bool),
    /// Plays on the device with this name, or on the system's with `None`.
    Output(Option<String>),
    /// Sends all of the system's sound through Sluice, or stops doing so.
    RouteAll(bool),
    /// Asks for [`Meters`], or stops them.
    Meters(bool),
    /// Ends the engine.
    Stop,
}

/// A numbered command. [`Event::State`] says which have been dealt with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub number: u32,
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    State {
        /// The last [`Request`] from this client that `state` includes.
        after: u32,
        state: State,
    },
    Meters(Meters),
    /// The engine is about to end because it was asked to.
    Stopping,
}

/// A device that sound can be played on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Output {
    /// Stays the same when the device is unplugged and comes back.
    pub name: String,
    /// For people to read.
    pub description: String,
}

/// Whether sound can flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Health {
    Starting,
    Ready,
    /// The sound system cannot be used at the moment. The engine keeps trying.
    Unavailable(String),
}

/// Everything about the engine that the interface shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub model: Model,
    /// The device chosen in Sluice, or `None` to follow the system's.
    pub output: Option<String>,
    /// Devices that are there now.
    pub outputs: Vec<Output>,
    /// The device sound really goes to at the moment.
    pub playing_on: Option<String>,
    pub route_all: bool,
    pub health: Health,
    pub sample_rate: u32,
    /// Delay added by the effects, in frames.
    pub latency: u32,
}

/// Points at which a chain is measured: before it, and after each effect.
pub const MAX_POINTS: usize = MAX_STAGES + 1;

/// What the meters need to draw a short stretch of sound.
///
/// Point 0 is what enters the chain; point `n + 1` is what leaves effect `n`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Meters {
    pub sample_rate: u32,
    /// The effects these were measured on, in order.
    pub stages: Vec<StageId>,
    /// Bit `n` is set if `sound` includes point `n`.
    pub heard: u16,
    /// Loudest sample at each point, for every block of [`TAP_FRAMES`] frames.
    pub peaks: Vec<f32>,
    /// Most that each effect turned the sound down, in dB, for every block.
    pub reductions: Vec<f32>,
    /// Left and right mixed together, for each block and each point heard.
    pub sound: Vec<f32>,
}

/// One block of [`Meters`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Block<'a> {
    pub peaks: &'a [f32],
    pub reductions: &'a [f32],
    heard: u16,
    sound: &'a [f32],
}

impl<'a> Block<'a> {
    /// The sound at a point, if it was sent.
    pub fn sound(&self, point: usize) -> Option<&'a [f32]> {
        if self.heard & (1 << point) == 0 {
            return None;
        }
        let before = (self.heard & ((1 << point) - 1)).count_ones() as usize;
        let blocks = self.sound.as_chunks::<TAP_FRAMES>().0;
        blocks.get(before).map(<[f32; TAP_FRAMES]>::as_slice)
    }
}

impl Meters {
    /// Packs taps that were all measured on the effects in `stages`. Only
    /// equalisers show a spectrum, so the sound itself is only included on both
    /// sides of those.
    pub fn measured(taps: &[Tap], stages: &[StageId], model: &Model, sample_rate: u32) -> Self {
        let mut heard = 0u16;
        for (index, id) in stages.iter().enumerate() {
            let stage = model.index(*id).map(|at| &model.stages[at]);
            if stage.is_some_and(|stage| stage.settings.kind() == Kind::Equaliser) {
                heard |= 0b11 << index;
            }
        }
        let count = stages.len();
        let points = (0..=count).filter(|point| heard & (1 << point) != 0);
        Self {
            sample_rate,
            stages: stages.to_vec(),
            heard,
            peaks: taps
                .iter()
                .flat_map(|tap| tap.peaks[..=count].iter().copied())
                .collect(),
            reductions: taps
                .iter()
                .flat_map(|tap| tap.reductions[..count].iter().copied())
                .collect(),
            sound: taps
                .iter()
                .flat_map(|tap| points.clone().flat_map(|point| tap.mono[point]))
                .collect(),
        }
    }

    /// Whether the lengths agree, so that [`Meters::block`] is safe to use.
    fn is_sound(&self) -> bool {
        let points = self.stages.len() + 1;
        let blocks = self.len();
        points <= MAX_POINTS
            && self.heard >> points == 0
            && self.peaks.len() == blocks * points
            && self.reductions.len() == blocks * self.stages.len()
            && self.sound.len() == blocks * TAP_FRAMES * self.heard.count_ones() as usize
    }

    /// Number of blocks.
    pub fn len(&self) -> usize {
        self.peaks.len() / (self.stages.len() + 1)
    }

    pub fn is_empty(&self) -> bool {
        self.peaks.is_empty()
    }

    pub fn block(&self, index: usize) -> Option<Block<'_>> {
        fn part(all: &[f32], index: usize, size: usize) -> Option<&[f32]> {
            all.get(index * size..(index + 1) * size)
        }
        let stages = self.stages.len();
        Some(Block {
            peaks: part(&self.peaks, index, stages + 1)?,
            reductions: part(&self.reductions, index, stages)?,
            heard: self.heard,
            sound: part(
                &self.sound,
                index,
                TAP_FRAMES * self.heard.count_ones() as usize,
            )?,
        })
    }
}

impl Request {
    /// Whether the size of everything in it is reasonable. Values that are out
    /// of range are not checked here; [`Model::apply`] corrects them.
    fn is_sound(&self) -> bool {
        match &self.command {
            Command::Output(Some(name)) => name.len() <= MAX_NAME,
            _ => true,
        }
    }
}

impl Event {
    fn is_sound(&self) -> bool {
        match self {
            Self::State { state, .. } => state.model.stages.len() <= MAX_STAGES,
            Self::Meters(meters) => meters.is_sound(),
            Self::Stopping => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_find_the_sound_of_their_points() {
        let mut meters = Meters {
            sample_rate: 48_000,
            stages: vec![StageId(3), StageId(1)],
            heard: 0b101,
            peaks: (0..6).map(|n| n as f32).collect(),
            reductions: (0..4).map(|n| n as f32).collect(),
            sound: (0..4 * TAP_FRAMES).map(|n| n as f32).collect(),
        };
        assert!(meters.is_sound());
        assert_eq!(meters.len(), 2);
        let block = meters.block(1).unwrap();
        assert_eq!(block.peaks, [3.0, 4.0, 5.0]);
        assert_eq!(block.reductions, [2.0, 3.0]);
        let first = |point| block.sound(point).map(|sound| sound[0]);
        let size = TAP_FRAMES as f32;
        assert_eq!(first(0), Some(2.0 * size));
        assert_eq!(first(1), None);
        assert_eq!(first(2), Some(3.0 * size));
        assert_eq!(meters.block(2), None);

        meters.sound.pop();
        assert!(!meters.is_sound());
        assert!(Meters::default().is_sound());
    }
}
