//! Desktop Shell adapter for Agent-first Freeze / Thaw (`FreezeCore`).
//!
//! Executes pure `FreezeEffect`s emitted by `retty_core::freeze::FreezeCore`:
//! - Scans live Agent & plain sessions (with sanitized `CapturedRuntimeEnv` + `cwd` + `resume_cmd`).
//! - Dispatches graceful POSIX `SIGTERM` / `SIGHUP` signals without forced `SIGKILL`.
//! - Commits / archives `freeze.json` strictly through the `Storage` single writer.
//! - Thaws frozen snapshots: restores Agent tabs with `cwd + env + PATH` and auto-runs `resume_cmd`;
//!   restores plain tabs at saved `cwd` with a clean one-line restored notice.

use super::*;
use crate::config::{FreezeSnapshot, FrozenTab, SessionResume, TabMetadata};
use crate::core::freeze::{
    DEFAULT_DRAIN_TIMEOUT_SECS, DrainSignal, FreezeEffect, FreezeEvent, FreezePhase, FreezeScope,
    FreezeSessionItem, FreezeWarn,
};

fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn format_hhmm(epoch_secs: u64) -> String {
    #[cfg(unix)]
    {
        use chrono::{Local, TimeZone};
        if let Some(dt) = Local.timestamp_opt(epoch_secs as i64, 0).single() {
            return dt.format("%H:%M").to_string();
        }
    }
    let mins = (epoch_secs / 60) % (24 * 60);
    format!("{:02}:{:02}", mins / 60, mins % 60)
}

impl AppState {
    pub fn freeze_modal_open(&self) -> bool {
        matches!(
            self.freeze_core.phase(),
            FreezePhase::Confirming | FreezePhase::Draining
        )
    }

    /// Loads any existing `freeze.json` snapshot into `FreezeCore` on startup.
    pub(super) fn load_initial_freeze(&mut self) {
        let loaded = match &self.persistence {
            Some(storage) => storage.initial_freeze.clone(),
            None => Ok(None),
        };
        let event = match loaded {
            Ok(Some(snapshot)) => {
                let summary = snapshot.summary();
                self.frozen_snapshot = Some(snapshot);
                FreezeEvent::LoadSnapshot(Ok(Some(summary)))
            }
            Ok(None) => FreezeEvent::LoadSnapshot(Ok(None)),
            Err(err) => FreezeEvent::LoadSnapshot(Err(err)),
        };
        let effects = self.freeze_core.step(event, self.last_clock);
        self.apply_freeze_effects(effects, None);
    }

    /// Starts an explicit whole-workspace Freeze confirmation flow.
    pub fn begin_workspace_freeze(&mut self) {
        self.begin_freeze_scope(FreezeScope::Workspace);
    }

    /// Starts an explicit single-machine Freeze confirmation flow (local or remote host).
    pub fn begin_host_freeze(&mut self, host_id: &str) {
        self.begin_freeze_scope(FreezeScope::Host(host_id.to_owned()));
    }

    fn begin_freeze_scope(&mut self, scope: FreezeScope) {
        self.close_panel();
        let items = self.scan_freeze_items(&scope);
        let effects = self
            .freeze_core
            .step(FreezeEvent::BeginFreeze { scope, items }, self.last_clock);
        self.apply_freeze_effects(effects, None);
    }

    pub fn toggle_freeze_skip(&mut self, terminal_id: usize) {
        let effects = self
            .freeze_core
            .step(FreezeEvent::ToggleSkip { terminal_id }, self.last_clock);
        self.apply_freeze_effects(effects, None);
    }

    pub fn confirm_freeze(&mut self) {
        let effects = self.freeze_core.step(
            FreezeEvent::ConfirmFreeze {
                drain_timeout_secs: DEFAULT_DRAIN_TIMEOUT_SECS,
            },
            self.last_clock,
        );
        self.apply_freeze_effects(effects, None);
    }

    pub fn cancel_freeze(&mut self) {
        let effects = self
            .freeze_core
            .step(FreezeEvent::CancelFreeze, self.last_clock);
        self.apply_freeze_effects(effects, None);
        self.focus_requested = true;
    }

    pub fn wait_more_freeze(&mut self) {
        let effects = self.freeze_core.step(
            FreezeEvent::WaitMore {
                extra_secs: DEFAULT_DRAIN_TIMEOUT_SECS,
            },
            self.last_clock,
        );
        self.apply_freeze_effects(effects, None);
    }

    pub fn commit_freeze_now(&mut self) {
        if let Some(freeze_id) = self.freeze_core.active_freeze_id() {
            let effects = self
                .freeze_core
                .step(FreezeEvent::CommitNow { freeze_id }, self.last_clock);
            self.apply_freeze_effects(effects, None);
        }
    }

    /// One-click Thaw: recreates frozen tabs in place with restored Agent env/PATH + auto-resume.
    pub fn thaw_workspace(&mut self) {
        let effects = self.freeze_core.step(FreezeEvent::Thaw, self.last_clock);
        self.apply_freeze_effects(effects, None);
    }

    /// Dismisses an unconsumed frozen snapshot without restoring it.
    pub fn dismiss_frozen_snapshot(&mut self) {
        let effects = self
            .freeze_core
            .step(FreezeEvent::DismissSnapshot, self.last_clock);
        self.apply_freeze_effects(effects, None);
    }

    pub fn clear_freeze_blocked(&mut self) {
        let effects = self
            .freeze_core
            .step(FreezeEvent::RepairCleared, self.last_clock);
        self.apply_freeze_effects(effects, None);
    }

    pub fn dismiss_restored_notice(&mut self, id: usize) {
        self.restored_notice.remove(&id);
    }

    /// Passive shutdown fallback: commits a best-effort atomic snapshot without blocking on drain.
    pub fn commit_emergency_freeze(&mut self) -> bool {
        if self.freeze_core.phase() != FreezePhase::Idle {
            return false;
        }
        let freeze_id = self.freeze_core.active_freeze_id().unwrap_or(0) + 1;
        let snapshot = self.build_freeze_snapshot(freeze_id, &FreezeScope::Workspace, &[]);
        if snapshot.tabs.is_empty() {
            return false;
        }
        if let Some(storage) = &self.persistence
            && storage.save_freeze(&snapshot).is_err()
        {
            return false;
        }
        let summary = snapshot.summary();
        self.frozen_snapshot = Some(snapshot);
        let effects = self
            .freeze_core
            .step(FreezeEvent::EmergencyCommitted(summary), self.last_clock);
        self.apply_freeze_effects(effects, None);
        true
    }

    pub(super) fn poll_freeze(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = false;

        // Clear "restored from freeze" notices once the user sends new input in that tab.
        if !self.restored_notice.is_empty() {
            let typed_ids: Vec<usize> = self
                .restored_notice
                .iter()
                .filter_map(|(&id, &(_, baseline))| {
                    self.session(id)
                        .is_some_and(|s| s.input_version() != baseline)
                        .then_some(id)
                })
                .collect();
            for id in typed_ids {
                self.restored_notice.remove(&id);
                changed = true;
            }
        }

        // Check passive OS shutdown watcher (PrepareForShutdown fallback).
        if self
            .shutdown_watcher
            .as_ref()
            .is_some_and(crate::shutdown::ShutdownWatcher::try_recv)
        {
            changed |= self.commit_emergency_freeze();
        }

        if self.freeze_core.phase() == FreezePhase::Draining {
            if let Some(freeze_id) = self.freeze_core.active_freeze_id() {
                let remaining = self.freeze_core.draining_remaining();
                for terminal_id in remaining {
                    let exited = self
                        .session(terminal_id)
                        .is_none_or(|session| !session.alive());
                    if exited {
                        let effects = self.freeze_core.step(
                            FreezeEvent::SessionExited {
                                freeze_id,
                                terminal_id,
                            },
                            clock,
                        );
                        self.apply_freeze_effects(effects, Some(tx));
                        changed = true;
                    }
                }
            }
            if self.freeze_core.phase() == FreezePhase::Draining {
                let effects = self.freeze_core.step(FreezeEvent::Tick, clock);
                if !effects.is_empty() {
                    self.apply_freeze_effects(effects, Some(tx));
                    changed = true;
                }
            }
        }
        changed
    }

    fn matches_scope(&self, page_id: &str, scope: &FreezeScope) -> bool {
        match scope {
            FreezeScope::Workspace => true,
            FreezeScope::Host(host_id) => self
                .config
                .page(page_id)
                .is_some_and(|p| p.machine_id == *host_id),
        }
    }

    fn scan_freeze_items(&self, scope: &FreezeScope) -> Vec<FreezeSessionItem> {
        let mut items = Vec::new();
        for page in &self.config.pages {
            if !self.matches_scope(&page.id, scope) {
                continue;
            }
            let Some(view) = self.pages.get(&page.id) else {
                continue;
            };
            for &id in &view.tabs {
                let Some(session) = self.session(id) else {
                    continue;
                };
                let agent = self
                    .live_scratchpad_scope(id)
                    .and_then(|s| self.scratchpad.agent_for_scope(&s));
                let is_agent = agent.is_some();
                let agent_busy = agent.is_some_and(|a| {
                    matches!(
                        a.run_state,
                        Some(
                            crate::scratchpad::AgentRunState::Working
                                | crate::scratchpad::AgentRunState::Blocked
                        )
                    )
                });
                let has_resume_cmd = agent
                    .and_then(|a| a.resume_cmd.as_deref())
                    .or_else(|| {
                        view.tab_meta
                            .get(&id)
                            .and_then(|m| m.restart_cmd.as_deref())
                    })
                    .is_some();
                let (env_var_count, redacted_env_count) = agent
                    .and_then(|a| a.freeze.as_ref())
                    .and_then(|f| f.runtime_env.as_ref())
                    .map_or((0, 0), |env| (env.entry_count(), env.redacted_count));
                items.push(FreezeSessionItem {
                    terminal_id: id,
                    host: page.machine_id.clone(),
                    is_agent,
                    agent_name: agent.map(|a| a.name.clone()),
                    agent_busy,
                    has_resume_cmd,
                    env_var_count,
                    redacted_env_count,
                    alive: session.alive(),
                });
            }
        }
        items
    }

    fn build_freeze_snapshot(
        &self,
        freeze_id: u64,
        scope: &FreezeScope,
        skipped_terminals: &[usize],
    ) -> FreezeSnapshot {
        let mut tabs = Vec::new();
        for page in &self.config.pages {
            if !self.matches_scope(&page.id, scope) {
                continue;
            }
            let Some(view) = self.pages.get(&page.id) else {
                continue;
            };
            for &id in &view.tabs {
                if skipped_terminals.contains(&id) {
                    continue;
                }
                let Some(session) = self.session(id) else {
                    continue;
                };
                let meta = view.tab_meta.get(&id);
                let agent = self
                    .live_scratchpad_scope(id)
                    .and_then(|s| self.scratchpad.agent_for_scope(&s));
                let cwd = agent
                    .and_then(|a| a.freeze.as_ref())
                    .and_then(|f| f.cwd.clone())
                    .or_else(|| session.current_cwd())
                    .unwrap_or_else(|| session.cwd.clone());
                let resume_cmd = meta
                    .and_then(|m| m.restart_cmd.as_deref())
                    .or_else(|| agent.and_then(|a| a.resume_cmd.as_deref()))
                    .and_then(|cmd| crate::config::sanitize_resume_cmd(cmd).ok().flatten());
                let runtime_env = agent
                    .and_then(|a| a.freeze.as_ref())
                    .and_then(|f| f.runtime_env.clone());
                tabs.push(FrozenTab {
                    page_id: page.id.clone(),
                    host: page.machine_id.clone(),
                    cwd,
                    title: meta.and_then(|m| m.title.clone()),
                    pinned: meta.is_some_and(|m| m.pinned),
                    restart_cmd: meta.and_then(|m| m.restart_cmd.clone()),
                    is_agent: agent.is_some(),
                    agent_id: agent.map(|a| a.id.clone()),
                    agent_name: agent.map(|a| a.name.clone()),
                    resume_cmd,
                    runtime_env,
                });
            }
        }
        FreezeSnapshot {
            version: 1,
            freeze_id,
            scope_host: match scope {
                FreezeScope::Workspace => None,
                FreezeScope::Host(host) => Some(host.clone()),
            },
            created_at: epoch_secs(),
            active_page_id: Some(self.config.active_page_id.clone()),
            tabs,
        }
    }

    fn apply_freeze_effects(&mut self, effects: Vec<FreezeEffect>, mut tx: Option<&mut Tx>) {
        for effect in effects {
            match effect {
                FreezeEffect::SendGracefulStop {
                    terminal_id,
                    signal,
                    ..
                } => self.dispatch_graceful_stop(terminal_id, signal),
                FreezeEffect::WakeAfter(delay) => {
                    if let Some(tx) = tx.as_deref_mut() {
                        tx.wake_after(delay);
                    }
                }
                FreezeEffect::DrainTimedOut { remaining, .. } => {
                    self.warn(tr!("freeze.drainTimeout", count = remaining.len()));
                }
                FreezeEffect::CommitSnapshot {
                    freeze_id,
                    scope,
                    skipped_terminals,
                } => {
                    let snapshot =
                        self.build_freeze_snapshot(freeze_id, &scope, &skipped_terminals);
                    let persist_res = match &self.persistence {
                        Some(storage) => storage.save_freeze(&snapshot),
                        None => Ok(()),
                    };
                    let result = match persist_res {
                        Ok(()) => {
                            let summary = snapshot.summary();
                            self.frozen_snapshot = Some(snapshot);
                            self.acknowledge(tr!(
                                "freeze.savedNotice",
                                agents = summary.agent_count,
                                plains = summary.plain_count
                            ));
                            Ok(summary)
                        }
                        Err(err) => Err(err),
                    };
                    let follow = self.freeze_core.step(
                        FreezeEvent::CommitResult { freeze_id, result },
                        self.last_clock,
                    );
                    self.apply_freeze_effects(follow, tx.as_deref_mut());
                }
                FreezeEffect::ExecuteThaw { .. } => {
                    self.execute_thaw_snapshot();
                }
                FreezeEffect::ArchiveConsumedSnapshot { .. } => {
                    self.frozen_snapshot = None;
                    if let Some(storage) = &self.persistence {
                        let _ = storage.archive_consumed_freeze();
                    }
                }
                FreezeEffect::Warn(warn) => match warn {
                    FreezeWarn::UnconsumedSnapshot => {
                        self.warn(tr!("freeze.unconsumed"));
                    }
                    FreezeWarn::SnapshotBlocked(reason) => {
                        self.warn(tr!("freeze.blocked", error = reason));
                    }
                    FreezeWarn::PersistFailed(reason) => {
                        self.warn(tr!("freeze.saveFailed", error = reason));
                    }
                },
            }
        }
    }

    fn dispatch_graceful_stop(&mut self, terminal_id: usize, signal: DrainSignal) {
        #[cfg(unix)]
        if let Some(daemon) = self.session(terminal_id).and_then(|s| s.daemon()) {
            let sock = daemon.socket.clone();
            let sid = daemon.id();
            let posix = match signal {
                DrainSignal::SigTerm => retty_daemon::SessionSignal::SigTerm,
                DrainSignal::SigHup => retty_daemon::SessionSignal::SigHup,
            };
            let _ = std::thread::Builder::new()
                .name(format!("retty-freeze-stop-{terminal_id}"))
                .spawn(move || {
                    if let Ok(mut client) = retty_daemon::Client::connect(&sock) {
                        let supports_freeze = client.hello().is_ok_and(|i| i.supports_freeze());
                        if supports_freeze {
                            let _ = client.signal(sid, posix);
                        } else {
                            let _ = client.close(sid);
                        }
                    }
                });
            return;
        }
        let _ = signal;
        if let Some(session) = self.session_mut(terminal_id) {
            session.terminate();
        }
    }

    fn execute_thaw_snapshot(&mut self) {
        let Some(snapshot) = self.frozen_snapshot.take() else {
            return;
        };
        let hhmm = format_hhmm(snapshot.created_at);
        let base_path = std::env::var("PATH").ok();
        let mut restored_agents = 0usize;
        let mut restored_plains = 0usize;

        for tab in &snapshot.tabs {
            let Some(page) = self.config.page(&tab.page_id).cloned() else {
                continue;
            };
            let Some(machine) = self.config.machine(&page.machine_id).cloned() else {
                continue;
            };
            let start_dir = if machine.is_local() {
                if tab.cwd.is_dir() {
                    StartDirectory::Path(tab.cwd.clone())
                } else {
                    StartDirectory::Page
                }
            } else if !tab.cwd.as_os_str().is_empty() {
                StartDirectory::Path(tab.cwd.clone())
            } else {
                StartDirectory::Page
            };
            let extra_env = tab
                .runtime_env
                .as_ref()
                .map(|env| {
                    env.to_spawn_env(if machine.is_local() {
                        base_path.as_deref()
                    } else {
                        None
                    })
                })
                .unwrap_or_default();

            let Ok(new_id) = self.spawn_terminal_with_env(
                &tab.page_id,
                self.grid[0],
                start_dir,
                true,
                &extra_env,
            ) else {
                continue;
            };
            let view = self.pages.entry(tab.page_id.clone()).or_default();
            view.tabs.push(new_id);
            if view.active.is_none() {
                view.active = Some(new_id);
            }
            let meta = TabMetadata {
                title: tab.title.clone(),
                pinned: tab.pinned,
                restart_cmd: tab.restart_cmd.clone(),
            };
            if !meta.is_default() {
                view.tab_meta.insert(new_id, meta);
            }

            if tab.is_agent {
                restored_agents += 1;
                if let Some(cmd) = tab.resume_cmd.as_deref()
                    && let Ok(Some(valid)) = crate::config::sanitize_resume_cmd(cmd)
                {
                    self.pending_resumes.insert(
                        new_id,
                        SessionResume {
                            command: valid,
                            label: tab.agent_name.clone(),
                        },
                    );
                    if self.session(new_id).is_some_and(|s| s.alive()) {
                        let _ = self.run_pending_resume(new_id);
                    } else {
                        self.auto_thaw_resumes.insert(new_id);
                    }
                }
                let name = tab.agent_name.as_deref().unwrap_or("Agent");
                let baseline = self
                    .session(new_id)
                    .map_or(0, TerminalSession::input_version);
                self.restored_notice.insert(
                    new_id,
                    (
                        tr!("freeze.restoredAgent", name = name, time = hhmm.as_str()),
                        baseline,
                    ),
                );
            } else {
                restored_plains += 1;
                let baseline = self
                    .session(new_id)
                    .map_or(0, TerminalSession::input_version);
                self.restored_notice.insert(
                    new_id,
                    (tr!("freeze.restoredPlain", time = hhmm.as_str()), baseline),
                );
            }
        }

        if let Some(active_page) = snapshot.active_page_id
            && self.config.page(&active_page).is_some()
        {
            self.config.active_page_id = active_page;
        }
        self.focus_requested = true;
        self.save();
        self.acknowledge(tr!(
            "freeze.thawedNotice",
            agents = restored_agents,
            plains = restored_plains
        ));
    }
}
