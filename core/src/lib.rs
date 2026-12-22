//! Pure, zero-I/O desktop control-plane state machines (`retty-core`).
//!
//! Hard architectural boundaries enforced at the crate level (see `docs/architecture.md`):
//! - Zero UI framework (`rune`), zero PTY (`portable-pty`), zero daemon RPC (`retty-daemon`),
//!   zero async runtime (`tokio`), zero filesystem/socket/thread/wall-clock access.
//! - All external inputs arrive as immutable `Event` / snapshot values; all side effects are
//!   returned as explicit `Effect` values executed by the Desktop Shell.
//! - Derived views are computed on demand instead of stored as duplicated mutable state.

pub mod agent_pad;
pub mod freeze;
pub mod host_lifecycle;
pub mod network_mode;
pub mod notify;
pub mod overlay;
pub mod paste_guard;
pub mod recovery;

#[cfg(any(test, feature = "harness"))]
pub mod graphs;
#[cfg(any(test, feature = "harness"))]
pub mod harness;

#[cfg(test)]
mod contracts;
#[cfg(test)]
mod graph_walks;
