//! The effects running on a small generated tune, inside the interface. For
//! systems without an engine, and for trying Sluice without touching any sound.

use sluice_dsp::tune::Tune;
use sluice_dsp::{Frame, Processor, Settings, Tap};
use sluice_protocol::{Command, Meters, Model, Outcome};

use crate::rack::Rack;

const SAMPLE_RATE: u32 = 48_000;

pub struct Demo {
    model: Model,
    tune: Tune,
    processor: Processor,
    /// The chain changed during a fade and has to wait for it.
    chain_due: bool,
    /// Fraction of a frame left over from the last picture.
    owed: f32,
    frames: Vec<Frame>,
    taps: Vec<Tap>,
}

/// Settings that give each effect something to show on the tune.
fn model() -> Model {
    let mut model = Model::neutral();
    for stage in &mut model.stages {
        stage.bypassed = false;
        match &mut stage.settings {
            Settings::Equaliser(bands) => {
                for (band, gain) in bands.iter_mut().zip([3.0, -4.0, 0.0, 4.5, 3.0]) {
                    band.set_gain(gain);
                }
            }
            Settings::Compressor(settings) => {
                settings.threshold_db = -22.0;
                settings.makeup_db = 7.0;
            }
            Settings::Limiter(settings) => settings.drive_db = 3.0,
        }
    }
    model
}

impl Demo {
    pub fn new(rack: &mut Rack) -> Self {
        let model = model();
        rack.show(&model);
        let equaliser = rack.stages[0].id;
        rack.select_band(equaliser, 3);
        Self {
            processor: Processor::new(model.chain(SAMPLE_RATE as f32)),
            model,
            tune: Tune::new(SAMPLE_RATE as f32),
            chain_due: false,
            owed: 0.0,
            frames: Vec::new(),
            taps: Vec::new(),
        }
    }

    pub fn command(&mut self, command: &Command) {
        match self.model.apply(command) {
            Outcome::Nothing => {}
            Outcome::Change(change) => self.processor.change(change),
            Outcome::Rebuild => self.chain_due = true,
        }
    }

    /// Runs `dt` seconds of the tune.
    pub fn advance(&mut self, dt: f32, rack: &mut Rack) {
        if self.chain_due {
            let chain = self.model.chain(SAMPLE_RATE as f32);
            self.chain_due = self.processor.swap(chain).is_err();
        }
        self.owed += dt * SAMPLE_RATE as f32;
        let count = self.owed as usize;
        self.owed -= count as f32;
        self.frames.clear();
        self.frames
            .extend((0..count).map(|_| self.tune.next_frame()));
        self.taps.clear();
        let taps = &mut self.taps;
        drop(
            self.processor
                .process(&mut self.frames, |tap| taps.push(*tap)),
        );

        let stages: Vec<_> = self.processor.chain().ids().collect();
        let meters = Meters::measured(&self.taps, &stages, &self.model, SAMPLE_RATE);
        for block in (0..meters.len()).filter_map(|index| meters.block(index)) {
            rack.hear(&meters, &block);
        }
    }
}

/// The demo's chain, for tests.
#[cfg(test)]
pub fn rack() -> Rack {
    let mut rack = Rack::default();
    Demo::new(&mut rack);
    rack
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(demo: &mut Demo, rack: &mut Rack, seconds: f32) {
        for _ in 0..(seconds * 60.0) as usize {
            for command in rack.outbox.drain(..) {
                demo.command(&command);
            }
            demo.advance(1.0 / 60.0, rack);
            rack.advance(1.0 / 60.0);
        }
    }

    #[test]
    fn effects_and_switches_change_the_output() {
        let mut rack = Rack::default();
        let mut demo = Demo::new(&mut rack);
        run(&mut demo, &mut rack, 3.0);
        assert!(rack.output_db <= -1.0 + 1e-3, "limiter holds its ceiling");
        assert!(rack.stages[1].meter.reduction_db > 1.0);

        rack.set_bypass_all(true);
        run(&mut demo, &mut rack, 3.0);
        assert!((rack.output_db - rack.input_db).abs() < 0.6);
        assert!(!rack.stages[1].bypassed, "own switches stay as they were");

        rack.set_open(false);
        run(&mut demo, &mut rack, 8.0);
        assert!(rack.output_db < -80.0);
    }

    #[test]
    fn every_change_of_the_chain_arrives() {
        let mut rack = Rack::default();
        let mut demo = Demo::new(&mut rack);
        while let Some(id) = rack.stages.first().map(|stage| stage.id) {
            rack.remove(id);
            run(&mut demo, &mut rack, 0.02);
        }
        run(&mut demo, &mut rack, 1.0);
        assert_eq!(demo.processor.chain().len(), 0);
        assert!(rack.input_db > -60.0);
        assert_eq!(rack.input_db, rack.output_db);
    }
}
