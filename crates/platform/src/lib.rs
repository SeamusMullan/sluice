//! What the engine needs from a system's sound server, and nothing about any
//! one system.
//!
//! A [`Backend`] offers a stereo output that programs can play into, passes
//! that sound through an [`AudioProcessor`], and plays it on a real device. It
//! only does as it is told: choices, such as what to do when someone picks
//! another default device, are the engine's.

mod audio;

use sluice_protocol::Output;

pub use audio::{AudioProcessor, Controls, Timing};

/// The name by which the system knows Sluice's own output.
pub const SINK_NAME: &str = "sluice";

/// What the engine asks of a backend.
pub enum Request {
    /// Runs the sound. Answers [`Report::NeedsAudio`].
    Audio(Box<AudioProcessor>),
    PlayOn(Target),
    /// Makes this device the system's default, or lets the system choose.
    /// [`SINK_NAME`] sends all sound through Sluice.
    SetDefault(Option<String>),
    /// The effects now add this delay, in frames.
    Latency(u32),
    /// Stops playing and ends. If Sluice was the default a moment ago, gives
    /// the system time to move programs to another device first.
    Stop,
}

/// Where Sluice should play. Never Sluice itself, whatever is asked for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Target {
    /// The device someone chose, or `None` to follow the system's. If it is
    /// not there, sound goes to the system's until it comes back.
    pub chosen: Option<String>,
    /// The system's device before Sluice became the default.
    pub before: Option<String>,
}

/// What a backend tells the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    /// Connected to the sound server, and waiting for [`Request::Audio`].
    NeedsAudio,
    /// Not connected. The backend keeps trying.
    Unavailable(String),
    /// Frames per second, once known and whenever it changes.
    SampleRate(u32),
    /// The devices that Sluice can play on now.
    Outputs(Vec<Output>),
    /// Where Sluice's sound really goes at the moment.
    PlayingOn(Option<String>),
    /// The device that is set as the system's default. `None` leaves the choice
    /// to the system.
    Default {
        name: Option<String>,
        /// This is how things were when the backend connected, not a change.
        first: bool,
    },
    /// The backend has ended.
    Stopped,
}

/// A connection to a sound server, running on threads of its own.
pub trait Backend: Send {
    fn request(&self, request: Request);
}

/// Receives reports, on any thread.
pub type Reporter = Box<dyn Fn(Report) + Send>;
