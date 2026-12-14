//! Reattach existing PTYs only. Never infer that a timeout means the
//! program is gone, and never rerun init, queued input or a failed create.
use super::*;
use std::{sync::mpsc, time::Instant};

struct Attempt {
    due: Instant,
    count: usize,
}

type Restored = Result<Option<(DaemonLink, TerminalSession)>, String>;

#[derive(Default)]
pub(super) struct Recovery {
    retries: HashMap<usize, Attempt>,
    local: Option<(usize, mpsc::Receiver<Restored>)>,
}

fn delay(count: usize) -> Duration {
    Duration::from_secs([1, 2, 5, 10, 30, 60][count.min(5)])
}

impl AppState {
    pub(crate) fn cancel_recovery(&mut self, id: usize) {
        self.recovery.retries.remove(&id);
        if self.recovery.local.as_ref().is_some_and(|job| job.0 == id) {
            self.recovery.local = None;
        }
    }

    pub(super) fn poll_recovery(&mut self, tx: &mut Tx) -> bool {
        let mut changed = false;
        let now = Instant::now();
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
                                if let Some(local) =
                                    self.config.machines.iter().find(|m| m.is_local())
                                {
                                    self.inbox
                                        .watch(&local.id, &local.name, link.socket.clone());
                                }
                                self.daemon = Some(link);
                            }
                            Err(e) => slot.disconnect(SessionStatus::Lost(e)),
                        }
                    }
                }
            }
        }
        let mut due = None;
        for s in &self.sessions {
            if s.alive()
                || matches!(
                    s.status(),
                    SessionStatus::Dormant | SessionStatus::Exited(_)
                )
            {
                self.recovery.retries.remove(&s.id);
                continue;
            }
            let SessionStatus::Lost(reason) = s.status() else {
                continue;
            };
            if s.daemon_id().is_none() || crate::deploy::needs_login(reason) {
                continue;
            }
            let retry = self
                .recovery
                .retries
                .entry(s.id)
                .or_insert_with(|| Attempt {
                    due: now + delay(0),
                    count: 0,
                });
            if retry.due > now {
                tx.wake_after(retry.due - now);
            } else if due.is_none() && (s.hosted_remote || self.recovery.local.is_none()) {
                retry.count += 1;
                retry.due = now + delay(retry.count);
                due = Some((s.id, s.hosted_remote));
            }
        }
        if let Some((id, remote)) = due {
            if remote {
                self.recover_remote(id);
            } else {
                self.recover_local(id);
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
