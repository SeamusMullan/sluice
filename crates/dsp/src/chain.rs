//! Effects in order, with the sound's state in each.

use crate::{Change, Frame, MAX_STAGES, Slot, Stage, StageId, Switches};

#[derive(Debug, Clone)]
struct Running {
    id: StageId,
    slot: Slot,
    /// This effect's own switch, apart from "bypass all".
    bypassed: bool,
}

/// Every effect, ready to run. Build it away from the audio thread.
#[derive(Debug, Clone)]
pub struct Chain {
    stages: Vec<Running>,
    pub(crate) switches: Switches,
    sample_rate: f32,
    /// Passed on in every [`Tap`](crate::Tap), to tell chains apart.
    pub tag: u32,
}

impl Chain {
    pub fn new(stages: &[Stage], switches: Switches, sample_rate: f32) -> Self {
        let stages = stages.iter().take(MAX_STAGES).map(|stage| Running {
            id: stage.id,
            slot: stage.slot(stage.bypassed || switches.bypass_all, sample_rate),
            bypassed: stage.bypassed,
        });
        Self {
            stages: stages.collect(),
            switches,
            sample_rate,
            tag: 0,
        }
    }

    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    pub fn len(&self) -> usize {
        self.stages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stages.is_empty()
    }

    pub fn ids(&self) -> impl Iterator<Item = StageId> {
        self.stages.iter().map(|stage| stage.id)
    }

    /// Frames between a sound going in and coming out.
    pub fn latency(&self) -> usize {
        self.stages.iter().map(|s| s.slot.effect.latency()).sum()
    }

    pub fn change(&mut self, change: Change) {
        match change {
            Change::Edit(id, edit) => {
                if let Some(stage) = self.stages.iter_mut().find(|stage| stage.id == id) {
                    edit.apply_live(&mut stage.slot.effect);
                }
            }
            Change::Bypass(id, bypassed) => {
                if let Some(stage) = self.stages.iter_mut().find(|stage| stage.id == id) {
                    stage.bypassed = bypassed;
                }
            }
            Change::Switches(switches) => self.switches = switches,
        }
        for stage in &mut self.stages {
            stage.slot.bypassed = stage.bypassed || self.switches.bypass_all;
        }
    }

    /// Lets effects that are in both chains carry on where they got to in
    /// `old`. Never allocates.
    pub(crate) fn resume(&mut self, old: &Self) {
        if self.sample_rate != old.sample_rate {
            return;
        }
        for new in &mut self.stages {
            if let Some(old) = old.stages.iter().find(|old| old.id == new.id) {
                new.slot.resume(&old.slot);
            }
        }
    }

    /// `after` hears what leaves each effect, and how far it is turned down.
    pub(crate) fn tick(
        &mut self,
        mut frame: Frame,
        mut after: impl FnMut(usize, Frame, f32),
    ) -> Frame {
        for (index, stage) in self.stages.iter_mut().enumerate() {
            frame = stage.slot.tick(frame);
            after(index, frame, stage.slot.reduction_db());
        }
        frame
    }
}
