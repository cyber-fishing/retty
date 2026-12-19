//! Thin Desktop Shell adapter over `retty_core::recovery::RecoveryCore`.
//!
//! Reattaches existing PTYs only. Never infers that a timeout means the program
//! is gone, and never reruns init, queued input, or a failed create. All backoff,
//! clock-skew, and probe-generation decisions live in pure zero-I/O `RecoveryCore`.

use super::*;
use crate::core::recovery::{
    RecoveryCore, RecoveryEffect, RecoveryEvent, RecoverySessionSnapshot, RecoverySessionStatus,
};
use std::{
    sync::mpsc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

type Restored = Result<Option<(DaemonLink, TerminalSession)>, String>;

pub(super) struct Recovery {
    core: RecoveryCore,
    epoch: Instant,
    scroll: HashMap<usize, usize>,
    local: Option<(usize, mpsc::Receiver<Restored>)>,
}

impl Default for Recovery {
    fn default() -> Self {
        Self {
            core: RecoveryCore::new(),
            epoch: Instant::now(),
            scroll: HashMap::new(),
            local: None,
        }
    }
}

impl Recovery {
    fn now_mono_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn now_wall_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u64::MAX as u128) as u64
    }
}

impl AppState {
    /// A network-change notification and a wake notification share this path.
    /// The actual validation is asynchronous and coalesced per machine.
    pub fn network_changed(&mut self) {
        let _ = self.recovery.core.step(RecoveryEvent::NetworkChanged);
    }

    pub(crate) fn cancel_recovery(&mut self, id: usize) {
        let _ = self.recovery.core.step(RecoveryEvent::CancelSession { id });
        self.recovery.scroll.remove(&id);
        if self.recovery.local.as_ref().is_some_and(|job| job.0 == id) {
            self.recovery.local = None;
        }
    }

    pub(crate) fn cancel_host_recovery(&mut self, host: &str) {
        let _ = self.recovery.core.step(RecoveryEvent::CancelHost {
            host: host.to_owned(),
        });
    }

    pub(crate) fn finish_probe(
        &mut self,
        host: &str,
        probe: u64,
        current: bool,
        result: Result<(), String>,
    ) {
        let (ok, error) = match result {
            Ok(()) => (true, None),
            Err(err) => (false, Some(err)),
        };
        let effects = self.recovery.core.step(RecoveryEvent::ProbeFinished {
            host: host.to_owned(),
            probe_id: probe,
            current_generation: current,
            ok,
            error,
        });
        for effect in effects {
            if let RecoveryEffect::DisconnectHostSessions { host, error } = effect {
                for session in &mut self.sessions {
                    if session.hosted_remote
                        && session.alive()
                        && self
                            .config
                            .page(&session.page_id)
                            .is_some_and(|page| page.machine_id == host)
                    {
                        session.disconnect(SessionStatus::Lost(error.clone()));
                    }
                }
            }
        }
    }

    fn recovery_session_snapshots(&self) -> Vec<RecoverySessionSnapshot> {
        self.sessions
            .iter()
            .map(|session| {
                let host = self
                    .config
                    .page(&session.page_id)
                    .map(|page| page.machine_id.clone())
                    .unwrap_or_default();
                let status = match session.status() {
                    SessionStatus::Running => RecoverySessionStatus::Running,
                    SessionStatus::Connecting(_) => RecoverySessionStatus::Connecting,
                    SessionStatus::Lost(reason) => RecoverySessionStatus::Lost {
                        needs_login: crate::deploy::needs_login(reason),
                    },
                    SessionStatus::Dormant | SessionStatus::Exited(_) | SessionStatus::Missing => {
                        RecoverySessionStatus::Inactive
                    }
                };
                RecoverySessionSnapshot {
                    id: session.id,
                    host,
                    hosted_remote: session.hosted_remote,
                    has_daemon_id: session.daemon_id().is_some(),
                    status,
                }
            })
            .collect()
    }

    pub(super) fn poll_recovery(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;

        let saved_scroll = &mut self.recovery.scroll;
        for session in &mut self.sessions {
            match session.status() {
                SessionStatus::Lost(_) | SessionStatus::Connecting(_) => {
                    if session.scroll_offset() > 0 {
                        saved_scroll
                            .entry(session.id)
                            .or_insert_with(|| session.scroll_offset());
                    }
                }
                SessionStatus::Running => {
                    if let Some(offset) = saved_scroll.get(&session.id).copied()
                        && session.history_len() >= offset
                    {
                        session.scroll_to(offset);
                        if session.scroll_offset() == offset {
                            saved_scroll.remove(&session.id);
                        }
                        changed = true;
                    }
                }
                SessionStatus::Dormant | SessionStatus::Exited(_) | SessionStatus::Missing => {
                    saved_scroll.remove(&session.id);
                }
            }
        }

        if let Some((id, rx)) = self.recovery.local.take() {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => self.recovery.local = Some((id, rx)),
                result => {
                    let _ = self
                        .recovery
                        .core
                        .step(RecoveryEvent::LocalReattachFinished { id });
                    if let Some(slot) = self.session_mut(id) {
                        changed = true;
                        match result.unwrap_or_else(|_| Err(tr!("host.interrupted").into())) {
                            Ok(None) => slot.disconnect(SessionStatus::Missing),
                            Ok(Some((link, session))) => {
                                slot.reattach(session);
                                let identity = crate::core::host_lifecycle::HostIdentity {
                                    socket: link.socket.clone(),
                                    daemon_pid: link.info.as_ref().map(|i| i.pid),
                                    daemon_protocol: link.info.as_ref().map(|i| i.protocol),
                                    daemon_build: link.info.as_ref().map(|i| i.build.clone()),
                                };
                                self.daemon = Some(link);
                                if let Some(local) =
                                    self.config.machines.iter().find(|m| m.is_local())
                                {
                                    let host = local.id.clone();
                                    let machine_name = local.name.clone();
                                    self.apply_host_lifecycle(
                                        crate::core::host_lifecycle::HostEvent::Connected {
                                            host,
                                            machine_name,
                                            identity,
                                        },
                                    );
                                }
                            }
                            Err(e) => slot.disconnect(SessionStatus::Lost(e)),
                        }
                    }
                }
            }
        }

        let now_mono_ms = self.recovery.now_mono_ms();
        let now_wall_ms = Recovery::now_wall_ms();
        let sessions = self.recovery_session_snapshots();
        let effects = self.recovery.core.step(RecoveryEvent::Tick {
            now_mono_ms,
            now_wall_ms,
            window_focused: self.window_focused,
            sessions,
        });

        for effect in effects {
            match effect {
                RecoveryEffect::StartProbe { host, probe_id } => {
                    if !self.hosts.probe(&host, probe_id, self.wake.clone()) {
                        let _ = self
                            .recovery
                            .core
                            .step(RecoveryEvent::ProbeSpawnRejected { host, probe_id });
                    }
                }
                RecoveryEffect::DisconnectHostSessions { host, error } => {
                    for session in &mut self.sessions {
                        if session.hosted_remote
                            && session.alive()
                            && self
                                .config
                                .page(&session.page_id)
                                .is_some_and(|page| page.machine_id == host)
                        {
                            session.disconnect(SessionStatus::Lost(error.clone()));
                        }
                    }
                }
                RecoveryEffect::RecoverLocal { id } => {
                    self.recover_local(id);
                    changed = true;
                }
                RecoveryEffect::RecoverRemote { session_ids, .. } => {
                    // All tabs on this machine enter Connecting before the next poll,
                    // so each daemon session is recovered exactly once per generation.
                    for id in session_ids {
                        self.recover_remote(id);
                    }
                    changed = true;
                }
                RecoveryEffect::WakeAfter(delay) => {
                    tx.wake_after(delay);
                }
            }
        }

        changed
    }

    fn recover_local(&mut self, id: usize) {
        let Some(slot) = self.session_mut(id) else {
            let _ = self
                .recovery
                .core
                .step(RecoveryEvent::LocalReattachFinished { id });
            return;
        };
        let Some(previous) = slot.daemon_id() else {
            let _ = self
                .recovery
                .core
                .step(RecoveryEvent::LocalReattachFinished { id });
            return;
        };
        let page = slot.page_id.clone();
        let title = slot.shell_name.clone();
        let remote = slot.is_remote();
        slot.disconnect(SessionStatus::Connecting(tr!("host.resume").into()));
        let (sender, rx) = mpsc::channel();
        self.recovery.local = Some((id, rx));
        let wake = self.wake.clone();
        let socket = self.daemon.as_ref().map(|d| d.socket.clone());
        std::thread::spawn(move || {
            let restored = (|| {
                let link = if let Some(path) = socket
                    && retty_daemon::socket_path().ok().as_ref() != Some(&path)
                {
                    DaemonLink::connect(path)?
                } else {
                    DaemonLink::connect_or_start()?
                };
                let Some(info) = link.sessions()?.into_iter().find(|s| s.id == previous) else {
                    return Ok(None);
                };
                let session = TerminalSession::from_daemon(
                    id,
                    page,
                    info.initial_cwd.clone(),
                    title,
                    (info.size.rows, info.size.cols),
                    info.pid,
                    remote,
                    |frames, ended| link.open(&info, frames, ended),
                    wake.clone(),
                )?;
                Ok(Some((link, session)))
            })();
            let _ = sender.send(restored);
            crate::terminal::wake(&wake);
        });
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use crate::config::{AppConfig, Machine, WorkPage};
    use crate::core::recovery::HEALTH_INTERVAL_MS;

    fn remote_state(tabs: usize) -> (AppState, String, Vec<usize>) {
        let machine = Machine::ssh("recovery-test", "example.invalid");
        let host = machine.id.clone();
        let page = WorkPage::new("recovery-test", &machine);
        let page_id = page.id.clone();
        let mut config = AppConfig::default();
        config.upsert_machine(machine);
        config.pages.push(page);
        let mut state = AppState::with_config(config);
        let ids = (0..tabs)
            .map(|index| {
                let id = index + 1;
                let mut session = TerminalSession::pending(
                    id,
                    page_id.clone(),
                    "/tmp".into(),
                    "ssh".into(),
                    Some(retty_daemon::SessionId::new_v4()),
                );
                session.disconnect(SessionStatus::Running);
                state.sessions.push(session);
                id
            })
            .collect();
        (state, host, ids)
    }

    fn quiet_poll(state: &mut AppState) {
        let due = state
            .recovery
            .now_mono_ms()
            .saturating_add(HEALTH_INTERVAL_MS);
        state.recovery.core.set_next_health_ms(Some(due));
        state.poll_recovery(&mut Tx::default());
    }

    #[test]
    fn late_health_failure_cannot_disconnect_a_new_connection() {
        let (mut state, host, ids) = remote_state(2);
        state.recovery.core.insert_synthetic_probe(host.clone(), 9);
        state.finish_probe(&host, 9, false, Err("old route".into()));
        assert!(ids.iter().all(|id| state.session(*id).unwrap().alive()));
        assert!(state.recovery.core.is_probe_pending(&host));

        state.recovery.core.insert_synthetic_probe(host.clone(), 10);
        state.finish_probe(&host, 10, true, Err("broken route".into()));
        assert!(ids.iter().all(|id| matches!(
            state.session(*id).unwrap().status(),
            SessionStatus::Lost(_) if state.session(*id).unwrap().connection_diagnostic().is_some_and(
                |d| d.stage() == crate::diagnostics::ConnectionStage::ChannelInterrupted
            )
        )));
    }

    #[test]
    fn split_tabs_share_backoff_and_manual_disconnect_cancels_it() {
        let (mut state, host, ids) = remote_state(2);
        for id in &ids {
            state
                .session_mut(*id)
                .unwrap()
                .disconnect(SessionStatus::Lost("reset".into()));
        }
        quiet_poll(&mut state);
        assert_eq!(state.recovery.core.remote_retry_len(), 1);
        assert!(state.recovery.core.has_remote_retry(&host));
        assert_eq!(state.recovery.core.remote_retry_count(&host), Some(0));

        state.disconnect_host(&host);
        assert!(
            ids.iter()
                .all(|id| matches!(state.session(*id).unwrap().status(), SessionStatus::Dormant))
        );
        assert_eq!(state.recovery.core.remote_retry_len(), 0);
        state.network_changed();
        quiet_poll(&mut state);
        assert_eq!(state.recovery.core.remote_retry_len(), 0);
    }

    #[test]
    fn authentication_failures_do_not_enter_transport_retries() {
        let (mut state, host, ids) = remote_state(1);
        state
            .session_mut(ids[0])
            .unwrap()
            .disconnect(SessionStatus::Lost("Permission denied (publickey)".into()));
        quiet_poll(&mut state);
        assert!(!state.recovery.core.has_remote_retry(&host));
    }
}
