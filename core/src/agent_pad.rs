//! Pure state machine for Agent leases (`TerminalAttachment`), conversation-addressed
//! Scratchpad ownership (`PadKey`), archive save/load scheduling, and guarded draft
//! delivery / delayed auto-submit (`DeliveryTransaction` + `TargetGuard`).

use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Delay between pasting a draft into a registered Agent and submitting a standalone Enter.
pub const SUBMIT_DELAY: f64 = 0.05;

/// Coalescing debounce for persisting dirty conversation Scratchpads to disk.
pub const SAVE_DEBOUNCE: f64 = 0.35;

/// Synthetic writer sentinel used when delivering a draft from a live,
/// not-yet-bound terminal (`LocalDraft` mode). Replaced by `agent_id` (`PtyOnly`)
/// or `binding_id` (`Conversation`) once an Agent binds, so `TargetGuard` still
/// fences strictly across binding transitions.
pub const UNBOUND_WRITER_ID: &str = "local:unbound";

/// Stable key identifying a persistent conversation across PTYs on one host.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ConversationId {
    pub host: String,
    pub conversation: String,
}

impl ConversationId {
    pub fn new(host: impl Into<String>, conversation: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            conversation: conversation.into(),
        }
    }

    /// Deterministic filename hash (`sha256(host \0 conversation).json`) matching
    /// the on-disk `scratchpads/` archive format.
    pub fn archive_filename(&self) -> String {
        let mut h = Sha256::new();
        h.update(self.host.as_bytes());
        h.update([0]);
        h.update(self.conversation.as_bytes());
        format!("{:x}.json", h.finalize())
    }
}

/// Primary ownership key for a `SessionPad`.
///
/// Named conversations live under `PadKey::Conversation` so switching conversations
/// or handing off across terminals never shuffles pads between temporary/parked maps.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PadKey {
    Pty(usize),
    Conversation(ConversationId),
}

/// Read-only control-plane snapshot of one terminal supplied by the Shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub terminal: usize,
    pub host: String,
    pub daemon_id: Option<String>,
    pub alive: bool,
    pub session_instance: u64,
    pub input_version: u64,
    pub has_pending_input: bool,
    pub bracketed_paste: bool,
    pub is_remote: bool,
    pub hosted_remote: bool,
}

/// Read-only projection of one Agent record from a Daemon snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLeaseSource {
    pub host: String,
    pub machine: String,
    pub agent_id: String,
    pub session_id: Option<String>,
    pub conversation_key: Option<String>,
    pub binding_id: Option<String>,
    pub healthy: bool,
}

/// Closed state machine describing one terminal's current Agent lease.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum TerminalAttachment {
    #[default]
    Unbound,
    PtyOnly {
        host: String,
        agent_id: String,
    },
    Conversation {
        agent_id: String,
        conversation: ConversationId,
        binding_id: String,
        daemon_session_id: String,
        machine: String,
    },
}

impl TerminalAttachment {
    pub fn is_bound(&self) -> bool {
        !matches!(self, Self::Unbound)
    }

    pub fn writer_id(&self) -> Option<&str> {
        match self {
            Self::Unbound => None,
            Self::PtyOnly { agent_id, .. } => Some(agent_id.as_str()),
            Self::Conversation { binding_id, .. } => Some(binding_id.as_str()),
        }
    }

    /// Writer identity used for `TargetGuard` fencing on any live terminal,
    /// including `Unbound` local-draft sessions before an Agent hook registers.
    pub fn effective_writer_id(&self) -> &str {
        match self {
            Self::Unbound => UNBOUND_WRITER_ID,
            Self::PtyOnly { agent_id, .. } => agent_id.as_str(),
            Self::Conversation { binding_id, .. } => binding_id.as_str(),
        }
    }

    pub fn conversation(&self) -> Option<&ConversationId> {
        match self {
            Self::Conversation { conversation, .. } => Some(conversation),
            Self::Unbound | Self::PtyOnly { .. } => None,
        }
    }

    pub fn pad_key(&self, terminal: usize) -> PadKey {
        match self {
            Self::Conversation { conversation, .. } => PadKey::Conversation(conversation.clone()),
            Self::Unbound | Self::PtyOnly { .. } => PadKey::Pty(terminal),
        }
    }
}

/// Canonical payload prepared for terminal injection and Timeline step commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryPayload {
    pub wire_text: String,
    pub display_text: String,
    pub attachment_names: Vec<String>,
}

impl DeliveryPayload {
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update((self.wire_text.len() as u64).to_le_bytes());
        h.update(self.wire_text.as_bytes());
        h.update((self.display_text.len() as u64).to_le_bytes());
        h.update(self.display_text.as_bytes());
        h.update((self.attachment_names.len() as u64).to_le_bytes());
        for name in &self.attachment_names {
            h.update((name.len() as u64).to_le_bytes());
            h.update(name.as_bytes());
        }
        h.finalize().into()
    }
}

/// Immutable fencing token validated before any async paste or delayed Enter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetGuard {
    pub terminal: usize,
    pub session_instance: u64,
    pub input_version: u64,
    pub writer_id: String,
    /// Present during `StagingRemote` (before Composer is cleared); `None` during `AwaitingEnter`.
    pub payload_fingerprint: Option<[u8; 32]>,
}

impl TargetGuard {
    pub fn for_staging(
        term: &TerminalSnapshot,
        writer_id: impl Into<String>,
        payload: &DeliveryPayload,
    ) -> Self {
        Self {
            terminal: term.terminal,
            session_instance: term.session_instance,
            input_version: term.input_version,
            writer_id: writer_id.into(),
            payload_fingerprint: Some(payload.fingerprint()),
        }
    }

    pub fn for_enter(
        terminal: usize,
        session_instance: u64,
        input_version: u64,
        writer_id: impl Into<String>,
    ) -> Self {
        Self {
            terminal,
            session_instance,
            input_version,
            writer_id: writer_id.into(),
            payload_fingerprint: None,
        }
    }
}

/// Active delivery transaction for one terminal (absent entry = `Idle`).
#[derive(Clone, Debug, PartialEq)]
pub enum DeliveryTransaction {
    StagingRemote {
        tx_id: u64,
        guard: TargetGuard,
        payload: DeliveryPayload,
        auto_submit: bool,
    },
    AwaitingEnter {
        tx_id: u64,
        guard: TargetGuard,
        fire_at: Option<f64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    Loaded,
    Missing,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckKind {
    Staging,
    Injected,
    InjectedFile,
    InsertedOnly,
    InsertedFileOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WarnKind {
    NoTerminal,
    PromptBusy,
    CacheNeedsDaemon,
    TargetChanged,
    Custom(String),
}

/// Delivery intent submitted by the user (Send = `auto_submit: true`, Insert = `false`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryRequest {
    pub terminal: TerminalSnapshot,
    pub ui_ready: bool,
    pub payload: DeliveryPayload,
    pub deliver_as_file: bool,
    pub auto_submit: bool,
}

/// Events fed into `AgentPadCore::step`.
#[derive(Clone, Debug)]
pub enum Event {
    /// Reconcile terminal control-plane snapshots and latest Daemon agent registry snapshot.
    Sync {
        terminals: Vec<TerminalSnapshot>,
        agents: Vec<AgentLeaseSource>,
        focused: Option<usize>,
        ui_obscured: bool,
    },
    /// User opened the Scratchpad on `terminal`.
    OpenPad {
        terminal: usize,
        selection_quote: Option<String>,
    },
    /// User closed the Scratchpad on `terminal`.
    ClosePad { terminal: usize },
    /// Terminal tab was closed/removed.
    TerminalClosed { terminal: usize },
    /// Archive loader completed loading a conversation pad from disk.
    PadLoaded {
        conversation: ConversationId,
        outcome: LoadOutcome,
    },
    /// User requested sending or inserting the current Composer draft.
    DeliverDraft(DeliveryRequest),
    /// Shell completed pasting text into a terminal; Core commits post-paste transition.
    PasteCommitted {
        terminal: usize,
        session_instance: u64,
        post_paste_input_version: u64,
        writer_id: String,
        as_file: bool,
        auto_submit: bool,
    },
    /// Shell failed to start a remote staging upload thread.
    #[cfg_attr(not(unix), allow(dead_code))]
    StageStartFailed {
        tx_id: u64,
        terminal: usize,
        error: String,
    },
    /// Remote draft staging finished (success or failure).
    #[cfg_attr(not(unix), allow(dead_code))]
    DraftStaged {
        tx_id: u64,
        staged_guard: TargetGuard,
        payload: DeliveryPayload,
        auto_submit: bool,
        result: Result<String, String>,
        current_terminal: Option<TerminalSnapshot>,
        ui_ready: bool,
        current_payload: Option<DeliveryPayload>,
    },
    /// Frame timer tick (virtual clock injected from Shell/tests).
    Tick {
        clock: f64,
        terminals: Vec<TerminalSnapshot>,
    },
    /// Flush all dirty persistent conversation pads (e.g. shutdown).
    FlushAll,
}

/// Explicit side-effect instructions returned by `AgentPadCore::step`.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Load a conversation archive from disk (`scratchpads/<hash>.json`).
    LoadPad(ConversationId),
    /// Migrate any pre-bound local draft/steps (`PadKey::Pty(terminal)`) into a newly
    /// bound conversation pad (`PadKey::Conversation(conversation)`) after `LoadPad`.
    AdoptLocalPad {
        terminal: usize,
        conversation: ConversationId,
    },
    /// Checkpoint a conversation archive to disk (`scratchpads/<hash>.json`).
    SavePad(ConversationId),
    /// Cancel any in-flight attachment uploads on a conversation pad before detaching.
    CancelPadUploads(ConversationId),
    /// Scratchpad was opened automatically because an Agent newly bound to the focused tab.
    AutoOpenedPad { terminal: usize },
    /// Fetch archived conversation replies beyond the live daemon window.
    FetchHistory {
        terminal: usize,
        conversation: ConversationId,
        daemon_session_id: String,
        binding_id: String,
        writer_id: String,
        machine: String,
    },
    /// Stage draft text onto the remote host cache.
    StageRemoteDraft {
        tx_id: u64,
        guard: TargetGuard,
        payload: DeliveryPayload,
        auto_submit: bool,
    },
    /// Stage draft text into a local temporary file and paste its quoted path.
    StageLocalAndPaste {
        terminal: usize,
        writer_id: String,
        payload: DeliveryPayload,
        auto_submit: bool,
    },
    /// Paste text directly into the terminal and advance the Timeline step.
    PasteAndCommit {
        terminal: usize,
        text: String,
        writer_id: String,
        payload: DeliveryPayload,
        as_file: bool,
        auto_submit: bool,
    },
    /// Send standalone `\r` to submit a previously pasted draft.
    SendEnter { terminal: usize },
    /// Request keyboard focus back on the terminal pane.
    FocusTerminal,
    /// Clear transient Scratchpad UI overlays (zoom target, drop hover, split drag).
    ClearPadUiState,
    /// Schedule the next frame wakeup after `Duration`.
    WakeAfter(Duration),
    /// Surface a non-error toast.
    Acknowledge(AckKind),
    /// Surface a warning toast.
    Warn(WarnKind),
    /// Report an archive read/write error.
    ArchiveError(String),
}

#[cfg(any(test, feature = "harness"))]
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalFrameSnapshot {
    pub attachment: TerminalAttachment,
    pub pad_key: PadKey,
    pub is_open: bool,
    pub selection_quote: Option<String>,
    pub delivery: Option<DeliveryTransaction>,
}

#[cfg(any(test, feature = "harness"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationFrameSnapshot {
    pub loaded: bool,
    pub blocked: bool,
    pub dirty: bool,
}

/// Pure, zero-I/O state machine governing Agent bindings, pad addressing, and delivery.
#[derive(Debug, Default)]
pub struct AgentPadCore {
    attachments: HashMap<usize, TerminalAttachment>,
    open_tabs: HashSet<usize>,
    tab_quotes: HashMap<usize, String>,
    archive_enabled: bool,
    auto_open_on_bind: bool,
    loaded_conversations: HashSet<ConversationId>,
    blocked_conversations: HashSet<ConversationId>,
    dirty_conversations: HashSet<ConversationId>,
    next_save: Option<f64>,
    deliveries: HashMap<usize, DeliveryTransaction>,
    next_tx_id: u64,
}

impl AgentPadCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_archive_enabled(&mut self, enabled: bool) {
        self.archive_enabled = enabled;
        if !enabled {
            self.dirty_conversations.clear();
            self.next_save = None;
        }
    }

    pub fn auto_open_on_bind(&self) -> bool {
        self.auto_open_on_bind
    }

    pub fn set_auto_open_on_bind(&mut self, enabled: bool) {
        self.auto_open_on_bind = enabled;
    }

    pub fn attachment(&self, terminal: usize) -> &TerminalAttachment {
        self.attachments
            .get(&terminal)
            .unwrap_or(&TerminalAttachment::Unbound)
    }

    pub fn pad_key(&self, terminal: usize) -> PadKey {
        self.attachment(terminal).pad_key(terminal)
    }

    pub fn is_open(&self, terminal: usize) -> bool {
        self.open_tabs.contains(&terminal)
    }

    pub fn selection_quote(&self, terminal: usize) -> Option<&str> {
        self.tab_quotes.get(&terminal).map(String::as_str)
    }

    pub fn set_selection_quote(&mut self, terminal: usize, quote: Option<String>) {
        match quote {
            Some(text) if !text.trim().is_empty() => {
                self.tab_quotes.insert(terminal, text);
            }
            _ => {
                self.tab_quotes.remove(&terminal);
            }
        }
    }

    pub fn take_selection_quote(&mut self, terminal: usize) -> Option<String> {
        self.tab_quotes.remove(&terminal)
    }

    pub fn is_staging_remote(&self) -> bool {
        self.deliveries
            .values()
            .any(|tx| matches!(tx, DeliveryTransaction::StagingRemote { .. }))
    }

    pub fn is_staging_remote_for(&self, terminal: usize) -> bool {
        matches!(
            self.deliveries.get(&terminal),
            Some(DeliveryTransaction::StagingRemote { .. })
        )
    }

    pub fn has_pending_submit(&self, terminal: usize) -> bool {
        matches!(
            self.deliveries.get(&terminal),
            Some(DeliveryTransaction::AwaitingEnter { .. })
        )
    }

    /// Polling sync is needed whenever agents exist, any attachment is active,
    /// any tab has Scratchpad open (including `Unbound` local drafts), or any
    /// delivery transaction is in flight.
    pub fn needs_sync(&self, has_agents: bool) -> bool {
        has_agents
            || !self.attachments.is_empty()
            || !self.open_tabs.is_empty()
            || !self.deliveries.is_empty()
    }

    pub fn needs_tick(&self) -> bool {
        !self.deliveries.is_empty() || !self.dirty_conversations.is_empty()
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn pending_submit_count(&self) -> usize {
        self.deliveries
            .values()
            .filter(|tx| matches!(tx, DeliveryTransaction::AwaitingEnter { .. }))
            .count()
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn terminal_frame_snapshot(&self, terminal: usize) -> TerminalFrameSnapshot {
        TerminalFrameSnapshot {
            attachment: self.attachment(terminal).clone(),
            pad_key: self.pad_key(terminal),
            is_open: self.is_open(terminal),
            selection_quote: self.selection_quote(terminal).map(str::to_owned),
            delivery: self.deliveries.get(&terminal).cloned(),
        }
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn conversation_frame_snapshot(
        &self,
        conversation: &ConversationId,
    ) -> ConversationFrameSnapshot {
        ConversationFrameSnapshot {
            loaded: self.loaded_conversations.contains(conversation),
            blocked: self.blocked_conversations.contains(conversation),
            dirty: self.dirty_conversations.contains(conversation),
        }
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn delivery(&self, terminal: usize) -> Option<&DeliveryTransaction> {
        self.deliveries.get(&terminal)
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn all_attachments(&self) -> &HashMap<usize, TerminalAttachment> {
        &self.attachments
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn open_tabs(&self) -> &HashSet<usize> {
        &self.open_tabs
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn all_deliveries(&self) -> &HashMap<usize, DeliveryTransaction> {
        &self.deliveries
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn is_dirty(&self, conversation: &ConversationId) -> bool {
        self.dirty_conversations.contains(conversation)
    }

    pub fn mark_dirty(&mut self, conversation: ConversationId) {
        if self.archive_enabled && !self.blocked_conversations.contains(&conversation) {
            self.dirty_conversations.insert(conversation);
        }
    }

    pub fn mark_all_bound_dirty(&mut self) {
        if !self.archive_enabled {
            return;
        }
        let keys: Vec<ConversationId> = self
            .attachments
            .values()
            .filter_map(|att| att.conversation().cloned())
            .collect();
        for key in keys {
            if !self.blocked_conversations.contains(&key) {
                self.dirty_conversations.insert(key);
            }
        }
    }

    pub fn is_blocked(&self, conversation: &ConversationId) -> bool {
        self.blocked_conversations.contains(conversation)
    }

    /// Validates that `scope` (host + optional conversation key) matches `terminal`'s
    /// current attachment so stale UI actions cannot clear a different conversation.
    pub fn matches_scope(&self, terminal: usize, host: &str, conversation: Option<&str>) -> bool {
        match (self.attachment(terminal), conversation) {
            (
                TerminalAttachment::Conversation {
                    conversation: bound,
                    ..
                },
                Some(key),
            ) => bound.host == host && bound.conversation == key,
            (TerminalAttachment::Unbound | TerminalAttachment::PtyOnly { .. }, None) => true,
            _ => false,
        }
    }

    /// Checks whether a background history page still belongs to `terminal`'s active writer.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn accepts_history(&self, terminal: usize, writer: &str) -> Option<&ConversationId> {
        match self.attachment(terminal) {
            TerminalAttachment::Conversation {
                conversation,
                binding_id,
                ..
            } if binding_id == writer => Some(conversation),
            _ => None,
        }
    }

    pub fn current_staging_guard(
        &self,
        terminal: Option<&TerminalSnapshot>,
        ui_ready: bool,
        current_payload: Option<&DeliveryPayload>,
    ) -> Option<TargetGuard> {
        let term = terminal?;
        if !term.alive || !ui_ready || !self.is_open(term.terminal) {
            return None;
        }
        let writer_id = self.attachment(term.terminal).effective_writer_id();
        let payload = current_payload?;
        Some(TargetGuard::for_staging(term, writer_id, payload))
    }

    pub fn current_enter_guard(&self, terminal: Option<&TerminalSnapshot>) -> Option<TargetGuard> {
        let term = terminal?;
        if !term.alive {
            return None;
        }
        let writer_id = self.attachment(term.terminal).effective_writer_id();
        Some(TargetGuard::for_enter(
            term.terminal,
            term.session_instance,
            term.input_version,
            writer_id,
        ))
    }

    #[cfg(any(test, feature = "harness"))]
    pub fn delay_pending_submits_for_test(&mut self, until: f64) {
        for tx in self.deliveries.values_mut() {
            if let DeliveryTransaction::AwaitingEnter { fire_at, .. } = tx {
                *fire_at = Some(until);
            }
        }
    }

    fn alloc_tx_id(&mut self) -> u64 {
        self.next_tx_id = self.next_tx_id.wrapping_add(1).max(1);
        self.next_tx_id
    }

    pub fn step(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Sync {
                terminals,
                agents,
                focused,
                ui_obscured,
            } => self.handle_sync(&terminals, &agents, focused, ui_obscured),
            Event::OpenPad {
                terminal,
                selection_quote,
            } => {
                self.open_tabs.insert(terminal);
                self.set_selection_quote(terminal, selection_quote);
                Vec::new()
            }
            Event::ClosePad { terminal } => {
                self.open_tabs.remove(&terminal);
                self.tab_quotes.remove(&terminal);
                vec![Effect::ClearPadUiState]
            }
            Event::TerminalClosed { terminal } => self.handle_terminal_closed(terminal),
            Event::PadLoaded {
                conversation,
                outcome,
            } => {
                self.loaded_conversations.insert(conversation.clone());
                match outcome {
                    LoadOutcome::Loaded | LoadOutcome::Missing => Vec::new(),
                    LoadOutcome::Failed(error) => {
                        self.blocked_conversations.insert(conversation.clone());
                        self.dirty_conversations.remove(&conversation);
                        vec![Effect::ArchiveError(error)]
                    }
                }
            }
            Event::DeliverDraft(req) => self.handle_deliver(req),
            Event::PasteCommitted {
                terminal,
                session_instance,
                post_paste_input_version,
                writer_id,
                as_file,
                auto_submit,
            } => self.handle_paste_committed(
                terminal,
                session_instance,
                post_paste_input_version,
                writer_id,
                as_file,
                auto_submit,
            ),
            Event::StageStartFailed {
                tx_id,
                terminal,
                error,
            } => {
                if matches!(
                    self.deliveries.get(&terminal),
                    Some(DeliveryTransaction::StagingRemote { tx_id: id, .. }) if *id == tx_id
                ) {
                    self.deliveries.remove(&terminal);
                    vec![Effect::Warn(WarnKind::Custom(error))]
                } else {
                    Vec::new()
                }
            }
            Event::DraftStaged {
                tx_id,
                staged_guard,
                payload,
                auto_submit,
                result,
                current_terminal,
                ui_ready,
                current_payload,
            } => self.handle_draft_staged(
                tx_id,
                staged_guard,
                payload,
                auto_submit,
                result,
                current_terminal,
                ui_ready,
                current_payload,
            ),
            Event::Tick { clock, terminals } => self.handle_tick(clock, &terminals),
            Event::FlushAll => self.handle_flush_all(),
        }
    }

    fn compute_attachment(
        term: &TerminalSnapshot,
        agents: &[AgentLeaseSource],
    ) -> TerminalAttachment {
        if !term.alive {
            return TerminalAttachment::Unbound;
        }
        let Some(sid) = term.daemon_id.as_deref() else {
            return TerminalAttachment::Unbound;
        };
        let Some(agent) = agents
            .iter()
            .find(|a| a.healthy && a.host == term.host && a.session_id.as_deref() == Some(sid))
        else {
            return TerminalAttachment::Unbound;
        };
        if let (Some(conv), Some(binding_id)) = (&agent.conversation_key, &agent.binding_id) {
            TerminalAttachment::Conversation {
                agent_id: agent.agent_id.clone(),
                conversation: ConversationId::new(term.host.clone(), conv.clone()),
                binding_id: binding_id.clone(),
                daemon_session_id: sid.to_owned(),
                machine: agent.machine.clone(),
            }
        } else {
            TerminalAttachment::PtyOnly {
                host: term.host.clone(),
                agent_id: agent.agent_id.clone(),
            }
        }
    }

    /// Upgrades on the same live PTY (`Unbound -> PtyOnly`, `Unbound -> Conversation`,
    /// `PtyOnly -> Conversation`) keep an already-open Scratchpad open and adopt any
    /// pre-bound local draft into the newly bound conversation.
    fn is_seamless_upgrade(old: &TerminalAttachment, next: &TerminalAttachment) -> bool {
        matches!(
            (old, next),
            (
                TerminalAttachment::Unbound,
                TerminalAttachment::PtyOnly { .. }
            ) | (
                TerminalAttachment::Unbound,
                TerminalAttachment::Conversation { .. }
            ) | (
                TerminalAttachment::PtyOnly { .. },
                TerminalAttachment::Conversation { .. }
            )
        )
    }

    fn handle_sync(
        &mut self,
        terminals: &[TerminalSnapshot],
        agents: &[AgentLeaseSource],
        focused: Option<usize>,
        ui_obscured: bool,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let mut desired: HashMap<usize, TerminalAttachment> =
            HashMap::with_capacity(terminals.len());
        let mut term_map: HashMap<usize, &TerminalSnapshot> =
            HashMap::with_capacity(terminals.len());
        for term in terminals {
            desired.insert(term.terminal, Self::compute_attachment(term, agents));
            term_map.insert(term.terminal, term);
        }

        // Pass 1: detach all changed or disappeared terminals before attaching new ones
        // so conversation handoffs A -> B always save/cancel A before mounting B.
        let mut changed_terminals: Vec<usize> = self
            .attachments
            .keys()
            .copied()
            .filter(|id| desired.get(id) != self.attachments.get(id))
            .collect();
        changed_terminals.sort_unstable();

        let mut cleared_ui = false;
        let mut need_focus_terminal = false;
        let mut old_attachments: HashMap<usize, TerminalAttachment> = HashMap::new();

        for id in changed_terminals {
            let old = self.attachments.remove(&id).unwrap_or_default();
            let next = desired.get(&id).cloned().unwrap_or_default();
            let preserve_open = Self::is_seamless_upgrade(&old, &next);
            old_attachments.insert(id, old.clone());
            if !preserve_open {
                let was_open = self.open_tabs.remove(&id);
                self.tab_quotes.remove(&id);
                if was_open {
                    cleared_ui = true;
                    if focused == Some(id) && !ui_obscured {
                        need_focus_terminal = true;
                    }
                }
            }
            if let TerminalAttachment::Conversation {
                conversation: old_conv,
                ..
            } = old
                && next.conversation() != Some(&old_conv)
            {
                effects.push(Effect::CancelPadUploads(old_conv.clone()));
                if self.archive_enabled && !self.blocked_conversations.contains(&old_conv) {
                    self.dirty_conversations.remove(&old_conv);
                    effects.push(Effect::SavePad(old_conv));
                }
            }
        }

        // Close any open Scratchpad (including Unbound local drafts) whose terminal died
        // or disappeared from the live terminal list.
        let mut dead_open: Vec<usize> = self
            .open_tabs
            .iter()
            .copied()
            .filter(|id| !term_map.get(id).is_some_and(|t| t.alive))
            .collect();
        dead_open.sort_unstable();
        for id in dead_open {
            self.open_tabs.remove(&id);
            self.tab_quotes.remove(&id);
            cleared_ui = true;
            if focused == Some(id) && !ui_obscured {
                need_focus_terminal = true;
            }
        }

        // Pass 2: attach newly bound or rebound terminals.
        let mut attach_ids: Vec<usize> = desired.keys().copied().collect();
        attach_ids.sort_unstable();
        for id in attach_ids {
            let next = desired.remove(&id).unwrap_or_default();
            let current = self.attachments.get(&id).cloned().unwrap_or_default();
            if next == current {
                continue;
            }
            let prev = old_attachments.remove(&id).unwrap_or(current);
            let seamless = Self::is_seamless_upgrade(&prev, &next);
            if let TerminalAttachment::Conversation {
                conversation,
                binding_id,
                daemon_session_id,
                machine,
                ..
            } = &next
            {
                if self.archive_enabled && !self.loaded_conversations.contains(conversation) {
                    effects.push(Effect::LoadPad(conversation.clone()));
                }
                if seamless {
                    effects.push(Effect::AdoptLocalPad {
                        terminal: id,
                        conversation: conversation.clone(),
                    });
                }
                effects.push(Effect::FetchHistory {
                    terminal: id,
                    conversation: conversation.clone(),
                    daemon_session_id: daemon_session_id.clone(),
                    binding_id: binding_id.clone(),
                    writer_id: binding_id.clone(),
                    machine: machine.clone(),
                });
            }
            if next.is_bound() {
                self.attachments.insert(id, next);
                if self.auto_open_on_bind
                    && matches!(prev, TerminalAttachment::Unbound)
                    && focused == Some(id)
                    && !ui_obscured
                    && !self.open_tabs.contains(&id)
                    && term_map.get(&id).is_some_and(|t| !t.has_pending_input)
                {
                    self.open_tabs.insert(id);
                    effects.push(Effect::AutoOpenedPad { terminal: id });
                }
            } else {
                self.attachments.remove(&id);
            }
        }

        if cleared_ui {
            effects.push(Effect::ClearPadUiState);
        }
        if need_focus_terminal {
            effects.push(Effect::FocusTerminal);
        }

        // Pass 3: immediately fence in-flight deliveries against updated attachments/terminals.
        self.prune_invalid_deliveries(&term_map);

        effects
    }

    fn handle_terminal_closed(&mut self, terminal: usize) -> Vec<Effect> {
        let mut effects = Vec::new();
        let was_open = self.open_tabs.remove(&terminal);
        self.tab_quotes.remove(&terminal);
        self.deliveries.remove(&terminal);
        if was_open {
            effects.push(Effect::ClearPadUiState);
        }
        if let Some(TerminalAttachment::Conversation { conversation, .. }) =
            self.attachments.remove(&terminal)
        {
            effects.push(Effect::CancelPadUploads(conversation.clone()));
            if self.archive_enabled && !self.blocked_conversations.contains(&conversation) {
                self.dirty_conversations.remove(&conversation);
                effects.push(Effect::SavePad(conversation));
            }
        }
        effects
    }

    fn handle_deliver(&mut self, req: DeliveryRequest) -> Vec<Effect> {
        let id = req.terminal.terminal;
        if !req.ui_ready || !self.is_open(id) {
            return Vec::new();
        }
        if self.is_staging_remote_for(id) {
            return vec![Effect::Acknowledge(AckKind::Staging)];
        }
        if !req.terminal.alive {
            return vec![Effect::Warn(WarnKind::NoTerminal)];
        }
        let writer_id = self.attachment(id).effective_writer_id().to_owned();
        if req.terminal.has_pending_input || self.has_pending_submit(id) {
            return vec![Effect::Warn(WarnKind::PromptBusy)];
        }
        // Without bracketed paste a newline would be interpreted as Enter.
        let as_file = req.deliver_as_file
            || (!req.terminal.bracketed_paste && req.payload.wire_text.contains(['\n', '\r']));
        if !as_file {
            return vec![Effect::PasteAndCommit {
                terminal: id,
                text: req.payload.wire_text.clone(),
                writer_id,
                payload: req.payload,
                as_file: false,
                auto_submit: req.auto_submit,
            }];
        }
        if req.terminal.is_remote {
            if !req.terminal.hosted_remote {
                return vec![Effect::Warn(WarnKind::CacheNeedsDaemon)];
            }
            let tx_id = self.alloc_tx_id();
            let guard = TargetGuard::for_staging(&req.terminal, writer_id, &req.payload);
            self.deliveries.insert(
                id,
                DeliveryTransaction::StagingRemote {
                    tx_id,
                    guard: guard.clone(),
                    payload: req.payload.clone(),
                    auto_submit: req.auto_submit,
                },
            );
            return vec![
                Effect::StageRemoteDraft {
                    tx_id,
                    guard,
                    payload: req.payload,
                    auto_submit: req.auto_submit,
                },
                Effect::Acknowledge(AckKind::Staging),
            ];
        }
        vec![Effect::StageLocalAndPaste {
            terminal: id,
            writer_id,
            payload: req.payload,
            auto_submit: req.auto_submit,
        }]
    }

    fn handle_paste_committed(
        &mut self,
        terminal: usize,
        session_instance: u64,
        post_paste_input_version: u64,
        writer_id: String,
        as_file: bool,
        auto_submit: bool,
    ) -> Vec<Effect> {
        if self.attachment(terminal).effective_writer_id() != writer_id.as_str() {
            return Vec::new();
        }
        if let Some(conv) = self.attachment(terminal).conversation().cloned() {
            self.mark_dirty(conv);
        }
        if auto_submit {
            let tx_id = self.alloc_tx_id();
            let guard = TargetGuard::for_enter(
                terminal,
                session_instance,
                post_paste_input_version,
                writer_id,
            );
            self.deliveries.insert(
                terminal,
                DeliveryTransaction::AwaitingEnter {
                    tx_id,
                    guard,
                    fire_at: None,
                },
            );
            vec![Effect::Acknowledge(if as_file {
                AckKind::InjectedFile
            } else {
                AckKind::Injected
            })]
        } else {
            self.open_tabs.remove(&terminal);
            self.tab_quotes.remove(&terminal);
            vec![
                Effect::ClearPadUiState,
                Effect::FocusTerminal,
                Effect::Acknowledge(if as_file {
                    AckKind::InsertedFileOnly
                } else {
                    AckKind::InsertedOnly
                }),
            ]
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_draft_staged(
        &mut self,
        tx_id: u64,
        staged_guard: TargetGuard,
        payload: DeliveryPayload,
        auto_submit: bool,
        result: Result<String, String>,
        current_terminal: Option<TerminalSnapshot>,
        ui_ready: bool,
        current_payload: Option<DeliveryPayload>,
    ) -> Vec<Effect> {
        let terminal = staged_guard.terminal;
        // Matching the current text and writer alone would allow a cancelled or
        // already-consumed upload to paste again after the user restores the draft.
        let Some(DeliveryTransaction::StagingRemote {
            tx_id: active_id,
            guard,
            payload: original,
            auto_submit: submit,
        }) = self.deliveries.get(&terminal)
        else {
            return Vec::new();
        };
        if *active_id != tx_id
            || *guard != staged_guard
            || *original != payload
            || *submit != auto_submit
        {
            return Vec::new();
        }
        self.deliveries.remove(&terminal);
        let path = match result {
            Ok(path) => path,
            Err(error) => return vec![Effect::Warn(WarnKind::Custom(error))],
        };
        let current = self.current_staging_guard(
            current_terminal.as_ref(),
            ui_ready,
            current_payload.as_ref(),
        );
        if current.as_ref() == Some(&staged_guard) {
            vec![Effect::PasteAndCommit {
                terminal,
                text: path,
                writer_id: staged_guard.writer_id,
                payload,
                as_file: true,
                auto_submit,
            }]
        } else {
            vec![Effect::Warn(WarnKind::TargetChanged)]
        }
    }

    fn handle_tick(&mut self, clock: f64, terminals: &[TerminalSnapshot]) -> Vec<Effect> {
        let mut effects = Vec::new();
        let term_map: HashMap<usize, &TerminalSnapshot> =
            terminals.iter().map(|t| (t.terminal, t)).collect();

        // 1. Poll delayed auto-submits with strict immutable TargetGuard validation.
        self.prune_invalid_deliveries(&term_map);
        let mut ready_enters = Vec::new();
        let mut next_wake: Option<Duration> = None;

        let mut ids: Vec<usize> = self.deliveries.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if let Some(DeliveryTransaction::AwaitingEnter { fire_at, .. }) =
                self.deliveries.get_mut(&id)
            {
                let until = *fire_at.get_or_insert(clock + SUBMIT_DELAY);
                if clock >= until {
                    ready_enters.push(id);
                } else {
                    let wait = Duration::from_secs_f64((until - clock).clamp(0.001, SUBMIT_DELAY));
                    next_wake = Some(next_wake.map_or(wait, |prev| prev.min(wait)));
                }
            }
        }
        for id in ready_enters {
            self.deliveries.remove(&id);
            effects.push(Effect::SendEnter { terminal: id });
        }

        // 2. Coalesced dirty archive save timer.
        if !self.dirty_conversations.is_empty() {
            if !self.archive_enabled {
                self.dirty_conversations.clear();
                self.next_save = None;
            } else {
                let deadline = *self.next_save.get_or_insert(clock + SAVE_DEBOUNCE);
                if clock >= deadline {
                    effects.extend(self.drain_dirty_saves());
                    self.next_save = None;
                } else {
                    let wait =
                        Duration::from_secs_f64((deadline - clock).clamp(0.001, SAVE_DEBOUNCE));
                    next_wake = Some(next_wake.map_or(wait, |prev| prev.min(wait)));
                }
            }
        }

        if let Some(delay) = next_wake {
            effects.push(Effect::WakeAfter(delay));
        }
        effects
    }

    fn handle_flush_all(&mut self) -> Vec<Effect> {
        self.next_save = None;
        if !self.archive_enabled {
            self.dirty_conversations.clear();
            return Vec::new();
        }
        self.drain_dirty_saves()
    }

    fn drain_dirty_saves(&mut self) -> Vec<Effect> {
        let mut keys: Vec<ConversationId> = self.dirty_conversations.drain().collect();
        keys.sort_by(|a, b| {
            a.host
                .cmp(&b.host)
                .then(a.conversation.cmp(&b.conversation))
        });
        keys.into_iter()
            .filter(|k| !self.blocked_conversations.contains(k))
            .map(Effect::SavePad)
            .collect()
    }

    fn prune_invalid_deliveries(&mut self, term_map: &HashMap<usize, &TerminalSnapshot>) {
        let stale: Vec<usize> = self
            .deliveries
            .iter()
            .filter_map(|(&id, tx)| {
                let term = term_map.get(&id).copied();
                match tx {
                    DeliveryTransaction::AwaitingEnter { guard, .. } => {
                        let current = self.current_enter_guard(term);
                        (current.as_ref() != Some(guard)).then_some(id)
                    }
                    DeliveryTransaction::StagingRemote { guard, .. } => {
                        // Abort remote staging immediately if the terminal died, changed
                        // backend instance, or changed/lost its effective writer identity.
                        let still_valid = term.is_some_and(|t| {
                            t.alive
                                && t.session_instance == guard.session_instance
                                && self.attachment(id).effective_writer_id()
                                    == guard.writer_id.as_str()
                        });
                        (!still_valid).then_some(id)
                    }
                }
            })
            .collect();
        for id in stale {
            self.deliveries.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(id: usize, sid: &str) -> TerminalSnapshot {
        TerminalSnapshot {
            terminal: id,
            host: "local".into(),
            daemon_id: Some(sid.into()),
            alive: true,
            session_instance: 100 + id as u64,
            input_version: 1,
            has_pending_input: false,
            bracketed_paste: true,
            is_remote: false,
            hosted_remote: false,
        }
    }

    fn agent_pty(sid: &str, id: &str) -> AgentLeaseSource {
        AgentLeaseSource {
            host: "local".into(),
            machine: "Local".into(),
            agent_id: id.into(),
            session_id: Some(sid.into()),
            conversation_key: None,
            binding_id: None,
            healthy: true,
        }
    }

    fn agent_conv(sid: &str, conv: &str, binding: &str) -> AgentLeaseSource {
        AgentLeaseSource {
            host: "local".into(),
            machine: "Local".into(),
            agent_id: "antigravity".into(),
            session_id: Some(sid.into()),
            conversation_key: Some(conv.into()),
            binding_id: Some(binding.into()),
            healthy: true,
        }
    }

    fn payload(text: &str) -> DeliveryPayload {
        DeliveryPayload {
            wire_text: text.into(),
            display_text: text.into(),
            attachment_names: vec![],
        }
    }

    #[test]
    fn conversation_handoff_and_rebind_never_drop_pad_identity_or_leak_open_view() {
        let mut core = AgentPadCore::new();
        core.set_archive_enabled(true);
        let t1 = term(1, "pty-1");
        let t2 = term(2, "pty-2");

        // Initial bind on tab 1 -> loads conv A and fetches history.
        let fx = core.step(Event::Sync {
            terminals: vec![t1.clone(), t2.clone()],
            agents: vec![agent_conv("pty-1", "conv-A", "bid-1")],
            focused: Some(1),
            ui_obscured: false,
        });
        let conv_a = ConversationId::new("local", "conv-A");
        assert!(fx.contains(&Effect::LoadPad(conv_a.clone())));
        assert!(fx.iter().any(|e| matches!(
            e,
            Effect::FetchHistory {
                terminal: 1,
                binding_id,
                ..
            } if binding_id == "bid-1"
        )));
        assert_eq!(core.pad_key(1), PadKey::Conversation(conv_a.clone()));
        assert_eq!(core.pad_key(2), PadKey::Pty(2));

        // Acknowledge disk load and open Scratchpad on tab 1.
        core.step(Event::PadLoaded {
            conversation: conv_a.clone(),
            outcome: LoadOutcome::Missing,
        });
        core.step(Event::OpenPad {
            terminal: 1,
            selection_quote: Some("line".into()),
        });
        assert!(core.is_open(1));

        // Atomic handoff: conv-A moves from tab 1 to tab 2 with new binding_id.
        let fx = core.step(Event::Sync {
            terminals: vec![t1.clone(), t2.clone()],
            agents: vec![agent_conv("pty-2", "conv-A", "bid-2")],
            focused: Some(1),
            ui_obscured: false,
        });
        // Tab 1 closes, returns focus to terminal, saves conv-A, cancels uploads.
        assert!(!core.is_open(1));
        assert!(!core.is_open(2));
        assert!(core.selection_quote(1).is_none());
        assert!(fx.contains(&Effect::CancelPadUploads(conv_a.clone())));
        assert!(fx.contains(&Effect::SavePad(conv_a.clone())));
        assert!(fx.contains(&Effect::FocusTerminal));
        // conv-A was already loaded in memory, so tab 2 does NOT re-load from disk,
        // only fetches history under bid-2.
        assert!(!fx.contains(&Effect::LoadPad(conv_a.clone())));
        assert!(fx.iter().any(|e| matches!(
            e,
            Effect::FetchHistory {
                terminal: 2,
                binding_id,
                ..
            } if binding_id == "bid-2"
        )));
        assert_eq!(core.pad_key(1), PadKey::Pty(1));
        assert_eq!(core.pad_key(2), PadKey::Conversation(conv_a));
        assert!(core.accepts_history(1, "bid-1").is_none());
        assert!(core.accepts_history(2, "bid-2").is_some());
    }

    #[test]
    fn delayed_auto_submit_fires_after_delay_and_aborts_on_any_guard_mismatch() {
        let mut core = AgentPadCore::new();
        let mut t = term(1, "pty-1");
        core.step(Event::Sync {
            terminals: vec![t.clone()],
            agents: vec![agent_conv("pty-1", "conv-A", "bid-1")],
            focused: Some(1),
            ui_obscured: false,
        });
        core.step(Event::OpenPad {
            terminal: 1,
            selection_quote: None,
        });

        // Happy path: paste -> AwaitingEnter -> fires after SUBMIT_DELAY.
        let fx = core.step(Event::DeliverDraft(DeliveryRequest {
            terminal: t.clone(),
            ui_ready: true,
            payload: payload("hello"),
            deliver_as_file: false,
            auto_submit: true,
        }));
        assert!(matches!(fx.as_slice(), [Effect::PasteAndCommit { .. }]));
        t.input_version += 1;
        core.step(Event::PasteCommitted {
            terminal: 1,
            session_instance: t.session_instance,
            post_paste_input_version: t.input_version,
            writer_id: "bid-1".into(),
            as_file: false,
            auto_submit: true,
        });
        assert_eq!(core.pending_submit_count(), 1);
        let fx = core.step(Event::Tick {
            clock: 1.0,
            terminals: vec![t.clone()],
        });
        assert!(matches!(fx.as_slice(), [Effect::WakeAfter(_)]));
        // Virtual clock strictly before SUBMIT_DELAY must NOT fire SendEnter early.
        let fx_early = core.step(Event::Tick {
            clock: 1.0 + SUBMIT_DELAY - 0.01,
            terminals: vec![t.clone()],
        });
        assert!(matches!(fx_early.as_slice(), [Effect::WakeAfter(_)]));
        assert_eq!(core.pending_submit_count(), 1);
        let fx = core.step(Event::Tick {
            clock: 1.0 + SUBMIT_DELAY,
            terminals: vec![t.clone()],
        });
        assert_eq!(fx, vec![Effect::SendEnter { terminal: 1 }]);
        assert_eq!(core.pending_submit_count(), 0);

        // Guard mismatch 1: manual input during delay aborts Enter.
        t.input_version += 1;
        core.step(Event::PasteCommitted {
            terminal: 1,
            session_instance: t.session_instance,
            post_paste_input_version: t.input_version,
            writer_id: "bid-1".into(),
            as_file: false,
            auto_submit: true,
        });
        t.input_version += 1;
        let fx = core.step(Event::Tick {
            clock: 10.0,
            terminals: vec![t.clone()],
        });
        assert!(fx.is_empty());
        assert_eq!(core.pending_submit_count(), 0);

        // Guard mismatch 2: switching conversation immediately cancels queued Enter.
        core.step(Event::PasteCommitted {
            terminal: 1,
            session_instance: t.session_instance,
            post_paste_input_version: t.input_version,
            writer_id: "bid-1".into(),
            as_file: false,
            auto_submit: true,
        });
        assert_eq!(core.pending_submit_count(), 1);
        core.step(Event::Sync {
            terminals: vec![t.clone()],
            agents: vec![agent_conv("pty-1", "conv-B", "bid-2")],
            focused: Some(1),
            ui_obscured: false,
        });
        assert_eq!(core.pending_submit_count(), 0);
    }

    #[test]
    fn remote_staging_validates_payload_focus_input_and_tx_id() {
        let mut core = AgentPadCore::new();
        let mut t = term(1, "pty-1");
        t.is_remote = true;
        t.hosted_remote = true;
        core.step(Event::Sync {
            terminals: vec![t.clone()],
            agents: vec![agent_pty("pty-1", "demo")],
            focused: Some(1),
            ui_obscured: false,
        });
        core.step(Event::OpenPad {
            terminal: 1,
            selection_quote: None,
        });

        let orig = payload("line1\nline2");
        let fx = core.step(Event::DeliverDraft(DeliveryRequest {
            terminal: t.clone(),
            ui_ready: true,
            payload: orig.clone(),
            deliver_as_file: true,
            auto_submit: true,
        }));
        assert!(core.is_staging_remote());
        let (tx_id, guard) = match &fx[0] {
            Effect::StageRemoteDraft { tx_id, guard, .. } => (*tx_id, guard.clone()),
            other => panic!("expected StageRemoteDraft, got {other:?}"),
        };

        // Out-of-order stale tx_id is silently ignored while active tx remains.
        let stale_fx = core.step(Event::DraftStaged {
            tx_id: tx_id + 99,
            staged_guard: guard.clone(),
            payload: orig.clone(),
            auto_submit: true,
            result: Ok("'/tmp/stale.md'".into()),
            current_terminal: Some(t.clone()),
            ui_ready: true,
            current_payload: Some(orig.clone()),
        });
        assert!(stale_fx.is_empty());
        assert!(core.is_staging_remote());

        // Composer edited before completion -> rejected with TargetChanged.
        let modified = payload("edited");
        let fx = core.step(Event::DraftStaged {
            tx_id,
            staged_guard: guard.clone(),
            payload: orig.clone(),
            auto_submit: true,
            result: Ok("'/tmp/draft.md'".into()),
            current_terminal: Some(t.clone()),
            ui_ready: true,
            current_payload: Some(modified),
        });
        assert_eq!(fx, vec![Effect::Warn(WarnKind::TargetChanged)]);
        assert!(!core.is_staging_remote());

        // Happy path completion -> emits PasteAndCommit with as_file=true.
        let fx = core.step(Event::DeliverDraft(DeliveryRequest {
            terminal: t.clone(),
            ui_ready: true,
            payload: orig.clone(),
            deliver_as_file: true,
            auto_submit: false,
        }));
        let (tx_id, guard) = match &fx[0] {
            Effect::StageRemoteDraft { tx_id, guard, .. } => (*tx_id, guard.clone()),
            other => panic!("expected StageRemoteDraft, got {other:?}"),
        };
        let fx = core.step(Event::DraftStaged {
            tx_id,
            staged_guard: guard,
            payload: orig.clone(),
            auto_submit: false,
            result: Ok("'/remote/draft.md'".into()),
            current_terminal: Some(t),
            ui_ready: true,
            current_payload: Some(orig),
        });
        assert!(matches!(
            fx.as_slice(),
            [Effect::PasteAndCommit {
                terminal: 1,
                as_file: true,
                auto_submit: false,
                ..
            }]
        ));
    }

    #[test]
    fn staged_callback_must_match_the_live_transaction_and_can_only_commit_once() {
        let mut core = AgentPadCore::new();
        let mut t = term(1, "pty-1");
        t.is_remote = true;
        t.hosted_remote = true;
        core.step(Event::OpenPad {
            terminal: 1,
            selection_quote: None,
        });
        let draft = payload("draft");
        let fx = core.step(Event::DeliverDraft(DeliveryRequest {
            terminal: t.clone(),
            ui_ready: true,
            payload: draft.clone(),
            deliver_as_file: true,
            auto_submit: false,
        }));
        let Effect::StageRemoteDraft { tx_id, guard, .. } = &fx[0] else {
            panic!("expected StageRemoteDraft");
        };
        let complete = |tx_id, auto_submit, payload: DeliveryPayload| Event::DraftStaged {
            tx_id,
            staged_guard: guard.clone(),
            payload,
            auto_submit,
            result: Ok("'/remote/draft.md'".into()),
            current_terminal: Some(t.clone()),
            ui_ready: true,
            current_payload: Some(draft.clone()),
        };
        for stale in [
            complete(0, false, draft.clone()),
            complete(*tx_id, true, draft.clone()),
            complete(*tx_id, false, payload("different")),
            Event::StageStartFailed {
                terminal: 1,
                tx_id: tx_id + 1,
                error: "late".into(),
            },
        ] {
            assert!(core.step(stale).is_empty());
            assert!(core.is_staging_remote_for(1));
        }
        let valid = || complete(*tx_id, false, draft.clone());
        assert!(matches!(
            core.step(valid()).as_slice(),
            [Effect::PasteAndCommit {
                auto_submit: false,
                ..
            }]
        ));
        assert!(core.step(valid()).is_empty());
        assert!(!core.is_staging_remote_for(1));
    }

    #[test]
    fn failed_archive_load_blocks_future_overwrites() {
        let mut core = AgentPadCore::new();
        core.set_archive_enabled(true);
        let conv = ConversationId::new("local", "corrupt");
        let fx = core.step(Event::PadLoaded {
            conversation: conv.clone(),
            outcome: LoadOutcome::Failed("invalid json".into()),
        });
        assert_eq!(fx, vec![Effect::ArchiveError("invalid json".into())]);
        assert!(core.is_blocked(&conv));
        core.mark_dirty(conv.clone());
        let fx = core.step(Event::FlushAll);
        assert!(fx.is_empty());
    }

    #[test]
    fn non_bracketed_paste_multiline_forces_file_staging_and_non_hosted_remote_warns() {
        let mut core = AgentPadCore::new();
        let mut local = term(1, "pty-1");
        local.bracketed_paste = false;
        let mut remote_ssh = term(2, "pty-2");
        remote_ssh.is_remote = true;
        remote_ssh.hosted_remote = false;
        remote_ssh.bracketed_paste = false;

        core.step(Event::Sync {
            terminals: vec![local.clone(), remote_ssh.clone()],
            agents: vec![agent_pty("pty-1", "a1"), agent_pty("pty-2", "a2")],
            focused: Some(1),
            ui_obscured: false,
        });
        core.step(Event::OpenPad {
            terminal: 1,
            selection_quote: None,
        });
        core.step(Event::OpenPad {
            terminal: 2,
            selection_quote: None,
        });

        let multiline = payload("first\nsecond");
        let fx = core.step(Event::DeliverDraft(DeliveryRequest {
            terminal: local,
            ui_ready: true,
            payload: multiline.clone(),
            deliver_as_file: false,
            auto_submit: true,
        }));
        assert!(matches!(
            fx.as_slice(),
            [Effect::StageLocalAndPaste {
                terminal: 1,
                auto_submit: true,
                ..
            }]
        ));

        let fx = core.step(Event::DeliverDraft(DeliveryRequest {
            terminal: remote_ssh,
            ui_ready: true,
            payload: multiline,
            deliver_as_file: false,
            auto_submit: true,
        }));
        assert_eq!(fx, vec![Effect::Warn(WarnKind::CacheNeedsDaemon)]);
    }

    #[test]
    fn debounced_dirty_save_coalesces_until_deadline_and_flush_all_drains() {
        let mut core = AgentPadCore::new();
        core.set_archive_enabled(true);
        let conv = ConversationId::new("local", "conv-1");
        core.mark_dirty(conv.clone());

        let fx = core.step(Event::Tick {
            clock: 1.0,
            terminals: vec![],
        });
        assert!(matches!(fx.as_slice(), [Effect::WakeAfter(_)]));

        let fx = core.step(Event::Tick {
            clock: 1.0 + SAVE_DEBOUNCE - 0.01,
            terminals: vec![],
        });
        assert!(matches!(fx.as_slice(), [Effect::WakeAfter(_)]));

        let fx = core.step(Event::Tick {
            clock: 1.0 + SAVE_DEBOUNCE,
            terminals: vec![],
        });
        assert_eq!(fx, vec![Effect::SavePad(conv.clone())]);

        // Second edit drained immediately via FlushAll (e.g. shutdown).
        core.mark_dirty(conv.clone());
        let fx = core.step(Event::FlushAll);
        assert_eq!(fx, vec![Effect::SavePad(conv)]);
        assert!(core.step(Event::FlushAll).is_empty());
    }

    #[test]
    fn terminal_closed_checkpoints_conversation_and_cancels_in_flight_delivery() {
        let mut core = AgentPadCore::new();
        core.set_archive_enabled(true);
        let mut t = term(1, "pty-1");
        let conv = ConversationId::new("local", "conv-close");
        core.step(Event::Sync {
            terminals: vec![t.clone()],
            agents: vec![agent_conv("pty-1", "conv-close", "bid-1")],
            focused: Some(1),
            ui_obscured: false,
        });
        core.step(Event::OpenPad {
            terminal: 1,
            selection_quote: Some("selected".into()),
        });
        t.input_version += 1;
        core.step(Event::PasteCommitted {
            terminal: 1,
            session_instance: t.session_instance,
            post_paste_input_version: t.input_version,
            writer_id: "bid-1".into(),
            as_file: false,
            auto_submit: true,
        });
        assert_eq!(core.pending_submit_count(), 1);

        let fx = core.step(Event::TerminalClosed { terminal: 1 });
        assert!(fx.contains(&Effect::ClearPadUiState));
        assert!(fx.contains(&Effect::CancelPadUploads(conv.clone())));
        assert!(fx.contains(&Effect::SavePad(conv)));
        assert!(!core.is_open(1));
        assert!(core.selection_quote(1).is_none());
        assert_eq!(core.pending_submit_count(), 0);
        assert_eq!(core.attachment(1), &TerminalAttachment::Unbound);
    }

    #[test]
    fn stage_start_failed_releases_staging_lock_and_matches_scope_guards_stale_actions() {
        let mut core = AgentPadCore::new();
        let mut t = term(1, "pty-1");
        t.is_remote = true;
        t.hosted_remote = true;
        core.step(Event::Sync {
            terminals: vec![t.clone()],
            agents: vec![agent_conv("pty-1", "conv-A", "bid-1")],
            focused: Some(1),
            ui_obscured: false,
        });
        assert!(core.matches_scope(1, "local", Some("conv-A")));
        assert!(!core.matches_scope(1, "local", Some("conv-B")));
        assert!(!core.matches_scope(1, "local", None));

        core.step(Event::OpenPad {
            terminal: 1,
            selection_quote: None,
        });
        let fx = core.step(Event::DeliverDraft(DeliveryRequest {
            terminal: t,
            ui_ready: true,
            payload: payload("remote"),
            deliver_as_file: true,
            auto_submit: true,
        }));
        assert!(core.is_staging_remote());
        let tx_id = match fx[0] {
            Effect::StageRemoteDraft { tx_id, .. } => tx_id,
            _ => panic!("expected StageRemoteDraft"),
        };

        let fx = core.step(Event::StageStartFailed {
            tx_id,
            terminal: 1,
            error: "spawn failed".into(),
        });
        assert!(!core.is_staging_remote());
        assert_eq!(
            fx,
            vec![Effect::Warn(WarnKind::Custom("spawn failed".into()))]
        );
    }

    #[test]
    fn randomized_pure_state_machine_enforces_invariants_across_ten_thousand_steps() {
        let mut seed: u64 = 0x5eed_cafe_1234_5678;
        let mut next_u64 = || {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545_f491_4f6c_dd1d)
        };

        let mut core = AgentPadCore::new();
        core.set_archive_enabled(true);
        let mut terminals = [term(1, "pty-1"), term(2, "pty-2"), term(3, "pty-3")];
        let mut agents: Vec<AgentLeaseSource> = Vec::new();
        let mut focused = 1usize;
        let mut clock = 0.0f64;
        let mut bid_seq = 1u64;

        for step in 0..10_000usize {
            clock += 0.015;
            let idx = (next_u64() as usize) % terminals.len();
            let tid = terminals[idx].terminal;
            let sid = terminals[idx].daemon_id.clone().unwrap();
            let op = (next_u64() as usize) % 10;

            match op {
                0 => {
                    // Bind PtyOnly on tid.
                    agents.retain(|a| a.session_id.as_deref() != Some(sid.as_str()));
                    agents.push(agent_pty(&sid, "demo"));
                    core.step(Event::Sync {
                        terminals: terminals.to_vec(),
                        agents: agents.clone(),
                        focused: Some(focused),
                        ui_obscured: false,
                    });
                }
                1 => {
                    // Bind Conversation (with daemon-style takeover of any prior holder).
                    let conv = format!("conv-{}", (next_u64() as usize) % 3);
                    bid_seq += 1;
                    agents.retain(|a| {
                        a.session_id.as_deref() != Some(sid.as_str())
                            && a.conversation_key.as_deref() != Some(conv.as_str())
                    });
                    agents.push(agent_conv(&sid, &conv, &format!("bid-{bid_seq}")));
                    let fx = core.step(Event::Sync {
                        terminals: terminals.to_vec(),
                        agents: agents.clone(),
                        focused: Some(focused),
                        ui_obscured: false,
                    });
                    for e in fx {
                        if let Effect::LoadPad(c) = e {
                            core.step(Event::PadLoaded {
                                conversation: c,
                                outcome: LoadOutcome::Missing,
                            });
                        }
                    }
                }
                2 => {
                    // Unbind tid.
                    agents.retain(|a| a.session_id.as_deref() != Some(sid.as_str()));
                    core.step(Event::Sync {
                        terminals: terminals.to_vec(),
                        agents: agents.clone(),
                        focused: Some(focused),
                        ui_obscured: false,
                    });
                }
                3 => {
                    // Switch focus.
                    focused = tid;
                }
                4 => {
                    // Open pad on focused tab.
                    core.step(Event::OpenPad {
                        terminal: focused,
                        selection_quote: None,
                    });
                }
                5 => {
                    // Close pad on focused tab.
                    core.step(Event::ClosePad { terminal: focused });
                }
                6 => {
                    // Deliver draft on focused tab (local direct paste + auto_submit).
                    let fidx = focused - 1;
                    let fx = core.step(Event::DeliverDraft(DeliveryRequest {
                        terminal: terminals[fidx].clone(),
                        ui_ready: true,
                        payload: payload("msg"),
                        deliver_as_file: false,
                        auto_submit: true,
                    }));
                    for e in fx {
                        if let Effect::PasteAndCommit {
                            terminal,
                            writer_id,
                            as_file,
                            auto_submit,
                            ..
                        } = e
                        {
                            terminals[terminal - 1].input_version += 1;
                            core.step(Event::PasteCommitted {
                                terminal,
                                session_instance: terminals[terminal - 1].session_instance,
                                post_paste_input_version: terminals[terminal - 1].input_version,
                                writer_id,
                                as_file,
                                auto_submit,
                            });
                        }
                    }
                }
                7 => {
                    // Manual terminal keystroke increments input_version.
                    terminals[idx].input_version += 1;
                }
                8 => {
                    // Tick virtual clock; assert SendEnter only ever fires for a live terminal.
                    let fx = core.step(Event::Tick {
                        clock,
                        terminals: terminals.to_vec(),
                    });
                    for e in fx {
                        if let Effect::SendEnter { terminal } = e {
                            assert!(
                                terminals[terminal - 1].alive,
                                "step {step}: SendEnter fired for dead terminal {terminal}"
                            );
                        }
                    }
                }
                _ => {
                    // Mark current conversation dirty if bound.
                    if let Some(conv) = core.attachment(tid).conversation().cloned() {
                        core.mark_dirty(conv);
                    }
                }
            }

            // Global invariants after every single step:
            for t in &terminals {
                if !t.alive {
                    assert!(
                        !core.is_open(t.terminal),
                        "step {step}: dead terminal {} must never keep pad open",
                        t.terminal
                    );
                    assert!(
                        !core.has_pending_submit(t.terminal),
                        "step {step}: dead terminal {} must never keep pending submit",
                        t.terminal
                    );
                }
                if !core.attachment(t.terminal).is_bound() {
                    assert_eq!(
                        core.pad_key(t.terminal),
                        PadKey::Pty(t.terminal),
                        "step {step}: unbound terminal {} must stay on in-memory PadKey::Pty",
                        t.terminal
                    );
                }
            }
            // No two live terminals may point to the same ConversationId simultaneously.
            let mut seen_convs = HashSet::new();
            for t in &terminals {
                if let Some(conv) = core.attachment(t.terminal).conversation() {
                    assert!(
                        seen_convs.insert(conv.clone()),
                        "step {step}: duplicate conversation ownership for {conv:?}"
                    );
                }
            }
        }
    }
}
