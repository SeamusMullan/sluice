//! Sluice UI prototype. Everything it shows comes from a made-up signal;
//! no real audio is read or changed yet.

mod eq;
mod eq_editor;
mod signal;
mod theme;
mod water;

use std::path::{Path, PathBuf};
use std::time::Instant;

use iced::widget::{
    button, canvas, column, container, pick_list, row, scrollable, shader, slider, space, stack,
    text, text_input, toggler,
};
use iced::{Center, Element, Fill, Subscription, Task, window};

use eq::{Band, Shape};
use eq_editor::EqEditor;
use signal::Analyser;
use water::Water;

/// How long `--screenshot` runs before capturing.
const SCREENSHOT_AFTER: f32 = 4.0;
const FRAME_HISTORY: usize = 240;

const OUTPUTS: [&str; 4] = [
    "Demo speakers",
    "Demo headphones",
    "Demo HDMI",
    "Demo Bluetooth",
];
const EFFECTS: [&str; 16] = [
    "Equaliser",
    "Compressor",
    "Limiter",
    "Reverb",
    "Convolver",
    "Auto gain",
    "Noise removal",
    "Stereo width",
    "Crossfeed",
    "Bass boost",
    "Exciter",
    "De-esser",
    "Gate",
    "Delay",
    "Saturation",
    "Loudness",
];

#[derive(Debug, Clone)]
pub enum Message {
    Frame(Instant),
    GateToggled,
    OutputPicked(&'static str),
    SearchChanged(String),
    EffectToggled(usize, bool),
    BandSelected(usize),
    BandMoved {
        band: usize,
        freq: f32,
        gain_db: f32,
    },
    GainReset(usize),
    GainChanged(f32),
    QChanged(f32),
    QScaled(usize, f32),
    Captured(window::Screenshot),
}

struct App {
    started: Option<Instant>,
    last_frame: Option<Instant>,
    /// Recent frame intervals in seconds, oldest first.
    intervals: Vec<f32>,
    time: f32,
    analyser: Analyser,
    bands: Vec<Band>,
    selected: usize,
    open: bool,
    /// Animated position of the gate, 0..=1.
    gate: f32,
    output: &'static str,
    search: String,
    enabled: [bool; EFFECTS.len()],
    screenshot: Option<PathBuf>,
}

impl App {
    fn new(screenshot: Option<PathBuf>) -> Self {
        let mut enabled = [false; EFFECTS.len()];
        enabled[0] = true;
        Self {
            started: None,
            last_frame: None,
            intervals: Vec::with_capacity(FRAME_HISTORY),
            time: 0.0,
            analyser: Analyser::default(),
            bands: vec![
                Band::new(Shape::LowShelf, 90.0, 4.0, 0.7),
                Band::new(Shape::Peak, 320.0, -5.0, 1.2),
                Band::new(Shape::Peak, 1_200.0, 3.0, 1.0),
                Band::new(Shape::Peak, 3_800.0, 6.5, 1.8),
                Band::new(Shape::HighShelf, 10_000.0, 3.0, 0.7),
            ],
            selected: 3,
            open: true,
            gate: 0.0,
            output: OUTPUTS[0],
            search: String::new(),
            enabled,
            screenshot,
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Frame(now) => return self.advance(now),
            Message::GateToggled => self.open = !self.open,
            Message::OutputPicked(output) => self.output = output,
            Message::SearchChanged(search) => self.search = search,
            Message::EffectToggled(effect, on) => self.enabled[effect] = on,
            Message::BandSelected(band) => self.selected = band,
            Message::BandMoved {
                band,
                freq,
                gain_db,
            } => {
                self.bands[band].set_freq(freq);
                self.bands[band].set_gain(gain_db);
            }
            Message::GainReset(band) => {
                self.selected = band;
                self.bands[band].set_gain(0.0);
            }
            Message::GainChanged(gain_db) => self.bands[self.selected].set_gain(gain_db),
            Message::QChanged(q) => self.bands[self.selected].set_q(q),
            Message::QScaled(band, factor) => {
                self.selected = band;
                let q = self.bands[band].q * factor;
                self.bands[band].set_q(q);
            }
            Message::Captured(shot) => {
                if let Some(path) = &self.screenshot {
                    match save_png(path, &shot) {
                        Ok(()) => println!("saved {}", path.display()),
                        Err(error) => eprintln!("could not save {}: {error}", path.display()),
                    }
                    println!("{}", self.frame_report());
                }
                return iced::exit();
            }
        }
        Task::none()
    }

    fn advance(&mut self, now: Instant) -> Task<Message> {
        let started = *self.started.get_or_insert(now);
        let interval = self
            .last_frame
            .replace(now)
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
        if interval > 0.0 {
            if self.intervals.len() == FRAME_HISTORY {
                self.intervals.remove(0);
            }
            self.intervals.push(interval);
        }

        // Cap the step so a stall does not make the animation jump.
        let dt = interval.min(0.1);
        self.time += dt;
        let target = if self.open { 1.0 } else { 0.0 };
        self.gate += (target - self.gate) * (1.0 - (-4.5 * dt).exp());
        let bands: &[Band] = if self.enabled[0] { &self.bands } else { &[] };
        self.analyser.advance(self.time, dt, bands);

        if self.screenshot.is_some()
            && now.duration_since(started).as_secs_f32() > SCREENSHOT_AFTER
            && self
                .started
                .replace(now + std::time::Duration::from_secs(3600))
                .is_some()
        {
            return window::oldest()
                .and_then(window::screenshot)
                .map(Message::Captured);
        }
        Task::none()
    }

    fn fps(&self) -> f32 {
        let total: f32 = self.intervals.iter().sum();
        if total > 0.0 {
            self.intervals.len() as f32 / total
        } else {
            0.0
        }
    }

    fn frame_report(&self) -> String {
        let mut sorted = self.intervals.clone();
        sorted.sort_by(f32::total_cmp);
        let at = |fraction: f32| {
            let index = (sorted.len().saturating_sub(1) as f32 * fraction) as usize;
            sorted.get(index).copied().unwrap_or(0.0) * 1000.0
        };
        format!(
            "{} frames, {:.0} fps, interval ms: median {:.2}, p99 {:.2}, max {:.2}",
            sorted.len(),
            self.fps(),
            at(0.5),
            at(0.99),
            at(1.0)
        )
    }

    fn view(&self) -> Element<'_, Message> {
        row![self.sidebar(), column![self.stage(), self.band_strip()]].into()
    }

    fn sidebar(&self) -> Element<'_, Message> {
        let effects = matching_effects(&self.search).map(|(i, name)| {
            row![
                text(name).size(14).width(Fill),
                toggler(self.enabled[i])
                    .size(18)
                    .on_toggle(move |on| Message::EffectToggled(i, on)),
            ]
            .align_y(Center)
            .padding([9, 12])
            .into()
        });
        let gate = if self.open { "Gate open" } else { "Gate shut" };

        container(
            column![
                text("sluice").size(30).color(theme::FOAM),
                text("Demo signal, not your audio")
                    .size(12)
                    .color(theme::MUTED),
                space().height(10),
                text("Output").size(12).color(theme::MUTED),
                pick_list(OUTPUTS, Some(self.output), Message::OutputPicked)
                    .width(Fill)
                    .padding(10)
                    .text_size(14)
                    .style(theme::dropdown),
                space().height(6),
                text_input("Search effects", &self.search)
                    .on_input(Message::SearchChanged)
                    .padding(10)
                    .size(14)
                    .style(theme::input),
                scrollable(column(effects)).height(Fill).spacing(4),
                button(text(gate).size(15).width(Fill).center())
                    .on_press(Message::GateToggled)
                    .padding(13)
                    .width(Fill)
                    .style(theme::gate(self.open)),
            ]
            .spacing(8),
        )
        .padding(20)
        .width(270)
        .height(Fill)
        .style(theme::panel)
        .into()
    }

    fn stage(&self) -> Element<'_, Message> {
        let water = Water {
            time: self.time,
            gate: self.gate,
            loudness: self.analyser.loudness(),
            levels: *self.analyser.levels(),
        };
        let editor = EqEditor {
            bands: &self.bands,
            selected: self.selected,
        };
        stack![
            shader(water).width(Fill).height(Fill),
            canvas(editor).width(Fill).height(Fill),
        ]
        .into()
    }

    fn band_strip(&self) -> Element<'_, Message> {
        let band = &self.bands[self.selected];
        let gain = slider(
            -eq::MAX_GAIN_DB..=eq::MAX_GAIN_DB,
            band.gain_db,
            Message::GainChanged,
        );
        let q = slider(eq::MIN_Q..=eq::MAX_Q, band.q, Message::QChanged);
        let value = |label, value: String| {
            column![
                text(label).size(11).color(theme::MUTED),
                text(value).size(15),
            ]
            .spacing(3)
            .width(84)
        };

        container(
            row![
                value("Band", band.shape.to_string()),
                value("Frequency", format_freq(band.freq)),
                value("Gain", format!("{:+.1} dB", band.gain_db)),
                gain.step(0.1f32).width(Fill),
                value("Q", format!("{:.2}", band.q)),
                q.step(0.01f32).width(Fill),
                text(format!("{:.0} fps", self.fps()))
                    .size(12)
                    .color(theme::MUTED),
            ]
            .spacing(16)
            .align_y(Center),
        )
        .padding([16, 22])
        .width(Fill)
        .style(theme::panel)
        .into()
    }
}

fn matching_effects(search: &str) -> impl Iterator<Item = (usize, &'static str)> {
    let search = search.trim().to_lowercase();
    EFFECTS
        .into_iter()
        .enumerate()
        .filter(move |(_, name)| name.to_lowercase().contains(&search))
}

fn format_freq(freq: f32) -> String {
    if freq < 1_000.0 {
        format!("{freq:.0} Hz")
    } else {
        format!("{:.2} kHz", freq / 1_000.0)
    }
}

fn save_png(path: &Path, shot: &window::Screenshot) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut encoder = png::Encoder::new(file, shot.size.width, shot.size.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&shot.rgba)?;
    Ok(())
}

/// `--screenshot <file.png>` runs briefly, saves the window, prints frame times and exits.
fn screenshot_arg(mut args: impl Iterator<Item = String>) -> Result<Option<PathBuf>, String> {
    match args.next().as_deref() {
        None => Ok(None),
        Some("--screenshot") => match args.next() {
            Some(path) => Ok(Some(path.into())),
            None => Err("--screenshot needs a file name".into()),
        },
        Some(other) => Err(format!("unknown argument: {other}")),
    }
}

fn main() -> iced::Result {
    let screenshot = screenshot_arg(std::env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("{error}\nusage: sluice [--screenshot <file.png>]");
        std::process::exit(2);
    });

    iced::application(move || App::new(screenshot.clone()), App::update, App::view)
        .title("Sluice")
        .theme(|_: &App| theme::sluice())
        .subscription(|_| -> Subscription<Message> { window::frames().map(Message::Frame) })
        .antialiasing(true)
        .window_size((1240.0, 780.0))
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_ignores_case_and_keeps_original_indices() {
        let found: Vec<_> = matching_effects(" LIM ").collect();
        assert_eq!(found, [(2, "Limiter")]);
        assert_eq!(matching_effects("").count(), EFFECTS.len());
        assert_eq!(matching_effects("zzz").count(), 0);
    }

    #[test]
    fn arguments() {
        let parse = |args: &[&str]| screenshot_arg(args.iter().map(ToString::to_string));
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&["--screenshot", "a.png"]), Ok(Some("a.png".into())));
        assert!(parse(&["--screenshot"]).is_err());
        assert!(parse(&["--nope"]).is_err());
    }

    #[test]
    fn frequencies_read_naturally() {
        assert_eq!(format_freq(90.0), "90 Hz");
        assert_eq!(format_freq(3_800.0), "3.80 kHz");
    }
}
