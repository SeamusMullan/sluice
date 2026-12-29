//! Sluice's interface. The sound itself runs in the engine, a process of its
//! own that carries on when this one ends. Where there is no engine yet, the
//! interface shows its effects on a small generated tune instead.
#![cfg_attr(not(unix), allow(dead_code, reason = "there is no engine to talk to"))]

mod demo;
mod dynamics_editor;
mod eq_editor;
mod flow;
mod link;
mod meter;
mod playout;
mod rack;
mod theme;
mod water;

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use iced::widget::{
    button, canvas, center, column, container, opaque, pick_list, pin, row, shader, slider, space,
    stack, text, toggler,
};
use iced::{Center, Element, Fill, Size, Subscription, Task, window};
use sluice_dsp::eq::{self, Band};
use sluice_dsp::{Edit, Kind, SILENCE_DB, Settings, StageId, compressor, limiter};
use sluice_protocol::{Command, Health, State};

use demo::Demo;
use flow::Flow;
use link::{Link, Start, Status};
use rack::{Rack, Stage};
use water::Water;

/// How long `--screenshot` runs before capturing.
const SCREENSHOT_AFTER: f32 = 4.0;
const FRAME_HISTORY: usize = 240;
const MENU_WIDTH: f32 = 150.0;
const ENGINE_MENU_WIDTH: f32 = 250.0;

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
    BandSelected(StageId, usize),
    EngineMenuToggled,
    EngineStarted,
    EngineStopped,
    OutputPicked(Choice),
    RouteAllToggled(bool),
    Captured(window::Screenshot),
}

/// Where the sound runs that is on screen.
enum Source {
    Demo(Box<Demo>),
    Engine(Box<Link>),
}

/// An entry in the list of output devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Whatever the system uses, and what that is now, if known.
    System(Option<String>),
    Device {
        name: String,
        description: String,
    },
    /// Chosen, but not there at the moment.
    Missing(String),
}

impl std::fmt::Display for Choice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::System(None) => write!(f, "System output"),
            Self::System(Some(now)) => write!(f, "System output ({now})"),
            Self::Device { description, .. } => write!(f, "{description}"),
            Self::Missing(name) => write!(f, "Not connected: {name}"),
        }
    }
}

/// The devices to choose from, and the one that is chosen.
fn choices(state: &State) -> (Vec<Choice>, Choice) {
    let playing_on = state.playing_on.as_ref();
    let now = state
        .outputs
        .iter()
        .find(|output| state.output.is_none() && Some(&output.name) == playing_on)
        .map(|output| output.description.clone());
    let mut all = vec![Choice::System(now)];
    all.extend(state.outputs.iter().map(|output| Choice::Device {
        name: output.name.clone(),
        description: output.description.clone(),
    }));
    let Some(chosen) = &state.output else {
        let first = all[0].clone();
        return (all, first);
    };
    let there = all
        .iter()
        .find(|choice| matches!(choice, Choice::Device { name, .. } if name == chosen))
        .cloned();
    let chosen = there.unwrap_or_else(|| {
        let missing = Choice::Missing(chosen.clone());
        all.push(missing.clone());
        missing
    });
    (all, chosen)
}

struct App {
    started: Option<Instant>,
    last_frame: Option<Instant>,
    /// Recent frame intervals in seconds, oldest first.
    intervals: Vec<f32>,
    time: f32,
    rack: Rack,
    source: Source,
    menu: Option<usize>,
    engine_menu: bool,
    screenshot: Option<PathBuf>,
    scene: Scene,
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
        let mut rack = Rack::default();
        let source = if options.demo {
            Source::Demo(Box::new(Demo::new(&mut rack)))
        } else if options.screenshot.is_some() {
            // Taking a picture should not change how this computer sounds.
            Source::Engine(Box::new(Link::open(Start::Wait)))
        } else {
            Source::Engine(Box::new(Link::open(Start::Now)))
        };
        if options.scene == Scene::Shut && options.demo {
            rack.set_open(false);
        }
        Self {
            started: None,
            last_frame: None,
            intervals: Vec::with_capacity(FRAME_HISTORY),
            time: 0.0,
            rack,
            source,
            menu: None,
            engine_menu: false,
            screenshot: options.screenshot,
            scene: options.scene,
            capture: Capture::Waiting,
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle(message);
        for command in self.rack.outbox.drain(..) {
            match &mut self.source {
                Source::Demo(demo) => demo.command(&command),
                Source::Engine(link) => link.send(command),
            }
        }
        task
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Frame(now) => return self.advance(now),
            Message::Resized(area) => self.rack.resize(area),
            Message::GateToggled => self.rack.set_open(!self.rack.open),
            Message::BypassAllToggled(on) => self.rack.set_bypass_all(on),
            Message::Opened(id) => self.rack.focused = Some(id),
            Message::Back => {
                let menus = (self.menu.take(), std::mem::take(&mut self.engine_menu));
                if menus == (None, false) {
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
                self.engine_menu = false;
            }
            Message::MenuClosed => {
                self.menu = None;
                self.engine_menu = false;
            }
            Message::Added(index, kind) => {
                self.menu = None;
                self.rack.add(index, kind);
            }
            Message::Edit(id, edit) => self.rack.edit(id, edit),
            Message::BandSelected(id, band) => self.rack.select_band(id, band),
            Message::EngineMenuToggled => {
                self.engine_menu = !self.engine_menu;
                self.menu = None;
            }
            Message::EngineStarted => {
                if let Source::Engine(link) = &mut self.source {
                    link.start();
                }
            }
            Message::EngineStopped => {
                self.engine_menu = false;
                self.rack.outbox.push(Command::Stop);
            }
            Message::OutputPicked(choice) => {
                let name = match choice {
                    Choice::System(_) => None,
                    Choice::Device { name, .. } | Choice::Missing(name) => Some(name),
                };
                self.rack.outbox.push(Command::Output(name));
            }
            Message::RouteAllToggled(on) => self.rack.outbox.push(Command::RouteAll(on)),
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
        match &mut self.source {
            Source::Demo(demo) => demo.advance(dt, &mut self.rack),
            Source::Engine(link) => link.advance(dt, &mut self.rack),
        }
        if self
            .status()
            .is_some_and(|status| *status != Status::Connected)
        {
            self.menu = None;
            self.engine_menu = false;
        }
        if let Scene::Open(index) = self.scene
            && let Some(stage) = self.rack.stages.get(index)
        {
            self.rack.focused = Some(stage.id);
            self.scene = Scene::Overview;
        }
        self.rack.advance(dt);

        if self.screenshot.is_some() && now.duration_since(started).as_secs_f32() > SCREENSHOT_AFTER
        {
            self.capture = Capture::Settling;
        }
        Task::none()
    }

    /// How the engine is doing, unless this is the demo.
    fn status(&self) -> Option<&Status> {
        match &self.source {
            Source::Demo(_) => None,
            Source::Engine(link) => Some(&link.status),
        }
    }

    /// What the engine says, while there is one.
    fn state(&self) -> Option<&State> {
        match &self.source {
            Source::Engine(link) if link.status == Status::Connected => link.state.as_ref(),
            _ => None,
        }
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
        let level = |name, db: f32| {
            let value = if db < -99.0 {
                "silent".into()
            } else {
                format!("{db:.1} dB")
            };
            row![
                text(name).size(12).color(theme::MUTED).width(24),
                text(value).size(13).width(56),
            ]
            .align_y(Center)
        };
        let gate = if self.rack.open {
            "Gate open"
        } else {
            "Gate shut"
        };
        // Without an engine there is nothing for the switches to switch.
        let live = self.state().is_some() || matches!(self.source, Source::Demo(_));

        let engine = match (&self.source, self.state()) {
            (Source::Demo(_), _) => row![
                text("Demo: a test tune, not your audio")
                    .size(14)
                    .color(theme::AMBER)
            ],
            (_, Some(state)) => row![engine_button(state), output_picker(state), route_all(state)],
            (_, None) => row![],
        };

        container(
            row![
                text("sluice").size(26).color(theme::FOAM),
                engine.spacing(14).align_y(Center),
                space().width(Fill),
                column![
                    level("In", self.rack.input_db),
                    level("Out", self.rack.output_db),
                ],
                toggler(self.rack.bypass_all)
                    .label("Bypass all")
                    .text_size(14)
                    .size(18)
                    .on_toggle_maybe(live.then_some(Message::BypassAllToggled)),
                button(text(gate).size(14).width(74).center())
                    .on_press_maybe(live.then_some(Message::GateToggled))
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

    /// What the engine is doing, in numbers, and a way to stop it.
    fn engine_details(&self) -> Option<Element<'_, Message>> {
        let state = self.state().filter(|_| self.engine_menu)?;
        let rate = state.sample_rate as f32;
        let latency = state.latency as f32 / rate.max(1.0) * 1_000.0;
        let fact = |name, value: String| {
            row![
                text(name).size(13).color(theme::MUTED).width(Fill),
                text(value).size(13),
            ]
        };
        let menu = column![
            column![
                fact("Sample rate", format!("{:.1} kHz", rate / 1_000.0)),
                fact("Delay from effects", format!("{latency:.1} ms")),
                text("Closing this window does not stop the sound.")
                    .size(12)
                    .color(theme::MUTED),
            ]
            .spacing(8)
            .padding([8, 12]),
            quiet("Stop engine", Message::EngineStopped).width(Fill),
        ];
        let menu = container(menu)
            .padding(5)
            .width(ENGINE_MENU_WIDTH)
            .style(theme::menu);
        Some(pin(opaque(menu)).x(96.0).y(8.0).into())
    }

    /// Covers the river when there is no sound to show.
    fn notice(&self) -> Option<Element<'_, Message>> {
        let (title, words, action) = match self.status()? {
            Status::Connected => match &self.state()?.health {
                Health::Ready => return None,
                Health::Starting => (
                    "Connecting to the sound system\u{2026}",
                    String::new(),
                    None,
                ),
                Health::Unavailable(reason) => (
                    "No sound system",
                    format!("{reason}. Sluice keeps trying."),
                    None,
                ),
            },
            Status::Starting => ("Starting the engine\u{2026}", String::new(), None),
            Status::Off => (
                "The engine is off",
                "Your sound plays without Sluice.".into(),
                Some("Start engine"),
            ),
            Status::Lost => (
                "The engine stopped unexpectedly",
                "Your sound should be back on its usual device. A media player may have paused."
                    .into(),
                Some("Restart engine"),
            ),
            Status::Failed(reason) => (
                "The engine could not start",
                reason.clone(),
                Some("Try again"),
            ),
            Status::WrongVersion => (
                "The engine is from another version of Sluice",
                "Restarting it interrupts the sound for a moment.".into(),
                Some("Restart engine"),
            ),
        };
        let words = (!words.is_empty()).then(|| text(words).size(14).color(theme::MUTED).center());
        let action = action.map(|name| {
            button(text(name).size(14))
                .on_press(Message::EngineStarted)
                .padding([9, 16])
                .style(theme::gate(true))
        });
        let card = column![text(title).size(20), words, action]
            .spacing(14)
            .align_x(Center);
        let card = container(card)
            .padding([24, 32])
            .max_width(460)
            .style(theme::menu);
        Some(opaque(center(card).style(theme::veil)))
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
        .push(self.engine_details())
        .push(self.notice())
        .into()
    }

    /// Exact values for the open effect.
    fn strip(&self) -> Element<'_, Message> {
        let content: Element<'_, Message> = match self.rack.focused() {
            Some(stage) => row![
                quiet("\u{2190} All effects", Message::Back),
                controls(stage)
            ]
            .spacing(18)
            .align_y(Center)
            .into(),
            None => row![
                hint(self.advice()),
                space().width(Fill),
                self.rack
                    .can_undo_remove()
                    .then(|| quiet("Undo remove", Message::RemoveUndone)),
            ]
            .align_y(Center)
            .into(),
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

impl App {
    fn advice(&self) -> &'static str {
        let unused = |state: &State| !state.route_all && state.health == Health::Ready;
        if self.state().is_none() && self.status().is_some() {
            ""
        } else if self.state().is_some_and(unused) && self.rack.input_db <= SILENCE_DB + 1.0 {
            "Nothing is playing through Sluice. Turn on \u{201c}All system sound\u{201d}, \
             or choose Sluice as the output of one app."
        } else if self.rack.stages.is_empty() {
            "Press + to add an effect"
        } else {
            "Click an effect to open it. Drag to reorder. Press + to add one."
        }
    }
}

fn quiet(name: &str, message: Message) -> button::Button<'_, Message> {
    button(text(name).size(14))
        .on_press(message)
        .padding([8, 12])
        .style(theme::plain)
}

fn engine_button(state: &State) -> Element<'_, Message> {
    let color = match state.health {
        Health::Ready => theme::AQUA,
        _ => theme::AMBER,
    };
    button(
        row![
            text("\u{25cf}").size(11).color(color),
            text("Engine").size(14)
        ]
        .spacing(6)
        .align_y(Center),
    )
    .on_press(Message::EngineMenuToggled)
    .padding([8, 10])
    .style(theme::plain)
    .into()
}

fn output_picker(state: &State) -> Element<'_, Message> {
    let (all, chosen) = choices(state);
    pick_list(all, Some(chosen), Message::OutputPicked)
        .text_size(14)
        .padding([8, 12])
        .width(210)
        .style(theme::pick)
        .menu_style(theme::pick_menu)
        .into()
}

fn route_all(state: &State) -> Element<'_, Message> {
    toggler(state.route_all)
        .label("All system sound")
        .text_size(14)
        .size(18)
        .on_toggle(Message::RouteAllToggled)
        .into()
}

fn hint(words: &str) -> Element<'_, Message> {
    text(words).size(14).color(theme::MUTED).into()
}

fn controls(stage: &Stage) -> Element<'_, Message> {
    let id = stage.id;
    let items = match &stage.settings {
        Settings::Equaliser(bands) => {
            let index = stage.selected;
            let Some(&band) = bands.get(index) else {
                return hint("This equaliser has no bands");
            };
            let edit = move |band| Message::Edit(id, Edit::Band(index as u8, band));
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
        Settings::Compressor(now) => {
            let now = *now;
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
        Settings::Limiter(now) => {
            let now = *now;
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
    /// Show the demo tune although there is an engine.
    demo: bool,
    screenshot: Option<PathBuf>,
    scene: Scene,
}

const USAGE: &str = "usage: sluice [--demo] [--screenshot <file.png> [<scene>]]
       sluice engine [--detach]

  --demo        show the effects on a test tune; touches no sound
  --screenshot  run briefly, save the window, print frame times and exit;
                shows an engine that runs already, but does not start one
  engine        process sound without a window, until told to stop

Scenes: overview, equaliser, compressor, limiter, and with --demo also shut.";

fn options(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut args = args.peekable();
    let mut options = Options {
        demo: args.next_if(|arg| arg == "--demo").is_some() || !sluice_engine::SUPPORTED,
        ..Options::default()
    };
    match args.next().as_deref() {
        None => return Ok(options),
        Some("--screenshot") => {}
        Some(other) => return Err(format!("unknown argument: {other}")),
    }
    let screenshot = args.next().ok_or("--screenshot needs a file name")?;
    options.screenshot = Some(screenshot.into());
    options.scene = match args.next().as_deref() {
        None | Some("overview") => Scene::Overview,
        Some("equaliser") => Scene::Open(0),
        Some("compressor") => Scene::Open(1),
        Some("limiter") => Scene::Open(2),
        Some("shut") if options.demo => Scene::Shut,
        Some(other) => return Err(format!("unknown scene: {other}")),
    };
    match args.next() {
        None => Ok(options),
        Some(other) => Err(format!("unknown argument: {other}")),
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1).peekable();
    if args.next_if(|arg| arg == "engine").is_some() {
        return sluice_engine::main(args);
    }
    let options = match options(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let result = iced::application(move || App::new(options.clone()), App::update, App::view)
        .title("Sluice")
        .theme(|_: &App| theme::sluice())
        .subscription(|_| -> Subscription<Message> { window::frames().map(Message::Frame) })
        .antialiasing(true)
        .window(window::Settings {
            size: Size::new(1_280.0, 780.0),
            min_size: Some(Size::new(960.0, 520.0)),
            ..window::Settings::default()
        })
        .run();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> Options {
        Options {
            demo: true,
            ..Options::default()
        }
    }

    #[test]
    fn arguments() {
        let parse = |args: &[&str]| options(args.iter().map(ToString::to_string));
        let shot = |scene| {
            Ok(Options {
                screenshot: Some("a.png".into()),
                scene,
                ..demo()
            })
        };
        assert_eq!(parse(&["--demo"]), Ok(demo()));
        assert_eq!(parse(&[]).unwrap().demo, !sluice_engine::SUPPORTED);
        assert_eq!(
            parse(&["--demo", "--screenshot", "a.png"]),
            shot(Scene::Overview)
        );
        assert_eq!(
            parse(&["--demo", "--screenshot", "a.png", "limiter"]),
            shot(Scene::Open(2))
        );
        for wrong in [
            &["--screenshot"][..],
            &["--nope"],
            &["--screenshot", "a.png", "x"],
            &["--screenshot", "a.png", "limiter", "x"],
        ] {
            assert!(parse(wrong).is_err());
        }
    }

    #[test]
    fn devices_to_choose_from() {
        let output = |name: &str| sluice_protocol::Output {
            name: name.into(),
            description: name.to_uppercase(),
        };
        let mut state = State {
            model: sluice_protocol::Model::neutral(),
            output: None,
            outputs: vec![output("a"), output("b")],
            playing_on: Some("b".into()),
            route_all: false,
            health: Health::Ready,
            sample_rate: 48_000,
            latency: 0,
        };
        let names = |state: &State| {
            let (all, chosen) = choices(state);
            let all: Vec<_> = all.iter().map(ToString::to_string).collect();
            (all.join(", "), chosen.to_string())
        };
        let follow = "System output (B)".to_string();
        assert_eq!(names(&state), (format!("{follow}, A, B"), follow));
        state.output = Some("a".into());
        assert_eq!(names(&state), ("System output, A, B".into(), "A".into()));
        state.output = Some("c".into());
        let missing = "Not connected: c".to_string();
        assert_eq!(
            names(&state),
            (format!("System output, A, B, {missing}"), missing)
        );
    }

    #[test]
    fn escape_closes_the_menu_before_the_effect() {
        let mut app = App::new(demo());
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
