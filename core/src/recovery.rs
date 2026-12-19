//! Pure, zero-I/O state machine for daemon session reconnection, bounded exponential
//! backoff, sleep-wake clock-skew detection, and generation-fenced host health probes.
//!
//! All timestamps arrive explicitly as monotonic milliseconds (`now_mono_ms`) and wall-clock
//! milliseconds (`now_wall_ms`); zero `Instant::now()` / `SystemTime::now()` / thread I/O.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub const HEALTH_INTERVAL_MS: u64 = 30_000;
pub const MIN_PROBE_INTERVAL_MS: u64 = 3_000;
pub const SLEEP_SKEW_MS: u64 = 5_000;
pub const RETRY_POLL_WAKE_MS: u64 = 100;

const BACKOFF_SECS: [u64; 6] = [1, 2, 5, 10, 30, 60];

/// Bounded exponential retry backoff (`1 / 2 / 5 / 10 / 30 / 60s`).
pub fn backoff_delay_ms(count: usize) -> u64 {
    BACKOFF_SECS[count.min(BACKOFF_SECS.len() - 1)] * 1_000
}

/// Detects system suspend/resume from monotonic vs. wall-clock skew.
/// Monotonic clocks stop during sleep on macOS/Linux while wall time advances.
pub fn system_resumed(
    prev_mono_ms: u64,
    prev_wall_ms: u64,
    cur_mono_ms: u64,
    cur_wall_ms: u64,
) -> bool {
    let mono = cur_mono_ms.saturating_sub(prev_mono_ms);
    match cur_wall_ms.checked_sub(prev_wall_ms) {
        Some(wall) => wall > mono.saturating_add(SLEEP_SKEW_MS),
        None => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Attempt {
    due_ms: u64,
    count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoverySessionStatus {
    Running,
    Connecting,
    Lost { needs_login: bool },
    Inactive,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoverySessionSnapshot {
    pub id: usize,
    pub host: String,
    pub hosted_remote: bool,
    pub has_daemon_id: bool,
    pub status: RecoverySessionStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryEvent {
    /// OS network route or wake notification: coalesce health probes for all active hosts.
    NetworkChanged,
    /// Cancel local retry tracking for a closed/manually disconnected terminal.
    CancelSession { id: usize },
    /// Cancel all remote backoff and probe state for a manually disconnected host.
    CancelHost { host: String },
    /// The single serialized local reattach worker finished (success or failure).
    LocalReattachFinished { id: usize },
    /// Shell could not spawn a probe for `host` (e.g., host already disconnected).
    ProbeSpawnRejected { host: String, probe_id: u64 },
    /// A health probe completed on a worker thread.
    ProbeFinished {
        host: String,
        probe_id: u64,
        /// False when the host connection was replaced while the probe was in flight.
        current_generation: bool,
        ok: bool,
        error: Option<String>,
    },
    /// Advance virtual clocks and reconcile recovery/probe schedules against session snapshots.
    Tick {
        now_mono_ms: u64,
        now_wall_ms: u64,
        window_focused: bool,
        sessions: Vec<RecoverySessionSnapshot>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryEffect {
    StartProbe {
        host: String,
        probe_id: u64,
    },
    DisconnectHostSessions {
        host: String,
        error: String,
    },
    RecoverLocal {
        id: usize,
    },
    RecoverRemote {
        host: String,
        session_ids: Vec<usize>,
    },
    WakeAfter(Duration),
}

#[cfg(any(test, feature = "harness"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRecoverySnapshot {
    pub retry_due_ms: Option<u64>,
    pub retry_count: Option<usize>,
    pub active_probe: Option<u64>,
    pub pending_probe: bool,
    pub probe_ready_ms: Option<u64>,
}

/// Pure, zero-I/O recovery & health-probe coordinator.
#[derive(Debug, Default)]
pub struct RecoveryCore {
    local_retries: HashMap<usize, Attempt>,
    remote_retries: HashMap<String, Attempt>,
    local_in_flight: Option<usize>,
    active_probes: HashMap<String, u64>,
    pending_probes: HashSet<String>,
    probe_ready_ms: HashMap<String, u64>,
    next_probe_id: u64,
    next_health_ms: Option<u64>,
    check_all: bool,
    last_focus: Option<bool>,
    last_clock: Option<(u64, u64)>,
}

impl RecoveryCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_remote_retry(&self, host: &str) -> bool {
        self.remote_retries.contains_key(host)
    }

    pub fn remote_retry_count(&self, host: &str) -> Option<usize> {
        self.remote_retries.get(host).map(|a| a.count)
    }

    pub fn remote_retry_len(&self) -> usize {
        self.remote_retries.len()
    }

    pub fn is_probe_pending(&self, host: &str) -> bool {
        self.pending_probes.contains(host)
    }

    pub fn active_probe(&self, host: &str) -> Option<u64> {
        self.active_probes.get(host).copied()
    }

    pub fn local_in_flight(&self) -> Option<usize> {
        self.local_in_flight
    }

    pub fn set_next_health_ms(&mut self, due_ms: Option<u64>) {
        self.next_health_ms = due_ms;
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn insert_synthetic_probe(&mut self, host: impl Into<String>, probe_id: u64) {
        self.active_probes.insert(host.into(), probe_id);
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn host_snapshot(&self, host: &str) -> HostRecoverySnapshot {
        HostRecoverySnapshot {
            retry_due_ms: self.remote_retries.get(host).map(|a| a.due_ms),
            retry_count: self.remote_retries.get(host).map(|a| a.count),
            active_probe: self.active_probes.get(host).copied(),
            pending_probe: self.pending_probes.contains(host),
            probe_ready_ms: self.probe_ready_ms.get(host).copied(),
        }
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn local_retry_count(&self, id: usize) -> Option<usize> {
        self.local_retries.get(&id).map(|a| a.count)
    }

    pub fn step(&mut self, event: RecoveryEvent) -> Vec<RecoveryEffect> {
        match event {
            RecoveryEvent::NetworkChanged => {
                self.check_all = true;
                Vec::new()
            }
            RecoveryEvent::CancelSession { id } => {
                self.local_retries.remove(&id);
                if self.local_in_flight == Some(id) {
                    self.local_in_flight = None;
                }
                Vec::new()
            }
            RecoveryEvent::CancelHost { host } => {
                self.remote_retries.remove(&host);
                self.pending_probes.remove(&host);
                self.probe_ready_ms.remove(&host);
                self.active_probes.remove(&host);
                Vec::new()
            }
            RecoveryEvent::LocalReattachFinished { id } => {
                if self.local_in_flight == Some(id) {
                    self.local_in_flight = None;
                }
                Vec::new()
            }
            RecoveryEvent::ProbeSpawnRejected { host, probe_id } => {
                if self.active_probes.get(&host) == Some(&probe_id) {
                    self.active_probes.remove(&host);
                }
                Vec::new()
            }
            RecoveryEvent::ProbeFinished {
                host,
                probe_id,
                current_generation,
                ok,
                error,
            } => {
                if self.active_probes.get(&host) != Some(&probe_id) {
                    return Vec::new();
                }
                self.active_probes.remove(&host);
                if !current_generation {
                    // The old connection was replaced while the probe was in flight:
                    // validate the replacement rather than tearing it down with a stale error.
                    self.pending_probes.insert(host);
                    return Vec::new();
                }
                if ok {
                    self.remote_retries.remove(&host);
                    Vec::new()
                } else {
                    vec![RecoveryEffect::DisconnectHostSessions {
                        host,
                        error: error.unwrap_or_else(|| "host probe failed".into()),
                    }]
                }
            }
            RecoveryEvent::Tick {
                now_mono_ms,
                now_wall_ms,
                window_focused,
                sessions,
            } => self.handle_tick(now_mono_ms, now_wall_ms, window_focused, &sessions),
        }
    }

    fn handle_tick(
        &mut self,
        now_mono_ms: u64,
        now_wall_ms: u64,
        window_focused: bool,
        sessions: &[RecoverySessionSnapshot],
    ) -> Vec<RecoveryEffect> {
        let mut effects = Vec::new();

        if self
            .last_clock
            .is_some_and(|(pm, pw)| system_resumed(pm, pw, now_mono_ms, now_wall_ms))
            || (window_focused && self.last_focus == Some(false))
        {
            self.check_all = true;
        }
        self.last_clock = Some((now_mono_ms, now_wall_ms));
        self.last_focus = Some(window_focused);

        let periodic = self.next_health_ms.is_none_or(|due| due <= now_mono_ms);
        if periodic {
            self.next_health_ms = Some(now_mono_ms.saturating_add(HEALTH_INTERVAL_MS));
        } else if let Some(due) = self.next_health_ms {
            effects.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                due.saturating_sub(now_mono_ms),
            )));
        }

        if std::mem::take(&mut self.check_all) || periodic {
            for session in sessions {
                if session.hosted_remote
                    && matches!(
                        session.status,
                        RecoverySessionStatus::Running
                            | RecoverySessionStatus::Lost { needs_login: false }
                    )
                {
                    self.pending_probes.insert(session.host.clone());
                }
            }
        }

        // Start eligible probes in deterministic host order.
        let mut pending: Vec<String> = self.pending_probes.iter().cloned().collect();
        pending.sort();
        for host in pending {
            if self.active_probes.contains_key(&host) {
                continue;
            }
            let ready = self
                .probe_ready_ms
                .get(&host)
                .copied()
                .unwrap_or(now_mono_ms);
            if ready > now_mono_ms {
                effects.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                    ready - now_mono_ms,
                )));
                continue;
            }
            self.pending_probes.remove(&host);
            self.next_probe_id = self.next_probe_id.wrapping_add(1).max(1);
            let probe_id = self.next_probe_id;
            self.probe_ready_ms.insert(
                host.clone(),
                now_mono_ms.saturating_add(MIN_PROBE_INTERVAL_MS),
            );
            self.active_probes.insert(host.clone(), probe_id);
            effects.push(RecoveryEffect::StartProbe { host, probe_id });
        }

        // Compute due local (serialized) and remote (per-host coalesced) retries.
        let mut local_due: Option<usize> = None;
        let mut remote_lost: HashMap<String, Vec<usize>> = HashMap::new();
        let mut active_local: HashSet<usize> = HashSet::new();
        let mut connecting_remote: HashSet<String> = HashSet::new();

        for session in sessions {
            if !session.hosted_remote
                && matches!(
                    session.status,
                    RecoverySessionStatus::Lost { .. } | RecoverySessionStatus::Connecting
                )
            {
                active_local.insert(session.id);
            }
            if session.hosted_remote && session.status == RecoverySessionStatus::Connecting {
                connecting_remote.insert(session.host.clone());
            }

            let RecoverySessionStatus::Lost { needs_login } = session.status else {
                continue;
            };
            if !session.has_daemon_id || needs_login {
                continue;
            }
            if session.hosted_remote {
                remote_lost
                    .entry(session.host.clone())
                    .or_default()
                    .push(session.id);
            } else {
                let retry = self.local_retries.entry(session.id).or_insert(Attempt {
                    due_ms: now_mono_ms.saturating_add(backoff_delay_ms(0)),
                    count: 0,
                });
                if retry.due_ms > now_mono_ms {
                    effects.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                        retry.due_ms - now_mono_ms,
                    )));
                } else if local_due.is_none() && self.local_in_flight.is_none() {
                    retry.count = retry.count.saturating_add(1);
                    retry.due_ms = now_mono_ms.saturating_add(backoff_delay_ms(retry.count));
                    local_due = Some(session.id);
                }
            }
        }

        self.local_retries.retain(|id, _| active_local.contains(id));
        self.remote_retries
            .retain(|host, _| remote_lost.contains_key(host) || connecting_remote.contains(host));

        let mut remote_hosts: Vec<String> = remote_lost.keys().cloned().collect();
        remote_hosts.sort();
        let mut remote_due: Option<(String, Vec<usize>)> = None;
        for host in remote_hosts {
            let ids = remote_lost.remove(&host).unwrap_or_default();
            let retry = self.remote_retries.entry(host.clone()).or_insert(Attempt {
                due_ms: now_mono_ms.saturating_add(backoff_delay_ms(0)),
                count: 0,
            });
            if retry.due_ms > now_mono_ms {
                effects.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                    retry.due_ms - now_mono_ms,
                )));
            } else if remote_due.is_none() {
                retry.count = retry.count.saturating_add(1);
                retry.due_ms = now_mono_ms.saturating_add(backoff_delay_ms(retry.count));
                remote_due = Some((host, ids));
            }
        }

        if let Some(id) = local_due {
            self.local_in_flight = Some(id);
            effects.push(RecoveryEffect::RecoverLocal { id });
            effects.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                RETRY_POLL_WAKE_MS,
            )));
        }
        if let Some((host, session_ids)) = remote_due {
            effects.push(RecoveryEffect::RecoverRemote { host, session_ids });
            effects.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                RETRY_POLL_WAKE_MS,
            )));
        }

        effects
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_monotonic_and_capped_at_60s() {
        assert_eq!(backoff_delay_ms(0), 1_000);
        assert_eq!(backoff_delay_ms(1), 2_000);
        assert_eq!(backoff_delay_ms(2), 5_000);
        assert_eq!(backoff_delay_ms(3), 10_000);
        assert_eq!(backoff_delay_ms(4), 30_000);
        assert_eq!(backoff_delay_ms(5), 60_000);
        assert_eq!(backoff_delay_ms(100), 60_000);
    }

    #[test]
    fn wake_detection_catches_sleep_skew_and_ignores_normal_gaps() {
        assert!(!system_resumed(1_000, 10_000, 21_000, 30_000));
        assert!(!system_resumed(1_000, 10_000, 2_000, 16_000)); // skew == 5s boundary, not strictly >
        assert!(system_resumed(1_000, 10_000, 2_000, 16_001));
        assert!(system_resumed(1_000, 10_000, 2_000, 9_500)); // wall clock jumped backward
    }

    #[test]
    fn virtual_clock_does_not_fire_backoff_before_due_and_fires_at_exact_boundary() {
        let mut core = RecoveryCore::new();
        core.set_next_health_ms(Some(100_000));
        let sessions = vec![RecoverySessionSnapshot {
            id: 1,
            host: "gpu".into(),
            hosted_remote: true,
            has_daemon_id: true,
            status: RecoverySessionStatus::Lost { needs_login: false },
        }];

        // Initial tick arms 1000ms backoff without firing early.
        let fx0 = core.step(RecoveryEvent::Tick {
            now_mono_ms: 10_000,
            now_wall_ms: 10_000,
            window_focused: true,
            sessions: sessions.clone(),
        });
        assert!(
            !fx0.iter()
                .any(|e| matches!(e, RecoveryEffect::RecoverRemote { .. }))
        );

        // 1ms before deadline: MUST NOT fire early!
        let fx_early = core.step(RecoveryEvent::Tick {
            now_mono_ms: 10_999,
            now_wall_ms: 10_999,
            window_focused: true,
            sessions: sessions.clone(),
        });
        assert!(
            !fx_early
                .iter()
                .any(|e| matches!(e, RecoveryEffect::RecoverRemote { .. }))
        );

        // Exact deadline: fires RecoverRemote once and advances retry count.
        let fx_due = core.step(RecoveryEvent::Tick {
            now_mono_ms: 11_000,
            now_wall_ms: 11_000,
            window_focused: true,
            sessions,
        });
        assert!(fx_due.contains(&RecoveryEffect::RecoverRemote {
            host: "gpu".into(),
            session_ids: vec![1],
        }));
        assert_eq!(core.remote_retry_count("gpu"), Some(1));
    }
}
