//! Sending all of the system's sound through Sluice, and undoing it.
//!
//! This is done by making Sluice's output the system's default device. The
//! device that was the default before is remembered, and saved to disk before
//! anything changes, so that it can be restored even after a crash.
//!
//! The switch always tells the truth: if someone picks another default device
//! in the system's own settings, that turns the switch off instead of starting
//! a fight.

use std::collections::VecDeque;

use sluice_platform::SINK_NAME;

/// The device to make the default. `None` leaves the choice to the system.
type Device = Option<String>;

#[derive(Debug, Default)]
pub struct Routing {
    /// Whether all sound should go through Sluice.
    pub on: bool,
    /// The default device to go back to.
    pub before: Device,
    /// What the system says the default is, once it has said so.
    now: Option<Device>,
    /// Changes asked for that the system has not confirmed yet.
    asked: VecDeque<Device>,
    /// The engine is ending. What happens now is no longer anyone's choice.
    leaving: bool,
}

fn is_sluice(device: &Device) -> bool {
    device.as_deref() == Some(SINK_NAME)
}

impl Routing {
    pub fn new(on: bool, before: Device) -> Self {
        Self {
            on,
            before,
            ..Self::default()
        }
    }

    /// The default device, once everything asked for has happened.
    fn soon(&self) -> Option<&Device> {
        self.asked.back().or(self.now.as_ref())
    }

    #[must_use = "the default device needs setting"]
    fn ask(&mut self, device: Device) -> Option<Device> {
        self.asked.push_back(device.clone());
        Some(device)
    }

    fn take_over(&mut self, from: Device) -> Option<Device> {
        self.before = from;
        self.ask(Some(SINK_NAME.into()))
    }

    /// Turns the switch. Returns the device to make the default, if that needs
    /// to change. Save the settings before doing so.
    pub fn switch(&mut self, on: bool) -> Option<Device> {
        self.on = on;
        let soon = self.soon()?.clone();
        match (on, is_sluice(&soon)) {
            (true, false) => self.take_over(soon),
            (false, true) => {
                let before = self.before.take();
                self.ask(before)
            }
            _ => None,
        }
    }

    /// Takes in what the system says. Returns like [`Routing::switch`].
    pub fn heard(&mut self, device: Device, first: bool) -> Option<Device> {
        let was = self.now.replace(device.clone());
        if self.leaving {
            return None;
        }
        if first {
            // Whatever happened while nobody was watching, the switch decides.
            self.asked.clear();
            return self.switch(self.on);
        }
        // Usually the first. PipeWire may leave out some, but not reorder them.
        if let Some(index) = self.asked.iter().position(|asked| *asked == device) {
            self.asked.drain(..=index);
            return None;
        }
        if self.asked.is_empty() {
            // Someone else changed it.
            match (self.on, is_sluice(&device)) {
                (true, false) => {
                    self.on = false;
                    self.before = None;
                }
                (false, true) => {
                    self.on = true;
                    self.before = was.flatten();
                }
                _ => {}
            }
        }
        None
    }

    /// The engine is about to end. Returns like [`Routing::switch`], but leaves
    /// the switch alone, so that the next start continues where this ended.
    pub fn leave(&mut self) -> Option<Device> {
        self.leaving = true;
        if is_sluice(self.soon()?) {
            self.ask(self.before.clone())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str) -> Device {
        Some(name.into())
    }

    fn sluice() -> Device {
        device(SINK_NAME)
    }

    /// The system does as it was asked.
    fn confirm(routing: &mut Routing, device: Device) {
        assert_eq!(routing.heard(device, false), None);
    }

    #[test]
    fn nothing_changes_until_the_switch_is_turned() {
        let mut routing = Routing::default();
        assert_eq!(routing.heard(device("a"), true), None);
        confirm(&mut routing, device("b"));
        assert_eq!(routing.leave(), None);
        assert!(!routing.on);
    }

    #[test]
    fn on_and_off_restores_what_was_there() {
        for before in [device("a"), None] {
            let mut routing = Routing::default();
            assert_eq!(routing.heard(before.clone(), true), None);
            assert_eq!(routing.switch(true), Some(sluice()));
            assert_eq!(routing.before, before);
            confirm(&mut routing, sluice());
            assert!(routing.on);
            assert_eq!(routing.switch(false), Some(before.clone()));
            confirm(&mut routing, before);
            assert!(!routing.on);
        }
    }

    #[test]
    fn turning_it_quickly_does_not_confuse_it() {
        let mut routing = Routing::default();
        let _ = routing.heard(device("a"), true);
        assert_eq!(routing.switch(true), Some(sluice()));
        assert_eq!(routing.switch(false), Some(device("a")));
        assert_eq!(routing.switch(true), Some(sluice()));
        for confirmed in [sluice(), device("a"), sluice()] {
            confirm(&mut routing, confirmed);
        }
        assert!(routing.on);
        assert_eq!(routing.before, device("a"));
    }

    #[test]
    fn a_missing_confirmation_does_not_matter() {
        let mut routing = Routing::default();
        let _ = routing.heard(device("a"), true);
        let _ = routing.switch(true);
        let _ = routing.switch(false);
        confirm(&mut routing, device("a"));
        confirm(&mut routing, sluice());
        assert!(routing.on, "someone else turned it on");
    }

    #[test]
    fn turned_before_the_system_is_there_it_acts_later() {
        let mut routing = Routing::default();
        assert_eq!(routing.switch(true), None);
        assert_eq!(routing.heard(device("a"), true), Some(sluice()));
        assert_eq!(routing.before, device("a"));
    }

    #[test]
    fn after_a_crash_it_remembers_the_device_from_before() {
        // Still set, and still wanted: nothing to do but remember.
        let mut routing = Routing::new(true, device("a"));
        assert_eq!(routing.heard(sluice(), true), None);
        assert_eq!(routing.switch(false), Some(device("a")));

        // Someone picked another device in the meantime.
        let mut routing = Routing::new(true, device("a"));
        assert_eq!(routing.heard(device("b"), true), Some(sluice()));
        assert_eq!(routing.before, device("b"));

        // Not wanted, but left behind.
        let mut routing = Routing::new(false, device("a"));
        assert_eq!(routing.heard(sluice(), true), Some(device("a")));
        assert!(!routing.on);
    }

    #[test]
    fn picking_another_device_elsewhere_turns_the_switch() {
        let mut routing = Routing::default();
        let _ = routing.heard(device("a"), true);
        let _ = routing.switch(true);
        confirm(&mut routing, sluice());
        confirm(&mut routing, device("b"));
        assert!(!routing.on);
        confirm(&mut routing, sluice());
        assert!(routing.on);
        assert_eq!(routing.before, device("b"));
    }

    #[test]
    fn leaving_restores_the_device_but_keeps_the_switch() {
        let mut routing = Routing::default();
        let _ = routing.heard(device("a"), true);
        let _ = routing.switch(true);
        assert_eq!(routing.leave(), Some(device("a")));
        confirm(&mut routing, device("a"));
        confirm(&mut routing, None);
        assert!(routing.on);
        assert_eq!(routing.before, device("a"));
    }
}
