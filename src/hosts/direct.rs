//! Plain, interactive SSH owns its own ControlMaster (including password prompts).
//! Wait for that private socket, then request exactly one reverse forward per host.
//! An SSH process being alive is not an acknowledgement of a specific listener.
use super::*;
use retty_net::share::NetworkShare;
use std::{sync::mpsc::RecvTimeoutError, time::Duration};

pub(super) struct DirectShare {
    requested: ShareRequest,
    pub(super) port: Option<u16>,
    pub(super) generation: u64,
    commands: mpsc::Sender<ShareRequest>,
    results: mpsc::Receiver<(ShareRequest, Result<(), String>)>,
}

impl DirectShare {
    fn start(
        machine: &Machine,
        share_proxy: Arc<Mutex<Option<Arc<retty_net::MixedProxy>>>>,
        waker: SharedWaker,
    ) -> Self {
        let (commands, receive) = mpsc::channel::<ShareRequest>();
        let (reply, results) = mpsc::channel();
        let path = machine.control_path();
        let share = NetworkShare::for_machine(&machine.id);
        std::thread::spawn(move || {
            let mut active: Option<(Arc<retty_net::MixedProxy>, NetworkShare)> = None;
            let mut waiting = None;
            loop {
                let request = if let Some(previous) = waiting.take() {
                    match receive.recv_timeout(Duration::from_millis(150)) {
                        Ok(value) => value,
                        Err(RecvTimeoutError::Timeout) => previous,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    let Ok(value) = receive.recv() else { break };
                    value
                };
                // There may be no socket for the entire duration of an interactive
                // login. Never call a second SSH login or read from the terminal.
                let enable = request.enabled;
                if enable && active.is_none() && !path.exists() {
                    waiting = Some(request);
                    continue;
                }
                let result = if enable {
                    if active.is_some() {
                        Ok(())
                    } else {
                        match Hosts::ensure_share_proxy(&share_proxy) {
                            Ok(proxy) => {
                                let bound = share.bound_to(proxy.port());
                                match crate::deploy::plain_forward(&path, bound, true) {
                                    Ok(()) => {
                                        active = Some((proxy, bound));
                                        Ok(())
                                    }
                                    Err(e) => Err(e),
                                }
                            }
                            Err(e) => Err(e.to_string()),
                        }
                    }
                } else if let Some((proxy, bound)) = active.take() {
                    if !path.exists() {
                        drop(proxy);
                        Ok(())
                    } else {
                        match crate::deploy::plain_forward(&path, bound, false) {
                            Ok(()) => {
                                drop(proxy);
                                Ok(())
                            }
                            Err(e) => {
                                active = Some((proxy, bound));
                                Err(e)
                            }
                        }
                    }
                } else {
                    Ok(())
                };
                if reply.send((request, result)).is_err() {
                    break;
                }
                wake(&waker);
            }
        });
        Self {
            requested: ShareRequest::default(),
            port: None,
            generation: 0,
            commands,
            results,
        }
    }

    fn poll(&mut self, enabled: bool, port: u16) -> Option<Result<(), String>> {
        if enabled != self.requested.enabled {
            let _ = self.commands.send(self.requested.next(enabled));
        }
        while let Ok((request, result)) = self.results.try_recv() {
            if request != self.requested {
                continue;
            }
            // A rejected request leaves the listener in the opposite state.
            self.requested.enabled = if result.is_ok() { enabled } else { !enabled };
            let next_port = self.requested.enabled.then_some(port);
            if next_port.is_some() && next_port != self.port {
                self.generation = self.generation.saturating_add(1);
            }
            self.port = next_port;
            return Some(result);
        }
        None
    }
}

impl AppState {
    /// Reconcile on the UI thread, including after daemon reattachment. The
    /// worker sends one wake per acknowledgement and sleeps while forwarding.
    pub(crate) fn poll_direct_shares(&mut self) -> bool {
        if self.hosts.direct.is_empty()
            && !self
                .sessions
                .iter()
                .any(|s| s.is_remote() && !s.hosted_remote && s.alive())
        {
            return false;
        }
        let mut active = HashMap::new();
        for session in &self.sessions {
            if !session.is_remote() || session.hosted_remote || !session.alive() {
                continue;
            }
            let Some(page) = self.config.page(&session.page_id) else {
                continue;
            };
            let Some(machine) = self.config.machine(&page.machine_id) else {
                continue;
            };
            if !machine.remote_daemon {
                active.insert(machine.id.as_str(), machine.share_network);
                if machine.share_network && !self.hosts.direct.contains_key(&machine.id) {
                    self.hosts.direct.insert(
                        machine.id.clone(),
                        DirectShare::start(
                            machine,
                            Arc::clone(&self.hosts.share_proxy),
                            self.wake.clone(),
                        ),
                    );
                }
            }
        }
        let mut changed = false;
        let mut failed = Vec::new();
        self.hosts.direct.retain(|host, share| {
            let enabled = active.get(host.as_str()).copied().unwrap_or(false);
            let Some(result) = share.poll(enabled, NetworkShare::for_machine(host).remote_port)
            else {
                return true;
            };
            changed = true;
            if let Err(error) = result {
                failed.push((host.clone(), enabled, error));
            }
            share.port.is_some() && active.contains_key(host.as_str())
        });
        drop(active);
        for (host, requested, error) in failed {
            self.share_failed(&host, requested, tr!("deploy.share", error = error));
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_latest_forward_reply_may_change_badge_or_reverse_a_request() {
        let (commands, requests) = mpsc::channel();
        let (reply, results) = mpsc::channel();
        let mut share = DirectShare {
            requested: ShareRequest::default(),
            port: None,
            generation: 0,
            commands,
            results,
        };
        let port = 23001;
        for enable in [true, false, true] {
            assert!(share.poll(enable, port).is_none());
        }
        let first = requests.try_recv().unwrap();
        let second = requests.try_recv().unwrap();
        let third = requests.try_recv().unwrap();
        reply.send((first, Err("busy".into()))).unwrap();
        reply.send((second, Ok(()))).unwrap();
        assert!(share.poll(true, port).is_none());
        assert_eq!(share.port, None);
        reply.send((third, Ok(()))).unwrap();
        assert_eq!(share.poll(true, port), Some(Ok(())));
        assert_eq!(share.port, Some(port));
        assert!(share.poll(false, port).is_none());
        let cancel = requests.try_recv().unwrap();
        reply.send((cancel, Err("cancel failed".into()))).unwrap();
        assert!(matches!(share.poll(false, port), Some(Err(_))));
        assert_eq!(share.port, Some(port));
        assert!(share.poll(true, port).is_none());
        assert!(requests.try_recv().is_err());
    }
}
