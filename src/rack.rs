//! The chain of effects: what is in it, how sound runs through it, and where
//! each effect sits on screen.

use iced::{Rectangle, Size};
use sluice_dsp::eq::{Band, Shape};
use sluice_dsp::tune::Tune;
use sluice_dsp::{
    Compressor, Effect, Equaliser, Limiter, SILENCE_DB, Slot, compressor, limiter, peak, to_db,
};

use crate::meter::{Meter, SAMPLE_RATE, ease, fall};

/// Most effects at once. Must match `MAX_CHAMBERS` in `water.wgsl`.
pub const MAX_STAGES: usize = 8;

/// Space left and right of the chain, where sound enters and leaves.
pub const MARGIN: f32 = 52.0;
/// Space between effects.
pub const GAP: f32 = 36.0;
/// Width of an effect while another one is open.
const SLIVER: f32 = 60.0;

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

    /// A neutral effect that is ready to adjust.
    fn effect(self) -> Effect {
        match self {
            Self::Equaliser => Effect::Equaliser(Equaliser::new(
                vec![
                    Band::new(Shape::LowShelf, 90.0, 0.0, 0.7),
                    Band::new(Shape::Peak, 320.0, 0.0, 1.0),
                    Band::new(Shape::Peak, 1_200.0, 0.0, 1.0),
                    Band::new(Shape::Peak, 3_800.0, 0.0, 1.0),
                    Band::new(Shape::HighShelf, 10_000.0, 0.0, 0.7),
                ],
                SAMPLE_RATE,
            )),
            Self::Compressor => Effect::Compressor(Compressor::new(
                compressor::Settings::default(),
                SAMPLE_RATE,
            )),
            Self::Limiter => {
                Effect::Limiter(Limiter::new(limiter::Settings::default(), SAMPLE_RATE))
            }
        }
    }
}

/// Stays with an effect however often the chain is reordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageId(u32);

/// A change to one effect's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Edit {
    SelectBand(usize),
    Band(usize, Band),
    Compressor(compressor::Settings),
    Limiter(limiter::Settings),
}

pub struct Stage {
    pub id: StageId,
    pub slot: Slot,
    pub meter: Meter,
    pub bypassed: bool,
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
    fn new(id: StageId, effect: Effect) -> Self {
        let meter = match effect {
            Effect::Equaliser(_) => Meter::spectra(),
            Effect::Compressor(_) | Effect::Limiter(_) => Meter::levels(),
        };
        Self {
            id,
            slot: Slot::new(effect, SAMPLE_RATE),
            meter,
            bypassed: false,
            selected: 0,
            x: 0.0,
            width: 0.0,
            focus: 0.0,
            alive: 1.0,
        }
    }

    pub fn kind(&self) -> Kind {
        match self.slot.effect {
            Effect::Equaliser(_) => Kind::Equaliser,
            Effect::Compressor(_) => Kind::Compressor,
            Effect::Limiter(_) => Kind::Limiter,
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
    removed: Option<(usize, Stage)>,
    next_id: u32,
    tune: Tune,
    /// Fraction of an audio frame left over from the last picture.
    owed: f32,
}

impl Rack {
    pub fn new() -> Self {
        let mut rack = Self {
            stages: Vec::new(),
            focused: None,
            dragged: None,
            open: true,
            bypass_all: false,
            gate: 0.0,
            input_db: SILENCE_DB,
            output_db: SILENCE_DB,
            area: Size::ZERO,
            removed: None,
            next_id: 0,
            tune: Tune::new(SAMPLE_RATE),
            owed: 0.0,
        };
        for kind in Kind::ALL {
            rack.add(rack.stages.len(), kind);
        }
        // Settings that give each effect something to show on the demo tune.
        for stage in &mut rack.stages {
            match &mut stage.slot.effect {
                Effect::Equaliser(eq) => {
                    for (band, gain) in eq.bands.iter_mut().zip([3.0, -4.0, 0.0, 4.5, 3.0]) {
                        band.set_gain(gain);
                    }
                    stage.selected = 3;
                }
                Effect::Compressor(compressor) => {
                    compressor.settings.threshold_db = -22.0;
                    compressor.settings.makeup_db = 7.0;
                }
                Effect::Limiter(limiter) => limiter.settings.drive_db = 3.0,
            }
        }
        rack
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
        let id = StageId(self.next_id);
        self.next_id += 1;
        self.insert(index, Stage::new(id, kind.effect()));
    }

    fn insert(&mut self, index: usize, mut stage: Stage) {
        if self.is_full() {
            return;
        }
        let index = index.min(self.stages.len());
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
            self.insert(index, stage);
        }
    }

    pub fn toggle_bypass(&mut self, id: StageId) {
        if let Some(stage) = self.get_mut(id) {
            stage.bypassed = !stage.bypassed;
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
        let stage = self.stages.remove(from);
        self.stages.insert(to, stage);
    }

    pub fn edit(&mut self, id: StageId, edit: Edit) {
        let Some(stage) = self.get_mut(id) else {
            return;
        };
        match (&mut stage.slot.effect, edit) {
            (Effect::Equaliser(eq), Edit::SelectBand(band)) if band < eq.bands.len() => {
                stage.selected = band;
            }
            (Effect::Equaliser(eq), Edit::Band(index, new)) => {
                if let Some(band) = eq.bands.get_mut(index) {
                    band.set_freq(new.freq);
                    band.set_gain(new.gain_db);
                    band.set_q(new.q);
                    stage.selected = index;
                }
            }
            (Effect::Compressor(effect), Edit::Compressor(new)) => {
                effect.settings = compressor::Settings {
                    threshold_db: within(new.threshold_db, compressor::THRESHOLD_DB),
                    ratio: within(new.ratio, compressor::RATIO),
                    knee_db: within(new.knee_db, compressor::KNEE_DB),
                    attack_ms: within(new.attack_ms, compressor::ATTACK_MS),
                    release_ms: within(new.release_ms, compressor::RELEASE_MS),
                    makeup_db: within(new.makeup_db, compressor::MAKEUP_DB),
                };
            }
            (Effect::Limiter(effect), Edit::Limiter(new)) => {
                effect.settings = limiter::Settings {
                    drive_db: within(new.drive_db, limiter::DRIVE_DB),
                    ceiling_db: within(new.ceiling_db, limiter::CEILING_DB),
                    release_ms: within(new.release_ms, limiter::RELEASE_MS),
                };
            }
            _ => {}
        }
    }

    /// Runs `dt` seconds of the demo tune through the chain and moves everything on.
    pub fn advance(&mut self, dt: f32) {
        ease(&mut self.gate, if self.open { 1.0 } else { 0.0 }, 5.0, dt);
        for stage in &mut self.stages {
            stage.slot.bypassed = stage.bypassed || self.bypass_all;
        }

        self.owed += dt * SAMPLE_RATE;
        let frames = self.owed as usize;
        self.owed -= frames as f32;
        let (mut loudest_in, mut loudest_out) = (0.0f32, 0.0f32);
        for _ in 0..frames {
            let mut frame = self.tune.next_frame().map(|x| x * self.gate);
            loudest_in = loudest_in.max(peak(frame));
            for stage in &mut self.stages {
                let before = frame;
                frame = stage.slot.tick(before);
                stage.meter.push(before, frame, stage.slot.reduction_db());
            }
            loudest_out = loudest_out.max(peak(frame));
        }
        fall(&mut self.input_db, to_db(loudest_in), 20.0, dt);
        fall(&mut self.output_db, to_db(loudest_out), 20.0, dt);

        let mut left = MARGIN;
        for index in 0..self.stages.len() {
            let width = self.target_width(index);
            let stage = &mut self.stages[index];
            stage.meter.refresh(dt);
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
            let alive = if stage.slot.bypassed { 0.0 } else { 1.0 };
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

fn within(value: f32, range: std::ops::RangeInclusive<f32>) -> f32 {
    value.clamp(*range.start(), *range.end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::{Compressor as C, Equaliser as E, Limiter as L};

    fn rack() -> Rack {
        let mut rack = Rack::new();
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
        assert!(matches!(&rack.stages[1].slot.effect,
            Effect::Compressor(c) if c.settings == settings));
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
        rack.edit(eq, Edit::SelectBand(77));
        rack.edit(limiter, Edit::Limiter(wild));
        assert_eq!(rack.stages[0].selected, 3);
        let Effect::Limiter(effect) = &rack.stages[2].slot.effect else {
            panic!("third stage is a limiter");
        };
        assert_eq!(
            (effect.settings.drive_db, effect.settings.ceiling_db),
            (24.0, 0.0)
        );
    }

    #[test]
    fn effects_and_switches_change_the_output() {
        let mut rack = rack();
        run(&mut rack, 3.0);
        assert!(rack.output_db <= -1.0 + 1e-3, "limiter holds its ceiling");
        assert!(rack.stages[1].meter.reduction_db > 1.0);

        rack.bypass_all = true;
        run(&mut rack, 3.0);
        assert!((rack.output_db - rack.input_db).abs() < 0.6);
        assert!(!rack.stages[1].bypassed, "own switches stay as they were");

        rack.open = false;
        run(&mut rack, 8.0);
        assert!(rack.output_db < -80.0);
    }
}
