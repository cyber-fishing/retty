//! Pure, zero-I/O state machine for guarded clipboard/file-drop uploads and
//! deferred terminal path insertion (Issue #31 / M4).
//!
//! Replaces the duplicated `uploading: HashSet<usize>` + `upload_jobs` + `deferred` +
//! `file_drop_hover` mutable state and inline `AppState::poll()` guards with one
//! immutable `PasteGuard`-based state machine.

use std::collections::{HashMap, HashSet};

/// Immutable fencing token bound to one terminal instance and input version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasteGuard {
    pub terminal: usize,
    pub session_instance: u64,
    pub input_version: u64,
    pub job_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasteSessionSnapshot {
    pub terminal: usize,
    pub alive: bool,
    pub visible: bool,
    pub session_instance: u64,
    pub input_version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveUpload {
    guard: PasteGuard,
    cancelling: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasteEvent {
    StartUpload {
        terminal: usize,
        session_instance: u64,
        input_version: u64,
        can_paste: bool,
    },
    /// Used by tests injecting synthetic completions with an explicit job id.
    #[cfg(any(test, feature = "harness"))]
    RegisterSyntheticJob {
        guard: PasteGuard,
    },
    SpawnFailed {
        terminal: usize,
        job_id: u64,
        error: String,
    },
    CancelUpload {
        terminal: usize,
    },
    UploadCompleted {
        guard: PasteGuard,
        result: Result<String, String>,
        current_session: Option<PasteSessionSnapshot>,
        can_paste: bool,
        preedit_active: bool,
    },
    TakeDeferred {
        terminal: usize,
        can_paste: bool,
        preedit_active: bool,
    },
    SetDropHover {
        terminal: usize,
        over: bool,
    },
    ClearDropHover,
    TerminalReset {
        terminal: usize,
    },
    SyncSessions {
        sessions: Vec<PasteSessionSnapshot>,
        ui_blocks_hover: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteAck {
    Busy,
    Cancelling,
    Cancelled,
    Skipped,
    Deferred,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasteEffect {
    SpawnUpload { guard: PasteGuard },
    CancelToken { terminal: usize },
    PasteText { terminal: usize, text: String },
    Acknowledge(PasteAck),
    WarnCacheFailed(String),
}

#[cfg(any(test, feature = "harness"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteTerminalSnapshot {
    pub active_job_id: Option<u64>,
    pub cancelling: bool,
    pub deferred: Option<String>,
    pub has_drop_hover: bool,
}

/// Pure coordinator for per-terminal clipboard/drop uploads, deferred paths, and drop hover.
#[derive(Debug, Default)]
pub struct PasteUploadCore {
    active: HashMap<usize, ActiveUpload>,
    deferred: HashMap<usize, String>,
    drop_hover: Option<usize>,
    next_job_id: u64,
}

impl PasteUploadCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_uploading(&self, terminal: usize) -> bool {
        self.active.contains_key(&terminal)
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn is_uploading_any(&self) -> bool {
        !self.active.is_empty()
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn terminal_frame_snapshot(&self, terminal: usize) -> PasteTerminalSnapshot {
        PasteTerminalSnapshot {
            active_job_id: self.active.get(&terminal).map(|job| job.guard.job_id),
            cancelling: self.is_cancelling(terminal),
            deferred: self.deferred.get(&terminal).cloned(),
            has_drop_hover: self.drop_hover == Some(terminal),
        }
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn active_guard(&self, terminal: usize) -> Option<PasteGuard> {
        self.active.get(&terminal).map(|job| job.guard)
    }

    pub fn is_cancelling(&self, terminal: usize) -> bool {
        self.active.get(&terminal).is_some_and(|job| job.cancelling)
    }

    pub fn has_deferred(&self, terminal: usize) -> bool {
        self.deferred.contains_key(&terminal)
    }

    pub fn drop_hover(&self) -> Option<usize> {
        self.drop_hover
    }

    pub fn needs_sync(&self) -> bool {
        !self.active.is_empty() || self.drop_hover.is_some()
    }

    fn alloc_job_id(&mut self) -> u64 {
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        self.next_job_id
    }

    pub fn step(&mut self, event: PasteEvent) -> Vec<PasteEffect> {
        match event {
            PasteEvent::StartUpload {
                terminal,
                session_instance,
                input_version,
                can_paste,
            } => {
                if !can_paste {
                    return Vec::new();
                }
                if self.active.contains_key(&terminal) {
                    return vec![PasteEffect::Acknowledge(PasteAck::Busy)];
                }
                self.deferred.remove(&terminal);
                let guard = PasteGuard {
                    terminal,
                    session_instance,
                    input_version,
                    job_id: self.alloc_job_id(),
                };
                self.active.insert(
                    terminal,
                    ActiveUpload {
                        guard,
                        cancelling: false,
                    },
                );
                vec![PasteEffect::SpawnUpload { guard }]
            }
            #[cfg(any(test, feature = "harness"))]
            PasteEvent::RegisterSyntheticJob { guard } => {
                self.active.insert(
                    guard.terminal,
                    ActiveUpload {
                        guard,
                        cancelling: false,
                    },
                );
                Vec::new()
            }
            PasteEvent::SpawnFailed {
                terminal,
                job_id,
                error,
            } => {
                if self
                    .active
                    .get(&terminal)
                    .is_some_and(|job| job.guard.job_id == job_id)
                {
                    self.active.remove(&terminal);
                }
                vec![PasteEffect::WarnCacheFailed(error)]
            }
            PasteEvent::CancelUpload { terminal } => {
                if let Some(job) = self.active.get_mut(&terminal) {
                    if job.cancelling {
                        vec![PasteEffect::Acknowledge(PasteAck::Cancelling)]
                    } else {
                        job.cancelling = true;
                        vec![
                            PasteEffect::CancelToken { terminal },
                            PasteEffect::Acknowledge(PasteAck::Cancelling),
                        ]
                    }
                } else {
                    Vec::new()
                }
            }
            PasteEvent::UploadCompleted {
                guard,
                result,
                current_session,
                can_paste,
                preedit_active,
            } => {
                let Some(active) = self.active.get(&guard.terminal) else {
                    return Vec::new();
                };
                if active.guard.job_id != guard.job_id {
                    return Vec::new();
                }
                let cancelled = active.cancelling;
                self.active.remove(&guard.terminal);
                if cancelled {
                    return vec![PasteEffect::Acknowledge(PasteAck::Cancelled)];
                }
                // A restarted/reconnected terminal can retain its numeric id. Its backend
                // instance cannot: never paste or defer a stale path into a new session.
                let Some(session) = current_session else {
                    return Vec::new();
                };
                if session.session_instance != guard.session_instance {
                    return Vec::new();
                }
                if !can_paste {
                    return vec![PasteEffect::Acknowledge(PasteAck::Skipped)];
                }
                match result {
                    Ok(text) if session.input_version != guard.input_version || preedit_active => {
                        self.deferred.insert(guard.terminal, text);
                        vec![PasteEffect::Acknowledge(PasteAck::Deferred)]
                    }
                    Ok(text) => vec![PasteEffect::PasteText {
                        terminal: guard.terminal,
                        text,
                    }],
                    Err(error) => vec![PasteEffect::WarnCacheFailed(error)],
                }
            }
            PasteEvent::TakeDeferred {
                terminal,
                can_paste,
                preedit_active,
            } => {
                if can_paste
                    && !preedit_active
                    && let Some(text) = self.deferred.remove(&terminal)
                {
                    vec![PasteEffect::PasteText { terminal, text }]
                } else {
                    Vec::new()
                }
            }
            PasteEvent::SetDropHover { terminal, over } => {
                if over {
                    self.drop_hover = Some(terminal);
                } else if self.drop_hover == Some(terminal) {
                    self.drop_hover = None;
                }
                Vec::new()
            }
            PasteEvent::ClearDropHover => {
                self.drop_hover = None;
                Vec::new()
            }
            PasteEvent::TerminalReset { terminal } => {
                self.deferred.remove(&terminal);
                if self.drop_hover == Some(terminal) {
                    self.drop_hover = None;
                }
                if self.active.remove(&terminal).is_some() {
                    vec![PasteEffect::CancelToken { terminal }]
                } else {
                    Vec::new()
                }
            }
            PasteEvent::SyncSessions {
                sessions,
                ui_blocks_hover,
            } => {
                let by_id: HashMap<usize, &PasteSessionSnapshot> =
                    sessions.iter().map(|s| (s.terminal, s)).collect();
                let mut effects = Vec::new();
                let mut stale: Vec<usize> = self
                    .active
                    .iter()
                    .filter_map(|(&id, job)| {
                        by_id
                            .get(&id)
                            .is_none_or(|s| {
                                !s.alive || s.session_instance != job.guard.session_instance
                            })
                            .then_some(id)
                    })
                    .collect();
                stale.sort_unstable();
                for id in stale {
                    self.active.remove(&id);
                    effects.push(PasteEffect::CancelToken { terminal: id });
                }

                let visible_alive: HashSet<usize> = sessions
                    .iter()
                    .filter(|s| s.visible && s.alive)
                    .map(|s| s.terminal)
                    .collect();
                if self
                    .drop_hover
                    .is_some_and(|id| ui_blocks_hover || !visible_alive.contains(&id))
                {
                    self.drop_hover = None;
                }
                effects
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(terminal: usize, instance: u64, input_version: u64) -> PasteSessionSnapshot {
        PasteSessionSnapshot {
            terminal,
            alive: true,
            visible: true,
            session_instance: instance,
            input_version,
        }
    }

    #[test]
    fn upload_defers_on_input_change_or_preedit_and_drops_on_instance_change() {
        let mut core = PasteUploadCore::new();
        let fx = core.step(PasteEvent::StartUpload {
            terminal: 1,
            session_instance: 10,
            input_version: 3,
            can_paste: true,
        });
        assert!(core.is_uploading(1));
        let guard = match fx.as_slice() {
            [PasteEffect::SpawnUpload { guard }] => *guard,
            other => panic!("expected SpawnUpload, got {other:?}"),
        };

        // Concurrent upload on same terminal is rejected with Busy.
        let busy = core.step(PasteEvent::StartUpload {
            terminal: 1,
            session_instance: 10,
            input_version: 3,
            can_paste: true,
        });
        assert_eq!(busy, vec![PasteEffect::Acknowledge(PasteAck::Busy)]);

        // Input version changed while upload ran -> deferred instead of pasted.
        let fx = core.step(PasteEvent::UploadCompleted {
            guard,
            result: Ok("/tmp/a.png".into()),
            current_session: Some(snap(1, 10, 4)),
            can_paste: true,
            preedit_active: false,
        });
        assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Deferred)]);
        assert!(!core.is_uploading(1));
        assert!(core.has_deferred(1));

        // Taking deferred while preedit is active is blocked; once preedit clears it pastes.
        assert!(
            core.step(PasteEvent::TakeDeferred {
                terminal: 1,
                can_paste: true,
                preedit_active: true,
            })
            .is_empty()
        );
        let fx = core.step(PasteEvent::TakeDeferred {
            terminal: 1,
            can_paste: true,
            preedit_active: false,
        });
        assert_eq!(
            fx,
            vec![PasteEffect::PasteText {
                terminal: 1,
                text: "/tmp/a.png".into(),
            }]
        );
        assert!(!core.has_deferred(1));

        // Restarted terminal with a new session_instance silently drops stale completion.
        let fx = core.step(PasteEvent::StartUpload {
            terminal: 1,
            session_instance: 10,
            input_version: 4,
            can_paste: true,
        });
        let guard2 = match fx.as_slice() {
            [PasteEffect::SpawnUpload { guard }] => *guard,
            other => panic!("expected SpawnUpload, got {other:?}"),
        };
        let fx = core.step(PasteEvent::UploadCompleted {
            guard: guard2,
            result: Ok("/tmp/stale.png".into()),
            current_session: Some(snap(1, 11, 1)),
            can_paste: true,
            preedit_active: false,
        });
        assert!(fx.is_empty());
        assert!(!core.is_uploading(1));
        assert!(!core.has_deferred(1));
    }

    #[test]
    fn cancel_and_sync_sessions_fence_dead_or_replaced_terminals() {
        let mut core = PasteUploadCore::new();
        let fx = core.step(PasteEvent::StartUpload {
            terminal: 1,
            session_instance: 10,
            input_version: 1,
            can_paste: true,
        });
        let guard = match fx[0] {
            PasteEffect::SpawnUpload { guard } => guard,
            _ => panic!("expected SpawnUpload"),
        };

        let fx = core.step(PasteEvent::CancelUpload { terminal: 1 });
        assert_eq!(
            fx,
            vec![
                PasteEffect::CancelToken { terminal: 1 },
                PasteEffect::Acknowledge(PasteAck::Cancelling),
            ]
        );
        assert!(core.is_cancelling(1));

        let fx = core.step(PasteEvent::UploadCompleted {
            guard,
            result: Ok("/tmp/ignored.png".into()),
            current_session: Some(snap(1, 10, 1)),
            can_paste: true,
            preedit_active: false,
        });
        assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Cancelled)]);
        assert!(!core.is_uploading(1));

        // SyncSessions abandons uploads for dead/restarted terminals and clears obscured hover.
        core.step(PasteEvent::StartUpload {
            terminal: 2,
            session_instance: 20,
            input_version: 1,
            can_paste: true,
        });
        core.step(PasteEvent::SetDropHover {
            terminal: 2,
            over: true,
        });
        let fx = core.step(PasteEvent::SyncSessions {
            sessions: vec![PasteSessionSnapshot {
                terminal: 2,
                alive: false,
                visible: true,
                session_instance: 20,
                input_version: 1,
            }],
            ui_blocks_hover: false,
        });
        assert_eq!(fx, vec![PasteEffect::CancelToken { terminal: 2 }]);
        assert!(!core.is_uploading(2));
        assert_eq!(core.drop_hover(), None);
    }
}
