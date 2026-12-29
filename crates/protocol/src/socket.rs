//! Where the engine listens.
//!
//! The socket is in a folder that only its user can enter, inside the user's
//! runtime folder. Nobody else can reach it, whatever its own permissions are.

use std::io;
use std::path::PathBuf;

/// The folder for the engine's socket and lock.
pub fn folder() -> io::Result<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("sluice"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))
}

pub fn path() -> io::Result<PathBuf> {
    Ok(folder()?.join("engine.sock"))
}
