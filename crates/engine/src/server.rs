//! Accepts connections from the interface.
//!
//! Each client has a thread that reads and one that writes, so a client that is
//! slow, silent or broken only ever holds up itself. What it is sent waits in a
//! short queue. If that is full, meters are skipped and the state is sent later.

use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, sync_channel};
use std::time::Duration;

use sluice_protocol::wire::{self, Hello, Purpose};
use sluice_protocol::{Request, VERSION, socket};

/// Far more than anyone needs. Stops a runaway program from using up threads.
const MOST_CLIENTS: usize = 16;
/// Messages waiting for one client. About half a second of meters.
const QUEUE: usize = 64;
/// How long a client may take to say hello, or to take in one message.
const PATIENCE: Duration = Duration::from_secs(2);

/// Tells clients apart.
pub type ClientId = u64;

pub enum Note {
    Joined(ClientId, Outbox),
    Request(ClientId, Request),
    Left(ClientId),
    /// Someone asked the engine to end.
    Stop,
}

/// Sends to one client, without ever waiting for it.
pub struct Outbox {
    queue: SyncSender<Arc<Vec<u8>>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    Yes,
    /// The client is behind.
    Full,
    /// The client has gone.
    Gone,
}

impl Outbox {
    pub fn send(&self, message: &Arc<Vec<u8>>) -> Sent {
        match self.queue.try_send(message.clone()) {
            Ok(()) => Sent::Yes,
            Err(TrySendError::Full(_)) => Sent::Full,
            Err(TrySendError::Disconnected(_)) => Sent::Gone,
        }
    }
}

/// Holds the socket. Only one engine per user can.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    /// Locked for as long as this engine runs, however it ends.
    _lock: File,
}

impl Server {
    pub fn bind() -> io::Result<Self> {
        let folder = socket::folder()?;
        match DirBuilder::new().mode(0o700).create(&folder) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        // Does not follow links: a link would not be a folder.
        let found = fs::symlink_metadata(&folder)?;
        if !found.is_dir() || found.uid() != rustix::process::geteuid().as_raw() {
            return Err(io::Error::other(format!(
                "{} belongs to someone else",
                folder.display()
            )));
        }
        fs::set_permissions(&folder, Permissions::from_mode(0o700))?;

        let lock = File::create(folder.join("engine.lock"))?;
        lock.try_lock()
            .map_err(|_| io::Error::other("another engine is already running"))?;
        let path = socket::path()?;
        // Left over from an engine that crashed: the lock says it has gone.
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        Ok(Self {
            listener,
            path,
            _lock: lock,
        })
    }

    /// Accepts clients on threads of its own. Everything goes to `notes`.
    pub fn listen<T: From<Note> + Send + 'static>(&self, notes: Sender<T>) -> io::Result<()> {
        let listener = self.listener.try_clone()?;
        let clients = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("listener".into())
            .spawn(move || {
                for (id, stream) in (0..).zip(listener.incoming()) {
                    let Ok(stream) = stream else {
                        // Most likely out of file descriptors. Do not spin.
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    if clients.fetch_add(1, Ordering::Relaxed) >= MOST_CLIENTS {
                        clients.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    let (notes, seat) = (notes.clone(), Seat(clients.clone()));
                    // If no thread can start, the client is simply let go.
                    let _ = std::thread::Builder::new()
                        .name("client".into())
                        .spawn(move || {
                            let _seat = seat;
                            serve(id, stream, &|note| notes.send(T::from(note)).is_ok());
                        });
                }
            })?;
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Counts one client for as long as it stays.
struct Seat(Arc<AtomicUsize>);

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn greet(stream: &mut UnixStream) -> io::Result<Purpose> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let hello = Hello::read(stream)?;
    Hello::new(hello.purpose).write(stream)?;
    if hello.purpose == Purpose::Talk && hello.version != VERSION {
        return Err(io::Error::other("the client is from another version"));
    }
    stream.set_read_timeout(None)?;
    Ok(hello.purpose)
}

/// Reads from one client until it leaves or stops making sense.
fn serve(id: ClientId, mut stream: UnixStream, note: &dyn Fn(Note) -> bool) {
    match greet(&mut stream) {
        Ok(Purpose::Talk) => {}
        Ok(Purpose::Stop) => {
            note(Note::Stop);
            return;
        }
        Err(_) => return,
    }
    let Ok(writer) = stream.try_clone() else {
        return;
    };
    let (queue, messages) = sync_channel(QUEUE);
    let writing = std::thread::Builder::new()
        .name("client-writer".into())
        .spawn(move || write(writer, &messages));
    if writing.is_err() || !note(Note::Joined(id, Outbox { queue })) {
        return;
    }
    let mut reader = io::BufReader::new(&stream);
    while let Ok(request) = wire::read_request(&mut reader) {
        if !note(Note::Request(id, request)) {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
    note(Note::Left(id));
}

fn write(mut stream: UnixStream, messages: &Receiver<Arc<Vec<u8>>>) {
    for message in messages {
        if stream.write_all(&message).is_err() {
            break;
        }
    }
    // Ends the reader too.
    let _ = stream.shutdown(Shutdown::Both);
}
