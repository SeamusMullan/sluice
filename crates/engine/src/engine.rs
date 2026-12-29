//! The engine's main thread. It owns all settings, and is the only one that
//! talks to the audio thread, the sound server and the clients.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use sluice_dsp::{Kind, StageId, Tap};
use sluice_platform::{Backend, Controls, Report, Reporter, Request, Target};
use sluice_protocol::{Command, Event, Health, Meters, Model, Outcome, Output, State, wire};

use crate::routing::Routing;
use crate::server::{ClientId, Note, Outbox, Sent, Server};
use crate::store::{Saved, Store};

/// How often clients get meters. Finer than any screen, so motion stays smooth.
const METER_INTERVAL: Duration = Duration::from_millis(8);
/// How often to look after things that could not be done at once.
const CHORE_INTERVAL: Duration = Duration::from_millis(100);
/// How often to free what the audio thread has finished with.
const COLLECT_INTERVAL: Duration = Duration::from_secs(1);
/// Settings are saved this long after the first change, not on every movement.
const SAVE_AFTER: Duration = Duration::from_millis(500);
/// Longest wait for the sound server to say goodbye.
const FAREWELL: Duration = Duration::from_secs(3);

const USUAL_RATE: u32 = 48_000;

enum Input {
    Report(Report),
    Client(Note),
    Signal,
}

impl From<Note> for Input {
    fn from(note: Note) -> Self {
        Self::Client(note)
    }
}

#[cfg(target_os = "linux")]
fn backend(report: Reporter) -> io::Result<Box<dyn Backend>> {
    sluice_pipewire::start(report)
}

#[cfg(not(target_os = "linux"))]
fn backend(_report: Reporter) -> io::Result<Box<dyn Backend>> {
    Err(io::Error::other(
        "there is no audio engine for this system yet",
    ))
}

/// Runs until asked to stop.
pub fn run() -> io::Result<()> {
    let server = Server::bind()?;
    let (sender, inputs) = channel();
    watch_signals(sender.clone())?;
    let store = Store::open()?;
    let reports = sender.clone();
    let backend = backend(Box::new(move |report| {
        let _ = reports.send(Input::Report(report));
    }))?;
    let mut engine = Engine::new(store.load(), store, backend);
    engine.tell_target();
    server.listen(sender)?;
    engine.run(&inputs);
    Ok(())
}

fn watch_signals(inputs: Sender<Input>) -> io::Result<()> {
    let mut signals = Signals::new([SIGTERM, SIGINT, SIGHUP])?;
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            for _ in signals.forever() {
                let _ = inputs.send(Input::Signal);
            }
        })?;
    Ok(())
}

struct Client {
    outbox: Outbox,
    /// The last request dealt with.
    after: u32,
    meters: bool,
    /// Has not been sent the newest state.
    behind: bool,
}

struct Engine {
    model: Model,
    output: Option<String>,
    routing: Routing,
    store: Store,
    backend: Box<dyn Backend>,
    /// The way to the audio thread, while there is one.
    controls: Option<Controls>,
    /// The audio thread missed a change and needs a whole new chain.
    chain_due: bool,
    /// Which effects are in the chains that taps may still come from.
    tags: VecDeque<(u32, Vec<StageId>)>,
    next_tag: u32,

    outputs: Vec<Output>,
    playing_on: Option<String>,
    health: Health,
    sample_rate: u32,
    /// Delay of the newest chain, in frames.
    latency: u32,

    clients: BTreeMap<ClientId, Client>,
    /// Something changed that clients can see.
    changed: bool,
    save_at: Option<Instant>,
    /// Set once asked to stop: when to end even if the backend has not.
    ending: Option<Instant>,
}

impl Engine {
    fn new(saved: Saved, store: Store, backend: Box<dyn Backend>) -> Self {
        Self {
            model: saved.model,
            output: saved.output,
            routing: Routing::new(saved.route_all, saved.default_before),
            store,
            backend,
            controls: None,
            chain_due: false,
            tags: VecDeque::new(),
            next_tag: 0,
            outputs: Vec::new(),
            playing_on: None,
            health: Health::Starting,
            sample_rate: USUAL_RATE,
            latency: 0,
            clients: BTreeMap::new(),
            changed: false,
            save_at: None,
            ending: None,
        }
    }

    fn run(&mut self, inputs: &Receiver<Input>) {
        let mut next_meters = Instant::now();
        loop {
            let first = match self.next_wake(next_meters) {
                Some(wake) => {
                    match inputs.recv_timeout(wake.saturating_duration_since(Instant::now())) {
                        Ok(input) => Some(input),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match inputs.recv() {
                    Ok(input) => Some(input),
                    Err(_) => return,
                },
            };
            // Take in everything that is waiting, and answer it as a whole.
            for input in first.into_iter().chain(inputs.try_iter()) {
                match input {
                    Input::Report(Report::Stopped) => {
                        self.save();
                        self.say_goodbye();
                        return;
                    }
                    Input::Report(report) => self.report(report),
                    Input::Client(note) => self.client(note),
                    Input::Signal if self.ending.is_some() => return,
                    Input::Signal => self.end(),
                }
            }

            let now = Instant::now();
            if self.ending.is_some_and(|deadline| now >= deadline) {
                return;
            }
            if self.save_at.is_some_and(|at| now >= at) {
                self.save();
            }
            if self.chain_due {
                self.send_chain();
            }
            if let Some(controls) = &mut self.controls {
                controls.collect();
            }
            if now >= next_meters {
                next_meters = now + METER_INTERVAL;
                self.send_meters();
            }
            self.send_state();
        }
    }

    /// When there is something to do even if nothing happens.
    fn next_wake(&self, next_meters: Instant) -> Option<Instant> {
        let chores = self.chain_due || self.clients.values().any(|client| client.behind);
        // Nothing comes back while no sound plays, so there is no hurry.
        let collect = self.controls.as_ref().is_some_and(Controls::is_busy);
        [
            self.is_metering().then_some(next_meters),
            chores.then(|| Instant::now() + CHORE_INTERVAL),
            collect.then(|| Instant::now() + COLLECT_INTERVAL),
            self.save_at,
            self.ending,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn end(&mut self) {
        if self.ending.is_some() {
            return;
        }
        self.ending = Some(Instant::now() + FAREWELL);
        self.save();
        if let Some(device) = self.routing.leave() {
            self.backend.request(Request::SetDefault(device));
        }
        self.backend.request(Request::Stop);
    }

    fn say_goodbye(&mut self) {
        if let Ok(message) = wire::encode_event(&Event::Stopping) {
            let message = Arc::new(message);
            for client in self.clients.values() {
                client.outbox.send(&message);
            }
        }
        // Lets the writers finish before the process ends under them.
        self.clients.clear();
        std::thread::sleep(Duration::from_millis(50));
        self.print_timing();
    }

    fn print_timing(&self) {
        if let Some(timing) = self.controls.as_ref().and_then(Controls::timing) {
            eprintln!("sluice engine: audio thread: {timing}");
        }
    }

    // The sound server.

    fn report(&mut self, report: Report) {
        self.changed = true;
        match report {
            Report::NeedsAudio => {
                self.print_timing();
                let timed = std::env::var_os("SLUICE_TIMING").is_some();
                let (controls, audio) = Controls::new(self.tagged_chain(), timed);
                controls.set_metering(self.is_metering());
                self.controls = Some(controls);
                self.chain_due = false;
                self.backend.request(Request::Audio(Box::new(audio)));
                self.backend.request(Request::Latency(self.latency));
                self.health = Health::Ready;
            }
            Report::Unavailable(reason) => {
                eprintln!("sluice engine: {reason}");
                self.print_timing();
                self.controls = None;
                self.outputs.clear();
                self.playing_on = None;
                self.health = Health::Unavailable(reason);
            }
            Report::SampleRate(rate) => {
                if rate != self.sample_rate {
                    self.sample_rate = rate;
                    self.send_chain();
                }
            }
            Report::Outputs(outputs) => self.outputs = outputs,
            Report::PlayingOn(name) => self.playing_on = name,
            Report::Default { name, first } => {
                let was = (self.routing.on, self.routing.before.clone());
                let device = self.routing.heard(name, first);
                if was != (self.routing.on, self.routing.before.clone()) {
                    self.save_soon();
                }
                self.set_default(device);
            }
            Report::Stopped => {}
        }
    }

    /// Changes the system's default device, if there is anything to change.
    fn set_default(&mut self, device: Option<Option<String>>) {
        // Tell first where to play, so that sound never goes round in circles.
        self.tell_target();
        if let Some(device) = device {
            // Written down first: if the engine crashes right after, the next
            // one still knows which device to go back to.
            self.save();
            self.backend.request(Request::SetDefault(device));
        }
    }

    fn tell_target(&self) {
        self.backend.request(Request::PlayOn(Target {
            chosen: self.output.clone(),
            before: self.routing.before.clone(),
        }));
    }

    // The audio thread.

    fn tagged_chain(&mut self) -> Box<sluice_dsp::Chain> {
        let mut chain = self.model.chain(self.sample_rate as f32);
        self.latency = chain.latency() as u32;
        chain.tag = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1);
        self.tags.push_back((chain.tag, chain.ids().collect()));
        // More than can be on their way at once.
        if self.tags.len() > 64 {
            self.tags.pop_front();
        }
        chain
    }

    fn send_chain(&mut self) {
        let chain = self.tagged_chain();
        self.chain_due = match &mut self.controls {
            Some(controls) => !controls.swap(chain),
            // The next audio thread starts with the newest chain anyway.
            None => false,
        };
        self.backend.request(Request::Latency(self.latency));
    }

    // Clients.

    fn client(&mut self, note: Note) {
        match note {
            Note::Joined(id, outbox) => {
                self.clients.insert(
                    id,
                    Client {
                        outbox,
                        after: 0,
                        meters: false,
                        behind: true,
                    },
                );
            }
            Note::Left(id) => self.forget(id),
            Note::Stop => self.end(),
            Note::Request(id, request) => {
                if let Some(client) = self.clients.get_mut(&id) {
                    client.after = request.number;
                    client.behind = true;
                    self.command(id, &request.command);
                }
            }
        }
    }

    fn forget(&mut self, id: ClientId) {
        self.clients.remove(&id);
        self.update_metering();
    }

    fn is_metering(&self) -> bool {
        self.controls.is_some() && self.clients.values().any(|client| client.meters)
    }

    fn update_metering(&mut self) {
        let on = self.is_metering();
        if let Some(controls) = &mut self.controls {
            controls.set_metering(on);
            if !on {
                while controls.tap().is_some() {}
            }
        }
    }

    fn command(&mut self, id: ClientId, command: &Command) {
        match self.model.apply(command) {
            Outcome::Nothing => {}
            Outcome::Change(change) => {
                if let Some(controls) = &mut self.controls {
                    self.chain_due |= !controls.change(change);
                }
                self.changed = true;
                self.save_soon();
            }
            Outcome::Rebuild => {
                self.send_chain();
                self.changed = true;
                self.save_soon();
            }
        }
        match command {
            Command::Output(name) => {
                self.output.clone_from(name);
                self.tell_target();
                self.changed = true;
                self.save_soon();
            }
            Command::RouteAll(on) => {
                let device = self.routing.switch(*on);
                self.set_default(device);
                self.changed = true;
                self.save_soon();
            }
            Command::Meters(on) => {
                if let Some(client) = self.clients.get_mut(&id) {
                    client.meters = *on;
                }
                self.update_metering();
            }
            Command::Stop => self.end(),
            _ => {}
        }
    }

    fn state(&self) -> State {
        State {
            model: self.model.clone(),
            output: self.output.clone(),
            outputs: self.outputs.clone(),
            playing_on: self.playing_on.clone(),
            route_all: self.routing.on,
            health: self.health.clone(),
            sample_rate: self.sample_rate,
            latency: self.latency,
        }
    }

    /// Sends the state to every client that does not have the newest.
    fn send_state(&mut self) {
        if std::mem::take(&mut self.changed) {
            for client in self.clients.values_mut() {
                client.behind = true;
            }
        }
        if self.clients.values().all(|client| !client.behind) {
            return;
        }
        let state = self.state();
        self.clients.retain(|_, client| {
            if !client.behind {
                return true;
            }
            let event = Event::State {
                after: client.after,
                state: state.clone(),
            };
            let Ok(message) = wire::encode_event(&event) else {
                return false;
            };
            let sent = client.outbox.send(&Arc::new(message));
            client.behind = sent == Sent::Full;
            sent != Sent::Gone
        });
    }

    fn send_meters(&mut self) {
        let Some(controls) = &mut self.controls else {
            return;
        };
        let mut batch = Vec::new();
        while let Some(tap) = controls.tap() {
            batch.push(tap);
        }
        // Taps from before and after a change to the chain go separately.
        for taps in batch.chunk_by(|a, b| a.chain == b.chain) {
            let Some(meters) = meters(taps, &self.model, &self.tags, self.sample_rate) else {
                continue;
            };
            let Ok(message) = wire::encode_event(&Event::Meters(meters)) else {
                continue;
            };
            let message = Arc::new(message);
            for client in self.clients.values().filter(|client| client.meters) {
                // A client that is behind misses some. The next will do.
                client.outbox.send(&message);
            }
        }
    }

    // Settings.

    fn save_soon(&mut self) {
        self.save_at
            .get_or_insert_with(|| Instant::now() + SAVE_AFTER);
    }

    fn save(&mut self) {
        self.save_at = None;
        let mut saved = Saved::new(self.model.clone());
        saved.output.clone_from(&self.output);
        saved.route_all = self.routing.on;
        saved.default_before.clone_from(&self.routing.before);
        if let Err(error) = self.store.save(&saved) {
            eprintln!("sluice engine: could not save the settings: {error}");
        }
    }
}

/// Packs taps from one chain for sending. Only equalisers show a spectrum, so
/// the sound itself is only sent on both sides of those.
fn meters(
    taps: &[Tap],
    model: &Model,
    tags: &VecDeque<(u32, Vec<StageId>)>,
    sample_rate: u32,
) -> Option<Meters> {
    let tag = taps.first()?.chain;
    let (_, stages) = tags.iter().find(|(other, _)| *other == tag)?;
    let mut heard = 0u16;
    for (index, id) in stages.iter().enumerate() {
        let stage = model.stages.iter().find(|stage| stage.id == *id);
        if stage.is_some_and(|stage| stage.settings.kind() == Kind::Equaliser) {
            heard |= 0b11 << index;
        }
    }
    let count = stages.len();
    let points = (0..=count).filter(|point| heard & (1 << point) != 0);
    Some(Meters {
        sample_rate,
        stages: stages.clone(),
        heard,
        peaks: taps
            .iter()
            .flat_map(|t| t.peaks[..=count].iter().copied())
            .collect(),
        reductions: taps
            .iter()
            .flat_map(|t| t.reductions[..count].iter().copied())
            .collect(),
        sound: taps
            .iter()
            .flat_map(|tap| points.clone().flat_map(|point| tap.mono[point]))
            .collect(),
    })
}
