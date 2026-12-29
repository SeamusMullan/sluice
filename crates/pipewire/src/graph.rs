//! What is known about the server's nodes and links, and the choice of device.
//!
//! Nothing here talks to PipeWire, so all of it can be tested without one.

use std::collections::{BTreeMap, BTreeSet};

use sluice_platform::{SINK_NAME, Target};
use sluice_protocol::Output;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// A device or other output that sound can be played into.
    Sink,
    /// A program, or the far side of a filter, that is playing.
    Playing,
}

impl Class {
    pub fn from_media_class(class: &str) -> Option<Self> {
        match class {
            "Audio/Sink" | "Audio/Duplex" => Some(Self::Sink),
            "Stream/Output/Audio" => Some(Self::Playing),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub class: Class,
    /// Never used again, unlike the ID.
    pub serial: String,
    pub name: String,
    pub description: String,
    /// Nodes that pass sound to each other inside a program share one.
    pub link_group: Option<String>,
    pub client: Option<u32>,
    /// Belongs to a sound card, or something like one.
    pub is_device: bool,
    pub priority: i32,
}

/// Nodes of Sluice's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Own {
    pub sink: u32,
    pub playing: u32,
}

/// What to tell the session manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Aim {
    /// Play on the node with this ID.
    At(u32),
    /// Play on whichever device the session manager thinks best. It knows more
    /// than Sluice, such as whether anything is plugged in to a socket.
    Best,
}

#[derive(Debug, Default)]
pub struct Graph {
    pub nodes: BTreeMap<u32, Node>,
    /// Link ID to the nodes it goes from and to.
    pub links: BTreeMap<u32, (u32, u32)>,
    pub own: Option<Own>,
    /// The default device, as the session manager worked it out.
    pub default: Option<String>,
    /// The default device that someone chose. The session manager uses it
    /// whenever it is there.
    pub configured: Option<String>,
    /// The last default that was not Sluice.
    pub last_default: Option<String>,
}

impl Graph {
    pub fn remove(&mut self, id: u32) {
        self.nodes.remove(&id);
        self.links.remove(&id);
    }

    pub fn set_default(&mut self, name: Option<String>) {
        if let Some(name) = &name
            && name != SINK_NAME
        {
            self.last_default = Some(name.clone());
        }
        self.default = name;
    }

    pub fn is_default(&self) -> bool {
        self.default.as_deref() == Some(SINK_NAME)
    }

    fn sinks(&self) -> impl Iterator<Item = (u32, &Node)> {
        let own = self.own.map(|own| own.sink);
        let sinks = self.nodes.iter().map(|(id, node)| (*id, node));
        sinks.filter(move |(id, node)| {
            node.class == Class::Sink && Some(*id) != own && node.name != SINK_NAME
        })
    }

    fn targets(&self, playing: u32) -> impl Iterator<Item = u32> {
        let links = self.links.values();
        links.filter_map(move |(from, to)| (*from == playing).then_some(*to))
    }

    /// Where a filter plays what is sent to this sink. Empty for real devices.
    fn far_sides(&self, sink: &Node) -> impl Iterator<Item = u32> {
        self.nodes.iter().filter_map(move |(id, node)| {
            let same_group = node.link_group.is_some() && node.link_group == sink.link_group;
            // Not every filter says which of its nodes belong together, so
            // suspect everything that the same program plays.
            let same_client =
                !sink.is_device && node.client.is_some() && node.client == sink.client;
            (node.class == Class::Playing && (same_group || same_client)).then_some(*id)
        })
    }

    fn is_filter(&self, sink: &Node) -> bool {
        self.far_sides(sink).next().is_some()
    }

    /// Whether sound sent to this sink comes back to Sluice.
    fn loops(&self, sink: u32) -> bool {
        let Some(own) = self.own else {
            return false;
        };
        let mut seen = BTreeSet::new();
        let mut waiting = vec![sink];
        while let Some(sink) = waiting.pop() {
            if sink == own.sink {
                return true;
            }
            if seen.insert(sink)
                && let Some(node) = self.nodes.get(&sink)
            {
                waiting.extend(self.far_sides(node).flat_map(|far| self.targets(far)));
            }
        }
        false
    }

    /// Whether Sluice may play on this sink. While Sluice is the default, a
    /// filter could be moved to play into Sluice at any moment, so none are
    /// safe.
    fn is_safe(&self, id: u32, node: &Node) -> bool {
        !self.loops(id) && !(self.is_default() && self.is_filter(node))
    }

    pub fn outputs(&self) -> Vec<Output> {
        self.sinks()
            .filter(|(id, node)| self.is_safe(*id, node))
            .map(|(_, node)| Output {
                name: node.name.clone(),
                description: node.description.clone(),
            })
            .collect()
    }

    /// The sink that Sluice's sound goes to now.
    fn playing_on(&self) -> Option<(u32, &Node)> {
        let id = self.targets(self.own?.playing).next()?;
        Some((id, self.nodes.get(&id)?))
    }

    pub fn playing_on_name(&self) -> Option<String> {
        self.playing_on().map(|(_, node)| node.name.clone())
    }

    /// Whether any program plays into Sluice.
    pub fn is_in_use(&self) -> bool {
        let own = self.own.map(|own| own.sink);
        self.links.values().any(|(_, to)| Some(*to) == own)
    }

    /// The real device behind a filter.
    fn behind(&self, name: &str) -> Option<u32> {
        let (_, sink) = self.sinks().find(|(_, node)| node.name == name)?;
        let far = self.far_sides(sink).flat_map(|far| self.targets(far));
        far.into_iter().find(|id| {
            let node = self.nodes.get(id);
            node.is_some_and(|node| node.class == Class::Sink && self.is_safe(*id, node))
        })
    }

    pub fn aim(&self, target: &Target) -> Aim {
        let safe = |name: &String| {
            let mut sinks = self.sinks();
            sinks
                .find(|(id, node)| node.name == *name && self.is_safe(*id, node))
                .map(|(id, _)| id)
        };
        if let Some(id) = target.chosen.as_ref().and_then(safe) {
            return Aim::At(id);
        }
        // While Sluice is the default, "the system's device" is the one that
        // was the default before.
        let system = if self.is_default() {
            [target.before.as_ref(), self.last_default.as_ref()]
        } else {
            // The two should agree soon. But PipeWire does not repeat a change
            // that it announced while some other program was just connecting,
            // so either may be out of date.
            [self.configured.as_ref(), self.default.as_ref()]
        };
        for name in system.into_iter().flatten() {
            if let Some(id) = safe(name).or_else(|| self.behind(name)) {
                return Aim::At(id);
            }
        }
        // The session manager checks for loops too, but not every filter tells
        // it enough. If it got this wrong, choose here.
        let astray = self
            .playing_on()
            .is_some_and(|(id, node)| !self.is_safe(id, node));
        let sinks = self.sinks().filter(|(id, node)| self.is_safe(*id, node));
        match sinks.max_by_key(|(_, node)| (node.is_device, node.priority)) {
            Some((id, _)) if astray => Aim::At(id),
            _ => Aim::Best,
        }
    }

    /// The session manager remembers devices that were chosen before, and goes
    /// back to them. This tells whether it went back to Sluice although Sluice
    /// is not chosen, and could have picked something else.
    pub fn is_default_by_accident(&self) -> bool {
        self.is_default()
            && self.configured.as_deref() != Some(SINK_NAME)
            && self.sinks().next().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLUICE: u32 = 10;
    const OUT: u32 = 11;

    fn node(class: Class, name: &str, priority: i32) -> Node {
        Node {
            class,
            serial: name.into(),
            name: name.into(),
            description: name.to_uppercase(),
            link_group: None,
            client: None,
            is_device: false,
            priority,
        }
    }

    /// Two devices, and Sluice playing on the first.
    fn graph() -> Graph {
        let mut graph = Graph {
            own: Some(Own {
                sink: SLUICE,
                playing: OUT,
            }),
            ..Graph::default()
        };
        let device = |name, priority| Node {
            is_device: true,
            ..node(Class::Sink, name, priority)
        };
        let own = |class, name| Node {
            link_group: Some("sluice".into()),
            client: Some(7),
            ..node(class, name, -1)
        };
        graph.nodes.insert(1, device("a", 1_000));
        graph.nodes.insert(2, device("b", 900));
        graph.nodes.insert(SLUICE, own(Class::Sink, SINK_NAME));
        graph
            .nodes
            .insert(OUT, own(Class::Playing, "sluice-output"));
        graph.links.insert(50, (OUT, 1));
        graph.set_default(Some("a".into()));
        graph
    }

    /// A filter that plays on the node `to`.
    fn add_filter(graph: &mut Graph, to: u32, grouped: bool) {
        for (id, class, name) in [
            (20, Class::Sink, "filter"),
            (21, Class::Playing, "filter-out"),
        ] {
            let filter = Node {
                link_group: grouped.then(|| "f".into()),
                client: (!grouped).then_some(9),
                ..node(class, name, 2_000)
            };
            graph.nodes.insert(id, filter);
        }
        graph.links.insert(51, (21, to));
    }

    fn chosen(name: &str) -> Target {
        Target {
            chosen: Some(name.into()),
            before: None,
        }
    }

    #[test]
    fn a_new_default_counts_even_if_only_half_of_the_news_arrives() {
        let mut graph = graph();
        graph.configured = Some("b".into());
        assert_eq!(graph.aim(&Target::default()), Aim::At(2));
        graph.configured = Some("gone".into());
        assert_eq!(graph.aim(&Target::default()), Aim::At(1));
    }

    #[test]
    fn follows_the_system_unless_told_otherwise() {
        let mut graph = graph();
        let follow = Target::default();
        assert_eq!(graph.aim(&follow), Aim::At(1));
        graph.set_default(Some("b".into()));
        assert_eq!(graph.aim(&follow), Aim::At(2));
        assert_eq!(graph.aim(&chosen("a")), Aim::At(1));
        assert_eq!(graph.playing_on_name().as_deref(), Some("a"));
    }

    #[test]
    fn a_missing_device_falls_back_and_comes_back() {
        let mut graph = graph();
        let device = graph.nodes.remove(&2).unwrap();
        assert_eq!(graph.aim(&chosen("b")), Aim::At(1));
        graph.nodes.insert(72, device);
        assert_eq!(graph.aim(&chosen("b")), Aim::At(72));
    }

    #[test]
    fn never_plays_into_itself() {
        let mut graph = graph();
        assert_ne!(graph.aim(&chosen(SINK_NAME)), Aim::At(SLUICE));
        assert!(graph.outputs().iter().all(|out| out.name != SINK_NAME));
        graph.set_default(Some(SINK_NAME.into()));
        let target = Target {
            chosen: None,
            before: Some("b".into()),
        };
        assert_eq!(graph.aim(&target), Aim::At(2));
        assert_eq!(
            graph.aim(&Target::default()),
            Aim::At(1),
            "the last default"
        );
    }

    #[test]
    fn a_filter_that_leads_back_is_refused() {
        for grouped in [true, false] {
            let mut graph = graph();
            add_filter(&mut graph, 1, grouped);
            assert_eq!(graph.aim(&chosen("filter")), Aim::At(20), "harmless so far");
            add_filter(&mut graph, SLUICE, grouped);
            assert_eq!(graph.aim(&chosen("filter")), Aim::At(1));
            assert!(graph.outputs().iter().all(|out| out.name != "filter"));
        }
    }

    #[test]
    fn as_the_default_it_plays_on_the_device_behind_a_filter() {
        let mut graph = graph();
        add_filter(&mut graph, 2, true);
        graph.set_default(Some("filter".into()));
        assert_eq!(graph.aim(&Target::default()), Aim::At(20));
        graph.set_default(Some(SINK_NAME.into()));
        assert_eq!(graph.aim(&Target::default()), Aim::At(2));
    }

    #[test]
    fn chooses_for_itself_only_if_the_session_manager_got_it_wrong() {
        let mut graph = graph();
        graph.set_default(None);
        graph.last_default = None;
        assert_eq!(graph.aim(&Target::default()), Aim::Best);
        add_filter(&mut graph, SLUICE, false);
        graph.links.insert(50, (OUT, 20));
        assert_eq!(graph.aim(&Target::default()), Aim::At(1));
    }

    #[test]
    fn notices_when_the_session_manager_goes_back_to_sluice() {
        let mut graph = graph();
        graph.configured = None;
        assert!(!graph.is_default_by_accident());
        graph.set_default(Some(SINK_NAME.into()));
        graph.configured = Some("gone".into());
        assert!(graph.is_default_by_accident());
        graph.configured = Some(SINK_NAME.into());
        assert!(!graph.is_default_by_accident());
        graph.nodes.retain(|id, _| *id >= SLUICE);
        graph.configured = Some("gone".into());
        assert!(!graph.is_default_by_accident(), "no choice");
    }
}
