//! Pure, zero-I/O control-plane state machine governing transparent network sharing
//! drivers (`eBPF (cgroup v2)` → `Env` fallback, with explicit `Tun` reserved for Phase 2).
//!
//! Hard invariants:
//! - `NetworkShareMode::Auto` NEVER silently selects `ActiveNetworkDriver::Tun` (to avoid
//!   breaking `sudo` / host loopback semantics); it upgrades to `Ebpf` only when the
//!   explicitly installed helper probes ready, otherwise degrades cleanly to `Env`.
//! - Async helper probe callbacks carry an immutable `probe_id` version fence; stale or
//!   superseded callbacks are silently discarded.
//! - Derived status views (`HostNetworkStatus`) are computed on demand from canonical
//!   per-host state without storing duplicated mutable copies.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// User-configured network sharing driver preference for a remote machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkShareMode {
    /// Default: prefer transparent Linux cgroup v2 eBPF when `retty-net-helper` is
    /// installed and healthy, otherwise degrade cleanly to unprivileged `Env` proxy vars.
    /// Never silently enters `Tun` mode.
    #[default]
    Auto,
    /// Explicit rootless `userns+netns` virtual NIC mode (Phase 2). Selected only when
    /// explicitly chosen by the user and supported on the target host; degrades to `Env`
    /// if unavailable.
    Tun,
    /// Unprivileged environment-variable proxy injection (`HTTP_PROXY`/`HTTPS_PROXY`/
    /// `ALL_PROXY`) only. Never probes privileged helpers.
    Env,
}

impl NetworkShareMode {
    pub fn is_default(&self) -> bool {
        *self == Self::Auto
    }
}

/// Effective network sharing driver currently applied to a host's sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActiveNetworkDriver {
    Disabled,
    Env,
    Ebpf,
    Tun,
}

/// Capability report returned by probing a remote host's optional driver helpers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriverCapability {
    pub ebpf_ready: bool,
    pub ebpf_reason: Option<String>,
    pub tun_ready: bool,
    pub tun_reason: Option<String>,
}

/// On-demand derived status projection for UI and `retty context --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostNetworkStatus {
    pub host: String,
    pub enabled: bool,
    pub desired: NetworkShareMode,
    pub active: ActiveNetworkDriver,
    pub probing: bool,
    pub degraded_from: Option<ActiveNetworkDriver>,
    pub reason: Option<String>,
}

/// Events fed into `NetworkModeCore::step`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkEvent {
    /// User or config enabled/disabled network sharing or changed its desired mode.
    ConfigureHost {
        host: String,
        enabled: bool,
        mode: NetworkShareMode,
    },
    /// Async capability probe completed for `host` under fencing token `probe_id`.
    ProbeResult {
        host: String,
        probe_id: u64,
        capability: DriverCapability,
    },
    /// Active helper/TUN transport dropped at runtime; degrade safely to `Env`.
    DriverDropped { host: String, reason: String },
    /// Host was disconnected or removed from workspace state.
    RemoveHost { host: String },
}

/// Explicit side-effect instructions returned by `NetworkModeCore::step`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkEffect {
    /// Probe the host's optional eBPF helper / TUN capabilities under `probe_id`.
    ProbeDriver {
        host: String,
        mode: NetworkShareMode,
        probe_id: u64,
    },
    /// Apply or switch the active driver for `host`'s remote sessions.
    ApplyDriver {
        host: String,
        driver: ActiveNetworkDriver,
    },
    /// Surface a non-fatal graceful downgrade notice in UI / diagnostics.
    NotifyDegraded {
        host: String,
        from: ActiveNetworkDriver,
        to: ActiveNetworkDriver,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HostState {
    enabled: bool,
    mode: NetworkShareMode,
    active: ActiveNetworkDriver,
    pending_probe: Option<u64>,
    degraded_from: Option<ActiveNetworkDriver>,
    reason: Option<String>,
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: NetworkShareMode::Auto,
            active: ActiveNetworkDriver::Disabled,
            pending_probe: None,
            degraded_from: None,
            reason: None,
        }
    }
}

/// Pure control-plane state machine managing per-host transparent network drivers.
#[derive(Debug, Default)]
pub struct NetworkModeCore {
    hosts: HashMap<String, HostState>,
    next_probe_id: u64,
}

impl NetworkModeCore {
    pub fn new() -> Self {
        Self::default()
    }

    fn alloc_probe_id(&mut self) -> u64 {
        self.next_probe_id = self.next_probe_id.wrapping_add(1).max(1);
        self.next_probe_id
    }

    pub fn active_driver(&self, host: &str) -> ActiveNetworkDriver {
        self.hosts
            .get(host)
            .map_or(ActiveNetworkDriver::Disabled, |s| s.active)
    }

    pub fn pending_probe_id(&self, host: &str) -> Option<u64> {
        self.hosts.get(host).and_then(|s| s.pending_probe)
    }

    pub fn status(&self, host: &str) -> HostNetworkStatus {
        match self.hosts.get(host) {
            Some(s) => HostNetworkStatus {
                host: host.to_owned(),
                enabled: s.enabled,
                desired: s.mode,
                active: s.active,
                probing: s.pending_probe.is_some(),
                degraded_from: s.degraded_from,
                reason: s.reason.clone(),
            },
            None => HostNetworkStatus {
                host: host.to_owned(),
                enabled: false,
                desired: NetworkShareMode::Auto,
                active: ActiveNetworkDriver::Disabled,
                probing: false,
                degraded_from: None,
                reason: None,
            },
        }
    }

    pub fn step(&mut self, event: NetworkEvent) -> Vec<NetworkEffect> {
        match event {
            NetworkEvent::ConfigureHost {
                host,
                enabled,
                mode,
            } => self.handle_configure(host, enabled, mode),
            NetworkEvent::ProbeResult {
                host,
                probe_id,
                capability,
            } => self.handle_probe_result(host, probe_id, capability),
            NetworkEvent::DriverDropped { host, reason } => {
                self.handle_driver_dropped(host, reason)
            }
            NetworkEvent::RemoveHost { host } => self.handle_remove_host(host),
        }
    }

    fn handle_configure(
        &mut self,
        host: String,
        enabled: bool,
        mode: NetworkShareMode,
    ) -> Vec<NetworkEffect> {
        let mut effects = Vec::new();
        if !enabled {
            let prev = self.hosts.get(&host).cloned().unwrap_or_default();
            let was_active = prev.active != ActiveNetworkDriver::Disabled;
            self.hosts.insert(
                host.clone(),
                HostState {
                    enabled: false,
                    mode,
                    active: ActiveNetworkDriver::Disabled,
                    pending_probe: None,
                    degraded_from: None,
                    reason: None,
                },
            );
            if was_active {
                effects.push(NetworkEffect::ApplyDriver {
                    host,
                    driver: ActiveNetworkDriver::Disabled,
                });
            }
            return effects;
        }

        let prev = self.hosts.get(&host).cloned().unwrap_or_default();
        // Idempotent reconfiguration when already enabled in the same mode and settled on its target.
        if prev.enabled
            && prev.mode == mode
            && (mode == NetworkShareMode::Env
                || prev.pending_probe.is_some()
                || (mode == NetworkShareMode::Auto && prev.active == ActiveNetworkDriver::Ebpf)
                || (mode == NetworkShareMode::Tun && prev.active == ActiveNetworkDriver::Tun))
        {
            return effects;
        }

        match mode {
            NetworkShareMode::Env => {
                let prev_active = prev.active;
                self.hosts.insert(
                    host.clone(),
                    HostState {
                        enabled: true,
                        mode,
                        active: ActiveNetworkDriver::Env,
                        pending_probe: None,
                        degraded_from: None,
                        reason: None,
                    },
                );
                if prev_active != ActiveNetworkDriver::Env {
                    effects.push(NetworkEffect::ApplyDriver {
                        host,
                        driver: ActiveNetworkDriver::Env,
                    });
                }
            }
            NetworkShareMode::Auto | NetworkShareMode::Tun => {
                // Immediately establish safe zero-privilege Env fallback while probing
                // optional transparent drivers so new terminals never block on probing.
                let probe_id = self.alloc_probe_id();
                let prev_active = prev.active;
                self.hosts.insert(
                    host.clone(),
                    HostState {
                        enabled: true,
                        mode,
                        active: ActiveNetworkDriver::Env,
                        pending_probe: Some(probe_id),
                        degraded_from: None,
                        reason: None,
                    },
                );
                if prev_active != ActiveNetworkDriver::Env {
                    effects.push(NetworkEffect::ApplyDriver {
                        host: host.clone(),
                        driver: ActiveNetworkDriver::Env,
                    });
                }
                effects.push(NetworkEffect::ProbeDriver {
                    host,
                    mode,
                    probe_id,
                });
            }
        }
        effects
    }

    fn handle_probe_result(
        &mut self,
        host: String,
        probe_id: u64,
        capability: DriverCapability,
    ) -> Vec<NetworkEffect> {
        let Some(state) = self.hosts.get_mut(&host) else {
            return Vec::new();
        };
        if state.pending_probe != Some(probe_id) {
            // Stale, duplicate, or cancelled probe callback: discard silently.
            return Vec::new();
        }
        state.pending_probe = None;

        match state.mode {
            NetworkShareMode::Auto => {
                // Hard invariant: Auto ONLY upgrades to Ebpf, NEVER to Tun.
                if capability.ebpf_ready {
                    state.active = ActiveNetworkDriver::Ebpf;
                    state.degraded_from = None;
                    state.reason = None;
                    vec![NetworkEffect::ApplyDriver {
                        host,
                        driver: ActiveNetworkDriver::Ebpf,
                    }]
                } else {
                    let reason = capability
                        .ebpf_reason
                        .filter(|r| !r.trim().is_empty())
                        .unwrap_or_else(|| "eBPF helper unavailable".to_owned());
                    state.active = ActiveNetworkDriver::Env;
                    state.degraded_from = Some(ActiveNetworkDriver::Ebpf);
                    state.reason = Some(reason.clone());
                    vec![NetworkEffect::NotifyDegraded {
                        host,
                        from: ActiveNetworkDriver::Ebpf,
                        to: ActiveNetworkDriver::Env,
                        reason,
                    }]
                }
            }
            NetworkShareMode::Tun => {
                if capability.tun_ready {
                    state.active = ActiveNetworkDriver::Tun;
                    state.degraded_from = None;
                    state.reason = None;
                    vec![NetworkEffect::ApplyDriver {
                        host,
                        driver: ActiveNetworkDriver::Tun,
                    }]
                } else {
                    let reason = capability
                        .tun_reason
                        .filter(|r| !r.trim().is_empty())
                        .unwrap_or_else(|| "TUN driver unavailable".to_owned());
                    state.active = ActiveNetworkDriver::Env;
                    state.degraded_from = Some(ActiveNetworkDriver::Tun);
                    state.reason = Some(reason.clone());
                    vec![NetworkEffect::NotifyDegraded {
                        host,
                        from: ActiveNetworkDriver::Tun,
                        to: ActiveNetworkDriver::Env,
                        reason,
                    }]
                }
            }
            NetworkShareMode::Env => unreachable!("Env mode never schedules a probe"),
        }
    }

    fn handle_driver_dropped(&mut self, host: String, reason: String) -> Vec<NetworkEffect> {
        let Some(state) = self.hosts.get_mut(&host) else {
            return Vec::new();
        };
        if !matches!(
            state.active,
            ActiveNetworkDriver::Ebpf | ActiveNetworkDriver::Tun
        ) {
            return Vec::new();
        }
        let from = state.active;
        let clean_reason = if reason.trim().is_empty() {
            "transparent network driver disconnected".to_owned()
        } else {
            reason
        };
        state.active = ActiveNetworkDriver::Env;
        state.degraded_from = Some(from);
        state.reason = Some(clean_reason.clone());
        vec![
            NetworkEffect::ApplyDriver {
                host: host.clone(),
                driver: ActiveNetworkDriver::Env,
            },
            NetworkEffect::NotifyDegraded {
                host,
                from,
                to: ActiveNetworkDriver::Env,
                reason: clean_reason,
            },
        ]
    }

    fn handle_remove_host(&mut self, host: String) -> Vec<NetworkEffect> {
        let Some(prev) = self.hosts.remove(&host) else {
            return Vec::new();
        };
        if prev.active != ActiveNetworkDriver::Disabled {
            vec![NetworkEffect::ApplyDriver {
                host,
                driver: ActiveNetworkDriver::Disabled,
            }]
        } else {
            Vec::new()
        }
    }
}
