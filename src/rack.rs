//! The chain of effects as the interface shows it: what is in it, and where
//! each effect sits on screen.
//!
//! The sound runs elsewhere, in the engine or in the demo. Every change made
//! here is also left in the outbox as a [`Command`] for whichever that is.

use iced::{Rectangle, Size};
use sluice_dsp::{Edit, Kind, MAX_STAGES, SILENCE_DB, Settings, StageId, to_db};
use sluice_protocol::{Block, Command, Meters, Model};

use crate::meter::{Meter, Side, ease, fall};

/// Space left and right of the chain, where sound enters and leaves.
pub const MARGIN: f32 = 52.0;
/// Space between effects.
pub const GAP: f32 = 36.0;
/// Width of an effect while another one is open.
const SLIVER: f32 = 60.0;

pub struct Stage {
    pub id: StageId,
    pub settings: Settings,
    pub meter: Meter,
    pub bypassed: bool,
    /// Lets sound through unchanged, by its own switch or by the one for all.
    pub idle: bool,
    /// The equaliser band being edited.
    pub selected: usize,
    /// Animated position, in pixels.
    pub x: f32,
    pub width: f32,
    /// Animated: 0 in the overview, 1 when open for editing.
    pub focus: f32,
    /// Animated: 0 when bypassed, 1 when working.
    pub alive: f32,
}

impl Stage {
    fn new(stage: sluice_dsp::Stage) -> Self {
        let meter = match stage.settings.kind() {
            Kind::Equaliser => Meter::spectra(),
            Kind::Compressor | Kind::Limiter => Meter::levels(),
        };
        Self {
            id: stage.id,
            settings: stage.settings,
            meter,
            bypassed: stage.bypassed,
            idle: stage.bypassed,
            selected: 0,
            x: 0.0,
            width: 0.0,
            focus: 0.0,
            alive: 1.0,
        }
    }

    pub fn kind(&self) -> Kind {
        self.settings.kind()
    }

    fn plain(&self) -> sluice_dsp::Stage {
        sluice_dsp::Stage {
            id: self.id,
            settings: self.settings.clone(),
            bypassed: self.bypassed,
        }
    }
}

pub struct Rack {
    pub stages: Vec<Stage>,
    /// The effect open for editing.
    pub focused: Option<StageId>,
    /// The effect being carried to a new place.
    pub dragged: Option<StageId>,
    /// Shut stops the sound, as a sluice gate would.
    pub open: bool,
    /// Plays the original sound, without touching each effect's own switch.
    pub bypass_all: bool,
    /// Animated position of the gate, 0..=1.
    pub gate: f32,
    /// Peaks entering and leaving the chain, in dB.
    pub input_db: f32,
    pub output_db: f32,
    pub area: Size,
    pub sample_rate: f32,
    /// Loudest samples since the last picture.
    loudest: (f32, f32),
    removed: Option<(usize, Stage)>,
    /// What was changed here, for whatever runs the sound.
    pub outbox: Vec<Command>,
}

impl Default for Rack {
    fn default() -> Self {
        Self {
            stages: Vec::new(),
            focused: None,
            dragged: None,
            open: true,
            bypass_all: false,
            gate: 0.0,
            input_db: SILENCE_DB,
            output_db: SILENCE_DB,
            area: Size::ZERO,
            sample_rate: 48_000.0,
            loudest: (0.0, 0.0),
            removed: None,
            outbox: Vec::new(),
        }
    }
}

impl Rack {
    /// Shows the chain that is really running. Effects that are already here
    /// stay as they are on screen, and move if they have to.
    pub fn show(&mut self, model: &Model) {
        let had_any = !self.stages.is_empty();
        let mut before = std::mem::take(&mut self.stages);
        for wanted in &model.stages {
            let known = before
                .iter()
                .position(|stage| stage.id == wanted.id && stage.kind() == wanted.settings.kind());
            if let Some(index) = known {
                let mut stage = before.swap_remove(index);
                stage.settings.clone_from(&wanted.settings);
                stage.bypassed = wanted.bypassed;
                self.stages.push(stage);
            } else {
                self.insert(self.stages.len(), Stage::new(wanted.clone()));
            }
        }
        let gone = |id: &StageId| model.index(*id).is_none();
        self.focused = self.focused.filter(|id| !gone(id));
        self.dragged = self.dragged.filter(|id| !gone(id));
        self.open = model.switches.open;
        self.bypass_all = model.switches.bypass_all;
        if !had_any {
            self.resize(self.area);
        }
    }

    /// Takes in the sound before and after each effect.
    pub fn hear(&mut self, meters: &Meters, block: &Block) {
        self.sample_rate = meters.sample_rate as f32;
        let last = block.peaks.len() - 1;
        self.loudest.0 = self.loudest.0.max(block.peaks[0]);
        self.loudest.1 = self.loudest.1.max(block.peaks[last]);
        let side = |point: usize| Side {
            peak: block.peaks[point],
            sound: block.sound(point),
        };
        for stage in &mut self.stages {
            // An effect that was only just added is not in there yet.
            if let Some(index) = meters.stages.iter().position(|id| *id == stage.id) {
                stage.meter.push(
                    self.sample_rate,
                    side(index),
                    side(index + 1),
                    block.reductions[index],
                );
            }
        }
    }

    /// Lets time pass without sound, for one block.
    pub fn hear_nothing(&mut self) {
        let silence = Side {
            peak: 0.0,
            sound: None,
        };
        for stage in &mut self.stages {
            stage.meter.push(self.sample_rate, silence, silence, 0.0);
        }
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        self.outbox.push(Command::Open(open));
    }

    pub fn set_bypass_all(&mut self, on: bool) {
        self.bypass_all = on;
        self.outbox.push(Command::BypassAll(on));
    }

    pub fn index(&self, id: StageId) -> Option<usize> {
        self.stages.iter().position(|stage| stage.id == id)
    }

    fn get_mut(&mut self, id: StageId) -> Option<&mut Stage> {
        self.stages.iter_mut().find(|stage| stage.id == id)
    }

    pub fn focused(&self) -> Option<&Stage> {
        self.focused.and_then(|id| self.stages.get(self.index(id)?))
    }

    pub fn is_full(&self) -> bool {
        self.stages.len() >= MAX_STAGES
    }

    /// Adds a new effect so that it ends up at `index`.
    pub fn add(&mut self, index: usize, kind: Kind) {
        let removed = self.removed.iter().map(|(_, stage)| stage);
        let ids = self.stages.iter().chain(removed).map(|stage| stage.id.0);
        let id = StageId(ids.max().map_or(0, |id| id.wrapping_add(1)));
        self.insert_new(index, Stage::new(sluice_dsp::Stage::new(id, kind)));
    }

    fn insert_new(&mut self, index: usize, stage: Stage) {
        if !self.is_full() {
            let index = index.min(self.stages.len());
            let command = Command::Insert(index as u8, stage.plain());
            self.outbox.push(command);
            self.insert(index, stage);
        }
    }

    fn insert(&mut self, index: usize, mut stage: Stage) {
        // Grow out of the gap it was put in.
        stage.x = match index.checked_sub(1) {
            Some(before) => self.stages[before].x + self.stages[before].width + GAP / 2.0,
            None => MARGIN,
        };
        stage.width = 0.0;
        stage.focus = 0.0;
        self.stages.insert(index, stage);
    }

    pub fn remove(&mut self, id: StageId) {
        if let Some(index) = self.index(id) {
            self.removed = Some((index, self.stages.remove(index)));
            self.outbox.push(Command::Remove(id));
            self.focused = self.focused.filter(|focused| *focused != id);
            self.dragged = self.dragged.filter(|dragged| *dragged != id);
        }
    }

    pub fn can_undo_remove(&self) -> bool {
        self.removed.is_some() && !self.is_full()
    }

    pub fn undo_remove(&mut self) {
        if self.can_undo_remove()
            && let Some((index, stage)) = self.removed.take()
        {
            self.insert_new(index, stage);
        }
    }

    pub fn toggle_bypass(&mut self, id: StageId) {
        if let Some(stage) = self.get_mut(id) {
            stage.bypassed = !stage.bypassed;
            let command = Command::Bypass(id, stage.bypassed);
            self.outbox.push(command);
        }
    }

    /// Carries an effect so its left edge is at `x`, making room as it goes.
    pub fn drag(&mut self, id: StageId, x: f32) {
        let Some(from) = self.index(id) else {
            return;
        };
        self.dragged = Some(id);
        self.stages[from].x = x;
        let pitch = self.stage_width() + GAP;
        let to = ((x - MARGIN) / pitch).round().max(0.0) as usize;
        let to = to.min(self.stages.len() - 1);
        if from != to {
            let stage = self.stages.remove(from);
            self.stages.insert(to, stage);
            self.outbox.push(Command::Move(id, to as u8));
        }
    }

    pub fn select_band(&mut self, id: StageId, band: usize) {
        if let Some(stage) = self.get_mut(id)
            && matches!(&stage.settings, Settings::Equaliser(bands) if band < bands.len())
        {
            stage.selected = band;
        }
    }

    pub fn edit(&mut self, id: StageId, edit: Edit) {
        if let Some(stage) = self.get_mut(id)
            && edit.apply(&mut stage.settings)
        {
            if let Edit::Band(band, _) = edit {
                stage.selected = band.into();
            }
            self.outbox.push(Command::Edit(id, edit));
        }
    }

    /// Moves everything on by `dt` seconds.
    pub fn advance(&mut self, dt: f32) {
        ease(&mut self.gate, if self.open { 1.0 } else { 0.0 }, 5.0, dt);
        for stage in &mut self.stages {
            stage.idle = stage.bypassed || self.bypass_all;
        }
        let (loudest_in, loudest_out) = std::mem::take(&mut self.loudest);
        fall(&mut self.input_db, to_db(loudest_in), 20.0, dt);
        fall(&mut self.output_db, to_db(loudest_out), 20.0, dt);

        let mut left = MARGIN;
        for index in 0..self.stages.len() {
            let width = self.target_width(index);
            let stage = &mut self.stages[index];
            stage.meter.refresh(self.sample_rate, dt);
            if self.dragged != Some(stage.id) {
                ease(&mut stage.x, left, 14.0, dt);
            }
            ease(&mut stage.width, width, 14.0, dt);
            let focus = if self.focused == Some(stage.id) {
                1.0
            } else {
                0.0
            };
            ease(&mut stage.focus, focus, 10.0, dt);
            let alive = if stage.idle { 0.0 } else { 1.0 };
            ease(&mut stage.alive, alive, 10.0, dt);
            left += width + GAP;
        }
    }

    /// Room for all effects together, without margins and gaps.
    fn room(&self) -> f32 {
        let gaps = self.stages.len().saturating_sub(1) as f32 * GAP;
        (self.area.width - 2.0 * MARGIN - gaps).max(0.0)
    }

    fn stage_width(&self) -> f32 {
        self.room() / self.stages.len().max(1) as f32
    }

    fn target_width(&self, index: usize) -> f32 {
        let even = self.stage_width();
        match self.focused {
            None => even,
            Some(id) => {
                let sliver = SLIVER.min(even);
                if self.stages[index].id == id {
                    self.room() - sliver * (self.stages.len() - 1) as f32
                } else {
                    sliver
                }
            }
        }
    }

    /// Puts everything where it belongs at once, for a new window size.
    pub fn resize(&mut self, area: Size) {
        self.area = area;
        let mut left = MARGIN;
        for index in 0..self.stages.len() {
            let width = self.target_width(index);
            self.stages[index].x = left;
            self.stages[index].width = width;
            left += width + GAP;
        }
    }

    pub fn rect(&self, stage: &Stage) -> Rectangle {
        const TOP: f32 = 18.0;
        Rectangle {
            x: stage.x,
            y: TOP,
            width: stage.width,
            height: (self.area.height - 2.0 * TOP).max(0.0),
        }
    }

    /// Middle of each place where an effect can be added, left to right.
    pub fn gaps(&self) -> impl Iterator<Item = f32> {
        let first = self.stages.first().map_or(MARGIN, |s| s.x) - GAP / 2.0;
        std::iter::once(first).chain(self.stages.iter().map(|s| s.x + s.width + GAP / 2.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::{Compressor as C, Equaliser as E, Limiter as L};
    use sluice_dsp::{compressor, limiter};

    fn rack() -> Rack {
        let mut rack = Rack::default();
        rack.show(&Model::neutral());
        rack.resize(Size::new(1_200.0, 600.0));
        rack
    }

    fn kinds(rack: &Rack) -> Vec<Kind> {
        rack.stages.iter().map(Stage::kind).collect()
    }

    fn run(rack: &mut Rack, seconds: f32) {
        for _ in 0..(seconds * 60.0) as usize {
            rack.advance(1.0 / 60.0);
        }
    }

    #[test]
    fn stages_fill_the_window_without_overlapping() {
        let mut rack = rack();
        for focused in [None, Some(rack.stages[1].id)] {
            rack.focused = focused;
            run(&mut rack, 2.0);
            let mut left = MARGIN;
            for stage in &rack.stages {
                assert!((stage.x - left).abs() < 0.5);
                left = stage.x + stage.width + GAP;
            }
            assert!((left - GAP - (1_200.0 - MARGIN)).abs() < 0.5);
        }
        assert!(rack.stages[1].width > 800.0);
    }

    #[test]
    fn dragging_reorders_the_chain() {
        let mut rack = rack();
        let eq = rack.stages[0].id;
        rack.drag(eq, 420.0);
        assert_eq!(kinds(&rack), [C, E, L]);
        rack.drag(eq, 5_000.0);
        assert_eq!(kinds(&rack), [C, L, E]);
        rack.drag(eq, -5_000.0);
        assert_eq!(kinds(&rack), [E, C, L]);
    }

    #[test]
    fn removing_can_be_undone_with_settings_intact() {
        let mut rack = rack();
        let id = rack.stages[1].id;
        rack.focused = Some(id);
        let settings = compressor::Settings {
            threshold_db: -33.0,
            ..Default::default()
        };
        rack.edit(id, Edit::Compressor(settings));
        rack.remove(id);
        assert_eq!((kinds(&rack), rack.focused), (vec![E, L], None));
        rack.undo_remove();
        assert_eq!(kinds(&rack), [E, C, L]);
        assert!(matches!(&rack.stages[1].settings,
            Settings::Compressor(c) if *c == settings));
        assert!(!rack.can_undo_remove());
    }

    #[test]
    fn chain_has_a_size_limit_and_may_be_empty() {
        let mut rack = rack();
        for _ in 0..20 {
            rack.add(1, L);
        }
        assert_eq!(rack.stages.len(), MAX_STAGES);
        while let Some(stage) = rack.stages.first() {
            rack.remove(stage.id);
        }
        run(&mut rack, 0.5);
        assert_eq!(rack.gaps().count(), 1);
        assert_eq!(rack.input_db, rack.output_db);
    }

    #[test]
    fn edits_are_clamped_and_ignore_the_wrong_effect() {
        let mut rack = rack();
        let (eq, limiter) = (rack.stages[0].id, rack.stages[2].id);
        let wild = limiter::Settings {
            drive_db: 99.0,
            ceiling_db: 5.0,
            release_ms: 0.0,
        };
        rack.edit(eq, Edit::Limiter(wild));
        rack.select_band(eq, 3);
        rack.select_band(eq, 77);
        rack.edit(limiter, Edit::Limiter(wild));
        assert_eq!(rack.stages[0].selected, 3);
        let Settings::Limiter(now) = &rack.stages[2].settings else {
            panic!("third stage is a limiter");
        };
        assert_eq!((now.drive_db, now.ceiling_db), (24.0, 0.0));
    }

    #[test]
    fn whoever_gets_the_commands_ends_up_with_the_same_chain() {
        let mut rack = rack();
        let mut model = Model::neutral();
        let (eq, compressor) = (rack.stages[0].id, rack.stages[1].id);
        rack.add(1, L);
        rack.drag(eq, 900.0);
        rack.toggle_bypass(compressor);
        rack.set_bypass_all(true);
        rack.set_open(false);
        rack.edit(compressor, Edit::Limiter(limiter::Settings::default()));
        rack.remove(compressor);
        rack.add(9, E);
        rack.undo_remove();
        let before = rack.stages[0].x;
        for command in rack.outbox.drain(..) {
            model.apply(&command);
        }
        let shown: Vec<_> = rack.stages.iter().map(Stage::plain).collect();
        assert_eq!(model.stages, shown);
        assert_eq!(model.switches.open, rack.open);
        assert_eq!(model.switches.bypass_all, rack.bypass_all);

        rack.show(&model);
        assert_eq!(rack.stages[0].x, before, "nothing jumps");
        assert!(rack.outbox.is_empty(), "showing is not changing");
        rack.focused = Some(eq);
        rack.show(&Model::default());
        assert_eq!((rack.stages.len(), rack.focused), (0, None));
    }
}
