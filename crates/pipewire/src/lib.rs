//! Plays Sluice's sound through PipeWire.
//!
//! Sluice shows up as two nodes in one group: `sluice`, an output that programs
//! can play into, and `sluice-output`, which plays the result on a device. Both
//! run in the same cycle, so the pair adds no delay of its own.
//!
//! The session manager (WirePlumber) makes the links. This crate tells it which
//! device to link to through the `default` metadata, the way volume controls
//! do.
#![cfg(target_os = "linux")]

mod graph;
mod params;
mod session;
mod streams;

use std::io;

use pipewire as pw;
use sluice_platform::{Backend, Report, Reporter, Request};

use session::Server;

struct Handle {
    requests: pw::channel::Sender<Request>,
}

impl Backend for Handle {
    fn request(&self, request: Request) {
        // This only fails if the thread has ended, which it reports itself.
        let _ = self.requests.send(request);
    }
}

/// Connects to PipeWire, and stays connected until asked to stop.
pub fn start(report: Reporter) -> io::Result<Box<dyn Backend>> {
    let (requests, receiver) = pw::channel::channel();
    std::thread::Builder::new()
        .name("pipewire".into())
        .spawn(move || {
            if let Err(error) = Server::run(receiver, &report) {
                report(Report::Unavailable(error.to_string()));
            }
            report(Report::Stopped);
        })?;
    Ok(Box::new(Handle { requests }))
}
