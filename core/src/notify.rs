//! Pure, zero-I/O edge-triggered notification state machine (`NotifyCore`).
//!
//! Converges multiple authoritative and terminal-level activity sources
//! (`retty hook` `AgentRunState`, `OSC 7501`, `OSC 9;4`, `OSC 9/777/99`, `BEL`) into
//! deduplicated, focus-aware floating HUD cards and calm audio chimes.
//!
//! Hard architectural constraints (`docs/architecture.md`):
//! - Zero I/O, zero threads, zero wall-clock calls (`now` is always injected).
//! - Never accepts untrusted terminal body text into UI chrome; carries only trusted
//!   Retty metadata (`machine_name`, `tab_title`, `agent_name`) and typed `AlertKind`.
//! - Maximum blast radius is `L1LocalUi` (never touches disk persistence or PTY bytes).

use std::collections::HashMap;
use std::time::Duration;

pub const MAX_VISIBLE_ALERTS: usize = 3;
pub const BELL_COOLDOWN_SECS: f64 = 2.0;
pub const CHIME_MIN_GAP_SECS: f64 = 0.8;
pub const DEFAULT_SETTLE_DELAY_SECS: u64 = 5;
pub const URGENT_SETTLE_DELAY_SECS: f64 = 1.0;

const BLOCKED_TTL_SECS: f64 = 15.0;
const ERROR_TTL_SECS: f64 = 10.0;
const DONE_TTL_SECS: f64 = 6.0;
const BELL_TTL_SECS: f64 = 6.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionActivity {
    #[default]
    Idle,
    Working,
    Blocked,
    Done,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertKind {
    Bell,
    Done,
    Error,
    Blocked,
}

impl AlertKind {
    pub fn ttl_secs(self) -> f64 {
        match self {
            Self::Blocked => BLOCKED_TTL_SECS,
            Self::Error => ERROR_TTL_SECS,
            Self::Done => DONE_TTL_SECS,
            Self::Bell => BELL_TTL_SECS,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyScope {
    #[default]
    All,
    ImportantOnly,
}

impl NotifyScope {
    pub fn is_default(&self) -> bool {
        *self == Self::All
    }

    pub fn allows(self, kind: AlertKind) -> bool {
        match self {
            Self::All => true,
            Self::ImportantOnly => matches!(kind, AlertKind::Blocked | AlertKind::Error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotifyPolicy {
    pub hud_enabled: bool,
    pub sound_enabled: bool,
    pub only_when_unfocused: bool,
    pub settle_delay_secs: u64,
    pub scope: NotifyScope,
}

impl Default for NotifyPolicy {
    fn default() -> Self {
        Self {
            hud_enabled: true,
            sound_enabled: true,
            only_when_unfocused: true,
            settle_delay_secs: DEFAULT_SETTLE_DELAY_SECS,
            scope: NotifyScope::All,
        }
    }
}

impl NotifyPolicy {
    pub fn settle_delay_for(self, kind: AlertKind) -> f64 {
        if self.settle_delay_secs == 0 {
            return 0.0;
        }
        match kind {
            AlertKind::Blocked | AlertKind::Error => {
                (self.settle_delay_secs as f64).min(URGENT_SETTLE_DELAY_SECS)
            }
            AlertKind::Done | AlertKind::Bell => self.settle_delay_secs as f64,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlertItem {
    pub id: u64,
    pub session_id: usize,
    pub page_id: String,
    pub machine_name: String,
    pub tab_title: String,
    pub agent_name: Option<String>,
    pub kind: AlertKind,
    pub created_at: f64,
    pub expires_at: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSignalSnapshot {
    pub session_id: usize,
    pub page_id: String,
    pub machine_name: String,
    pub tab_title: String,
    pub agent_name: Option<String>,
    pub activity: SessionActivity,
    pub bell_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotifyEvent {
    PolicyUpdated(NotifyPolicy),
    FocusChanged {
        window_focused: bool,
        focused_session: Option<usize>,
    },
    SessionObserved(SessionSignalSnapshot),
    SessionRemoved(usize),
    Dismiss(u64),
    Activate(u64),
    Tick,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NotifyEffect {
    SyncHud(Vec<AlertItem>),
    PlayChime(AlertKind),
    FocusSession { session_id: usize, page_id: String },
    WakeAfter(Duration),
}

#[derive(Clone, Debug, PartialEq)]
struct SessionTrack {
    activity: SessionActivity,
    bell_count: u64,
    last_typed_alert_at: Option<f64>,
    notified_idle_cycle: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct PendingAlert {
    session_id: usize,
    page_id: String,
    machine_name: String,
    tab_title: String,
    agent_name: Option<String>,
    kind: AlertKind,
    fire_at: f64,
}

pub struct NotifyCore {
    policy: NotifyPolicy,
    window_focused: bool,
    focused_session: Option<usize>,
    sessions: HashMap<usize, SessionTrack>,
    pending: HashMap<usize, PendingAlert>,
    active: Vec<AlertItem>,
    next_alert_id: u64,
    last_chime_at: Option<f64>,
}

impl Default for NotifyCore {
    fn default() -> Self {
        Self::new(NotifyPolicy::default())
    }
}

impl NotifyCore {
    pub fn new(policy: NotifyPolicy) -> Self {
        Self {
            policy,
            window_focused: true,
            focused_session: None,
            sessions: HashMap::new(),
            pending: HashMap::new(),
            active: Vec::new(),
            next_alert_id: 1,
            last_chime_at: None,
        }
    }

    pub fn active_alerts(&self) -> &[AlertItem] {
        &self.active
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn needs_observe(
        &self,
        session_id: usize,
        activity: SessionActivity,
        bell_count: u64,
    ) -> bool {
        self.sessions
            .get(&session_id)
            .is_none_or(|t| t.activity != activity || t.bell_count != bell_count)
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn policy(&self) -> NotifyPolicy {
        self.policy
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn pending_alert(&self, id: usize) -> Option<AlertKind> {
        self.pending.get(&id).map(|p| p.kind)
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn tracked_session(&self, id: usize) -> Option<(SessionActivity, u64)> {
        self.sessions.get(&id).map(|t| (t.activity, t.bell_count))
    }

    pub fn step(&mut self, event: NotifyEvent, now: f64) -> Vec<NotifyEffect> {
        let mut effects = Vec::new();
        match event {
            NotifyEvent::PolicyUpdated(policy) => {
                self.policy = policy;
                if !self.policy.hud_enabled && !self.active.is_empty() {
                    self.active.clear();
                    effects.push(NotifyEffect::SyncHud(Vec::new()));
                }
                let allow_any = self.policy.hud_enabled || self.policy.sound_enabled;
                self.pending
                    .retain(|_, p| allow_any && self.policy.scope.allows(p.kind));
                self.push_next_wake(now, &mut effects);
            }
            NotifyEvent::FocusChanged {
                window_focused,
                focused_session,
            } => {
                self.window_focused = window_focused;
                self.focused_session = focused_session;
                if window_focused && let Some(sid) = focused_session {
                    self.pending.remove(&sid);
                    if let Some(track) = self.sessions.get_mut(&sid) {
                        track.notified_idle_cycle = false;
                    }
                    let before = self.active.len();
                    self.active.retain(|item| item.session_id != sid);
                    if self.active.len() != before {
                        effects.push(NotifyEffect::SyncHud(self.active.clone()));
                        self.push_next_wake(now, &mut effects);
                    }
                }
            }
            NotifyEvent::SessionRemoved(sid) => {
                self.sessions.remove(&sid);
                self.pending.remove(&sid);
                let before = self.active.len();
                self.active.retain(|item| item.session_id != sid);
                if self.active.len() != before {
                    effects.push(NotifyEffect::SyncHud(self.active.clone()));
                    self.push_next_wake(now, &mut effects);
                }
            }
            NotifyEvent::Dismiss(id) => {
                let before = self.active.len();
                self.active.retain(|item| item.id != id);
                if self.active.len() != before {
                    effects.push(NotifyEffect::SyncHud(self.active.clone()));
                    self.push_next_wake(now, &mut effects);
                }
            }
            NotifyEvent::Activate(id) => {
                let target = self
                    .active
                    .iter()
                    .find(|item| item.id == id)
                    .map(|item| (item.session_id, item.page_id.clone()));
                if let Some((session_id, page_id)) = target {
                    self.pending.remove(&session_id);
                    if let Some(track) = self.sessions.get_mut(&session_id) {
                        track.notified_idle_cycle = false;
                    }
                    self.active.retain(|item| item.session_id != session_id);
                    effects.push(NotifyEffect::SyncHud(self.active.clone()));
                    effects.push(NotifyEffect::FocusSession {
                        session_id,
                        page_id,
                    });
                    self.push_next_wake(now, &mut effects);
                }
            }
            NotifyEvent::Tick => {
                let before = self.active.len();
                self.active.retain(|item| now < item.expires_at);
                let mut hud_changed = self.active.len() != before;
                let mut due: Vec<usize> = self
                    .pending
                    .iter()
                    .filter(|(_, p)| now >= p.fire_at)
                    .map(|(&sid, _)| sid)
                    .collect();
                due.sort_unstable();
                for sid in due {
                    let Some(pending) = self.pending.remove(&sid) else {
                        continue;
                    };
                    let suppressed = self.policy.only_when_unfocused && self.is_focused(sid);
                    if suppressed || !self.policy.scope.allows(pending.kind) {
                        continue;
                    }
                    let mut emitted = false;
                    self.emit_alert(
                        pending.session_id,
                        pending.page_id,
                        pending.machine_name,
                        pending.tab_title,
                        pending.agent_name,
                        pending.kind,
                        now,
                        &mut emitted,
                        &mut effects,
                    );
                    if emitted {
                        effects.push(NotifyEffect::SyncHud(self.active.clone()));
                        hud_changed = false;
                    }
                }
                if hud_changed {
                    effects.push(NotifyEffect::SyncHud(self.active.clone()));
                }
                self.push_next_wake(now, &mut effects);
            }
            NotifyEvent::SessionObserved(snap) => {
                self.handle_observed(snap, now, &mut effects);
            }
        }
        effects
    }

    fn is_focused(&self, session_id: usize) -> bool {
        self.window_focused && self.focused_session == Some(session_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_alert(
        &mut self,
        session_id: usize,
        page_id: String,
        machine_name: String,
        tab_title: String,
        agent_name: Option<String>,
        kind: AlertKind,
        now: f64,
        hud_changed: &mut bool,
        effects: &mut Vec<NotifyEffect>,
    ) {
        if let Some(track) = self.sessions.get_mut(&session_id) {
            if kind != AlertKind::Bell {
                track.last_typed_alert_at = Some(now);
            }
            if matches!(kind, AlertKind::Done | AlertKind::Bell) {
                track.notified_idle_cycle = true;
            }
        }
        if self.policy.hud_enabled {
            let id = self.next_alert_id;
            self.next_alert_id = self.next_alert_id.saturating_add(1);
            let item = AlertItem {
                id,
                session_id,
                page_id,
                machine_name,
                tab_title,
                agent_name,
                kind,
                created_at: now,
                expires_at: now + kind.ttl_secs(),
            };
            self.active
                .retain(|existing| existing.session_id != item.session_id);
            self.active.insert(0, item);
            while self.active.len() > MAX_VISIBLE_ALERTS {
                // Prefer evicting oldest non-Blocked card before any active Blocked card.
                let victim = self
                    .active
                    .iter()
                    .rposition(|a| a.kind != AlertKind::Blocked)
                    .unwrap_or(self.active.len() - 1);
                self.active.remove(victim);
            }
            *hud_changed = true;
        }
        if self.policy.sound_enabled
            && self
                .last_chime_at
                .is_none_or(|last| now - last >= CHIME_MIN_GAP_SECS)
        {
            self.last_chime_at = Some(now);
            effects.push(NotifyEffect::PlayChime(kind));
        }
    }

    fn handle_observed(
        &mut self,
        snap: SessionSignalSnapshot,
        now: f64,
        effects: &mut Vec<NotifyEffect>,
    ) {
        let Some(track) = self.sessions.get_mut(&snap.session_id) else {
            // Seed baseline without alerting on startup, restore, or initial attach.
            self.sessions.insert(
                snap.session_id,
                SessionTrack {
                    activity: snap.activity,
                    bell_count: snap.bell_count,
                    last_typed_alert_at: None,
                    notified_idle_cycle: false,
                },
            );
            return;
        };

        let prev_activity = track.activity;
        let prev_bell = track.bell_count;

        let typed_alert = match (prev_activity, snap.activity) {
            (prev, SessionActivity::Blocked) if prev != SessionActivity::Blocked => {
                Some(AlertKind::Blocked)
            }
            (SessionActivity::Working, SessionActivity::Done) => Some(AlertKind::Done),
            (prev, SessionActivity::Error) if prev != SessionActivity::Error => {
                Some(AlertKind::Error)
            }
            _ => None,
        };

        if typed_alert.is_some() {
            track.last_typed_alert_at = Some(now);
        }

        let has_higher_active = self
            .active
            .iter()
            .any(|a| a.session_id == snap.session_id && a.kind > AlertKind::Bell);
        let has_higher_pending = self
            .pending
            .get(&snap.session_id)
            .is_some_and(|p| p.kind > AlertKind::Bell);

        let bell_alert = if typed_alert.is_none()
            && snap.bell_count > prev_bell
            && !track.notified_idle_cycle
            && !has_higher_active
            && !has_higher_pending
            && track
                .last_typed_alert_at
                .is_none_or(|t| now - t >= BELL_COOLDOWN_SECS)
        {
            Some(AlertKind::Bell)
        } else {
            None
        };

        track.activity = snap.activity;
        track.bell_count = snap.bell_count;
        if snap.activity == SessionActivity::Working {
            track.notified_idle_cycle = false;
        }

        let mut hud_changed = false;
        // Clear lingering waiting/error/done cards and pending alerts on Working resume.
        if snap.activity == SessionActivity::Working {
            self.pending.remove(&snap.session_id);
            if prev_activity != SessionActivity::Working {
                let before = self.active.len();
                self.active
                    .retain(|item| item.session_id != snap.session_id);
                hud_changed |= self.active.len() != before;
            }
        } else if snap.activity == SessionActivity::Idle && prev_activity != SessionActivity::Idle {
            if matches!(
                prev_activity,
                SessionActivity::Blocked | SessionActivity::Error
            ) {
                self.pending.remove(&snap.session_id);
            }
            let before = self.active.len();
            self.active
                .retain(|item| item.session_id != snap.session_id);
            hud_changed |= self.active.len() != before;
        }

        let alert_kind = typed_alert.or(bell_alert);
        let suppressed = self.policy.only_when_unfocused && self.is_focused(snap.session_id);
        let mut schedule_wake = hud_changed;

        if let Some(kind) = alert_kind
            && !suppressed
            && self.policy.scope.allows(kind)
            && (self.policy.hud_enabled || self.policy.sound_enabled)
        {
            let delay = self.policy.settle_delay_for(kind);
            if delay <= 0.0 {
                self.pending.remove(&snap.session_id);
                self.emit_alert(
                    snap.session_id,
                    snap.page_id,
                    snap.machine_name,
                    snap.tab_title,
                    snap.agent_name,
                    kind,
                    now,
                    &mut hud_changed,
                    effects,
                );
                schedule_wake |= hud_changed;
            } else {
                let keep_existing = self
                    .pending
                    .get(&snap.session_id)
                    .is_some_and(|existing| existing.kind > kind);
                if !keep_existing {
                    self.pending.insert(
                        snap.session_id,
                        PendingAlert {
                            session_id: snap.session_id,
                            page_id: snap.page_id,
                            machine_name: snap.machine_name,
                            tab_title: snap.tab_title,
                            agent_name: snap.agent_name,
                            kind,
                            fire_at: now + delay,
                        },
                    );
                }
                schedule_wake = true;
            }
        }

        if hud_changed {
            effects.push(NotifyEffect::SyncHud(self.active.clone()));
        }
        if schedule_wake {
            self.push_next_wake(now, effects);
        }
    }

    fn push_next_wake(&self, now: f64, effects: &mut Vec<NotifyEffect>) {
        let active_min = self
            .active
            .iter()
            .map(|item| (item.expires_at - now).max(0.05));
        let pending_min = self.pending.values().map(|p| (p.fire_at - now).max(0.05));
        if let Some(min_rem) = active_min.chain(pending_min).reduce(f64::min) {
            effects.push(NotifyEffect::WakeAfter(Duration::from_secs_f64(min_rem)));
        }
    }
}

/// Combines terminal program status (`OSC 7501` / `OSC 9;4`) and authoritative Agent Hook
/// `run_state` (`retty hook`) into one unified `SessionActivity`.
pub fn merge_activity(
    terminal: Option<SessionActivity>,
    agent: Option<SessionActivity>,
) -> SessionActivity {
    match (terminal, agent) {
        (Some(SessionActivity::Blocked), _) | (_, Some(SessionActivity::Blocked)) => {
            SessionActivity::Blocked
        }
        (Some(SessionActivity::Error), _) | (_, Some(SessionActivity::Error)) => {
            SessionActivity::Error
        }
        (Some(SessionActivity::Working), _) | (_, Some(SessionActivity::Working)) => {
            SessionActivity::Working
        }
        (Some(SessionActivity::Done), _) | (_, Some(SessionActivity::Done)) => {
            SessionActivity::Done
        }
        _ => SessionActivity::Idle,
    }
}
