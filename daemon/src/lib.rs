//! Local IPC client for Retty. Run blocking control calls and frame reads off the UI thread.
#![forbid(unsafe_code)]
#![cfg(unix)]

mod client;
mod protocol;
mod server;
mod session;

use std::io;
use std::path::PathBuf;
pub use client::{Attachment, Client};
pub use protocol::{Frame, SessionId, SessionInfo, Size, Status};
pub use server::serve;

/// Each OS user gets a private directory. An explicit path is useful for isolated tests.
pub fn socket_path() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join("retty"))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|p| p.join(".retty")))
        .ok_or_else(|| io::Error::other("set HOME or XDG_RUNTIME_DIR, or provide --socket"))?;
    Ok(base.join("daemon.sock"))
}
