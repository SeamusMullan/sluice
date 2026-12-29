//! The connection to the engine, on threads of its own so that nothing here can
//! hold up the picture.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sluice_protocol::{Command, Meters, State};

use crate::playout::Playout;
use crate::rack::Rack;

/// Meters kept for a window that is not being drawn. About a second's worth.
const MOST_METERS: usize = 128;

/// How things stand between the interface and the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    Connected,
    /// It was asked to stop, or never started.
    Off,
    /// It ended without being asked to.
    Lost,
    Failed(String),
    /// The one that runs belongs to another version of Sluice.
    WrongVersion,
}

/// What to do if no engine runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Now,
    /// Wait for someone else to start it.
    Wait,
    /// End the one that runs first.
    Again,
}

/// What has arrived since the last picture. Only the newest state counts.
#[derive(Default)]
struct Mailbox {
    commands: Option<mpsc::Sender<Command>>,
    state: Option<(u32, State)>,
    meters: VecDeque<Meters>,
    end: Option<Status>,
}

#[derive(Default)]
struct Shared {
    mailbox: Mutex<Mailbox>,
    cancelled: AtomicBool,
}

impl Shared {
    fn mailbox(&self) -> MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self, status: Status) {
        self.mailbox().end = Some(status);
    }
}

/// The engine, seen from the interface.
pub struct Link {
    pub status: Status,
    /// The last the engine said, even if it has gone since.
    pub state: Option<State>,
    shared: Arc<Shared>,
    commands: Option<mpsc::Sender<Command>>,
    /// Commands sent on this connection. The engine counts along.
    sent: u32,
    playout: Playout,
}

impl Link {
    pub fn open(start: Start) -> Self {
        let mut link = Self {
            status: match start {
                Start::Wait => Status::Off,
                Start::Now | Start::Again => Status::Starting,
            },
            state: None,
            shared: Arc::default(),
            commands: None,
            sent: 0,
            playout: Playout::default(),
        };
        link.connect(start);
        link
    }

    fn connect(&mut self, start: Start) {
        self.shared.cancelled.store(true, Relaxed);
        self.shared = Arc::default();
        self.commands = None;
        self.sent = 0;
        let shared = self.shared.clone();
        let thread = std::thread::Builder::new().name("engine-link".into());
        if let Err(error) = thread.spawn(move || connection::run(&shared, start)) {
            self.shared.end(Status::Failed(error.to_string()));
        }
    }

    pub fn start(&mut self) {
        let start = if self.status == Status::WrongVersion {
            Start::Again
        } else {
            Start::Now
        };
        self.status = Status::Starting;
        self.connect(start);
    }

    pub fn send(&mut self, command: Command) {
        if let Some(commands) = &self.commands
            && commands.send(command).is_ok()
        {
            self.sent = self.sent.wrapping_add(1);
        }
    }

    /// Takes in what has arrived, and shows it.
    pub fn advance(&mut self, dt: f32, rack: &mut Rack) {
        let news = std::mem::take(&mut *self.shared.mailbox());
        if let Some(commands) = news.commands {
            self.commands = Some(commands);
            self.send(Command::Meters(true));
        }
        if let Some((after, state)) = news.state {
            // Until the engine has caught up, what is on screen is newer.
            if after == self.sent || self.status != Status::Connected {
                rack.show(&state.model);
            }
            self.status = Status::Connected;
            self.state = Some(state);
        }
        self.playout.advance(dt, news.meters.into_iter(), rack);
        if let Some(status) = news.end {
            self.status = status;
            // Someone may start it elsewhere.
            self.connect(Start::Wait);
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Relaxed);
    }
}

#[cfg(unix)]
mod connection {
    use std::fs::{self, File};
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command as Program, Stdio};
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use sluice_protocol::client::{self, Refusal};
    use sluice_protocol::{Event, socket};

    use super::{MOST_METERS, Shared, Start, Status};

    /// Longest wait for an engine to start or to end.
    const PATIENCE: Duration = Duration::from_secs(8);

    pub fn run(shared: &Shared, start: Start) {
        let result = match socket::path() {
            Ok(path) => connect(shared, start, &path),
            Err(error) => Err(Status::Failed(error.to_string())),
        };
        match result {
            Ok(Some((sender, receiver))) => shared.end(talk(shared, sender, receiver)),
            Ok(None) => {}
            Err(status) => shared.end(status),
        }
    }

    type Connection = (client::Sender, client::Receiver);

    /// `Ok(None)` if nobody is interested any more.
    fn connect(shared: &Shared, start: Start, path: &Path) -> Result<Option<Connection>, Status> {
        if start == Start::Again {
            let _ = client::stop(path);
            let deadline = Instant::now() + PATIENCE;
            while !matches!(client::connect(path), Err(Refusal::NotRunning)) {
                if Instant::now() > deadline {
                    return Err(Status::Failed("The old engine does not stop.".into()));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if start == Start::Wait {
            // Whatever ended the last one may still be going on.
            std::thread::sleep(Duration::from_secs(1));
        }
        let mut engine: Option<Child> = None;
        let deadline = Instant::now() + PATIENCE;
        while !shared.cancelled.load(Relaxed) {
            // Before trying to connect, so that nothing slips in between.
            let ended = engine
                .as_mut()
                .is_some_and(|engine| matches!(engine.try_wait(), Ok(Some(_))));
            match client::connect(path) {
                Ok(connection) => {
                    if let Some(mut engine) = engine {
                        // Someone has to notice when it ends.
                        std::thread::spawn(move || engine.wait());
                    }
                    return Ok(Some(connection));
                }
                Err(Refusal::WrongVersion(_)) => return Err(Status::WrongVersion),
                Err(_) if start == Start::Wait => {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
                Err(_) if ended => return Err(Status::Failed(last_words())),
                Err(Refusal::NotRunning) => {
                    if engine.is_none() {
                        engine = Some(launch().map_err(|error| Status::Failed(error.to_string()))?);
                    }
                }
                Err(Refusal::Failed(error)) => return Err(Status::Failed(error.to_string())),
            }
            if Instant::now() > deadline {
                return Err(Status::Failed("The engine does not answer.".into()));
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(None)
    }

    fn talk(shared: &Shared, mut sender: client::Sender, mut receiver: client::Receiver) -> Status {
        let (commands, inbox) = mpsc::channel();
        // Ends when the interface drops its side, and closes the connection.
        std::thread::spawn(move || {
            while let Ok(command) = inbox.recv() {
                if sender.send(command).is_err() {
                    break;
                }
            }
        });
        shared.mailbox().commands = Some(commands);
        while let Ok(event) = receiver.receive() {
            match event {
                Event::State { after, state } => shared.mailbox().state = Some((after, state)),
                Event::Meters(meters) => {
                    let mut mailbox = shared.mailbox();
                    if mailbox.meters.len() == MOST_METERS {
                        mailbox.meters.pop_front();
                    }
                    mailbox.meters.push_back(meters);
                }
                Event::Stopping => return Status::Off,
            }
        }
        Status::Lost
    }

    /// Where the engine's messages go when nobody sees its terminal.
    fn log_path() -> Option<PathBuf> {
        let variable = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let folder = variable("XDG_STATE_HOME")
            .or_else(|| variable("HOME").map(|home| home.join(".local/state")))?;
        Some(folder.join("sluice/engine.log"))
    }

    /// Starts this same program as an engine that outlives the interface.
    fn launch() -> io::Result<Child> {
        let log = log_path().and_then(|path| {
            fs::create_dir_all(path.parent()?).ok()?;
            File::create(path).ok()
        });
        Program::new(std::env::current_exe()?)
            .args(["engine", "--detach"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log.map_or_else(Stdio::null, Stdio::from))
            .spawn()
    }

    /// Why the engine ended, as far as it said.
    fn last_words() -> String {
        let log = log_path().and_then(|path| fs::read_to_string(path).ok());
        let line = log.as_ref().and_then(|log| {
            let mut lines = log.lines().rev();
            lines.find(|line| !line.trim().is_empty())
        });
        line.map_or("It ended without a word.", |line| {
            line.trim_start_matches("sluice engine: ")
        })
        .into()
    }
}

#[cfg(not(unix))]
mod connection {
    use super::{Shared, Start, Status};

    pub fn run(shared: &Shared, _start: Start) {
        shared.end(Status::Failed(
            "There is no audio engine for this system yet.".into(),
        ));
    }
}
