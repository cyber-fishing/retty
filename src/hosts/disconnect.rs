//! Explicit separation between `Detach` (keep remote tasks running silently in the background)
//! and `Kill` (end remote/dormant tasks, close local tabs, clear notifications, and disconnect).

use crate::app::AppState;
use crate::core::host_lifecycle::HostEvent;
use crate::manage::DeleteTarget;
use crate::terminal::{SessionStatus, TerminalSession};

impl AppState {
    /// Backwards-compatible alias for `detach_host`.
    pub fn disconnect_host(&mut self, host: &str) {
        self.detach_host(host);
    }

    /// Opens the confirmation modal for killing all tasks on `host` and disconnecting.
    pub fn request_kill_host(&mut self, host: &str) {
        if matches!(
            &self.panel,
            crate::app::Panel::MachineMenu(_) | crate::app::Panel::Switcher { .. }
        ) {
            self.close_panel();
        }
        self.confirm_delete =
            Some(DeleteTarget::KillHost(host.to_owned())).filter(|t| t.valid(self));
    }

    /// Detaches from `host` (`Attached -> Detached`): remote daemon tasks keep running in the
    /// background, tabs become `Dormant`, and all active/pending/archived notifications for `host`
    /// are cleared and silenced until reattach completes.
    pub fn detach_host(&mut self, host: &str) {
        self.apply_host_lifecycle(HostEvent::Detach {
            host: host.to_owned(),
        });
        self.cancel_host_recovery(host);
        self.hosts.discovery.remove(host);
        self.hosts.route_switches.remove(host);
        self.hosts.upgrading.remove(host);
        self.hosts.startup_reconcile.remove(host);
        let removed_entry = self.hosts.entries.remove(host);
        self.net_ui.invalidate_host(host);
        self.forwards.close_machine(host);
        if self.confirm_delete.as_ref().is_some_and(|target| {
            matches!(
                target,
                DeleteTarget::KillHost(id) | DeleteTarget::Machine(id) if id == host
            )
        }) {
            self.confirm_delete = None;
        }
        let ids: Vec<usize> = self
            .sessions
            .iter()
            .filter(|session| {
                self.config
                    .page(&session.page_id)
                    .is_some_and(|p| p.machine_id == host)
            })
            .map(|session| session.id)
            .collect();
        for id in ids {
            self.hosts.cancel(id);
            self.cancel_recovery(id);
            self.clear_session_notifications(id);
            if let Some(session) = self.session_mut(id)
                && session.hosted_remote
            {
                session.disconnect(SessionStatus::Dormant);
            }
        }
        if let Some(entry) = removed_entry {
            let _ = std::thread::Builder::new()
                .name("retty-detach-host".into())
                .spawn(move || drop(entry));
        }
        self.save();
    }

    /// Kills all tasks on `host` and disconnects (`Attached | Detached -> Idle`): closes remote
    /// daemon sessions off the UI thread when connected, removes local/dormant tabs and state,
    /// and purges all notifications while keeping the server configuration intact.
    pub fn kill_host_tasks(&mut self, host: &str) {
        let machine_name = self
            .config
            .machine(host)
            .map(|m| {
                m.display_name(self.config.appearance.language.messages())
                    .to_owned()
            })
            .unwrap_or_else(|| host.to_owned());
        let host_sessions: Vec<(usize, Option<retty_daemon::SessionId>, bool)> = self
            .sessions
            .iter()
            .filter(|session| {
                self.config
                    .page(&session.page_id)
                    .is_some_and(|p| p.machine_id == host)
            })
            .map(|session| (session.id, session.daemon_id(), session.hosted_remote))
            .collect();
        let tracked_daemon_ids: Vec<retty_daemon::SessionId> = host_sessions
            .iter()
            .filter_map(|(_, daemon_id, hosted)| hosted.then_some(*daemon_id).flatten())
            .collect();

        self.apply_host_lifecycle(HostEvent::Kill {
            host: host.to_owned(),
        });
        self.cancel_host_recovery(host);
        self.hosts.discovery.remove(host);
        self.hosts.route_switches.remove(host);
        self.hosts.upgrading.remove(host);
        self.hosts.startup_reconcile.remove(host);
        let removed_entry = self.hosts.entries.remove(host);
        self.net_ui.invalidate_host(host);
        self.forwards.close_machine(host);
        if self.confirm_delete.as_ref().is_some_and(|target| {
            matches!(
                target,
                DeleteTarget::KillHost(id) | DeleteTarget::Machine(id) if id == host
            )
        }) {
            self.confirm_delete = None;
        }

        if removed_entry.is_some() || !tracked_daemon_ids.is_empty() {
            let _ = std::thread::Builder::new()
                .name("retty-kill-host".into())
                .spawn(move || {
                    if let Some(entry) = removed_entry {
                        if let Ok(guard) = entry.connection.lock()
                            && let Some(conn) = guard.as_ref()
                            && let Ok(mut client) = conn.link.client()
                        {
                            let mut to_close = tracked_daemon_ids;
                            if let Ok(list) = client.list() {
                                for info in list {
                                    if !to_close.contains(&info.id) {
                                        to_close.push(info.id);
                                    }
                                }
                            }
                            for sid in to_close {
                                let _ = client.close(sid);
                            }
                            let _ = client.shutdown(false);
                        }
                        drop(entry);
                    }
                });
        }

        for (id, _, hosted_remote) in host_sessions {
            self.scratchpad.remove_session(id);
            self.net_ui.remove_terminal(id);
            if self.focused_id() == Some(id) || self.ime_owner == Some(id) {
                self.cancel_ime();
            }
            self.hosts.cancel(id);
            self.cancel_recovery(id);
            self.parked.retain(|&tab| tab != id);
            self.reset_terminal_paste(id);
            self.selections.remove(&id);
            if self.selection_scroll.is_some_and(|s| s.id == id) {
                self.selection_scroll = None;
            }
            self.command_selection.remove(&id);
            self.command_flash = self.command_flash.filter(|flash| flash.id != id);
            self.bell_flash.remove(&id);
            self.pending_resumes.remove(&id);
            self.auto_thaw_resumes.remove(&id);
            self.pending_thaw_env.remove(&id);
            self.restored_notice.remove(&id);
            self.auto_rebuilt_remote.remove(&id);
            self.clear_session_notifications(id);
            if let Some(pos) = self.sessions.iter().position(|s| s.id == id) {
                let mut session: TerminalSession = self.sessions.remove(pos);
                let page_id = session.page_id.clone();
                if !hosted_remote {
                    session.terminate();
                }
                drop(session);
                if let Some(view) = self.pages.get_mut(&page_id) {
                    view.remove_terminal(id);
                    view.tab_meta.remove(&id);
                }
            }
        }

        let active_on_host = self
            .config
            .page(&self.config.active_page_id)
            .is_some_and(|p| p.machine_id == host);
        if active_on_host {
            let fallback_page = self
                .config
                .pages
                .iter()
                .find(|p| {
                    p.machine_id != host
                        && self
                            .config
                            .machine(&p.machine_id)
                            .is_some_and(|m| m.is_local())
                })
                .or_else(|| self.config.pages.iter().find(|p| p.machine_id != host))
                .map(|p| p.id.clone());
            if let Some(page_id) = fallback_page {
                self.select_page(&page_id);
                self.ensure_terminal();
            }
        }

        self.focus_requested = true;
        self.refresh_notify_hud();
        self.acknowledge(tr!("host.killed", name = machine_name));
        self.save();
    }
}
