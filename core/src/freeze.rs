//! Pure, zero-I/O control-plane state machine for Agent-first graceful Freeze / Thaw (`FreezeCore`).
//!
//! Coordinates explicit pre-shutdown workspace freezing and post-reboot thawing without
//! ever touching the filesystem, OS signals, PTY bytes, or system wall clock directly:
//! - Tracks explicit `Idle -> Confirming -> Draining -> Frozen / Blocked` lifecycle.
//! - Fences every asynchronous drain callback and disk commit with a monotonic `freeze_id`.
//! - Never silently `SIGKILL`s still-running processes on drain timeout; surfaces a timeout
//!   decision (`WaitMore`, `CommitNow`, or `Cancel`) to the user instead.
//! - Protects corrupted on-disk `freeze.json` files by entering `Blocked` and refusing
//!   to overwrite original bytes until repaired.

use std::collections::BTreeSet;
use std::time::Duration;

pub const DEFAULT_DRAIN_TIMEOUT_SECS: f64 = 8.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FreezeScope {
    Workspace,
    Host(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FreezePhase {
    Idle,
    Confirming,
    Draining,
    Frozen,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainSignal {
    SigTerm,
    SigHup,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreezeSessionItem {
    pub terminal_id: usize,
    pub host: String,
    pub is_agent: bool,
    pub agent_name: Option<String>,
    pub agent_busy: bool,
    pub has_resume_cmd: bool,
    pub env_var_count: usize,
    pub redacted_env_count: usize,
    pub alive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenSummary {
    pub freeze_id: u64,
    pub scope: FreezeScope,
    pub created_at_secs: u64,
    pub agent_count: usize,
    pub plain_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FreezeWarn {
    UnconsumedSnapshot,
    SnapshotBlocked(String),
    PersistFailed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FreezeEvent {
    LoadSnapshot(Result<Option<FrozenSummary>, String>),
    BeginFreeze {
        scope: FreezeScope,
        items: Vec<FreezeSessionItem>,
    },
    ToggleSkip {
        terminal_id: usize,
    },
    ConfirmFreeze {
        drain_timeout_secs: f64,
    },
    CancelFreeze,
    SessionExited {
        freeze_id: u64,
        terminal_id: usize,
    },
    Tick,
    WaitMore {
        extra_secs: f64,
    },
    CommitNow {
        freeze_id: u64,
    },
    CommitResult {
        freeze_id: u64,
        result: Result<FrozenSummary, String>,
    },
    EmergencyCommitted(FrozenSummary),
    Thaw,
    DismissSnapshot,
    RepairCleared,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FreezeEffect {
    SendGracefulStop {
        freeze_id: u64,
        terminal_id: usize,
        signal: DrainSignal,
    },
    WakeAfter(Duration),
    DrainTimedOut {
        freeze_id: u64,
        remaining: Vec<usize>,
    },
    CommitSnapshot {
        freeze_id: u64,
        scope: FreezeScope,
        skipped_terminals: Vec<usize>,
    },
    ExecuteThaw {
        freeze_id: u64,
    },
    ArchiveConsumedSnapshot {
        freeze_id: u64,
    },
    Warn(FreezeWarn),
}

#[derive(Clone, Debug, PartialEq)]
struct ConfirmState {
    scope: FreezeScope,
    items: Vec<FreezeSessionItem>,
    skipped: BTreeSet<usize>,
}

#[derive(Clone, Debug, PartialEq)]
struct DrainState {
    freeze_id: u64,
    scope: FreezeScope,
    skipped: BTreeSet<usize>,
    pending_exit: BTreeSet<usize>,
    deadline: f64,
    timed_out: bool,
    commit_sent: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum State {
    #[default]
    Idle,
    Confirming(ConfirmState),
    Draining(DrainState),
    Frozen(FrozenSummary),
    Blocked(String),
}

#[derive(Clone, Debug, Default)]
pub struct FreezeCore {
    state: State,
    next_freeze_id: u64,
}

impl FreezeCore {
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            next_freeze_id: 0,
        }
    }

    pub fn phase(&self) -> FreezePhase {
        match &self.state {
            State::Idle => FreezePhase::Idle,
            State::Confirming(_) => FreezePhase::Confirming,
            State::Draining(_) => FreezePhase::Draining,
            State::Frozen(_) => FreezePhase::Frozen,
            State::Blocked(_) => FreezePhase::Blocked,
        }
    }

    pub fn frozen_summary(&self) -> Option<&FrozenSummary> {
        match &self.state {
            State::Frozen(summary) => Some(summary),
            _ => None,
        }
    }

    pub fn blocked_reason(&self) -> Option<&str> {
        match &self.state {
            State::Blocked(reason) => Some(reason),
            _ => None,
        }
    }

    pub fn confirming_items(&self) -> &[FreezeSessionItem] {
        match &self.state {
            State::Confirming(cfg) => &cfg.items,
            _ => &[],
        }
    }

    pub fn confirming_scope(&self) -> Option<&FreezeScope> {
        match &self.state {
            State::Confirming(cfg) => Some(&cfg.scope),
            _ => None,
        }
    }

    pub fn is_skipped(&self, terminal_id: usize) -> bool {
        match &self.state {
            State::Confirming(cfg) => cfg.skipped.contains(&terminal_id),
            State::Draining(drain) => drain.skipped.contains(&terminal_id),
            _ => false,
        }
    }

    pub fn busy_agent_count(&self) -> usize {
        self.confirming_items()
            .iter()
            .filter(|item| item.is_agent && item.agent_busy && !self.is_skipped(item.terminal_id))
            .count()
    }

    pub fn draining_remaining(&self) -> Vec<usize> {
        match &self.state {
            State::Draining(drain) => drain.pending_exit.iter().copied().collect(),
            _ => Vec::new(),
        }
    }

    pub fn drain_timed_out(&self) -> bool {
        matches!(&self.state, State::Draining(drain) if drain.timed_out)
    }

    pub fn active_freeze_id(&self) -> Option<u64> {
        match &self.state {
            State::Draining(drain) => Some(drain.freeze_id),
            State::Frozen(summary) => Some(summary.freeze_id),
            _ => None,
        }
    }

    fn alloc_freeze_id(&mut self) -> u64 {
        self.next_freeze_id += 1;
        self.next_freeze_id
    }

    pub fn step(&mut self, event: FreezeEvent, now: f64) -> Vec<FreezeEffect> {
        match event {
            FreezeEvent::LoadSnapshot(outcome) => match &self.state {
                State::Idle | State::Frozen(_) | State::Blocked(_) => match outcome {
                    Ok(Some(summary)) => {
                        self.next_freeze_id = self.next_freeze_id.max(summary.freeze_id);
                        self.state = State::Frozen(summary);
                        Vec::new()
                    }
                    Ok(None) => {
                        self.state = State::Idle;
                        Vec::new()
                    }
                    Err(reason) => {
                        let msg = if reason.trim().is_empty() {
                            "freeze snapshot on disk is corrupted".to_owned()
                        } else {
                            reason
                        };
                        self.state = State::Blocked(msg.clone());
                        vec![FreezeEffect::Warn(FreezeWarn::SnapshotBlocked(msg))]
                    }
                },
                State::Confirming(_) | State::Draining(_) => Vec::new(),
            },

            FreezeEvent::BeginFreeze { scope, items } => match &self.state {
                State::Idle => {
                    self.state = State::Confirming(ConfirmState {
                        scope,
                        items,
                        skipped: BTreeSet::new(),
                    });
                    Vec::new()
                }
                State::Frozen(_) => vec![FreezeEffect::Warn(FreezeWarn::UnconsumedSnapshot)],
                State::Blocked(reason) => {
                    vec![FreezeEffect::Warn(FreezeWarn::SnapshotBlocked(
                        reason.clone(),
                    ))]
                }
                State::Confirming(_) | State::Draining(_) => Vec::new(),
            },

            FreezeEvent::ToggleSkip { terminal_id } => {
                if let State::Confirming(cfg) = &mut self.state
                    && cfg.items.iter().any(|item| item.terminal_id == terminal_id)
                    && !cfg.skipped.remove(&terminal_id)
                {
                    cfg.skipped.insert(terminal_id);
                }
                Vec::new()
            }

            FreezeEvent::ConfirmFreeze { drain_timeout_secs } => {
                let State::Confirming(cfg) = &self.state else {
                    return Vec::new();
                };
                let cfg = cfg.clone();
                let freeze_id = self.alloc_freeze_id();
                let timeout = if drain_timeout_secs.is_finite() && drain_timeout_secs > 0.0 {
                    drain_timeout_secs
                } else {
                    DEFAULT_DRAIN_TIMEOUT_SECS
                };
                let mut effects = Vec::new();
                let mut pending_exit = BTreeSet::new();
                for item in &cfg.items {
                    if !item.alive || cfg.skipped.contains(&item.terminal_id) {
                        continue;
                    }
                    pending_exit.insert(item.terminal_id);
                    let signal = if item.is_agent {
                        DrainSignal::SigTerm
                    } else {
                        DrainSignal::SigHup
                    };
                    effects.push(FreezeEffect::SendGracefulStop {
                        freeze_id,
                        terminal_id: item.terminal_id,
                        signal,
                    });
                }
                let commit_sent = pending_exit.is_empty();
                if commit_sent {
                    effects.push(FreezeEffect::CommitSnapshot {
                        freeze_id,
                        scope: cfg.scope.clone(),
                        skipped_terminals: cfg.skipped.iter().copied().collect(),
                    });
                } else {
                    effects.push(FreezeEffect::WakeAfter(Duration::from_secs_f64(timeout)));
                }
                self.state = State::Draining(DrainState {
                    freeze_id,
                    scope: cfg.scope,
                    skipped: cfg.skipped,
                    pending_exit,
                    deadline: now + timeout,
                    timed_out: false,
                    commit_sent,
                });
                effects
            }

            FreezeEvent::CancelFreeze => match &self.state {
                State::Confirming(_) | State::Draining(_) => {
                    self.state = State::Idle;
                    Vec::new()
                }
                State::Idle | State::Frozen(_) | State::Blocked(_) => Vec::new(),
            },

            FreezeEvent::SessionExited {
                freeze_id,
                terminal_id,
            } => {
                let State::Draining(drain) = &mut self.state else {
                    return Vec::new();
                };
                if drain.freeze_id != freeze_id || !drain.pending_exit.remove(&terminal_id) {
                    return Vec::new();
                }
                if drain.pending_exit.is_empty() && !drain.commit_sent {
                    drain.commit_sent = true;
                    drain.timed_out = false;
                    return vec![FreezeEffect::CommitSnapshot {
                        freeze_id,
                        scope: drain.scope.clone(),
                        skipped_terminals: drain.skipped.iter().copied().collect(),
                    }];
                }
                Vec::new()
            }

            FreezeEvent::Tick => {
                let State::Draining(drain) = &mut self.state else {
                    return Vec::new();
                };
                if drain.commit_sent || drain.pending_exit.is_empty() || drain.timed_out {
                    return Vec::new();
                }
                if now < drain.deadline {
                    return vec![FreezeEffect::WakeAfter(Duration::from_secs_f64(
                        (drain.deadline - now).max(0.001),
                    ))];
                }
                drain.timed_out = true;
                vec![FreezeEffect::DrainTimedOut {
                    freeze_id: drain.freeze_id,
                    remaining: drain.pending_exit.iter().copied().collect(),
                }]
            }

            FreezeEvent::WaitMore { extra_secs } => {
                let State::Draining(drain) = &mut self.state else {
                    return Vec::new();
                };
                if drain.commit_sent || !drain.timed_out {
                    return Vec::new();
                }
                let extra = if extra_secs.is_finite() && extra_secs > 0.0 {
                    extra_secs
                } else {
                    DEFAULT_DRAIN_TIMEOUT_SECS
                };
                drain.timed_out = false;
                drain.deadline = now + extra;
                vec![FreezeEffect::WakeAfter(Duration::from_secs_f64(extra))]
            }

            FreezeEvent::CommitNow { freeze_id } => {
                let State::Draining(drain) = &mut self.state else {
                    return Vec::new();
                };
                if drain.freeze_id != freeze_id || drain.commit_sent {
                    return Vec::new();
                }
                drain.commit_sent = true;
                drain.timed_out = false;
                vec![FreezeEffect::CommitSnapshot {
                    freeze_id,
                    scope: drain.scope.clone(),
                    skipped_terminals: drain.skipped.iter().copied().collect(),
                }]
            }

            FreezeEvent::CommitResult { freeze_id, result } => {
                let State::Draining(drain) = &self.state else {
                    return Vec::new();
                };
                if drain.freeze_id != freeze_id || !drain.commit_sent {
                    return Vec::new();
                }
                match result {
                    Ok(summary) => {
                        self.next_freeze_id = self.next_freeze_id.max(summary.freeze_id);
                        self.state = State::Frozen(summary);
                        Vec::new()
                    }
                    Err(reason) => {
                        let msg = if reason.trim().is_empty() {
                            "failed to persist freeze snapshot".to_owned()
                        } else {
                            reason
                        };
                        self.state = State::Blocked(msg.clone());
                        vec![FreezeEffect::Warn(FreezeWarn::PersistFailed(msg))]
                    }
                }
            }

            FreezeEvent::EmergencyCommitted(summary) => match &self.state {
                State::Idle => {
                    self.next_freeze_id = self.next_freeze_id.max(summary.freeze_id);
                    self.state = State::Frozen(summary);
                    Vec::new()
                }
                State::Confirming(_)
                | State::Draining(_)
                | State::Frozen(_)
                | State::Blocked(_) => Vec::new(),
            },

            FreezeEvent::Thaw => {
                let State::Frozen(summary) = &self.state else {
                    return Vec::new();
                };
                let freeze_id = summary.freeze_id;
                self.state = State::Idle;
                vec![
                    FreezeEffect::ExecuteThaw { freeze_id },
                    FreezeEffect::ArchiveConsumedSnapshot { freeze_id },
                ]
            }

            FreezeEvent::DismissSnapshot => {
                let State::Frozen(summary) = &self.state else {
                    return Vec::new();
                };
                let freeze_id = summary.freeze_id;
                self.state = State::Idle;
                vec![FreezeEffect::ArchiveConsumedSnapshot { freeze_id }]
            }

            FreezeEvent::RepairCleared => {
                if matches!(self.state, State::Blocked(_)) {
                    self.state = State::Idle;
                }
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: usize, is_agent: bool, agent_busy: bool, alive: bool) -> FreezeSessionItem {
        FreezeSessionItem {
            terminal_id: id,
            host: "local".into(),
            is_agent,
            agent_name: is_agent.then(|| "DemoAgent".into()),
            agent_busy,
            has_resume_cmd: is_agent,
            env_var_count: if is_agent { 3 } else { 0 },
            redacted_env_count: if is_agent { 1 } else { 0 },
            alive,
        }
    }

    fn summary(id: u64) -> FrozenSummary {
        FrozenSummary {
            freeze_id: id,
            scope: FreezeScope::Workspace,
            created_at_secs: 1_700_000_000,
            agent_count: 1,
            plain_count: 1,
        }
    }

    #[test]
    fn full_freeze_drain_commit_and_thaw_lifecycle() {
        let mut core = FreezeCore::new();
        assert_eq!(core.phase(), FreezePhase::Idle);
        assert!(core.frozen_summary().is_none());
        assert!(core.blocked_reason().is_none());
        assert!(core.confirming_scope().is_none());
        assert!(core.confirming_items().is_empty());
        assert!(!core.is_skipped(1));
        assert!(core.draining_remaining().is_empty());
        assert!(!core.drain_timed_out());
        assert!(core.active_freeze_id().is_none());

        // Begin freeze with 1 busy agent, 1 plain shell, 1 dead shell.
        let fx = core.step(
            FreezeEvent::BeginFreeze {
                scope: FreezeScope::Workspace,
                items: vec![
                    item(1, true, true, true),
                    item(2, false, false, true),
                    item(3, false, false, false),
                ],
            },
            10.0,
        );
        assert!(fx.is_empty());
        assert_eq!(core.phase(), FreezePhase::Confirming);
        assert_eq!(core.confirming_scope(), Some(&FreezeScope::Workspace));
        assert_eq!(core.confirming_items().len(), 3);
        assert_eq!(core.busy_agent_count(), 1);

        // Toggle skip on terminal 1 and unknown id (ignored), then toggle back.
        assert!(
            core.step(FreezeEvent::ToggleSkip { terminal_id: 999 }, 10.1)
                .is_empty()
        );
        assert!(
            core.step(FreezeEvent::ToggleSkip { terminal_id: 1 }, 10.2)
                .is_empty()
        );
        assert!(core.is_skipped(1));
        assert_eq!(core.busy_agent_count(), 0);
        assert!(
            core.step(FreezeEvent::ToggleSkip { terminal_id: 1 }, 10.3)
                .is_empty()
        );
        assert!(!core.is_skipped(1));
        assert_eq!(core.busy_agent_count(), 1);

        // Confirm freeze with non-positive timeout falls back to DEFAULT_DRAIN_TIMEOUT_SECS.
        let fx = core.step(
            FreezeEvent::ConfirmFreeze {
                drain_timeout_secs: 0.0,
            },
            20.0,
        );
        assert_eq!(core.phase(), FreezePhase::Draining);
        assert_eq!(core.active_freeze_id(), Some(1));
        assert_eq!(core.draining_remaining(), vec![1, 2]);
        assert!(!core.is_skipped(1));
        assert_eq!(
            fx,
            vec![
                FreezeEffect::SendGracefulStop {
                    freeze_id: 1,
                    terminal_id: 1,
                    signal: DrainSignal::SigTerm,
                },
                FreezeEffect::SendGracefulStop {
                    freeze_id: 1,
                    terminal_id: 2,
                    signal: DrainSignal::SigHup,
                },
                FreezeEffect::WakeAfter(Duration::from_secs_f64(DEFAULT_DRAIN_TIMEOUT_SECS)),
            ]
        );

        // Stale exit & commit callbacks are silently ignored.
        assert!(
            core.step(
                FreezeEvent::SessionExited {
                    freeze_id: 99,
                    terminal_id: 1
                },
                21.0
            )
            .is_empty()
        );
        assert!(
            core.step(
                FreezeEvent::CommitResult {
                    freeze_id: 1,
                    result: Ok(summary(1))
                },
                21.5
            )
            .is_empty()
        );

        // Tick before deadline schedules remaining wait, never times out early.
        let fx = core.step(FreezeEvent::Tick, 25.0);
        assert_eq!(fx, vec![FreezeEffect::WakeAfter(Duration::from_secs(3))]);
        assert!(!core.drain_timed_out());

        // First terminal exits.
        assert!(
            core.step(
                FreezeEvent::SessionExited {
                    freeze_id: 1,
                    terminal_id: 2
                },
                26.0
            )
            .is_empty()
        );
        assert_eq!(core.draining_remaining(), vec![1]);

        // Tick at deadline surfaces DrainTimedOut instead of SIGKILL.
        let fx = core.step(FreezeEvent::Tick, 28.0);
        assert_eq!(
            fx,
            vec![FreezeEffect::DrainTimedOut {
                freeze_id: 1,
                remaining: vec![1],
            }]
        );
        assert!(core.drain_timed_out());
        // Duplicate tick while timed out is idempotent no-op.
        assert!(core.step(FreezeEvent::Tick, 29.0).is_empty());

        // WaitMore extends deadline cleanly (and falls back on invalid <=0).
        let fx = core.step(FreezeEvent::WaitMore { extra_secs: -1.0 }, 30.0);
        assert_eq!(
            fx,
            vec![FreezeEffect::WakeAfter(Duration::from_secs_f64(
                DEFAULT_DRAIN_TIMEOUT_SECS
            ))]
        );
        assert!(!core.drain_timed_out());
        // WaitMore when not timed out is no-op.
        assert!(
            core.step(FreezeEvent::WaitMore { extra_secs: 5.0 }, 31.0)
                .is_empty()
        );

        // Remaining agent exits -> triggers CommitSnapshot.
        let fx = core.step(
            FreezeEvent::SessionExited {
                freeze_id: 1,
                terminal_id: 1,
            },
            32.0,
        );
        assert_eq!(
            fx,
            vec![FreezeEffect::CommitSnapshot {
                freeze_id: 1,
                scope: FreezeScope::Workspace,
                skipped_terminals: vec![],
            }]
        );
        // Tick after commit_sent is no-op.
        assert!(core.step(FreezeEvent::Tick, 40.0).is_empty());

        // CommitResult(Ok) moves to Frozen.
        assert!(
            core.step(
                FreezeEvent::CommitResult {
                    freeze_id: 1,
                    result: Ok(summary(1))
                },
                33.0
            )
            .is_empty()
        );
        assert_eq!(core.phase(), FreezePhase::Frozen);
        assert_eq!(core.frozen_summary(), Some(&summary(1)));
        assert_eq!(core.active_freeze_id(), Some(1));

        // BeginFreeze while unconsumed snapshot exists warns without clobbering.
        assert_eq!(
            core.step(
                FreezeEvent::BeginFreeze {
                    scope: FreezeScope::Workspace,
                    items: vec![],
                },
                34.0
            ),
            vec![FreezeEffect::Warn(FreezeWarn::UnconsumedSnapshot)]
        );
        assert_eq!(core.phase(), FreezePhase::Frozen);

        // One-click Thaw executes thaw & archives snapshot, returning to Idle.
        assert_eq!(
            core.step(FreezeEvent::Thaw, 35.0),
            vec![
                FreezeEffect::ExecuteThaw { freeze_id: 1 },
                FreezeEffect::ArchiveConsumedSnapshot { freeze_id: 1 },
            ]
        );
        assert_eq!(core.phase(), FreezePhase::Idle);
    }

    #[test]
    fn corrupt_snapshot_blocking_emergency_commit_and_force_commit() {
        let mut core = FreezeCore::new();

        // Corrupt load enters Blocked and refuses BeginFreeze.
        let fx = core.step(FreezeEvent::LoadSnapshot(Err("".into())), 1.0);
        assert_eq!(core.phase(), FreezePhase::Blocked);
        assert!(core.blocked_reason().is_some());
        assert!(matches!(
            fx.as_slice(),
            [FreezeEffect::Warn(FreezeWarn::SnapshotBlocked(_))]
        ));
        assert!(matches!(
            core.step(
                FreezeEvent::BeginFreeze {
                    scope: FreezeScope::Host("gpu".into()),
                    items: vec![],
                },
                2.0
            )
            .as_slice(),
            [FreezeEffect::Warn(FreezeWarn::SnapshotBlocked(_))]
        ));
        // EmergencyCommitted ignored while Blocked.
        assert!(
            core.step(FreezeEvent::EmergencyCommitted(summary(5)), 2.5)
                .is_empty()
        );
        assert_eq!(core.phase(), FreezePhase::Blocked);

        // RepairCleared returns to Idle; EmergencyCommitted transitions to Frozen.
        assert!(core.step(FreezeEvent::RepairCleared, 3.0).is_empty());
        assert_eq!(core.phase(), FreezePhase::Idle);
        assert!(
            core.step(FreezeEvent::EmergencyCommitted(summary(7)), 4.0)
                .is_empty()
        );
        assert_eq!(core.phase(), FreezePhase::Frozen);
        assert_eq!(
            core.step(FreezeEvent::DismissSnapshot, 5.0),
            vec![FreezeEffect::ArchiveConsumedSnapshot { freeze_id: 7 }]
        );
        assert_eq!(core.phase(), FreezePhase::Idle);

        // Confirm with zero alive targets emits CommitSnapshot immediately, and CommitResult(Err) enters Blocked.
        assert!(
            core.step(
                FreezeEvent::BeginFreeze {
                    scope: FreezeScope::Workspace,
                    items: vec![item(1, false, false, false)],
                },
                6.0
            )
            .is_empty()
        );
        let fx = core.step(
            FreezeEvent::ConfirmFreeze {
                drain_timeout_secs: 5.0,
            },
            7.0,
        );
        assert_eq!(
            fx,
            vec![FreezeEffect::CommitSnapshot {
                freeze_id: 8,
                scope: FreezeScope::Workspace,
                skipped_terminals: vec![],
            }]
        );
        let err_fx = core.step(
            FreezeEvent::CommitResult {
                freeze_id: 8,
                result: Err("disk full".into()),
            },
            8.0,
        );
        assert_eq!(core.phase(), FreezePhase::Blocked);
        assert_eq!(
            err_fx,
            vec![FreezeEffect::Warn(FreezeWarn::PersistFailed(
                "disk full".into()
            ))]
        );

        // LoadSnapshot(Ok(None)) recovers Blocked back to Idle cleanly.
        assert!(
            core.step(FreezeEvent::LoadSnapshot(Ok(None)), 9.0)
                .is_empty()
        );
        assert_eq!(core.phase(), FreezePhase::Idle);

        // CommitNow during Draining forces commit with matching freeze_id and ignores stale ids.
        core.step(
            FreezeEvent::BeginFreeze {
                scope: FreezeScope::Workspace,
                items: vec![item(1, true, true, true)],
            },
            10.0,
        );
        core.step(
            FreezeEvent::ConfirmFreeze {
                drain_timeout_secs: 5.0,
            },
            11.0,
        );
        assert!(
            core.step(FreezeEvent::CommitNow { freeze_id: 999 }, 12.0)
                .is_empty()
        );
        assert_eq!(
            core.step(FreezeEvent::CommitNow { freeze_id: 9 }, 12.5),
            vec![FreezeEffect::CommitSnapshot {
                freeze_id: 9,
                scope: FreezeScope::Workspace,
                skipped_terminals: vec![],
            }]
        );
        assert!(
            core.step(FreezeEvent::CommitNow { freeze_id: 9 }, 13.0)
                .is_empty()
        );
        assert!(
            core.step(
                FreezeEvent::CommitResult {
                    freeze_id: 9,
                    result: Err("".into())
                },
                14.0
            )
            .iter()
            .any(|e| matches!(e, FreezeEffect::Warn(FreezeWarn::PersistFailed(_))))
        );
        assert_eq!(core.phase(), FreezePhase::Blocked);

        // LoadSnapshot(Ok(Some)) transitions cleanly into Frozen; WaitMore with explicit positive secs works.
        core.step(FreezeEvent::LoadSnapshot(Ok(Some(summary(20)))), 15.0);
        assert_eq!(core.phase(), FreezePhase::Frozen);
        core.step(FreezeEvent::DismissSnapshot, 16.0);
        core.step(
            FreezeEvent::BeginFreeze {
                scope: FreezeScope::Workspace,
                items: vec![item(1, true, false, true)],
            },
            17.0,
        );
        core.step(
            FreezeEvent::ConfirmFreeze {
                drain_timeout_secs: 2.0,
            },
            18.0,
        );
        core.step(FreezeEvent::Tick, 20.0);
        assert_eq!(
            core.step(FreezeEvent::WaitMore { extra_secs: 4.0 }, 20.5),
            vec![FreezeEffect::WakeAfter(Duration::from_secs(4))]
        );
        core.step(FreezeEvent::CancelFreeze, 21.0);
        assert_eq!(core.phase(), FreezePhase::Idle);

        // No-op coverage on invalid-state transitions.
        assert!(core.step(FreezeEvent::CancelFreeze, 22.0).is_empty());
        assert!(core.step(FreezeEvent::Thaw, 22.0).is_empty());
        assert!(core.step(FreezeEvent::DismissSnapshot, 22.0).is_empty());
        assert!(
            core.step(
                FreezeEvent::ConfirmFreeze {
                    drain_timeout_secs: 2.0
                },
                22.0
            )
            .is_empty()
        );
        assert!(
            core.step(
                FreezeEvent::SessionExited {
                    freeze_id: 1,
                    terminal_id: 1
                },
                22.0
            )
            .is_empty()
        );
        assert!(core.step(FreezeEvent::Tick, 22.0).is_empty());
        assert!(
            core.step(FreezeEvent::WaitMore { extra_secs: 2.0 }, 22.0)
                .is_empty()
        );
        assert!(
            core.step(FreezeEvent::CommitNow { freeze_id: 1 }, 22.0)
                .is_empty()
        );
        assert!(
            core.step(
                FreezeEvent::CommitResult {
                    freeze_id: 1,
                    result: Ok(summary(1))
                },
                22.0
            )
            .is_empty()
        );
        assert!(core.step(FreezeEvent::RepairCleared, 22.0).is_empty());
        assert!(
            core.step(FreezeEvent::ToggleSkip { terminal_id: 1 }, 22.0)
                .is_empty()
        );
        assert!(
            core.step(FreezeEvent::LoadSnapshot(Err("bad".into())), 23.0)
                .iter()
                .any(|e| matches!(e, FreezeEffect::Warn(FreezeWarn::SnapshotBlocked(m)) if m == "bad"))
        );
        // LoadSnapshot ignored during Confirming/Draining; BeginFreeze ignored during Confirming/Draining.
        core.step(FreezeEvent::RepairCleared, 24.0);
        core.step(
            FreezeEvent::BeginFreeze {
                scope: FreezeScope::Workspace,
                items: vec![item(1, true, false, true)],
            },
            25.0,
        );
        assert!(
            core.step(FreezeEvent::LoadSnapshot(Ok(None)), 25.5)
                .is_empty()
        );
        assert!(
            core.step(
                FreezeEvent::BeginFreeze {
                    scope: FreezeScope::Workspace,
                    items: vec![],
                },
                25.6
            )
            .is_empty()
        );
    }
}
