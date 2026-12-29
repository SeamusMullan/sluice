//! Sluice UI prototype. It runs real effects on a small generated tune; no
//! audio from this computer is read or changed yet, and nothing is played.

mod dynamics_editor;
mod eq_editor;
mod flow;
mod meter;
mod rack;
mod theme;
mod water;

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::Instant;

use iced::widget::{
    button, canvas, column, container, pin, row, shader, slider, space, stack, text, toggler,
};
use iced::{Center, Element, Fill, Size, Subscription, Task, window};
use sluice_dsp::eq::{self, Band};
use sluice_dsp::{Effect, compressor, limiter};

use flow::Flow;
use rack::{Edit, Kind, Rack, Stage, StageId};
use water::Water;

/// How long `--screenshot` runs before capturing.
const SCREENSHOT_AFTER: f32 = 4.0;
const FRAME_HISTORY: usize = 240;
const MENU_WIDTH: f32 = 150.0;

#[derive(Debug, Clone)]
pub enum Message {
    Frame(Instant),
    Resized(Size),
    GateToggled,
    BypassAllToggled(bool),
    Opened(StageId),
    /// Escape, or the back button.
    Back,
    Dragged(StageId, f32),
    Dropped,
    BypassToggled(StageId),
    Removed(StageId),
    RemoveUndone,
    /// Choose an effect to add at this position.
    MenuOpened(usize),
    MenuClosed,
    Added(usize, Kind),
    Edit(StageId, Edit),
    Captured(window::Screenshot),
}

struct App {
    started: Option<Instant>,
    last_frame: Option<Instant>,
    /// Recent frame intervals in seconds, oldest first.
    intervals: Vec<f32>,
    time: f32,
    rack: Rack,
    menu: Option<usize>,
    screenshot: Option<PathBuf>,
    capture: Capture,
}

/// Progress of `--screenshot`.
#[derive(Debug, Clone, Copy)]
enum Capture {
    Waiting,
    Settling,
    Requested,
}

impl App {
    fn new(options: Options) -> Self {
        let mut rack = Rack::new();
        match options.scene {
            Scene::Overview => {}
            Scene::Open(index) => rack.focused = rack.stages.get(index).map(|s| s.id),
            Scene::Shut => rack.open = false,
        }
        Self {
            started: None,
            last_frame: None,
            intervals: Vec::with_capacity(FRAME_HISTORY),
            time: 0.0,
            rack,
            menu: None,
            screenshot: options.screenshot,
            capture: Capture::Waiting,
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Frame(now) => return self.advance(now),
            Message::Resized(area) => self.rack.resize(area),
            Message::GateToggled => self.rack.open = !self.rack.open,
            Message::BypassAllToggled(on) => self.rack.bypass_all = on,
            Message::Opened(id) => self.rack.focused = Some(id),
            Message::Back => {
                if self.menu.take().is_none() {
                    self.rack.focused = None;
                }
            }
            Message::Dragged(id, x) => {
                self.menu = None;
                self.rack.drag(id, x);
            }
            Message::Dropped => self.rack.dragged = None,
            Message::BypassToggled(id) => self.rack.toggle_bypass(id),
            Message::Removed(id) => {
                self.menu = None;
                self.rack.remove(id);
            }
            Message::RemoveUndone => {
                self.menu = None;
                self.rack.undo_remove();
            }
            Message::MenuOpened(index) => {
                self.menu = (self.menu != Some(index)).then_some(index);
            }
            Message::MenuClosed => self.menu = None,
            Message::Added(index, kind) => {
                self.menu = None;
                self.rack.add(index, kind);
            }
            Message::Edit(id, edit) => self.rack.edit(id, edit),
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
        // iced leaves out text that changed since the last drawn frame, so
        // hold everything still for one frame before capturing.
        match self.capture {
            Capture::Waiting => {}
            Capture::Settling => {
                self.capture = Capture::Requested;
                return window::oldest()
                    .and_then(window::screenshot)
                    .map(Message::Captured);
            }
            Capture::Requested => return Task::none(),
        }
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
        self.rack.advance(dt);

        if self.screenshot.is_some() && now.duration_since(started).as_secs_f32() > SCREENSHOT_AFTER
        {
            self.capture = Capture::Settling;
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
        column![self.top_bar(), self.river(), self.strip()].into()
    }

    fn top_bar(&self) -> Element<'_, Message> {
        let quiet = |name: &'static str, message| {
            button(text(name).size(14))
                .on_press(message)
                .padding([8, 12])
                .style(theme::plain)
        };
        let level = |name, db: f32| {
            let value = if db < -99.0 {
                "silent".into()
            } else {
                format!("{db:.1} dB")
            };
            row![
                text(name).size(12).color(theme::MUTED),
                text(value).size(14).width(62),
            ]
            .spacing(7)
            .align_y(Center)
        };
        let gate = if self.rack.open {
            "Gate open"
        } else {
            "Gate shut"
        };

        container(
            row![
                text("sluice").size(26).color(theme::FOAM),
                text("Test tune, not your audio")
                    .size(12)
                    .color(theme::MUTED),
                self.rack
                    .focused
                    .map(|_| quiet("\u{2190} All effects", Message::Back)),
                space().width(Fill),
                self.rack
                    .can_undo_remove()
                    .then(|| quiet("Undo remove", Message::RemoveUndone)),
                level("In", self.rack.input_db),
                level("Out", self.rack.output_db),
                toggler(self.rack.bypass_all)
                    .label("Bypass all")
                    .text_size(14)
                    .size(18)
                    .on_toggle(Message::BypassAllToggled),
                button(text(gate).size(14).width(74).center())
                    .on_press(Message::GateToggled)
                    .padding([9, 14])
                    .style(theme::gate(self.rack.open)),
            ]
            .spacing(16)
            .align_y(Center),
        )
        .padding([10, 20])
        .width(Fill)
        .style(theme::panel)
        .into()
    }

    fn river(&self) -> Element<'_, Message> {
        let water = Water {
            rack: &self.rack,
            time: self.time,
        };
        let menu = self.menu.and_then(|index| {
            let x = self.rack.gaps().nth(index)? - MENU_WIDTH / 2.0;
            let entries = Kind::ALL.map(|kind| {
                button(text(kind.name()).size(14))
                    .on_press(Message::Added(index, kind))
                    .padding([9, 12])
                    .width(Fill)
                    .style(theme::plain)
                    .into()
            });
            let menu = container(column(entries))
                .padding(5)
                .width(MENU_WIDTH)
                .style(theme::menu);
            Some(
                pin(menu)
                    .x(x.clamp(8.0, (self.rack.area.width - MENU_WIDTH - 8.0).max(8.0)))
                    .y(self.rack.area.height / 2.0 + 20.0),
            )
        });
        stack![
            shader(water).width(Fill).height(Fill),
            canvas(Flow { rack: &self.rack }).width(Fill).height(Fill),
        ]
        .push(menu)
        .into()
    }

    /// Exact values for the open effect.
    fn strip(&self) -> Element<'_, Message> {
        let content = match self.rack.focused() {
            Some(stage) => controls(stage),
            None if self.rack.stages.is_empty() => hint("Press + to add an effect"),
            None => hint("Click an effect to open it. Drag to reorder. Press + to add one."),
        };
        container(content)
            .padding([0, 22])
            .height(78)
            .width(Fill)
            .align_y(Center)
            .style(theme::panel)
            .into()
    }
}

fn hint(words: &str) -> Element<'_, Message> {
    text(words).size(14).color(theme::MUTED).into()
}

fn controls(stage: &Stage) -> Element<'_, Message> {
    let id = stage.id;
    let items = match &stage.slot.effect {
        Effect::Equaliser(eq) => {
            let index = stage.selected;
            let Some(&band) = eq.bands.get(index) else {
                return hint("This equaliser has no bands");
            };
            let edit = move |band| Message::Edit(id, Edit::Band(index, band));
            vec![
                fact("Band", band.shape.to_string()),
                control(
                    "Frequency",
                    format_freq(band.freq),
                    // Even steps by ear, not by hertz.
                    0.0..=1.0,
                    eq::freq_to_x(band.freq),
                    move |x| {
                        edit(Band {
                            freq: eq::x_to_freq(x),
                            ..band
                        })
                    },
                ),
                control(
                    "Gain",
                    format!("{:+.1} dB", band.gain_db),
                    -eq::MAX_GAIN_DB..=eq::MAX_GAIN_DB,
                    band.gain_db,
                    move |gain_db| edit(Band { gain_db, ..band }),
                ),
                control(
                    "Q",
                    format!("{:.2}", band.q),
                    eq::MIN_Q.ln()..=eq::MAX_Q.ln(),
                    band.q.ln(),
                    move |q| edit(Band { q: q.exp(), ..band }),
                ),
            ]
        }
        Effect::Compressor(effect) => {
            let now = effect.settings;
            let edit = move |settings| Message::Edit(id, Edit::Compressor(settings));
            vec![
                control(
                    "Threshold",
                    format!("{:.1} dB", now.threshold_db),
                    compressor::THRESHOLD_DB,
                    now.threshold_db,
                    move |threshold_db| {
                        edit(compressor::Settings {
                            threshold_db,
                            ..now
                        })
                    },
                ),
                log_control(
                    "Ratio",
                    format!("{:.1} : 1", now.ratio),
                    compressor::RATIO,
                    now.ratio,
                    move |ratio| edit(compressor::Settings { ratio, ..now }),
                ),
                control(
                    "Knee",
                    format!("{:.1} dB", now.knee_db),
                    compressor::KNEE_DB,
                    now.knee_db,
                    move |knee_db| edit(compressor::Settings { knee_db, ..now }),
                ),
                log_control(
                    "Attack",
                    format_ms(now.attack_ms),
                    compressor::ATTACK_MS,
                    now.attack_ms,
                    move |attack_ms| edit(compressor::Settings { attack_ms, ..now }),
                ),
                log_control(
                    "Release",
                    format_ms(now.release_ms),
                    compressor::RELEASE_MS,
                    now.release_ms,
                    move |release_ms| edit(compressor::Settings { release_ms, ..now }),
                ),
                control(
                    "Make-up",
                    format!("{:+.1} dB", now.makeup_db),
                    compressor::MAKEUP_DB,
                    now.makeup_db,
                    move |makeup_db| edit(compressor::Settings { makeup_db, ..now }),
                ),
            ]
        }
        Effect::Limiter(effect) => {
            let now = effect.settings;
            let edit = move |settings| Message::Edit(id, Edit::Limiter(settings));
            vec![
                control(
                    "Drive",
                    format!("{:+.1} dB", now.drive_db),
                    limiter::DRIVE_DB,
                    now.drive_db,
                    move |drive_db| edit(limiter::Settings { drive_db, ..now }),
                ),
                control(
                    "Ceiling",
                    format!("{:.1} dB", now.ceiling_db),
                    limiter::CEILING_DB,
                    now.ceiling_db,
                    move |ceiling_db| edit(limiter::Settings { ceiling_db, ..now }),
                ),
                log_control(
                    "Release",
                    format_ms(now.release_ms),
                    limiter::RELEASE_MS,
                    now.release_ms,
                    move |release_ms| edit(limiter::Settings { release_ms, ..now }),
                ),
            ]
        }
    };
    row(items).spacing(26).align_y(Center).into()
}

fn fact<'a>(name: &'a str, value: String) -> Element<'a, Message> {
    column![
        text(name).size(12).color(theme::MUTED),
        text(value).size(15),
    ]
    .spacing(4)
    .width(84)
    .into()
}

/// A named slider with its value beside the name.
fn control<'a>(
    name: &'a str,
    value: String,
    range: RangeInclusive<f32>,
    now: f32,
    on_change: impl Fn(f32) -> Message + 'a,
) -> Element<'a, Message> {
    let step = (range.end() - range.start()) / 1_000.0;
    column![
        row![
            text(name).size(12).color(theme::MUTED).width(Fill),
            text(value).size(13),
        ]
        .align_y(Center),
        slider(range, now, on_change).step(step).width(Fill),
    ]
    .spacing(6)
    .width(Fill)
    .into()
}

/// Like [`control`], with finer steps at the low end.
fn log_control<'a>(
    name: &'a str,
    value: String,
    range: RangeInclusive<f32>,
    now: f32,
    on_change: impl Fn(f32) -> Message + 'a,
) -> Element<'a, Message> {
    let logs = range.start().ln()..=range.end().ln();
    control(name, value, logs, now.ln(), move |x| on_change(x.exp()))
}

fn format_ms(ms: f32) -> String {
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else if ms < 1_000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.2} s", ms / 1_000.0)
    }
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

/// What `--screenshot` shows.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Scene {
    #[default]
    Overview,
    Open(usize),
    Shut,
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Options {
    screenshot: Option<PathBuf>,
    scene: Scene,
}

const USAGE: &str =
    "usage: sluice [--screenshot <file.png> [overview|equaliser|compressor|limiter|shut]]";

/// `--screenshot <file.png>` runs briefly, saves the window, prints frame times and exits.
fn options(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    match args.next().as_deref() {
        None => return Ok(Options::default()),
        Some("--screenshot") => {}
        Some(other) => return Err(format!("unknown argument: {other}")),
    }
    let screenshot = args.next().ok_or("--screenshot needs a file name")?;
    let scene = match args.next().as_deref() {
        None | Some("overview") => Scene::Overview,
        Some("equaliser") => Scene::Open(0),
        Some("compressor") => Scene::Open(1),
        Some("limiter") => Scene::Open(2),
        Some("shut") => Scene::Shut,
        Some(other) => return Err(format!("unknown scene: {other}")),
    };
    Ok(Options {
        screenshot: Some(screenshot.into()),
        scene,
    })
}

fn main() -> iced::Result {
    let options = options(std::env::args().skip(1)).unwrap_or_else(|error| {
        eprintln!("{error}\n{USAGE}");
        std::process::exit(2);
    });

    iced::application(move || App::new(options.clone()), App::update, App::view)
        .title("Sluice")
        .theme(|_: &App| theme::sluice())
        .subscription(|_| -> Subscription<Message> { window::frames().map(Message::Frame) })
        .antialiasing(true)
        .window(window::Settings {
            size: Size::new(1_280.0, 780.0),
            min_size: Some(Size::new(960.0, 520.0)),
            ..window::Settings::default()
        })
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let parse = |args: &[&str]| options(args.iter().map(ToString::to_string));
        let shot = |scene| {
            Ok(Options {
                screenshot: Some("a.png".into()),
                scene,
            })
        };
        assert_eq!(parse(&[]), Ok(Options::default()));
        assert_eq!(parse(&["--screenshot", "a.png"]), shot(Scene::Overview));
        assert_eq!(
            parse(&["--screenshot", "a.png", "limiter"]),
            shot(Scene::Open(2))
        );
        for wrong in [
            &["--screenshot"][..],
            &["--nope"],
            &["--screenshot", "a.png", "x"],
        ] {
            assert!(parse(wrong).is_err());
        }
    }

    #[test]
    fn escape_closes_the_menu_before_the_effect() {
        let mut app = App::new(Options::default());
        let id = app.rack.stages[0].id;
        for message in [Message::Opened(id), Message::MenuOpened(1), Message::Back] {
            let _ = app.update(message);
        }
        assert_eq!((app.menu, app.rack.focused), (None, Some(id)));
        let _ = app.update(Message::Back);
        assert_eq!(app.rack.focused, None);
    }

    #[test]
    fn values_read_naturally() {
        assert_eq!(format_freq(90.0), "90 Hz");
        assert_eq!(format_freq(3_800.0), "3.80 kHz");
        assert_eq!(format_ms(0.1), "0.1 ms");
        assert_eq!(format_ms(140.0), "140 ms");
        assert_eq!(format_ms(2_000.0), "2.00 s");
    }
}
