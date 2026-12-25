//! Pure state machine tracking immutable per-host daemon connection generations
//! (`HostGeneration`) and deriving `Inbox` / `Scratchpad` watcher lifecycles.
//!
//! Root-cause invariant (Issue #31 / M3):
//! Upgrading a local or remote daemon in-place reuses the same Unix socket path.
//! Keying watcher restarts solely on `socket != prev_socket` silently left old
//! subscriptions dead (e.g. after upgrading from `< p15` to `p16`). Driving all
//! subscriptions from an immutable `HostGeneration` makes upgrades, route switches,
//! and reconnects emit explicit restart effects deterministically.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Explicit three-state lifecycle of a managed host connection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HostPhase {
    /// No active tunnel and no detached background sessions tracked for this host.
    #[default]
    Idle,
    /// Active tunnel and live watchers attached to this host.
    Attached,
    /// Detached locally while remote daemon tasks keep running silently in the background.
    Detached,
}

/// Immutable daemon endpoint fingerprint for one host connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostIdentity {
    pub socket: PathBuf,
    pub daemon_pid: Option<u32>,
    pub daemon_protocol: Option<u32>,
    pub daemon_build: Option<String>,
}

/// Immutable snapshot of one active host connection generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostGeneration {
    pub host: String,
    pub machine_name: String,
    pub generation: u64,
    pub identity: HostIdentity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// Attach (or reattach from `Detached`) to a local or remote daemon tunnel.
    Attach {
        host: String,
        machine_name: String,
        identity: HostIdentity,
    },
    /// A remote host switched SSH routes onto a newly forwarded daemon socket.
    RouteSwitched {
        host: String,
        machine_name: String,
        identity: HostIdentity,
    },
    /// The local or remote daemon was upgraded in-place (often on the exact same socket path).
    DaemonUpgraded {
        host: String,
        machine_name: String,
        identity: HostIdentity,
    },
    /// Detach locally while keeping remote tasks running silently in the background.
    Detach { host: String },
    /// End all remote/dormant tasks, clear tabs and alerts, and return the host to `Idle`.
    Kill { host: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEffect {
    /// Start or restart `Inbox` and `Scratchpad` watchers for `generation`.
    /// `reseed_notify` is `true` when reattaching from `Detached` so offline alerts stay silent.
    Watch {
        generation: HostGeneration,
        force_restart: bool,
        reseed_notify: bool,
    },
    /// Stop all watchers for `host` while preserving remote daemon tasks.
    Detach { host: String },
    /// Stop all watchers for `host` and clear all tasks/tabs/alerts.
    Kill { host: String, was_attached: bool },
}

/// Pure, zero-I/O coordinator deriving host watcher subscriptions from `HostGeneration`.
#[derive(Debug, Default)]
pub struct HostLifecycleCore {
    active: HashMap<String, HostGeneration>,
    detached: HashSet<String>,
    next_generation: u64,
}

impl HostLifecycleCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self, host: &str) -> HostPhase {
        if self.active.contains_key(host) {
            HostPhase::Attached
        } else if self.detached.contains(host) {
            HostPhase::Detached
        } else {
            HostPhase::Idle
        }
    }

    pub fn generation(&self, host: &str) -> Option<&HostGeneration> {
        self.active.get(host)
    }

    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    pub fn step(&mut self, event: HostEvent) -> Vec<HostEffect> {
        match event {
            HostEvent::Attach {
                host,
                machine_name,
                identity,
            } => {
                if let Some(current) = self.active.get(&host)
                    && current.identity == identity
                    && current.machine_name == machine_name
                {
                    return Vec::new();
                }
                let reseed_notify = self.detached.remove(&host);
                let force_restart = self.active.contains_key(&host);
                let generation = HostGeneration {
                    host: host.clone(),
                    machine_name,
                    generation: self.alloc_generation(),
                    identity,
                };
                self.active.insert(host, generation.clone());
                vec![HostEffect::Watch {
                    generation,
                    force_restart,
                    reseed_notify,
                }]
            }
            HostEvent::RouteSwitched {
                host,
                machine_name,
                identity,
            }
            | HostEvent::DaemonUpgraded {
                host,
                machine_name,
                identity,
            } => {
                self.detached.remove(&host);
                let generation = HostGeneration {
                    host: host.clone(),
                    machine_name,
                    generation: self.alloc_generation(),
                    identity,
                };
                self.active.insert(host, generation.clone());
                vec![HostEffect::Watch {
                    generation,
                    force_restart: true,
                    reseed_notify: false,
                }]
            }
            HostEvent::Detach { host } => {
                if self.active.remove(&host).is_some() {
                    self.detached.insert(host.clone());
                    vec![HostEffect::Detach { host }]
                } else {
                    Vec::new()
                }
            }
            HostEvent::Kill { host } => {
                if self.active.remove(&host).is_some() {
                    self.detached.remove(&host);
                    vec![HostEffect::Kill {
                        host,
                        was_attached: true,
                    }]
                } else if self.detached.remove(&host) {
                    vec![HostEffect::Kill {
                        host,
                        was_attached: false,
                    }]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(sock: &str, pid: u32, protocol: u32, build: &str) -> HostIdentity {
        HostIdentity {
            socket: PathBuf::from(sock),
            daemon_pid: Some(pid),
            daemon_protocol: Some(protocol),
            daemon_build: Some(build.into()),
        }
    }

    #[test]
    fn repeated_attach_with_same_identity_is_idempotent() {
        let mut core = HostLifecycleCore::new();
        let ident = id("/tmp/d.sock", 100, 16, "build-a");

        let fx = core.step(HostEvent::Attach {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: ident.clone(),
        });
        assert_eq!(core.phase("gpu"), HostPhase::Attached);
        assert_eq!(fx.len(), 1);
        assert!(matches!(
            &fx[0],
            HostEffect::Watch {
                generation,
                force_restart: false,
                reseed_notify: false,
            } if generation.generation == 1
        ));

        // Second tab on same host with identical daemon identity emits no redundant Watch.
        let fx2 = core.step(HostEvent::Attach {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: ident,
        });
        assert!(fx2.is_empty());
    }

    #[test]
    fn daemon_upgrade_on_same_socket_forces_watcher_restart() {
        let mut core = HostLifecycleCore::new();
        core.step(HostEvent::Attach {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: id("/tmp/forwarded.sock", 100, 14, "old-build"),
        });

        // Upgrade daemon in-place on the EXACT same forwarded socket path from p14 -> p16.
        let fx = core.step(HostEvent::DaemonUpgraded {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: id("/tmp/forwarded.sock", 200, 16, "new-build"),
        });
        assert_eq!(fx.len(), 1);
        assert!(matches!(
            &fx[0],
            HostEffect::Watch {
                generation,
                force_restart: true,
                reseed_notify: false,
            } if generation.generation == 2
                && generation.identity.daemon_protocol == Some(16)
                && generation.identity.socket == std::path::Path::new("/tmp/forwarded.sock")
        ));
    }

    #[test]
    fn attach_detach_reattach_and_kill_transitions_match_three_state_model() {
        let mut core = HostLifecycleCore::new();
        assert_eq!(core.phase("gpu"), HostPhase::Idle);

        core.step(HostEvent::Attach {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: id("/tmp/route-a.sock", 100, 16, "build-1"),
        });
        let fx = core.step(HostEvent::RouteSwitched {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: id("/tmp/route-b.sock", 100, 16, "build-1"),
        });
        assert!(matches!(
            fx.as_slice(),
            [HostEffect::Watch {
                generation,
                force_restart: true,
                reseed_notify: false,
            }] if generation.generation == 2
                && generation.identity.socket == std::path::Path::new("/tmp/route-b.sock")
        ));

        // Detach transitions Attached -> Detached and keeps remote tasks alive.
        let fx = core.step(HostEvent::Detach { host: "gpu".into() });
        assert_eq!(fx, vec![HostEffect::Detach { host: "gpu".into() }]);
        assert_eq!(core.phase("gpu"), HostPhase::Detached);
        assert!(core.generation("gpu").is_none());

        // Reattaching from Detached emits reseed_notify=true so stale offline alerts stay silent.
        let fx = core.step(HostEvent::Attach {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: id("/tmp/route-b.sock", 100, 16, "build-1"),
        });
        assert!(matches!(
            fx.as_slice(),
            [HostEffect::Watch {
                generation,
                force_restart: false,
                reseed_notify: true,
            }] if generation.generation == 3
        ));
        assert_eq!(core.phase("gpu"), HostPhase::Attached);

        // Kill from Attached clears tasks and returns to Idle.
        let fx = core.step(HostEvent::Kill { host: "gpu".into() });
        assert_eq!(
            fx,
            vec![HostEffect::Kill {
                host: "gpu".into(),
                was_attached: true,
            }]
        );
        assert_eq!(core.phase("gpu"), HostPhase::Idle);

        // Kill from Detached also clears dormant tasks and returns to Idle.
        core.step(HostEvent::Attach {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: id("/tmp/route-b.sock", 100, 16, "build-1"),
        });
        core.step(HostEvent::Detach { host: "gpu".into() });
        let fx = core.step(HostEvent::Kill { host: "gpu".into() });
        assert_eq!(
            fx,
            vec![HostEffect::Kill {
                host: "gpu".into(),
                was_attached: false,
            }]
        );
        assert_eq!(core.phase("gpu"), HostPhase::Idle);
    }
}
