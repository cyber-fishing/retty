//! Local session daemon for Retty: owns PTYs and terminal state so shells outlive the GUI.
//! The client is blocking; run its calls and frame reads off the UI thread.
#![forbid(unsafe_code)]
#![cfg(unix)]

#[macro_use]
mod protocol;
pub mod agents;
pub mod cache;
pub mod capture;
mod cli;
mod client;
pub use cli::{FILE_HELP, file_cli, relay_cli};
mod events;
mod flow_control;
pub mod freeze;
pub mod graphics;
mod holder;
pub mod hook;
pub mod hyperlinks;
pub mod locale;
mod mesh;
pub mod net_driver;
pub mod notes;
pub mod program;
pub mod queries;
mod relay_host;
mod server;
mod session;
pub mod shell;
pub mod skill;
mod transfer;
pub mod verify;

pub use agents::{AgentProfile, AgentRunState, CheckStatus, MAX_PREFS_BYTES, VerifyCheck};
pub use freeze::{CapturedEnv, DaemonFreezeSnapshot, FrozenDaemonSession};

pub use notes::{
    MAX_NOTE_BODY_BYTES, MAX_NOTE_IMAGE_BYTES, MAX_NOTE_IMAGES, MAX_NOTE_TOTAL_IMAGE_BYTES, Note,
    NoteId, NoteImage, NoteImageOffer,
};
pub use transfer::{MAX_FILE_SIZE, Transfer, TransferId};

pub use client::{
    AgentSubscription, AttachOptions, Attachment, Client, FileSubscription, NoteSubscription,
    ShutdownHandle,
};
pub use mesh::{MeshExecResult, MeshPeer, MeshPolicy, MeshSendResult};
pub use protocol::{
    ActualNetDriver, DaemonInfo, Frame, PROTOCOL_VERSION, RequestedNetMode, SessionCapabilities,
    SessionId, SessionInfo, SessionNetCapability, SessionNetHealth, SessionNetworkInfo,
    SessionSignal, Size, Status, TextRange, build_id, fuzz_wire_frame, short_build_id,
};
pub use relay_host::{RelayAgentStatus, RelayStatus};
pub use server::serve;
pub use session::{CreateSpec, process_cwd};
use std::io;
use std::path::{Path, PathBuf};

/// Each OS user gets a private directory. An explicit path is useful for isolated tests.
pub fn socket_path() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("retty"))
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".retty"))
        })
        .ok_or_else(|| io::Error::other("set HOME or XDG_RUNTIME_DIR, or provide --socket"))?;
    Ok(base.join("daemon.sock"))
}

/// Runs [`serve`] on a new multi-threaded runtime until SIGTERM or SIGINT. Used by `retty --daemon`.
pub fn run_blocking(path: &Path) -> io::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(serve(path))
}

/// Native launchers support a second process. Library embedders can still
/// use run_blocking without having to implement a private argv contract.
pub fn run_service(path: &Path, holder: bool) -> io::Result<()> {
    run_native(path, holder.then_some(0))
}

fn run_native(path: &Path, holder: Option<usize>) -> io::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(server::native(path, holder))
}
