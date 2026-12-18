//! Pure, zero-I/O desktop state machines (see `docs/architecture.md`).
//!
//! Rules enforced in this module:
//! - No filesystem, socket, SSH, thread spawning, or wall-clock access (`Instant`/`SystemTime`).
//! - All external inputs arrive as immutable `Event` / snapshot values; all side effects are
//!   returned as explicit `Effect` values executed by the Desktop Shell.
//! - Derived views are computed on demand instead of stored as duplicated mutable state.

pub mod agent_pad;
#[cfg(test)]
mod contracts;
#[cfg(unix)]
pub mod host_lifecycle;
pub mod notify;
#[cfg(unix)]
pub mod paste_guard;
