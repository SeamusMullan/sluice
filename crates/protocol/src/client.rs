//! The interface's end of the socket.

use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::wire::{self, Hello, Purpose};
use crate::{Command, Event, Request, VERSION};

/// The engine answers at once, unless it has hung.
const PATIENCE: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub enum Refusal {
    /// Nothing is listening.
    NotRunning,
    /// An engine from another version of Sluice is running.
    WrongVersion(u16),
    Failed(io::Error),
}

impl From<io::Error> for Refusal {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Self::NotRunning,
            _ => Self::Failed(error),
        }
    }
}

fn greet(path: &Path, purpose: Purpose) -> Result<UnixStream, Refusal> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    Hello::new(purpose).write(&mut stream)?;
    let answer = Hello::read(&mut stream)?;
    if answer.version != VERSION && purpose == Purpose::Talk {
        return Err(Refusal::WrongVersion(answer.version));
    }
    Ok(stream)
}

/// Asks the engine to end, whichever version it is.
pub fn stop(path: &Path) -> Result<(), Refusal> {
    greet(path, Purpose::Stop).map(drop)
}

/// Connects to a running engine.
pub fn connect(path: &Path) -> Result<(Sender, Receiver), Refusal> {
    let stream = greet(path, Purpose::Talk)?;
    // The engine only speaks when something changes, so silence is normal.
    stream.set_read_timeout(None)?;
    let reader = io::BufReader::with_capacity(64 * 1024, stream.try_clone()?);
    Ok((Sender { stream, sent: 0 }, Receiver { reader }))
}

pub struct Sender {
    stream: UnixStream,
    sent: u32,
}

impl Sender {
    /// Sends a command, and returns its number.
    pub fn send(&mut self, command: Command) -> io::Result<u32> {
        self.sent += 1;
        let request = Request {
            number: self.sent,
            command,
        };
        self.stream.write_all(&wire::encode_request(&request)?)?;
        Ok(self.sent)
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        // Ends the receiver too, wherever it is waiting.
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

pub struct Receiver {
    reader: io::BufReader<UnixStream>,
}

impl Receiver {
    /// Waits for the next event.
    pub fn receive(&mut self) -> io::Result<Event> {
        wire::read_event(&mut self.reader)
    }
}
