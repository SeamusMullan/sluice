//! What a chain of effects is set to, apart from the sound running through it.
//!
//! These are plain values, so they can be saved and sent between processes.
//! Anything that arrives from outside must go through [`Stage::clamped`] or
//! [`Edit::apply`], which keep every setting in range.

use serde::{Deserialize, Serialize};

use crate::eq::{Band, Shape};
use crate::{Compressor, Effect, Equaliser, Limiter, Slot, compressor, limiter};

/// Most effects at once.
pub const MAX_STAGES: usize = 8;
/// Most bands in one equaliser.
pub const MAX_BANDS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Equaliser,
    Compressor,
    Limiter,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Equaliser, Self::Compressor, Self::Limiter];

    pub fn name(self) -> &'static str {
        match self {
            Self::Equaliser => "Equaliser",
            Self::Compressor => "Compressor",
            Self::Limiter => "Limiter",
        }
    }

    /// Settings for a neutral effect that is ready to adjust.
    pub fn settings(self) -> Settings {
        match self {
            Self::Equaliser => Settings::Equaliser(vec![
                Band::new(Shape::LowShelf, 90.0, 0.0, 0.7),
                Band::new(Shape::Peak, 320.0, 0.0, 1.0),
                Band::new(Shape::Peak, 1_200.0, 0.0, 1.0),
                Band::new(Shape::Peak, 3_800.0, 0.0, 1.0),
                Band::new(Shape::HighShelf, 10_000.0, 0.0, 0.7),
            ]),
            Self::Compressor => Settings::Compressor(compressor::Settings::default()),
            Self::Limiter => Settings::Limiter(limiter::Settings::default()),
        }
    }
}

/// Everything there is to set on one effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Settings {
    Equaliser(Vec<Band>),
    Compressor(compressor::Settings),
    Limiter(limiter::Settings),
}

impl Settings {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Equaliser(_) => Kind::Equaliser,
            Self::Compressor(_) => Kind::Compressor,
            Self::Limiter(_) => Kind::Limiter,
        }
    }

    fn effect(&self, sample_rate: f32) -> Effect {
        match self {
            Self::Equaliser(bands) => Effect::Equaliser(Equaliser::new(bands.clone(), sample_rate)),
            Self::Compressor(settings) => {
                Effect::Compressor(Compressor::new(*settings, sample_rate))
            }
            Self::Limiter(settings) => Effect::Limiter(Limiter::new(*settings, sample_rate)),
        }
    }
}

/// Stays with an effect however often the chain is reordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageId(pub u32);

/// One effect in the chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub id: StageId,
    pub settings: Settings,
    pub bypassed: bool,
}

impl Stage {
    pub fn new(id: StageId, kind: Kind) -> Self {
        Self {
            id,
            settings: kind.settings(),
            bypassed: false,
        }
    }

    /// The nearest stage that is in range.
    pub fn clamped(mut self) -> Self {
        match &mut self.settings {
            Settings::Equaliser(bands) => {
                bands.truncate(MAX_BANDS);
                for band in bands {
                    *band = band.clamped();
                }
            }
            Settings::Compressor(settings) => *settings = settings.clamped(),
            Settings::Limiter(settings) => *settings = settings.clamped(),
        }
        self
    }

    pub(crate) fn slot(&self, bypassed: bool, sample_rate: f32) -> Slot {
        Slot::starting(self.settings.effect(sample_rate), bypassed, sample_rate)
    }
}

/// A change to one effect's settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Edit {
    Band(u8, Band),
    Compressor(compressor::Settings),
    Limiter(limiter::Settings),
}

impl Edit {
    /// Changes `settings`, within range. Does nothing, and returns false, if
    /// this edit is meant for another kind of effect or a missing band.
    pub fn apply(self, settings: &mut Settings) -> bool {
        match (settings, self) {
            (Settings::Equaliser(bands), Self::Band(index, new)) => replace_band(bands, index, new),
            (Settings::Compressor(settings), Self::Compressor(new)) => {
                *settings = new.clamped();
                true
            }
            (Settings::Limiter(settings), Self::Limiter(new)) => {
                *settings = new.clamped();
                true
            }
            _ => false,
        }
    }

    /// Like [`Edit::apply`], for an effect that is running.
    pub(crate) fn apply_live(self, effect: &mut Effect) {
        match (effect, self) {
            (Effect::Equaliser(effect), Self::Band(index, new)) => {
                replace_band(&mut effect.bands, index, new);
            }
            (Effect::Compressor(effect), Self::Compressor(new)) => effect.settings = new.clamped(),
            (Effect::Limiter(effect), Self::Limiter(new)) => effect.settings = new.clamped(),
            _ => {}
        }
    }
}

fn replace_band(bands: &mut [Band], index: u8, new: Band) -> bool {
    let band = bands.get_mut(usize::from(index));
    // A band keeps its shape.
    band.map(|band| {
        *band = Band {
            shape: band.shape,
            ..new.clamped()
        }
    })
    .is_some()
}

/// Switches for the chain as a whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switches {
    /// Shut stops the sound, as a sluice gate would.
    pub open: bool,
    /// Plays the original sound, without touching each effect's own switch.
    pub bypass_all: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            open: true,
            bypass_all: false,
        }
    }
}

/// A change that a running chain can follow as it is. Anything else, such as a
/// new order, needs a new [`Chain`](crate::Chain).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    Edit(StageId, Edit),
    Bypass(StageId, bool),
    Switches(Switches),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_are_clamped_and_ignore_the_wrong_effect() {
        let mut limiter = Kind::Limiter.settings();
        let mut eq = Kind::Equaliser.settings();
        let wild = Edit::Limiter(limiter::Settings {
            drive_db: 99.0,
            ceiling_db: f32::NAN,
            release_ms: f32::NEG_INFINITY,
        });
        assert!(!wild.apply(&mut eq));
        assert_eq!(eq, Kind::Equaliser.settings());
        assert!(wild.apply(&mut limiter));
        assert_eq!(
            limiter,
            Settings::Limiter(limiter::Settings {
                drive_db: 24.0,
                ceiling_db: -24.0,
                release_ms: 10.0,
            })
        );
        let band = Band::new(Shape::Peak, f32::INFINITY, -99.0, f32::NAN);
        assert!(!Edit::Band(5, band).apply(&mut eq));
        assert!(Edit::Band(0, band).apply(&mut eq));
        let Settings::Equaliser(bands) = eq else {
            panic!("still an equaliser");
        };
        assert_eq!(bands[0], Band::new(Shape::LowShelf, 20_000.0, -18.0, 0.2));
    }

    #[test]
    fn an_edit_does_the_same_to_a_running_effect() {
        for kind in Kind::ALL {
            let mut settings = kind.settings();
            let edit = match kind {
                Kind::Equaliser => Edit::Band(1, Band::new(Shape::Peak, 500.0, 40.0, 2.0)),
                Kind::Compressor => Edit::Compressor(compressor::Settings {
                    ratio: 400.0,
                    ..Default::default()
                }),
                Kind::Limiter => Edit::Limiter(limiter::Settings {
                    drive_db: -4.0,
                    ..Default::default()
                }),
            };
            let mut effect = settings.effect(48_000.0);
            edit.apply_live(&mut effect);
            assert!(edit.apply(&mut settings));
            let live = match effect {
                Effect::Equaliser(effect) => Settings::Equaliser(effect.bands),
                Effect::Compressor(effect) => Settings::Compressor(effect.settings),
                Effect::Limiter(effect) => Settings::Limiter(effect.settings),
            };
            assert_eq!(live, settings);
        }
    }
}
