//! Pure state machine tracking immutable per-host daemon connection generations
//! (`HostGeneration`) and deriving `Inbox` / `Scratchpad` watcher lifecycles.
//!
//! Root-cause invariant (Issue #31 / M3):
//! Upgrading a local or remote daemon in-place reuses the same Unix socket path.
//! Keying watcher restarts solely on `socket != prev_socket` silently left old
//! subscriptions dead (e.g. after upgrading from `< p15` to `p16`). Driving all
//! subscriptions from an immutable `HostGeneration` makes upgrades, route switches,
//! and reconnects emit explicit restart effects deterministically.

use std::collections::HashMap;
use std::path::PathBuf;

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
    /// A local or remote daemon tunnel is ready (terminal attach, inbox sync, startup).
    Connected {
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
    /// The host was disconnected; all watchers for it must stop.
    Disconnected { host: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostEffect {
    /// Start or restart `Inbox` and `Scratchpad` watchers for `generation`.
    Watch {
        generation: HostGeneration,
        force_restart: bool,
    },
    /// Stop all watchers for `host`.
    Disconnect { host: String },
}

/// Pure, zero-I/O coordinator deriving host watcher subscriptions from `HostGeneration`.
#[derive(Debug, Default)]
pub struct HostLifecycleCore {
    active: HashMap<String, HostGeneration>,
    next_generation: u64,
}

impl HostLifecycleCore {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn generation(&self, host: &str) -> Option<&HostGeneration> {
        self.active.get(host)
    }

    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    pub fn step(&mut self, event: HostEvent) -> Vec<HostEffect> {
        match event {
            HostEvent::Connected {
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
                }]
            }
            HostEvent::Disconnected { host } => {
                if self.active.remove(&host).is_some() {
                    vec![HostEffect::Disconnect { host }]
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
    fn repeated_connect_with_same_identity_is_idempotent() {
        let mut core = HostLifecycleCore::new();
        let ident = id("/tmp/d.sock", 100, 16, "build-a");

        let fx = core.step(HostEvent::Connected {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: ident.clone(),
        });
        assert_eq!(fx.len(), 1);
        assert!(matches!(
            &fx[0],
            HostEffect::Watch {
                generation,
                force_restart: false,
            } if generation.generation == 1
        ));

        // Second tab on same host with identical daemon identity emits no redundant Watch.
        let fx2 = core.step(HostEvent::Connected {
            host: "gpu".into(),
            machine_name: "GPU".into(),
            identity: ident,
        });
        assert!(fx2.is_empty());
    }

    #[test]
    fn daemon_upgrade_on_same_socket_forces_watcher_restart() {
        let mut core = HostLifecycleCore::new();
        core.step(HostEvent::Connected {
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
            } if generation.generation == 2
                && generation.identity.daemon_protocol == Some(16)
                && generation.identity.socket == std::path::Path::new("/tmp/forwarded.sock")
        ));
    }

    #[test]
    fn route_switch_and_disconnect_advance_and_clear_generations() {
        let mut core = HostLifecycleCore::new();
        core.step(HostEvent::Connected {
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
            }] if generation.generation == 2
                && generation.identity.socket == std::path::Path::new("/tmp/route-b.sock")
        ));

        let fx = core.step(HostEvent::Disconnected { host: "gpu".into() });
        assert_eq!(fx, vec![HostEffect::Disconnect { host: "gpu".into() }]);
        assert!(core.generation("gpu").is_none());
    }
}
