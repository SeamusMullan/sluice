//! The chain as people see it, and how commands change it.

use serde::{Deserialize, Serialize};
use sluice_dsp::{Chain, Change, Kind, MAX_STAGES, Stage, StageId, Switches};

use crate::Command;

/// The effects in order, and the switches for all of them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Model {
    pub stages: Vec<Stage>,
    pub switches: Switches,
}

/// What a command means for a chain that is running.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    /// Nothing changed, or the command was not about the chain.
    Nothing,
    /// The chain can follow as it is.
    Change(Change),
    /// The chain needs replacing with [`Model::chain`].
    Rebuild,
}

impl Model {
    /// One of each effect, set so that nothing changes until someone says so,
    /// except that the limiter keeps peaks from clipping.
    pub fn neutral() -> Self {
        let stages = (0..).zip(Kind::ALL).map(|(id, kind)| Stage {
            bypassed: kind == Kind::Compressor,
            ..Stage::new(StageId(id), kind)
        });
        Self {
            stages: stages.collect(),
            switches: Switches::default(),
        }
    }

    /// Brings settings from a file or another program into range.
    pub fn clamped(mut self) -> Self {
        self.stages.truncate(MAX_STAGES);
        let mut stages: Vec<Stage> = Vec::with_capacity(self.stages.len());
        for stage in self.stages {
            if stages.iter().all(|other| other.id != stage.id) {
                stages.push(stage.clamped());
            }
        }
        Self { stages, ..self }
    }

    pub fn chain(&self, sample_rate: f32) -> Box<Chain> {
        Box::new(Chain::new(&self.stages, self.switches, sample_rate))
    }

    pub fn index(&self, id: StageId) -> Option<usize> {
        self.stages.iter().position(|stage| stage.id == id)
    }

    fn get_mut(&mut self, id: StageId) -> Option<&mut Stage> {
        self.stages.iter_mut().find(|stage| stage.id == id)
    }

    /// An ID that no effect here has.
    pub fn free_id(&self) -> StageId {
        let ids = self.stages.iter().map(|stage| stage.id.0);
        StageId(ids.max().map_or(0, |id| id.wrapping_add(1)))
    }

    /// Carries out a command. Whatever cannot be done is ignored: the sender
    /// sees from the state that nothing happened.
    pub fn apply(&mut self, command: &Command) -> Outcome {
        match command {
            Command::Insert(index, stage) => {
                if self.stages.len() >= MAX_STAGES || self.index(stage.id).is_some() {
                    return Outcome::Nothing;
                }
                let index = usize::from(*index).min(self.stages.len());
                self.stages.insert(index, stage.clone().clamped());
                Outcome::Rebuild
            }
            Command::Remove(id) => match self.index(*id) {
                Some(index) => {
                    self.stages.remove(index);
                    Outcome::Rebuild
                }
                None => Outcome::Nothing,
            },
            Command::Move(id, to) => match self.index(*id) {
                Some(from) => {
                    let to = usize::from(*to).min(self.stages.len() - 1);
                    if from == to {
                        return Outcome::Nothing;
                    }
                    let stage = self.stages.remove(from);
                    self.stages.insert(to, stage);
                    Outcome::Rebuild
                }
                None => Outcome::Nothing,
            },
            Command::Edit(id, edit) => {
                let stage = self.get_mut(*id);
                if stage.is_some_and(|stage| edit.apply(&mut stage.settings)) {
                    Outcome::Change(Change::Edit(*id, *edit))
                } else {
                    Outcome::Nothing
                }
            }
            Command::Bypass(id, bypassed) => match self.get_mut(*id) {
                Some(stage) => {
                    stage.bypassed = *bypassed;
                    Outcome::Change(Change::Bypass(*id, *bypassed))
                }
                None => Outcome::Nothing,
            },
            Command::BypassAll(bypass_all) => {
                self.switches.bypass_all = *bypass_all;
                Outcome::Change(Change::Switches(self.switches))
            }
            Command::Open(open) => {
                self.switches.open = *open;
                Outcome::Change(Change::Switches(self.switches))
            }
            Command::Output(_) | Command::RouteAll(_) | Command::Meters(_) | Command::Stop => {
                Outcome::Nothing
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sluice_dsp::{Edit, limiter};

    fn ids(model: &Model) -> Vec<u32> {
        model.stages.iter().map(|stage| stage.id.0).collect()
    }

    #[test]
    fn commands_change_the_chain() {
        let mut model = Model::neutral();
        assert_eq!(ids(&model), [0, 1, 2]);
        assert_eq!(
            model.apply(&Command::Move(StageId(0), 99)),
            Outcome::Rebuild
        );
        assert_eq!(ids(&model), [1, 2, 0]);
        assert_eq!(model.apply(&Command::Move(StageId(0), 2)), Outcome::Nothing);

        let new = Stage::new(model.free_id(), Kind::Limiter);
        let insert = Command::Insert(1, new);
        assert_eq!(model.apply(&insert), Outcome::Rebuild);
        assert_eq!(model.apply(&insert), Outcome::Nothing, "the ID is taken");
        assert_eq!(ids(&model), [1, 3, 2, 0]);

        assert_eq!(model.apply(&Command::Remove(StageId(1))), Outcome::Rebuild);
        assert_eq!(model.apply(&Command::Remove(StageId(1))), Outcome::Nothing);
        assert_eq!(ids(&model), [3, 2, 0]);

        let edit = Edit::Limiter(limiter::Settings::default());
        assert_eq!(
            model.apply(&Command::Edit(StageId(0), edit)),
            Outcome::Nothing,
            "an equaliser is not a limiter"
        );
        assert!(matches!(
            model.apply(&Command::Edit(StageId(2), edit)),
            Outcome::Change(_)
        ));
    }

    #[test]
    fn the_chain_has_a_size_limit_and_may_be_empty() {
        let mut model = Model::default();
        for _ in 0..20 {
            let stage = Stage::new(model.free_id(), Kind::Equaliser);
            model.apply(&Command::Insert(0, stage));
        }
        assert_eq!(model.stages.len(), MAX_STAGES);
        assert_eq!(model.chain(48_000.0).len(), MAX_STAGES);
        assert!(Model::default().chain(48_000.0).is_empty());
    }

    #[test]
    fn doubled_ids_and_extra_effects_are_dropped() {
        let stage = Stage::new(StageId(5), Kind::Limiter);
        let model = Model {
            stages: vec![stage; 40],
            ..Model::default()
        };
        assert_eq!(ids(&model.clamped()), [5]);
    }
}
