//! Reattach existing PTYs only. Never infer that a timeout means the
//! program is gone, and never rerun init, queued input or a failed create.
use super::*;
use std::{
    sync::mpsc,
    time::{Instant, SystemTime},
};

struct Attempt {
    due: Instant,
    count: usize,
}

type Restored = Result<Option<(DaemonLink, TerminalSession)>, String>;

const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
const MIN_PROBE_INTERVAL: Duration = Duration::from_secs(3);
const SLEEP_SKEW: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Recovery {
    // Local reattachment is serialized by the single local daemon. Remote
    // retries are keyed by machine so split panes share one backoff and one
    // authenticated connection instead of racing independent reconnects.
    retries: HashMap<usize, Attempt>,
    remote_retries: HashMap<String, Attempt>,
    scroll: HashMap<usize, usize>,
    local: Option<(usize, mpsc::Receiver<Restored>)>,
    probes: HashMap<String, u64>,
    pending_probes: HashSet<String>,
    probe_ready: HashMap<String, Instant>,
    next_probe_id: u64,
    next_health: Option<Instant>,
    check_all: bool,
    last_focus: Option<bool>,
    last_clock: Option<(Instant, SystemTime)>,
}

fn delay(count: usize) -> Duration {
    Duration::from_secs([1, 2, 5, 10, 30, 60][count.min(5)])
}

/// `Instant` stops while macOS is asleep, unlike wall time. A large skew is a
/// useful platform-independent wake hint; a wall-clock correction only causes
/// a harmless bounded health check.
fn system_resumed(previous: (Instant, SystemTime), current: (Instant, SystemTime)) -> bool {
    let mono = current.0.saturating_duration_since(previous.0);
    match current.1.duration_since(previous.1) {
        Ok(wall) => wall > mono + SLEEP_SKEW,
        Err(_) => true,
    }
}

impl AppState {
    /// A network-change notification and a wake notification share this path.
    /// The actual validation is asynchronous and coalesced per machine.
    pub fn network_changed(&mut self) {
        self.recovery.check_all = true;
    }

    pub(crate) fn cancel_recovery(&mut self, id: usize) {
        self.recovery.retries.remove(&id);
        self.recovery.scroll.remove(&id);
        if self.recovery.local.as_ref().is_some_and(|job| job.0 == id) {
            self.recovery.local = None;
        }
    }

    pub(crate) fn cancel_host_recovery(&mut self, host: &str) {
        self.recovery.remote_retries.remove(host);
        self.recovery.pending_probes.remove(host);
        self.recovery.probe_ready.remove(host);
        self.recovery.probes.remove(host);
    }

    fn recovery_machines(&self) -> HashSet<String> {
        self.sessions
            .iter()
            .filter(|session| {
                session.hosted_remote
                    && (session.alive()
                        || matches!(session.status(), SessionStatus::Lost(reason)
                            if !crate::deploy::needs_login(reason)))
            })
            .filter_map(|session| {
                self.config
                    .page(&session.page_id)
                    .map(|page| page.machine_id.clone())
            })
            .collect()
    }

    pub(crate) fn finish_probe(
        &mut self,
        host: &str,
        probe: u64,
        current: bool,
        result: Result<(), String>,
    ) {
        if self.recovery.probes.get(host) != Some(&probe) {
            return;
        }
        self.recovery.probes.remove(host);
        if !current {
            // The old connection was replaced while its result was in flight.
            // Validate the replacement rather than applying an old failure.
            self.recovery.pending_probes.insert(host.to_owned());
            return;
        }
        match result {
            Ok(()) => {
                // A newly available route should not wait for the old 60 s
                // backoff. Successful probes never force healthy PTYs to
                // reattach or replay their scrollback.
                self.recovery.remote_retries.remove(host);
            }
            Err(error) => {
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

    fn start_probes(&mut self, now: Instant, tx: &mut Tx) {
        let pending: Vec<String> = self.recovery.pending_probes.iter().cloned().collect();
        for host in pending {
            if self.recovery.probes.contains_key(&host) {
                continue;
            }
            let ready = self.recovery.probe_ready.get(&host).copied().unwrap_or(now);
            if ready > now {
                tx.wake_after(ready - now);
                continue;
            }
            self.recovery.pending_probes.remove(&host);
            self.recovery.next_probe_id = self.recovery.next_probe_id.wrapping_add(1);
            let probe = self.recovery.next_probe_id;
            self.recovery
                .probe_ready
                .insert(host.clone(), now + MIN_PROBE_INTERVAL);
            self.recovery.probes.insert(host.clone(), probe);
            if !self.hosts.probe(&host, probe, self.wake.clone()) {
                self.recovery.probes.remove(&host);
            }
        }
    }

    pub(super) fn poll_recovery(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        let now = Instant::now();
        let wall = SystemTime::now();
        if self
            .recovery
            .last_clock
            .is_some_and(|previous| system_resumed(previous, (now, wall)))
            || (self.window_focused && self.recovery.last_focus == Some(false))
        {
            self.recovery.check_all = true;
        }
        self.recovery.last_clock = Some((now, wall));
        self.recovery.last_focus = Some(self.window_focused);

        let periodic = self.recovery.next_health.is_none_or(|due| due <= now);
        if periodic {
            self.recovery.next_health = Some(now + HEALTH_INTERVAL);
        } else if let Some(due) = self.recovery.next_health {
            tx.wake_after(due - now);
        }
        if std::mem::take(&mut self.recovery.check_all) || periodic {
            self.recovery
                .pending_probes
                .extend(self.recovery_machines());
        }
        self.start_probes(now, tx);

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

        let mut local_due = None;
        let mut remote: HashMap<String, Vec<usize>> = HashMap::new();
        for session in &self.sessions {
            let SessionStatus::Lost(reason) = session.status() else {
                continue;
            };
            if session.daemon_id().is_none() || crate::deploy::needs_login(reason) {
                continue;
            }
            if session.hosted_remote {
                if let Some(page) = self.config.page(&session.page_id) {
                    remote
                        .entry(page.machine_id.clone())
                        .or_default()
                        .push(session.id);
                }
            } else {
                let retry = self
                    .recovery
                    .retries
                    .entry(session.id)
                    .or_insert_with(|| Attempt {
                        due: now + delay(0),
                        count: 0,
                    });
                if retry.due > now {
                    tx.wake_after(retry.due - now);
                } else if local_due.is_none() && self.recovery.local.is_none() {
                    retry.count += 1;
                    retry.due = now + delay(retry.count);
                    local_due = Some(session.id);
                }
            }
        }
        let active_local: HashSet<usize> = self
            .sessions
            .iter()
            .filter(|session| {
                matches!(
                    session.status(),
                    SessionStatus::Lost(_) | SessionStatus::Connecting(_)
                ) && !session.hosted_remote
            })
            .map(|session| session.id)
            .collect();
        self.recovery
            .retries
            .retain(|id, _| active_local.contains(id));
        let connecting_remote: HashSet<String> = self
            .sessions
            .iter()
            .filter(|session| {
                session.hosted_remote && matches!(session.status(), SessionStatus::Connecting(_))
            })
            .filter_map(|session| {
                self.config
                    .page(&session.page_id)
                    .map(|page| page.machine_id.clone())
            })
            .collect();
        self.recovery
            .remote_retries
            .retain(|host, _| remote.contains_key(host) || connecting_remote.contains(host));

        let mut remote_due = None;
        for (host, ids) in remote {
            let retry = self
                .recovery
                .remote_retries
                .entry(host.clone())
                .or_insert_with(|| Attempt {
                    due: now + delay(0),
                    count: 0,
                });
            if retry.due > now {
                tx.wake_after(retry.due - now);
            } else if remote_due.is_none() {
                retry.count += 1;
                retry.due = now + delay(retry.count);
                remote_due = Some(ids);
            }
        }
        if let Some(id) = local_due {
            self.recover_local(id);
            tx.wake_after(Duration::from_millis(100));
            changed = true;
        }
        if let Some(ids) = remote_due {
            // All tabs on this machine enter Connecting before the next poll,
            // so each daemon session is recovered exactly once per generation.
            for id in ids {
                self.recover_remote(id);
            }
            tx.wake_after(Duration::from_millis(100));
            changed = true;
        }
        changed
    }

    fn recover_local(&mut self, id: usize) {
        let Some(slot) = self.session_mut(id) else {
            return;
        };
        let Some(previous) = slot.daemon_id() else {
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

#[test]
fn retries_slow_down_and_are_bounded() {
    assert_eq!(delay(0), Duration::from_secs(1));
    assert!(delay(2) > delay(1));
    assert_eq!(delay(100), Duration::from_secs(60));
}

#[test]
fn wake_detection_ignores_normal_poll_gaps() {
    let mono = Instant::now();
    let wall = SystemTime::now();
    assert!(!system_resumed(
        (mono, wall),
        (
            mono + Duration::from_secs(20),
            wall + Duration::from_secs(20)
        )
    ));
    assert!(system_resumed(
        (mono, wall),
        (
            mono + Duration::from_secs(2),
            wall + Duration::from_secs(20)
        )
    ));
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use crate::config::{AppConfig, Machine, WorkPage};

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
        state.recovery.next_health = Some(Instant::now() + HEALTH_INTERVAL);
        state.poll_recovery(&mut Tx::default());
    }

    #[test]
    fn late_health_failure_cannot_disconnect_a_new_connection() {
        let (mut state, host, ids) = remote_state(2);
        state.recovery.probes.insert(host.clone(), 9);
        state.finish_probe(&host, 9, false, Err("old route".into()));
        assert!(ids.iter().all(|id| state.session(*id).unwrap().alive()));
        assert!(state.recovery.pending_probes.contains(&host));

        state.recovery.probes.insert(host.clone(), 10);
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
        assert_eq!(state.recovery.remote_retries.len(), 1);
        assert!(state.recovery.remote_retries.contains_key(&host));
        assert_eq!(state.recovery.remote_retries[&host].count, 0);

        state.disconnect_host(&host);
        assert!(
            ids.iter()
                .all(|id| matches!(state.session(*id).unwrap().status(), SessionStatus::Dormant))
        );
        assert!(state.recovery.remote_retries.is_empty());
        state.network_changed();
        quiet_poll(&mut state);
        assert!(state.recovery.remote_retries.is_empty());
    }

    #[test]
    fn authentication_failures_do_not_enter_transport_retries() {
        let (mut state, host, ids) = remote_state(1);
        state
            .session_mut(ids[0])
            .unwrap()
            .disconnect(SessionStatus::Lost("Permission denied (publickey)".into()));
        quiet_poll(&mut state);
        assert!(!state.recovery.remote_retries.contains_key(&host));
    }
}
