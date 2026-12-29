//! The connection to PipeWire, and everything that happens on it apart from
//! the sound itself.
//!
//! PipeWire calls back at awkward moments, for instance while it is still
//! creating something. So callbacks only leave a [`Note`], and the notes are
//! dealt with one at a time between iterations of the loop.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::context::ContextRc;
use pw::core::CoreRc;
use pw::loop_::Timeout;
use pw::main_loop::MainLoopRc;
use pw::metadata::{Metadata, MetadataListener};
use pw::node::{Node as NodeProxy, NodeListener};
use pw::properties::PropertiesBox;
use pw::registry::{GlobalObject, RegistryRc};
use pw::spa::utils::Direction;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;
use sluice_platform::{Report, Reporter, Request, Target};
use sluice_protocol::Output;

use crate::graph::{Aim, Class, Graph, Node};
use crate::params::Latency;
use crate::streams::Streams;

/// How often to try again without a server.
const RETRY: Duration = Duration::from_secs(1);
/// Longest wait for programs to move away before Sluice's output disappears.
const FAREWELL: Duration = Duration::from_millis(1_500);
/// How long programs get to move, once Sluice is no longer the default.
const MOVING: Duration = Duration::from_millis(400);

/// How long the session manager gets to act on a new choice of device.
const CATCHING_UP: Duration = Duration::from_millis(300);

const EFFECTIVE: &str = "default.audio.sink";
const CONFIGURED: &str = "default.configured.audio.sink";
const TARGET: &str = "target.object";
const JSON: &str = "Spa:String:JSON";
const EPIPE: i32 = 32;

/// Something that happened.
pub enum Note {
    Request(Request),
    Appeared(GlobalObject<PropertiesBox>),
    Removed(u32),
    /// A node said more about itself.
    Described(u32, Node),
    Property {
        subject: u32,
        key: Option<String>,
        value: Option<String>,
    },
    /// Everything asked for before this sync has arrived.
    Synced(i32),
    SampleRate(u32),
    Latency(Latency),
    StreamChanged,
    StreamFailed(String),
    Lost(String),
}

#[derive(Clone)]
pub struct Notes(pub(crate) Rc<RefCell<VecDeque<Note>>>);

/// Ends when asked to; until then it reconnects whenever the server is lost.
pub struct Server<'a> {
    notes: Notes,
    report: &'a Reporter,
    session: Option<Session>,
    target: Target,
    latency: u32,
    /// The last problem reported, to report each only once.
    problem: Option<String>,
    /// Set once asked to stop.
    leaving: Option<Leaving>,
}

struct Leaving {
    deadline: Instant,
    /// When Sluice stopped being the default.
    moved: Option<Instant>,
}

struct BoundMetadata {
    id: u32,
    metadata: Metadata,
    _listener: MetadataListener,
    /// The sync after which its first properties have arrived.
    sync: i32,
    ready: bool,
}

/// Sluice being the default although nobody chose it.
#[derive(Clone, Copy, PartialEq)]
enum Accident {
    None,
    /// Seen, but the session manager may only be a little behind.
    Suspected(Instant),
    /// Dealt with. If that did not help, trying again would not either.
    Corrected,
}

struct Session {
    // Dropped from top to bottom: whatever uses the connection goes first.
    streams: Option<Streams>,
    default: Option<BoundMetadata>,
    nodes: BTreeMap<u32, (NodeProxy, NodeListener)>,
    _registry_listener: pw::registry::Listener,
    registry: RegistryRc,
    _core_listener: pw::core::Listener,
    core: CoreRc,
    _context: ContextRc,

    graph: Graph,
    configured: Option<String>,
    first_sync: i32,
    /// Audio has been asked for.
    asked: bool,
    /// What the session manager was last told.
    aimed: Option<Option<String>>,
    accident: Accident,
    /// The way from here to the device, and from programs to here.
    latencies: [Option<Latency>; 2],
    outputs: Option<Vec<Output>>,
    playing_on: Option<Option<String>>,
    sample_rate: u32,
}

impl<'a> Server<'a> {
    pub fn run(
        requests: pw::channel::Receiver<Request>,
        report: &'a Reporter,
    ) -> Result<(), pw::Error> {
        pw::init();
        let main_loop = MainLoopRc::new(None)?;
        let notes = Notes::new();
        let asked = notes.clone();
        let _requests = requests.attach(main_loop.loop_(), move |request| {
            asked.push(Note::Request(request));
        });
        let mut server = Self {
            notes,
            report,
            session: None,
            target: Target::default(),
            latency: 0,
            problem: None,
            leaving: None,
        };

        let mut next_try = Instant::now();
        loop {
            if server.session.is_none() && Instant::now() >= next_try {
                next_try = Instant::now() + RETRY;
                match Session::new(&main_loop, &server.notes) {
                    Ok(session) => server.session = Some(session),
                    Err(_) => server.trouble("PipeWire is not running".into()),
                }
            }
            let timeout = match (&server.leaving, &server.session) {
                (Some(_), _) => Timeout::Finite(Duration::from_millis(20)),
                (None, Some(session)) if matches!(session.accident, Accident::Suspected(_)) => {
                    Timeout::Finite(CATCHING_UP)
                }
                (None, None) => Timeout::Finite(RETRY),
                (None, Some(_)) => Timeout::Infinite,
            };
            main_loop.loop_().iterate(timeout);
            while let Some(note) = server.notes.pop() {
                server.handle(note);
            }
            if let Some(session) = &mut server.session {
                session.settle(&server.target, server.report);
            }
            if server.may_leave() {
                return Ok(());
            }
        }
    }

    fn trouble(&mut self, problem: String) {
        if self.problem.as_ref() != Some(&problem) {
            (self.report)(Report::Unavailable(problem.clone()));
            self.problem = Some(problem);
        }
    }

    /// Whether every program has had its chance to move to another device.
    /// Media players pause if their device disappears under them.
    fn may_leave(&mut self) -> bool {
        let Some(leaving) = &mut self.leaving else {
            return false;
        };
        let Some(session) = &self.session else {
            return true;
        };
        let now = Instant::now();
        if session.graph.is_default() && session.default.is_some() {
            leaving.moved = None;
        } else {
            let moved = *leaving.moved.get_or_insert(now);
            if !session.graph.is_in_use() || now >= moved + MOVING {
                return true;
            }
        }
        now >= leaving.deadline
    }

    fn handle(&mut self, note: Note) {
        match note {
            Note::Request(Request::Stop) => {
                self.leaving.get_or_insert(Leaving {
                    deadline: Instant::now() + FAREWELL,
                    moved: None,
                });
                return;
            }
            Note::Request(Request::PlayOn(target)) => {
                self.target = target;
                return;
            }
            Note::Request(Request::Latency(frames)) => self.latency = frames,
            Note::Lost(reason) => {
                self.session = None;
                self.trouble(format!("Lost the connection to PipeWire: {reason}"));
                return;
            }
            Note::StreamFailed(reason) => {
                self.session = None;
                self.trouble(format!("PipeWire refused Sluice's streams: {reason}"));
                return;
            }
            _ => {}
        }
        // Notes from a connection that has ended mean nothing.
        let Some(session) = &mut self.session else {
            return;
        };
        match note {
            Note::Request(Request::Audio(audio)) => {
                match Streams::new(&session.core, *audio, &self.notes) {
                    Ok(streams) => {
                        session.streams = Some(streams);
                        self.problem = None;
                    }
                    Err(error) => {
                        self.session = None;
                        self.trouble(format!("PipeWire refused Sluice's streams: {error}"));
                    }
                }
            }
            Note::Request(Request::SetDefault(name)) => session.set_default(name.as_deref()),
            Note::Request(Request::Latency(_)) => session.pass_on_latency(self.latency),
            Note::Latency(latency) => {
                let slot = usize::from(latency.direction == Direction::Output);
                // Older versions of PipeWire repeat it after every report.
                // Answering those would never end.
                if session.latencies[slot].as_ref() != Some(&latency) {
                    session.latencies[slot] = Some(latency);
                    session.pass_on_latency(self.latency);
                }
            }
            Note::Appeared(object) => session.appeared(&object, &self.notes),
            Note::Removed(id) => {
                session.graph.remove(id);
                session.nodes.remove(&id);
                if session.default.as_ref().is_some_and(|bound| bound.id == id) {
                    // The session manager has gone. A new one starts afresh.
                    session.default = None;
                    session.aimed = None;
                    session.configured = None;
                    session.graph.set_default(None);
                }
            }
            Note::Described(id, node) => {
                session.graph.nodes.insert(id, node);
            }
            Note::Property {
                subject: 0,
                key,
                value,
            } => session.property(key.as_deref(), value.as_deref(), self.report),
            Note::SampleRate(rate) if session.sample_rate != rate => {
                session.sample_rate = rate;
                (self.report)(Report::SampleRate(rate));
            }
            Note::Synced(sync) => session.synced(sync, self.report),
            _ => {}
        }
    }
}

impl Session {
    fn new(main_loop: &MainLoopRc, notes: &Notes) -> Result<Self, pw::Error> {
        let context = ContextRc::new(main_loop, None)?;
        let core = context.connect_rc(None)?;
        let (failed, synced) = (notes.clone(), notes.clone());
        let core_listener = core
            .add_listener_local()
            .error(move |id, _, result, message| {
                // Errors about single objects are harmless: they went away
                // just as we asked about them.
                if id == pw::core::PW_ID_CORE && result == -EPIPE {
                    failed.push(Note::Lost(message.into()));
                }
            })
            .done(move |id, seq| {
                if id == pw::core::PW_ID_CORE {
                    synced.push(Note::Synced(seq.seq()));
                }
            })
            .register();
        let registry = core.get_registry_rc()?;
        let (appeared, removed) = (notes.clone(), notes.clone());
        let registry_listener = registry
            .add_listener_local()
            .global(move |object| {
                if matches!(
                    object.type_,
                    ObjectType::Node | ObjectType::Link | ObjectType::Metadata
                ) {
                    appeared.push(Note::Appeared(object.to_owned()));
                }
            })
            .global_remove(move |id| removed.push(Note::Removed(id)))
            .register();
        let first_sync = core.sync(0)?.seq();
        Ok(Self {
            streams: None,
            default: None,
            nodes: BTreeMap::new(),
            _registry_listener: registry_listener,
            registry,
            _core_listener: core_listener,
            core,
            _context: context,
            graph: Graph::default(),
            configured: None,
            first_sync,
            asked: false,
            aimed: None,
            accident: Accident::None,
            latencies: [None, None],
            outputs: None,
            playing_on: None,
            sample_rate: 0,
        })
    }

    fn appeared(&mut self, object: &GlobalObject<PropertiesBox>, notes: &Notes) {
        let Some(props) = &object.props else {
            return;
        };
        let props: &DictRef = props.as_ref();
        match object.type_ {
            ObjectType::Link => {
                let end = |key| props.get(key).and_then(|id| id.parse().ok());
                if let (Some(from), Some(to)) = (
                    end(*pw::keys::LINK_OUTPUT_NODE),
                    end(*pw::keys::LINK_INPUT_NODE),
                ) {
                    self.graph.links.insert(object.id, (from, to));
                }
            }
            ObjectType::Node => {
                let Some(node) = describe(props) else {
                    return;
                };
                self.graph.nodes.insert(object.id, node);
                // Link groups are not in the summary, only in the details.
                if let Ok(proxy) = self.registry.bind::<NodeProxy, _>(object) {
                    let (id, notes) = (object.id, notes.clone());
                    let listener = proxy
                        .add_listener_local()
                        .info(move |info| {
                            if let Some(node) = info.props().and_then(describe) {
                                notes.push(Note::Described(id, node));
                            }
                        })
                        .register();
                    self.nodes.insert(object.id, (proxy, listener));
                }
            }
            ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
                let Ok(metadata) = self.registry.bind::<Metadata, _>(object) else {
                    return;
                };
                let notes = notes.clone();
                let listener = metadata
                    .add_listener_local()
                    .property(move |subject, key, _, value| {
                        notes.push(Note::Property {
                            subject,
                            key: key.map(Into::into),
                            value: value.map(Into::into),
                        });
                        0
                    })
                    .register();
                self.default = self.core.sync(0).ok().map(|sync| BoundMetadata {
                    id: object.id,
                    metadata,
                    _listener: listener,
                    sync: sync.seq(),
                    ready: false,
                });
            }
            _ => {}
        }
    }

    fn property(&mut self, key: Option<&str>, value: Option<&str>, report: &Reporter) {
        let name = value.and_then(name_in);
        // No key means that everything was cleared.
        if key.is_none_or(|key| key == EFFECTIVE) {
            self.graph.set_default(name.clone());
        }
        if key.is_none_or(|key| key == CONFIGURED) {
            self.configured = name;
            if self.default.as_ref().is_some_and(|bound| bound.ready) {
                report(Report::Default {
                    name: self.configured.clone(),
                    first: false,
                });
            }
        }
    }

    fn synced(&mut self, sync: i32, report: &Reporter) {
        if let Some(bound) = &mut self.default
            && bound.sync == sync
        {
            bound.ready = true;
            report(Report::Default {
                name: self.configured.clone(),
                first: true,
            });
        }
        // Learn what the default was before Sluice's output can become it.
        let waiting = self.default.as_ref().is_some_and(|bound| !bound.ready);
        if !self.asked && !waiting && (sync == self.first_sync || self.default.is_some()) {
            self.asked = true;
            report(Report::NeedsAudio);
        }
    }

    fn set_default(&self, name: Option<&str>) {
        if let Some(bound) = &self.default {
            let value = name.map(|name| serde_json::json!({ "name": name }).to_string());
            bound
                .metadata
                .set_property(0, CONFIGURED, Some(JSON), value.as_deref());
        }
    }

    fn pass_on_latency(&self, own: u32) {
        if let Some(streams) = &self.streams {
            for latency in self.latencies.iter().flatten() {
                streams.pass_on(latency, own);
            }
        }
    }

    fn correct_accident(&mut self) {
        let configured = self.configured.clone();
        if !self.graph.is_default_by_accident(configured.as_deref()) {
            self.accident = Accident::None;
            return;
        }
        match self.accident {
            Accident::None => self.accident = Accident::Suspected(Instant::now()),
            Accident::Suspected(since) if since.elapsed() >= CATCHING_UP => {
                // Clearing the choice makes the session manager forget the
                // devices it might go back to, Sluice included. Then restore
                // the choice.
                self.accident = Accident::Corrected;
                self.set_default(None);
                if configured.is_some() {
                    self.set_default(configured.as_deref());
                }
            }
            Accident::Suspected(_) | Accident::Corrected => {}
        }
    }

    /// Brings everything in line after something changed.
    fn settle(&mut self, target: &Target, report: &Reporter) {
        self.graph.own = self.streams.as_ref().and_then(Streams::own);

        self.correct_accident();

        if let (Some(own), Some(bound)) = (self.graph.own, &self.default)
            && self.graph.nodes.contains_key(&own.playing)
        {
            let serial = match self.graph.aim(target) {
                Aim::At(id) => self.graph.nodes.get(&id).map(|node| node.serial.clone()),
                Aim::Best => None,
            };
            if self.aimed.as_ref() != Some(&serial) {
                bound
                    .metadata
                    .set_property(own.playing, TARGET, Some("Spa:Id"), serial.as_deref());
                self.aimed = Some(serial);
            }
        }

        let outputs = self.graph.outputs();
        if self.outputs.as_ref() != Some(&outputs) {
            self.outputs = Some(outputs.clone());
            report(Report::Outputs(outputs));
        }
        let playing_on = self.graph.playing_on_name();
        if self.playing_on.as_ref() != Some(&playing_on) {
            self.playing_on = Some(playing_on.clone());
            report(Report::PlayingOn(playing_on));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let short = self.streams.as_ref().map(|s| s.short.load(Relaxed));
        if let Some(short @ 1..) = short {
            eprintln!("sluice engine: the device ran short of sound {short} times");
        }
    }
}

fn describe(props: &DictRef) -> Option<Node> {
    let get = |key: &str| props.get(key).map(String::from);
    let name = get(*pw::keys::NODE_NAME)?;
    Some(Node {
        class: Class::from_media_class(props.get(*pw::keys::MEDIA_CLASS)?)?,
        serial: get("object.serial")?,
        description: get(*pw::keys::NODE_DESCRIPTION)
            .or_else(|| get(*pw::keys::NODE_NICK))
            .unwrap_or_else(|| name.clone()),
        name,
        link_group: get(*pw::keys::NODE_LINK_GROUP),
        client: props
            .get(*pw::keys::CLIENT_ID)
            .and_then(|id| id.parse().ok()),
        is_device: props.get(*pw::keys::DEVICE_ID).is_some(),
        priority: props
            .get(*pw::keys::PRIORITY_SESSION)
            .and_then(|priority| priority.parse().ok())
            .unwrap_or(0),
    })
}

/// The name in metadata such as `{"name": "speakers"}`.
fn name_in(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let name = value.get("name")?.as_str()?;
    // Used for this only: an empty name is no choice at all.
    (!name.is_empty()).then(|| name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_out_of_metadata_and_nonsense_does_not() {
        assert_eq!(
            name_in(r#"{ "name": "a \"b\"" }"#).as_deref(),
            Some("a \"b\"")
        );
        for wrong in ["", "{", "[]", r#"{"name":3}"#, r#"{"name":""}"#] {
            assert_eq!(name_in(wrong), None);
        }
    }
}
