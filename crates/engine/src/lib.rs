//! Sluice's audio engine: a process without a window that owns the effects,
//! the connection to the sound server, and the saved settings.
//!
//! Closing the interface does not touch it. It ends when asked to, by the
//! interface or by SIGTERM or SIGINT.

#[cfg(unix)]
mod engine;
#[cfg(unix)]
mod routing;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod store;

use std::process::ExitCode;

/// Whether there is an engine for this system at all.
pub const SUPPORTED: bool = cfg!(target_os = "linux");

const USAGE: &str = "usage: sluice-engine [--detach]

Processes this system's sound until it is told to stop.
  --detach  keep running when the terminal closes

Set SLUICE_TIMING=1 to print how long the audio thread took, at the end.";

/// Runs the engine until it is told to stop.
pub fn main(args: impl Iterator<Item = String>) -> ExitCode {
    let mut detach = false;
    for arg in args {
        match arg.as_str() {
            "--detach" => detach = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    match run(detach) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sluice engine: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn run(detach: bool) -> std::io::Result<()> {
    if detach {
        // Fails if this already leads a session, which is just as good.
        let _ = rustix::process::setsid();
        // Lets go of the folder it was started from.
        let _ = std::env::set_current_dir("/");
    }
    engine::run()
}

#[cfg(not(unix))]
fn run(_detach: bool) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "there is no audio engine for this system yet",
    ))
}
