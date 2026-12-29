//! A PipeWire session for one test, and the programs in it.
//!
//! Nothing here can reach the sound of whoever runs the tests: programs only
//! get the private session's environment, and streams connect to its socket by
//! its full path.

mod streams;

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use sluice_protocol::client::{self, Sender};
use sluice_protocol::{Command as Ask, Event, Health, Meters, Model, State};

pub use streams::{Player, Recorder};

/// Longest wait for anything to happen. Generous, for slow test machines.
const PATIENCE: Duration = Duration::from_secs(15);

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "gave up waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Other sessions wait while one that counts every sample runs. With many
/// at once, a test machine may not keep up with cycles of a millisecond.
static MACHINE: RwLock<()> = RwLock::new(());

enum Share {
    Some {
        _guard: RwLockReadGuard<'static, ()>,
    },
    All {
        _guard: RwLockWriteGuard<'static, ()>,
    },
}

/// Killed at the end of the test, however that comes.
pub struct Process(pub Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Session {
    script: Child,
    /// The session ends when this closes, even if the test is killed.
    input: Option<ChildStdin>,
    env: Vec<(String, String)>,
    pub root: PathBuf,
    _share: Share,
}

impl Session {
    pub fn start() -> Self {
        // A test that failed leaves the lock poisoned, but nothing behind it.
        let guard = MACHINE.read().unwrap_or_else(|error| error.into_inner());
        Self::with(Share::Some { _guard: guard })
    }

    /// Starts a session while no other runs.
    pub fn start_alone() -> Self {
        let guard = MACHINE.write().unwrap_or_else(|error| error.into_inner());
        Self::with(Share::All { _guard: guard })
    }

    fn with(share: Share) -> Self {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/private-pipewire.sh");
        let mut script = Command::new(script)
            .args(["sh", "-c", "env -0; printf '\\0'; exec cat >/dev/null"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the private session should start");
        let input = script.stdin.take();
        let mut output = BufReader::new(script.stdout.take().unwrap());
        let mut env = Vec::new();
        loop {
            let mut entry = Vec::new();
            output.read_until(0, &mut entry).unwrap();
            assert_eq!(entry.pop(), Some(0), "the private session did not start");
            if entry.is_empty() {
                break;
            }
            let entry = String::from_utf8_lossy(&entry).into_owned();
            if let Some((name, value)) = entry.split_once('=') {
                env.push((name.into(), value.into()));
            }
        }
        let get = |name: &str| {
            let found = env.iter().find(|(other, _)| other == name);
            PathBuf::from(&found.unwrap_or_else(|| panic!("{name} should be set")).1)
        };
        let root = get("SLUICE_PRIVATE_SESSION");
        assert!(get("XDG_RUNTIME_DIR").starts_with(&root));
        assert!(get("PIPEWIRE_RUNTIME_DIR").starts_with(&root));
        Self {
            script,
            input,
            env,
            root,
            _share: share,
        }
    }

    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command.env_clear().envs(self.env.iter().cloned());
        command
    }

    pub fn run(&self, program: &str, args: &[&str]) -> String {
        let output = self.command(program).args(args).output();
        let output = output.unwrap_or_else(|error| panic!("{program}: {error}"));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The socket of the private server.
    fn remote(&self) -> String {
        self.root.join("run/pipewire-0").to_str().unwrap().into()
    }

    pub fn settings(&self) -> PathBuf {
        self.root.join("config/sluice/engine.json")
    }

    /// Forces the cycle length and the sample rate. 0 stops forcing.
    pub fn force(&self, quantum: u32, rate: u32) {
        for (key, value) in [("clock.force-quantum", quantum), ("clock.force-rate", rate)] {
            self.run(
                "pw-metadata",
                &["-n", "settings", "0", key, &value.to_string()],
            );
        }
    }

    /// The device in a key such as `default.audio.sink`.
    pub fn default(&self, key: &str) -> Option<String> {
        let output = self.run("pw-metadata", &["-n", "default", "0", key]);
        let (_, rest) = output.split_once("value:'")?;
        let value: serde_json::Value = serde_json::from_str(rest.split_once('\'')?.0).ok()?;
        Some(value["name"].as_str()?.into())
    }

    pub fn configure_default(&self, name: &str) {
        let value = serde_json::json!({ "name": name }).to_string();
        let key = "default.configured.audio.sink";
        self.run(
            "pw-metadata",
            &["-n", "default", "0", key, &value, "Spa:String:JSON"],
        );
        wait_until("the default changes", || {
            self.default("default.audio.sink").as_deref() == Some(name)
        });
    }

    fn dump(&self) -> Vec<serde_json::Value> {
        serde_json::from_str(&self.run("pw-dump", &[])).unwrap_or_default()
    }

    /// Version of the server, without the last part.
    pub fn version(&self) -> (u32, u32) {
        let dump = self.dump();
        let core = dump.iter().find(|object| object["id"] == 0).unwrap();
        let version = core["info"]["version"].as_str().unwrap();
        let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
        (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
    }

    pub fn node(&self, name: &str) -> Option<u64> {
        let dump = self.dump();
        let node = dump.iter().find(|object| {
            object["info"]["props"]["node.name"] == name
                && object["type"] == "PipeWire:Interface:Node"
        })?;
        node["id"].as_u64()
    }

    /// The nodes that a node plays to, by name.
    pub fn plays_on(&self, name: &str) -> Vec<String> {
        let dump = self.dump();
        let name_of = |id: &serde_json::Value| {
            let node = dump.iter().find(|object| object["id"] == *id)?;
            Some(node["info"]["props"]["node.name"].as_str()?.to_owned())
        };
        let mut names: Vec<String> = dump
            .iter()
            .filter(|object| object["type"] == "PipeWire:Interface:Link")
            .filter(|link| name_of(&link["info"]["output-node-id"]).as_deref() == Some(name))
            .filter_map(|link| name_of(&link["info"]["input-node-id"]))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    pub fn unplug(&self, device: &str) {
        let id = self.node(device).expect("the device should be there");
        self.run("pw-cli", &["destroy", &id.to_string()]);
        wait_until("the device goes away", || self.node(device).is_none());
    }

    pub fn plug_in(&self, device: &str, priority: u32) {
        let props = format!(
            "{{ factory.name=support.null-audio-sink node.name={device} \
             node.description=\"{device}\" media.class=Audio/Sink \
             audio.position=[ FL FR ] priority.session={priority} \
             priority.driver=25000 object.linger=true }}"
        );
        self.run("pw-cli", &["create-node", "adapter", &props]);
        wait_until("the device appears", || self.node(device).is_some());
    }

    /// Plays to a device, or to the default.
    pub fn play(&self, sound: Vec<[f32; 2]>, rate: u32, target: Option<&str>) -> Player {
        Player::start(&self.remote(), sound, rate, target)
    }

    /// Records what a device plays.
    pub fn record(&self, device: &str, rate: u32) -> Recorder {
        let recorder = Recorder::start(&self.remote(), device, rate);
        wait_until("recording starts", || recorder.len() > 0);
        recorder
    }

    pub fn socket(&self) -> PathBuf {
        self.root.join("run/sluice/engine.sock")
    }

    pub fn engine(&self) -> Engine {
        let mut command = self.command(env!("CARGO_BIN_EXE_sluice-engine"));
        let child = command.env("SLUICE_TIMING", "1").stderr(Stdio::piped());
        let mut child = child.spawn().expect("the engine should start");
        let mut errors = child.stderr.take().unwrap();
        let log = std::thread::spawn(move || {
            let mut log = String::new();
            let _ = errors.read_to_string(&mut log);
            log
        });
        Engine {
            child,
            log: Some(log),
        }
    }

    /// Connects to the engine once it listens, and waits until it is ready.
    pub fn client(&self) -> Client {
        let mut connected = None;
        wait_until("the engine listens", || {
            connected = client::connect(&self.socket()).ok();
            connected.is_some()
        });
        let (sender, mut receiver) = connected.unwrap();
        let (events, inbox) = channel();
        std::thread::spawn(move || {
            while let Ok(event) = receiver.receive() {
                if events.send(event).is_err() {
                    break;
                }
            }
        });
        let mut client = Client {
            sender,
            inbox,
            state: None,
            after: 0,
            meters: Vec::new(),
        };
        client.wait_for("the engine is ready", |state| {
            state.health == Health::Ready && state.playing_on.is_some()
        });
        client
    }

    /// Starts an engine and connects to it.
    pub fn engine_and_client(&self) -> (Engine, Client) {
        let engine = self.engine();
        let client = self.client();
        (engine, client)
    }

    /// Starts one of them again.
    pub fn start_server(&self, name: &str) -> Process {
        let mut command = self.command(name);
        command
            .env("PIPEWIRE_CONFIG_DIR", self.root.join("config/pipewire"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Process(command.spawn().unwrap())
    }

    /// Kills one of the session's own servers.
    pub fn kill_server(&self, name: &str) {
        let pid = std::fs::read_to_string(self.root.join(format!("{name}.pid"))).unwrap();
        self.run("kill", &["-9", pid.trim()]);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.script.wait();
    }
}

pub struct Engine {
    child: Child,
    log: Option<std::thread::JoinHandle<String>>,
}

impl Engine {
    pub fn signal(&self, signal: &str) {
        let pid = self.child.id().to_string();
        let status = Command::new("kill").args([signal, &pid]).status();
        assert!(status.is_ok_and(|status| status.success()));
    }

    /// Waits for it to end. Returns whether it ended well, and what it printed.
    pub fn finish(mut self) -> (bool, String) {
        let mut status = None;
        wait_until("the engine ends", || {
            status = self.child.try_wait().unwrap();
            status.is_some()
        });
        let log = self.log.take().unwrap().join().unwrap();
        eprintln!("{log}");
        (status.unwrap().success(), log)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What the interface would be.
pub struct Client {
    pub sender: Sender,
    inbox: Receiver<Event>,
    state: Option<State>,
    after: u32,
    pub meters: Vec<Meters>,
}

impl Client {
    pub fn state(&self) -> &State {
        self.state.as_ref().expect("the engine sent its state")
    }

    pub fn model(&self) -> &Model {
        &self.state().model
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::State { after, state } => {
                self.after = after;
                self.state = Some(state);
            }
            Event::Meters(meters) => self.meters.push(meters),
            Event::Stopping => {}
        }
    }

    pub fn wait_for(&mut self, what: &str, done: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !self.state.as_ref().is_some_and(&done) {
            match self.inbox.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => self.take(event),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => panic!("the engine left: {what}"),
            }
            assert!(
                Instant::now() < deadline,
                "gave up waiting: {what}; state: {:?}",
                self.state
            );
        }
    }

    /// Sends a command, and waits until the engine has dealt with it.
    pub fn ask(&mut self, command: Ask) {
        let number = self.sender.send(command).unwrap();
        let deadline = Instant::now() + PATIENCE;
        while self.after < number {
            assert!(Instant::now() < deadline, "the engine does not answer");
            if let Ok(event) = self.inbox.recv_timeout(Duration::from_millis(100)) {
                self.take(event);
            }
        }
    }

    /// Takes in everything that arrives for a while.
    pub fn listen(&mut self, time: Duration) {
        let deadline = Instant::now() + time;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            if let Ok(event) = self.inbox.recv_timeout(left) {
                self.take(event);
            }
        }
    }
}
