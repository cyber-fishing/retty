//! Desktop notification orchestration: feeds `NotifyCore`, archives every alert in
//! `NotificationCenter`, drives the floating HUD overlay, and handles jump/clear actions.

use std::time::Instant;

use rune::Tx;

use super::{AppState, DrawerTab};
use crate::core::notify::{
    NotifyEffect, NotifyEvent, NotifyPolicy, SessionActivity, SessionSignalSnapshot, merge_activity,
};
#[cfg(unix)]
use crate::terminal::TerminalSession;

impl AppState {
    pub(crate) fn session_activity(&self, id: usize) -> SessionActivity {
        #[cfg(unix)]
        let terminal = self
            .session(id)
            .and_then(TerminalSession::program_signal)
            .map(|(_, state)| match state {
                retty_daemon::program::State::Working => SessionActivity::Working,
                retty_daemon::program::State::Done => SessionActivity::Done,
                retty_daemon::program::State::Error => SessionActivity::Error,
                retty_daemon::program::State::Blocked => SessionActivity::Blocked,
            });
        #[cfg(not(unix))]
        let terminal = None;

        let agent = if self.config.agent_integration {
            self.agent_run_state(id).map(|state| match state {
                crate::scratchpad::AgentRunState::Idle => SessionActivity::Idle,
                crate::scratchpad::AgentRunState::Working => SessionActivity::Working,
                crate::scratchpad::AgentRunState::Blocked => SessionActivity::Blocked,
                crate::scratchpad::AgentRunState::Done => SessionActivity::Done,
            })
        } else {
            None
        };
        merge_activity(terminal, agent)
    }

    pub(crate) fn sync_notify_policy(&mut self) {
        let policy = NotifyPolicy {
            hud_enabled: self.config.notify_hud,
            sound_enabled: self.config.notify_sound,
            only_when_unfocused: true,
            settle_delay_secs: self.config.notify_delay_secs,
            scope: self.config.notify_scope,
        };
        let effects = self
            .notify_core
            .step(NotifyEvent::PolicyUpdated(policy), self.last_clock);
        self.apply_notify_effects(effects, None);
    }

    pub(crate) fn notify_session_removed(&mut self, id: usize) {
        self.notify_push.remove_session(id);
        let effects = self
            .notify_core
            .step(NotifyEvent::SessionRemoved(id), self.last_clock);
        self.apply_notify_effects(effects, None);
    }

    pub fn test_notify_push(&mut self) {
        let cfg = match &self.panel {
            crate::app::Panel::Settings(form) => form.notify_push.to_config(),
            _ => self.config.notify_push.clone(),
        };
        let lang = match &self.panel {
            crate::app::Panel::Settings(form) => form.appearance.language.messages(),
            _ => self.config.appearance.language.messages(),
        };
        self.notify_push
            .send_test(&cfg, lang, std::sync::Arc::clone(&self.wake));
    }

    /// Silences and purges all active, pending, and archived notifications for one session.
    pub(crate) fn clear_session_notifications(&mut self, id: usize) {
        self.reattaching_notify_seed.remove(&id);
        self.bells_seen.remove(&id);
        #[cfg(unix)]
        self.signals_seen.remove(&id);
        self.notify_center.remove_session(id);
        self.notify_session_removed(id);
        self.refresh_notify_hud();
    }

    pub fn dismiss_notification(&mut self, alert_id: u64) {
        self.notify_center.mark_read(alert_id);
        let effects = self
            .notify_core
            .step(NotifyEvent::Dismiss(alert_id), self.last_clock);
        self.apply_notify_effects(effects, None);
    }

    pub fn activate_notification(&mut self, alert_id: u64) {
        self.notify_center.mark_read(alert_id);
        let archived = self
            .notify_center
            .find(alert_id)
            .map(|r| (r.session_id, r.page_id.clone()));
        let effects = self
            .notify_core
            .step(NotifyEvent::Activate(alert_id), self.last_clock);
        let focused_by_core = effects
            .iter()
            .any(|e| matches!(e, NotifyEffect::FocusSession { .. }));
        self.apply_notify_effects(effects, None);
        if !focused_by_core && let Some((session_id, page_id)) = archived {
            self.focus_notification_target(session_id, &page_id);
        }
        if self.notifications_open() {
            self.close_drawer();
        }
    }

    fn focus_notification_target(&mut self, session_id: usize, page_id: &str) {
        self.notify_center.mark_session_read(session_id);
        if !self.config.agent_integration {
            self.scratchpad.close_for(session_id);
            self.scratchpad.dock.set_open(session_id, false);
        }
        if self.config.page(page_id).is_some() {
            self.select_page(page_id);
        }
        if self.session(session_id).is_some() {
            self.activate_terminal(session_id);
        }
    }

    pub fn open_notifications(&mut self) {
        self.select_drawer_tab(DrawerTab::Notifications);
    }

    pub fn notifications_open(&self) -> bool {
        self.tools_open && matches!(self.drawer_tab, DrawerTab::Notifications)
    }

    fn session_attention_priority(&self, sid: usize, focused: Option<usize>) -> Option<u8> {
        if Some(sid) == focused {
            return None;
        }
        let session = self.session(sid)?;
        if !session.alive() {
            return None;
        }
        let activity = self.session_activity(sid);
        let alert_kind = self
            .notify_core
            .active_alerts()
            .iter()
            .find(|a| a.session_id == sid)
            .map(|a| a.kind);
        if activity == SessionActivity::Blocked
            || alert_kind == Some(crate::core::notify::AlertKind::Blocked)
        {
            return Some(0);
        }
        if activity == SessionActivity::Error
            || alert_kind == Some(crate::core::notify::AlertKind::Error)
            || self.tab_has_network_anomaly(sid)
        {
            return Some(1);
        }
        let has_unread_pad = self.config.agent_integration
            && self
                .registered_scope(sid)
                .is_some_and(|scope| self.scratchpad.unread_for(&scope) > 0);
        #[cfg(unix)]
        let has_unseen_done = session.program_signal().is_some_and(|(seq, st)| {
            matches!(st, retty_daemon::program::State::Done)
                && seq > self.signals_seen.get(&sid).copied().unwrap_or(0)
        });
        #[cfg(not(unix))]
        let has_unseen_done = false;
        if has_unread_pad
            || has_unseen_done
            || alert_kind == Some(crate::core::notify::AlertKind::Done)
        {
            return Some(2);
        }
        let has_unseen_bell =
            session.bell_count() > self.bells_seen.get(&sid).copied().unwrap_or(0);
        if has_unseen_bell || alert_kind == Some(crate::core::notify::AlertKind::Bell) {
            return Some(3);
        }
        None
    }

    /// Zero-allocation `(best_priority, count)` summary across unfocused live sessions.
    pub(crate) fn attention_summary(&self) -> Option<(u8, usize)> {
        if self.sessions.len() <= 1 {
            return None;
        }
        let focused = self.focused_id();
        let mut best: Option<u8> = None;
        let mut count = 0usize;
        for session in &self.sessions {
            if let Some(p) = self.session_attention_priority(session.id, focused) {
                best = Some(best.map_or(p, |cur| cur.min(p)));
                count += 1;
            }
        }
        best.map(|p| (p, count))
    }

    /// Priority-ordered attention sessions across all pages (excluding the currently focused tab):
    /// `0` = Blocked (approval/input needed), `1` = Error or background network anomaly,
    /// `2` = Unread Scratchpad reply or Done/active alert, `3` = Unseen terminal bell.
    pub fn attention_candidates(&self) -> Vec<(u8, String, usize)> {
        if self.attention_summary().is_none() {
            return Vec::new();
        }
        let focused = self.focused_id();
        let active_page = self.active_page_id();

        // Build deterministic workspace ordering starting immediately after current focus.
        let mut ordered: Vec<(String, usize)> = Vec::new();
        for machine in &self.config.machines {
            for page in self.config.pages_of(&machine.id) {
                if let Some(view) = self.pages.get(&page.id) {
                    for &sid in &view.tabs {
                        ordered.push((page.id.clone(), sid));
                    }
                }
            }
        }
        if let Some(pos) = ordered
            .iter()
            .position(|(pid, sid)| *pid == active_page && Some(*sid) == focused)
        {
            let shift = (pos + 1) % ordered.len().max(1);
            ordered.rotate_left(shift);
        }

        let mut ranked: Vec<(u8, usize, String, usize)> = Vec::new();
        for (order_idx, (page_id, sid)) in ordered.into_iter().enumerate() {
            if let Some(p) = self.session_attention_priority(sid, focused) {
                ranked.push((p, order_idx, page_id, sid));
            }
        }
        ranked.sort_by_key(|(p, order_idx, _, _)| (*p, *order_idx));
        ranked
            .into_iter()
            .map(|(p, _, page_id, sid)| (p, page_id, sid))
            .collect()
    }

    /// Jumps to the highest-priority unfocused session needing attention (`Blocked > Error/Net > Unread/Done > Bell`).
    /// When no attention sessions remain, returns to the saved origin session if still live.
    pub fn jump_next_attention(&mut self) -> bool {
        let candidates = self.attention_candidates();
        if let Some((_, page_id, target_id)) = candidates.into_iter().next() {
            if let Some(current_id) = self.focused_id() {
                let current_page = self.active_page_id();
                if self.attention_return.is_none() {
                    self.attention_return = Some((current_page, current_id));
                }
            }
            if !matches!(self.panel, crate::app::Panel::None) {
                self.close_panel();
            }
            if self.tools_open {
                self.close_drawer();
            }
            self.focus_notification_target(target_id, &page_id);
            return true;
        }
        if let Some((ret_page, ret_id)) = self.attention_return.take()
            && self.config.page(&ret_page).is_some()
            && self.session(ret_id).is_some()
            && (self.active_page_id() != ret_page || self.focused_id() != Some(ret_id))
        {
            if !matches!(self.panel, crate::app::Panel::None) {
                self.close_panel();
            }
            self.focus_notification_target(ret_id, &ret_page);
            return true;
        }
        self.acknowledge(tr!("notify.noAttention"));
        false
    }

    pub fn remove_notification_record(&mut self, id: u64) {
        self.notify_center.remove(id);
        let effects = self
            .notify_core
            .step(NotifyEvent::Dismiss(id), self.last_clock);
        self.apply_notify_effects(effects, None);
        self.refresh_notify_hud();
    }

    pub fn mark_all_notifications_read(&mut self) {
        if self.notify_center.mark_all_read() {
            self.refresh_notify_hud();
        }
    }

    pub fn clear_notifications(&mut self) {
        self.notify_center.clear();
        let ids: Vec<u64> = self
            .notify_core
            .active_alerts()
            .iter()
            .map(|a| a.id)
            .collect();
        let mut effects = Vec::new();
        for id in ids {
            effects.extend(
                self.notify_core
                    .step(NotifyEvent::Dismiss(id), self.last_clock),
            );
        }
        self.apply_notify_effects(effects, None);
        self.refresh_notify_hud();
    }

    pub(crate) fn refresh_notify_hud(&mut self) {
        let dark =
            crate::render::Palette::from_appearance(self.appearance(), self.system_dark.get()).0;
        let lang = self.config.appearance.language.messages();
        let alerts = self.notify_core.active_alerts();
        let extra = self.notify_center.hidden_unread_count(alerts);
        self.notify_hud.sync(alerts, extra, dark, lang);
    }

    fn short_notification_title(&self, id: usize, page_id: &str, home: &std::path::Path) -> String {
        let Some(session) = self.session(id) else {
            return String::new();
        };
        let custom = self
            .pages
            .get(page_id)
            .and_then(|view| view.tab_meta.get(&id))
            .and_then(|meta| meta.title.as_deref());
        let entry = crate::tab_title::entry(
            id,
            crate::tab_title::TitleInput {
                shell: &session.shell_name,
                program: session.program_title(),
                cwd: session.display_cwd(),
                home,
            },
            custom,
        );
        crate::tab_title::titles(&[entry])
            .remove(&id)
            .unwrap_or_else(|| session.shell_name.clone())
    }

    pub(crate) fn poll_notifications(&mut self, clock: f64, tx: &mut Tx) {
        if self.window_focused
            && let Some(sid) = self.focused_id()
        {
            self.notify_center.mark_session_read(sid);
        }
        let mut effects = self.notify_core.step(
            NotifyEvent::FocusChanged {
                window_focused: self.window_focused,
                focused_session: self.focused_id(),
            },
            clock,
        );

        let lang = self.config.appearance.language.messages();
        let mut home: Option<std::path::PathBuf> = None;
        for idx in 0..self.sessions.len() {
            let (id, bell_count, alive) = {
                let s = &self.sessions[idx];
                (s.id, s.bell_count(), s.alive())
            };
            if !alive || self.reattaching_notify_seed.contains(&id) {
                continue;
            }
            let activity = self.session_activity(id);
            if !self.notify_core.needs_observe(id, activity, bell_count) {
                continue;
            }
            let home_ref = home.get_or_insert_with(crate::config::home_dir);
            let Some(session) = self.session(id) else {
                continue;
            };
            let page_id = session.page_id.clone();
            let machine_name = self
                .config
                .page(&page_id)
                .and_then(|p| self.config.machine(&p.machine_id))
                .map(|m| m.display_name(lang).to_owned())
                .unwrap_or_else(|| tr!(@get lang, "machine.local").to_owned());
            let tab_title = self.short_notification_title(id, &page_id, home_ref);
            let agent_name = if self.config.agent_integration {
                self.session_scope(id)
                    .and_then(|scope| self.scratchpad.agent_for_scope(&scope))
                    .map(|agent| agent.name.clone())
            } else {
                None
            };
            let snap = SessionSignalSnapshot {
                session_id: id,
                page_id,
                machine_name,
                tab_title,
                agent_name,
                activity,
                bell_count,
            };
            effects.extend(
                self.notify_core
                    .step(NotifyEvent::SessionObserved(snap), clock),
            );
        }

        if !self.notify_core.active_alerts().is_empty() || self.notify_core.has_pending() {
            effects.extend(self.notify_core.step(NotifyEvent::Tick, clock));
        }
        self.apply_notify_effects(effects, Some(tx));
        self.poll_notify_push(clock, tx);
    }

    fn poll_notify_push(&mut self, clock: f64, tx: &mut Tx) {
        let _ = self.notify_push.poll_test_result();
        let push_cfg = self.config.notify_push.clone();
        if !push_cfg.enabled || !push_cfg.is_configured() {
            return;
        }
        let lang = self.config.appearance.language.messages();
        let focused_sid = self.focused_id();
        let window_focused = self.window_focused;
        let scan_kw = !push_cfg.keywords.is_empty();
        let delay_secs = self.config.notify_delay_secs;
        let mut home: Option<std::path::PathBuf> = None;
        let mut to_send = Vec::new();
        for idx in 0..self.sessions.len() {
            let (id, bell_count, alive) = {
                let s = &self.sessions[idx];
                (s.id, s.bell_count(), s.alive())
            };
            if !alive || self.reattaching_notify_seed.contains(&id) {
                continue;
            }
            let activity = self.session_activity(id);
            let focused = window_focused && focused_sid == Some(id);
            let home_ref = home.get_or_insert_with(crate::config::home_dir);
            let Some(session) = self.session(id) else {
                continue;
            };
            let page_id = session.page_id.clone();
            let machine_name = self
                .config
                .page(&page_id)
                .and_then(|p| self.config.machine(&p.machine_id))
                .map(|m| m.display_name(lang).to_owned())
                .unwrap_or_else(|| tr!(@get lang, "machine.local").to_owned());
            let tab_title = self.short_notification_title(id, &page_id, home_ref);
            let agent_name = if self.config.agent_integration {
                self.session_scope(id)
                    .and_then(|scope| self.scratchpad.agent_for_scope(&scope))
                    .map(|agent| agent.name.clone())
            } else {
                None
            };
            let meta = crate::notify::push::PushSessionMeta {
                machine_name,
                tab_title,
                agent_name,
            };
            let snap = crate::notify::push::PushSessionSnap {
                session_id: id,
                activity,
                bell_count,
                meta: meta.clone(),
            };
            to_send.extend(
                self.notify_push
                    .monitor
                    .observe_session(&push_cfg, delay_secs, clock, focused, &snap),
            );
            if scan_kw {
                let screen = self.sessions[idx].screen();
                let rows = screen.size().0.get();
                let hash = (0..rows).fold(0u64, |acc, r| {
                    acc.rotate_left(7) ^ screen.visible_row_hash(r)
                });
                to_send.extend(self.notify_push.monitor.scan_keywords(
                    &push_cfg,
                    clock,
                    focused,
                    id,
                    hash,
                    || screen.contents(),
                    meta,
                ));
            }
        }
        to_send.extend(self.notify_push.monitor.tick(
            &push_cfg,
            clock,
            window_focused,
            focused_sid,
        ));
        for msg in to_send {
            self.notify_push
                .enqueue(&push_cfg, msg, lang, std::sync::Arc::clone(&self.wake));
        }
        if let Some(wait) = self.notify_push.monitor.next_wake(clock) {
            tx.wake_after(wait);
        }
    }

    #[cfg(test)]
    pub(crate) fn apply_notify_effects_for_test(&mut self, effects: Vec<NotifyEffect>) {
        self.apply_notify_effects(effects, None);
    }

    pub(super) fn apply_notify_effects(
        &mut self,
        effects: Vec<NotifyEffect>,
        mut tx: Option<&mut Tx>,
    ) {
        let dark =
            crate::render::Palette::from_appearance(self.appearance(), self.system_dark.get()).0;
        let now = Instant::now();
        for effect in effects {
            match effect {
                NotifyEffect::SyncHud(alerts) => {
                    self.notify_center.record_alerts(&alerts, now);
                    let extra = self.notify_center.hidden_unread_count(&alerts);
                    let lang = self.config.appearance.language.messages();
                    self.notify_hud.sync(&alerts, extra, dark, lang);
                }
                NotifyEffect::PlayChime(kind) => {
                    self.chime_player.play(kind);
                }
                NotifyEffect::FocusSession {
                    session_id,
                    page_id,
                } => {
                    self.focus_notification_target(session_id, &page_id);
                }
                NotifyEffect::WakeAfter(duration) => {
                    if let Some(tx) = tx.as_deref_mut() {
                        tx.wake_after(duration);
                    }
                }
            }
        }
    }
}
