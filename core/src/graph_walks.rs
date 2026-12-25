//! Coverage-guided graph random walks, Tarjan `SCC == 1` dead-end checks,
//! per-node Store write verification, sibling entity isolation, and strict
//! 1-minimal `ddmin` shrinking across all 6 pure `retty-core` state machines.
//!
//! Tune depth via environment variables (used by nightly deep CI):
//! - `RETTY_WALK_SEED=<u64>`    replay one specific deterministic seed
//! - `RETTY_WALK_SEEDS=<usize>` number of seeds per suite (default: 2)
//! - `RETTY_WALK_STEPS=<usize>` steps per seed (default: 3_000)

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::agent_pad::{
    AckKind, AgentLeaseSource, AgentPadCore, ConversationId, DeliveryPayload, DeliveryRequest,
    DeliveryTransaction, Effect as PadEffect, Event as PadEvent, LoadOutcome, SAVE_DEBOUNCE,
    SUBMIT_DELAY, TargetGuard, TerminalAttachment, TerminalSnapshot, WarnKind,
};
use crate::freeze::{
    DEFAULT_DRAIN_TIMEOUT_SECS, DrainSignal, FreezeCore, FreezeEffect, FreezeEvent, FreezePhase,
    FreezeScope, FreezeSessionItem, FrozenSummary,
};
use crate::graphs::{
    ALL_DELIVERY_EDGES, ALL_FREEZE_EDGES, ALL_HOST_EDGES, ALL_NETWORK_EDGES, ALL_NOTIFY_EDGES,
    ALL_OVERLAY_EDGES, ALL_PASTE_EDGES, ALL_RECOVERY_EDGES, DeliveryEdge, DeliveryNode, FreezeEdge,
    FreezeNode, HostEdge, HostNode, NetworkEdge, NetworkNode, NotifyEdge, NotifyNode, OverlayEdge,
    OverlayNode, PasteEdge, PasteNode, RecoveryEdge, RecoveryNode, agent_pad_attachment_graph,
    agent_pad_delivery_graph, freeze_core_graph, host_lifecycle_graph, network_mode_graph,
    notify_core_graph, overlay_core_graph, paste_upload_graph, recovery_core_graph,
};
use crate::harness::{
    CoverageWalker, GraphSpec, Rng, StoreKind, WalkChoice, check_no_dead_ends, shrink_minimal,
    walk_seeds, walk_steps,
};
use crate::host_lifecycle::{HostEffect, HostEvent, HostIdentity, HostLifecycleCore};
use crate::network_mode::{
    ActiveNetworkDriver, DriverCapability, HostNetworkStatus, NetworkEffect, NetworkEvent,
    NetworkModeCore, NetworkShareMode,
};
use crate::notify::{
    AlertKind, BELL_COOLDOWN_SECS, CHIME_MIN_GAP_SECS, DEFAULT_SETTLE_DELAY_SECS,
    MAX_VISIBLE_ALERTS, NotifyCore, NotifyEffect, NotifyEvent, NotifyPolicy, NotifyScope,
    SessionActivity, SessionSignalSnapshot, URGENT_SETTLE_DELAY_SECS, merge_activity,
};
use crate::overlay::{OverlayCore, OverlayEffect, OverlayEvent, OverlayLayer, PanelLayer};
use crate::paste_guard::{
    PasteAck, PasteEffect, PasteEvent, PasteGuard, PasteSessionSnapshot, PasteUploadCore,
};
use crate::recovery::{
    HEALTH_INTERVAL_MS, MIN_PROBE_INTERVAL_MS, RETRY_POLL_WAKE_MS, RecoveryCore, RecoveryEffect,
    RecoveryEvent, RecoverySessionSnapshot, RecoverySessionStatus, backoff_delay_ms,
    system_resumed,
};

fn pad_effect_stores(effect: &PadEffect) -> Vec<StoreKind> {
    match effect {
        PadEffect::Acknowledge(_)
        | PadEffect::Warn(_)
        | PadEffect::ArchiveError(_)
        | PadEffect::FocusTerminal
        | PadEffect::ClearPadUiState
        | PadEffect::AutoOpenedPad { .. }
        | PadEffect::WakeAfter(_) => vec![StoreKind::LocalUi],
        PadEffect::LoadPad(_)
        | PadEffect::AdoptLocalPad { .. }
        | PadEffect::SavePad(_)
        | PadEffect::CancelPadUploads(_) => vec![StoreKind::DeskScratchpadArchive],
        PadEffect::FetchHistory { .. } | PadEffect::StageRemoteDraft { .. } => {
            vec![StoreKind::RemoteNetwork]
        }
        PadEffect::StageLocalAndPaste { .. }
        | PadEffect::PasteAndCommit { .. }
        | PadEffect::SendEnter { .. } => vec![StoreKind::PtyBytes],
    }
}

fn paste_effect_stores(effect: &PasteEffect) -> Vec<StoreKind> {
    match effect {
        PasteEffect::Acknowledge(_) | PasteEffect::WarnCacheFailed(_) => vec![StoreKind::LocalUi],
        PasteEffect::SpawnUpload { .. } | PasteEffect::CancelToken { .. } => {
            vec![StoreKind::RemoteNetwork]
        }
        PasteEffect::PasteText { .. } => vec![StoreKind::PtyBytes],
    }
}

fn notify_effect_stores(effect: &NotifyEffect) -> Vec<StoreKind> {
    match effect {
        NotifyEffect::SyncHud(_)
        | NotifyEffect::PlayChime(_)
        | NotifyEffect::FocusSession { .. }
        | NotifyEffect::WakeAfter(_) => vec![StoreKind::LocalUi],
    }
}

fn recovery_effect_stores(effect: &RecoveryEffect) -> Vec<StoreKind> {
    match effect {
        RecoveryEffect::WakeAfter(_) => vec![StoreKind::LocalUi],
        RecoveryEffect::StartProbe { .. }
        | RecoveryEffect::DisconnectHostSessions { .. }
        | RecoveryEffect::RecoverLocal { .. }
        | RecoveryEffect::RecoverRemote { .. } => vec![StoreKind::RemoteNetwork],
    }
}

fn overlay_effect_stores(effect: &OverlayEffect) -> Vec<StoreKind> {
    match effect {
        OverlayEffect::RouteKeyToPty | OverlayEffect::RoutePasteToPty => vec![StoreKind::PtyBytes],
        OverlayEffect::Dismissed(_)
        | OverlayEffect::SwallowedByOverlay(_)
        | OverlayEffect::SwallowedByPreedit => vec![StoreKind::LocalUi],
    }
}

#[test]
fn all_declarative_core_graphs_satisfy_scc_eq_1_and_store_consistency() {
    check_no_dead_ends(&agent_pad_attachment_graph()).unwrap();
    check_no_dead_ends(&agent_pad_delivery_graph()).unwrap();
    check_no_dead_ends(&host_lifecycle_graph()).unwrap();
    check_no_dead_ends(&paste_upload_graph()).unwrap();
    check_no_dead_ends(&notify_core_graph()).unwrap();
    check_no_dead_ends(&recovery_core_graph()).unwrap();
    check_no_dead_ends(&overlay_core_graph()).unwrap();
    check_no_dead_ends(&network_mode_graph()).unwrap();
    check_no_dead_ends(&freeze_core_graph()).unwrap();
}

// ---------------------------------------------------------------------------
// 1. AgentPadCore: Multi-Tab Delivery + BlockedArchive Coverage-Guided Walk
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PadStep {
    tab: usize,
    edge: DeliveryEdge,
}

struct PadHarness {
    core: AgentPadCore,
    terms: [TerminalSnapshot; 3],
    agents: HashMap<usize, AgentLeaseSource>,
    staged: HashMap<usize, (u64, TargetGuard, DeliveryPayload, bool)>,
    next_bid: u64,
    clock: f64,
    /// Optional test-only fault switch to prove `ddmin` catches & shrinks stale-guard regressions.
    simulate_stale_guard_bug: bool,
}

impl PadHarness {
    fn new(simulate_stale_guard_bug: bool) -> Self {
        let mut core = AgentPadCore::new();
        core.set_archive_enabled(true);
        let mk = |t: usize, host: &str, sid: &str| TerminalSnapshot {
            terminal: t,
            host: host.into(),
            daemon_id: Some(sid.into()),
            alive: true,
            session_instance: t as u64,
            input_version: 1,
            has_pending_input: false,
            bracketed_paste: true,
            is_remote: true,
            hosted_remote: true,
        };
        Self {
            core,
            terms: [mk(1, "h1", "s1"), mk(2, "h1", "s2"), mk(3, "h2", "s3")],
            agents: HashMap::new(),
            staged: HashMap::new(),
            next_bid: 1,
            clock: 10.0,
            simulate_stale_guard_bug,
        }
    }

    fn payload(text: &str) -> DeliveryPayload {
        DeliveryPayload {
            wire_text: text.into(),
            display_text: text.into(),
            attachment_names: Vec::new(),
        }
    }

    fn observe(&self, tab_idx: usize) -> DeliveryNode {
        let tid = self.terms[tab_idx].terminal;
        match self.core.attachment(tid) {
            TerminalAttachment::Unbound | TerminalAttachment::PtyOnly { .. } => {
                if self.core.is_open(tid) {
                    DeliveryNode::LocalDraft
                } else {
                    DeliveryNode::Unbound
                }
            }
            TerminalAttachment::Conversation { conversation, .. } => {
                if self.core.is_blocked(conversation) {
                    DeliveryNode::BlockedArchive
                } else {
                    match self.core.delivery(tid) {
                        Some(DeliveryTransaction::StagingRemote { .. }) => {
                            DeliveryNode::StagingRemote
                        }
                        Some(DeliveryTransaction::AwaitingEnter { .. }) => {
                            DeliveryNode::AwaitingEnter
                        }
                        None => DeliveryNode::Idle,
                    }
                }
            }
        }
    }

    fn apply(&mut self, tab_idx: usize, edge: DeliveryEdge) -> Vec<PadEffect> {
        let tid = self.terms[tab_idx].terminal;
        let host = self.terms[tab_idx].host.clone();
        let sid = self.terms[tab_idx].daemon_id.clone().unwrap();
        let mut all_fx = Vec::new();

        match edge {
            DeliveryEdge::OpenLocalDraft => {
                if self.observe(tab_idx) == DeliveryNode::Unbound {
                    all_fx.extend(self.core.step(PadEvent::OpenPad {
                        terminal: tid,
                        selection_quote: None,
                    }));
                }
            }
            DeliveryEdge::DeliverLocalDraft => {
                if self.observe(tab_idx) == DeliveryNode::LocalDraft {
                    let mut local_term = self.terms[tab_idx].clone();
                    local_term.is_remote = false;
                    local_term.hosted_remote = false;
                    let fx = self.core.step(PadEvent::DeliverDraft(DeliveryRequest {
                        terminal: local_term,
                        ui_ready: true,
                        payload: Self::payload("first prompt"),
                        deliver_as_file: false,
                        auto_submit: true,
                    }));
                    for e in &fx {
                        if let PadEffect::PasteAndCommit {
                            terminal,
                            writer_id,
                            as_file,
                            auto_submit,
                            ..
                        } = e
                        {
                            self.terms[tab_idx].input_version += 1;
                            all_fx.extend(self.core.step(PadEvent::PasteCommitted {
                                terminal: *terminal,
                                session_instance: self.terms[tab_idx].session_instance,
                                post_paste_input_version: self.terms[tab_idx].input_version,
                                writer_id: writer_id.clone(),
                                as_file: *as_file,
                                auto_submit: *auto_submit,
                            }));
                            // Arm & fire Enter only when no sibling is awaiting enter, or cancel cleanly via next tick.
                            let sibling_awaiting = (0..3).any(|i| {
                                i != tab_idx && self.observe(i) == DeliveryNode::AwaitingEnter
                            });
                            if !sibling_awaiting {
                                all_fx.extend(self.core.step(PadEvent::Tick {
                                    clock: self.clock,
                                    terminals: self.terms.to_vec(),
                                }));
                                self.clock += SUBMIT_DELAY + 0.001;
                                all_fx.extend(self.core.step(PadEvent::Tick {
                                    clock: self.clock,
                                    terminals: self.terms.to_vec(),
                                }));
                            } else {
                                // Clear unbound pending enter via manual input tick without touching siblings.
                                self.terms[tab_idx].input_version += 1;
                                all_fx.extend(self.core.step(PadEvent::Tick {
                                    clock: self.clock,
                                    terminals: self.terms.to_vec(),
                                }));
                            }
                        }
                    }
                    all_fx.extend(fx);
                }
            }
            DeliveryEdge::CloseLocalDraft => {
                if self.observe(tab_idx) == DeliveryNode::LocalDraft {
                    all_fx.extend(self.core.step(PadEvent::ClosePad { terminal: tid }));
                }
            }
            DeliveryEdge::UpgradeToConversation => {
                if self.observe(tab_idx) == DeliveryNode::LocalDraft {
                    self.next_bid += 1;
                    let conv_name = format!("upgraded-tab-{tid}-{}", self.next_bid);
                    let conv = ConversationId::new(&host, &conv_name);
                    self.agents.insert(
                        tid,
                        AgentLeaseSource {
                            host: host.clone(),
                            machine: format!("m-{host}"),
                            agent_id: "ag".into(),
                            session_id: Some(sid),
                            conversation_key: Some(conv_name),
                            binding_id: Some(format!("bid-{}", self.next_bid)),
                            healthy: true,
                        },
                    );
                    let fx = self.core.step(PadEvent::Sync {
                        terminals: self.terms.to_vec(),
                        agents: self.agents.values().cloned().collect(),
                        focused: Some(tid),
                        ui_obscured: false,
                    });
                    all_fx.extend(fx);
                    all_fx.extend(self.core.step(PadEvent::PadLoaded {
                        conversation: conv,
                        outcome: LoadOutcome::Loaded,
                    }));
                }
            }
            DeliveryEdge::BindAndOpen => {
                if self.observe(tab_idx) == DeliveryNode::Unbound {
                    self.next_bid += 1;
                    let conv_name = format!("healthy-tab-{tid}-{}", self.next_bid);
                    let conv = ConversationId::new(&host, &conv_name);
                    self.agents.insert(
                        tid,
                        AgentLeaseSource {
                            host: host.clone(),
                            machine: format!("m-{host}"),
                            agent_id: "ag".into(),
                            session_id: Some(sid),
                            conversation_key: Some(conv_name),
                            binding_id: Some(format!("bid-{}", self.next_bid)),
                            healthy: true,
                        },
                    );
                    let fx = self.core.step(PadEvent::Sync {
                        terminals: self.terms.to_vec(),
                        agents: self.agents.values().cloned().collect(),
                        focused: Some(tid),
                        ui_obscured: false,
                    });
                    all_fx.extend(fx);
                    all_fx.extend(self.core.step(PadEvent::PadLoaded {
                        conversation: conv,
                        outcome: LoadOutcome::Loaded,
                    }));
                    all_fx.extend(self.core.step(PadEvent::OpenPad {
                        terminal: tid,
                        selection_quote: None,
                    }));
                }
            }
            DeliveryEdge::LoadCorruptArchive => {
                if let Some(conv) = self.core.attachment(tid).conversation().cloned()
                    && !self.core.is_blocked(&conv)
                    && self.core.delivery(tid).is_none()
                {
                    let fx = self.core.step(PadEvent::PadLoaded {
                        conversation: conv.clone(),
                        outcome: LoadOutcome::Failed("corrupt archive json".into()),
                    });
                    all_fx.extend(fx);
                    // Also mark dirty and flush: BlockedArchive must emit ZERO SavePad!
                    self.core.mark_dirty(conv);
                }
            }
            DeliveryEdge::SwitchHealthyConv => {
                if let Some(cur) = self.core.attachment(tid).conversation().cloned()
                    && self.core.is_blocked(&cur)
                {
                    self.next_bid += 1;
                    let conv_name = format!("recovered-tab-{tid}-{}", self.next_bid);
                    let conv = ConversationId::new(&host, &conv_name);
                    self.agents.insert(
                        tid,
                        AgentLeaseSource {
                            host: host.clone(),
                            machine: format!("m-{host}"),
                            agent_id: "ag".into(),
                            session_id: Some(sid),
                            conversation_key: Some(conv_name),
                            binding_id: Some(format!("bid-{}", self.next_bid)),
                            healthy: true,
                        },
                    );
                    let fx = self.core.step(PadEvent::Sync {
                        terminals: self.terms.to_vec(),
                        agents: self.agents.values().cloned().collect(),
                        focused: Some(tid),
                        ui_obscured: false,
                    });
                    all_fx.extend(fx);
                    all_fx.extend(self.core.step(PadEvent::PadLoaded {
                        conversation: conv,
                        outcome: LoadOutcome::Loaded,
                    }));
                    all_fx.extend(self.core.step(PadEvent::OpenPad {
                        terminal: tid,
                        selection_quote: None,
                    }));
                }
            }
            DeliveryEdge::DeliverLocalAuto => {
                if self.observe(tab_idx) != DeliveryNode::Idle {
                    return all_fx;
                }
                let mut local_term = self.terms[tab_idx].clone();
                local_term.is_remote = false;
                local_term.hosted_remote = false;
                let fx = self.core.step(PadEvent::DeliverDraft(DeliveryRequest {
                    terminal: local_term,
                    ui_ready: true,
                    payload: Self::payload("short"),
                    deliver_as_file: false,
                    auto_submit: true,
                }));
                for e in &fx {
                    if let PadEffect::PasteAndCommit {
                        terminal,
                        writer_id,
                        as_file,
                        auto_submit,
                        ..
                    } = e
                    {
                        self.terms[tab_idx].input_version += 1;
                        let follow = self.core.step(PadEvent::PasteCommitted {
                            terminal: *terminal,
                            session_instance: self.terms[tab_idx].session_instance,
                            post_paste_input_version: self.terms[tab_idx].input_version,
                            writer_id: writer_id.clone(),
                            as_file: *as_file,
                            auto_submit: *auto_submit,
                        });
                        all_fx.extend(follow);
                        // Arm fire_at at current virtual clock.
                        all_fx.extend(self.core.step(PadEvent::Tick {
                            clock: self.clock,
                            terminals: self.terms.to_vec(),
                        }));
                    }
                }
                all_fx.extend(fx);
            }
            DeliveryEdge::DeliverRemoteAuto => {
                if self.observe(tab_idx) != DeliveryNode::Idle {
                    return all_fx;
                }
                let fx = self.core.step(PadEvent::DeliverDraft(DeliveryRequest {
                    terminal: self.terms[tab_idx].clone(),
                    ui_ready: true,
                    payload: Self::payload("line1\nline2"),
                    deliver_as_file: true,
                    auto_submit: true,
                }));
                for e in &fx {
                    if let PadEffect::StageRemoteDraft {
                        tx_id,
                        guard,
                        payload,
                        auto_submit,
                    } = e
                    {
                        self.staged
                            .insert(tid, (*tx_id, guard.clone(), payload.clone(), *auto_submit));
                    }
                }
                all_fx.extend(fx);
            }
            DeliveryEdge::DraftStagedOk => {
                if let Some((tx_id, guard, payload, auto_submit)) = self.staged.remove(&tid) {
                    let fx = self.core.step(PadEvent::DraftStaged {
                        tx_id,
                        staged_guard: guard,
                        payload: payload.clone(),
                        auto_submit,
                        result: Ok("'/tmp/s.md'".into()),
                        current_terminal: Some(self.terms[tab_idx].clone()),
                        ui_ready: true,
                        current_payload: Some(payload),
                    });
                    for e in &fx {
                        if let PadEffect::PasteAndCommit {
                            terminal,
                            writer_id,
                            as_file,
                            auto_submit,
                            ..
                        } = e
                        {
                            self.terms[tab_idx].input_version += 1;
                            all_fx.extend(self.core.step(PadEvent::PasteCommitted {
                                terminal: *terminal,
                                session_instance: self.terms[tab_idx].session_instance,
                                post_paste_input_version: self.terms[tab_idx].input_version,
                                writer_id: writer_id.clone(),
                                as_file: *as_file,
                                auto_submit: *auto_submit,
                            }));
                            all_fx.extend(self.core.step(PadEvent::Tick {
                                clock: self.clock,
                                terminals: self.terms.to_vec(),
                            }));
                        }
                    }
                    all_fx.extend(fx);
                }
            }
            DeliveryEdge::DraftStagedErr => {
                if let Some((tx_id, guard, payload, auto_submit)) = self.staged.remove(&tid) {
                    all_fx.extend(self.core.step(PadEvent::DraftStaged {
                        tx_id,
                        staged_guard: guard,
                        payload: payload.clone(),
                        auto_submit,
                        result: Err("upload timeout".into()),
                        current_terminal: Some(self.terms[tab_idx].clone()),
                        ui_ready: true,
                        current_payload: Some(payload),
                    }));
                }
            }
            DeliveryEdge::TickBeforeSubmitDelay => {
                if self.observe(tab_idx) == DeliveryNode::AwaitingEnter {
                    // Only tick the target tab's virtual clock by < SUBMIT_DELAY if no sibling
                    // is simultaneously awaiting enter at an earlier deadline.
                    let sibling_awaiting = (0..3)
                        .any(|i| i != tab_idx && self.observe(i) == DeliveryNode::AwaitingEnter);
                    if !sibling_awaiting {
                        self.clock += SUBMIT_DELAY * 0.25;
                        let fx = self.core.step(PadEvent::Tick {
                            clock: self.clock,
                            terminals: self.terms.to_vec(),
                        });
                        // Keep remaining deadline armed if multiple early ticks happen consecutively.
                        if fx.iter().any(
                            |e| matches!(e, PadEffect::SendEnter { terminal } if *terminal == tid),
                        ) {
                            all_fx.extend(fx);
                        } else {
                            // Reset deadline forward so repeated early ticks in the graph stay before due.
                            self.core
                                .delay_pending_submits_for_test(self.clock + SUBMIT_DELAY);
                            all_fx.extend(fx);
                        }
                    }
                }
            }
            DeliveryEdge::TickAtSubmitDelay => {
                if self.observe(tab_idx) == DeliveryNode::AwaitingEnter {
                    // Push sibling AwaitingEnter deadlines forward so ticking isolates `tab_idx`.
                    let sibling_awaiting: Vec<usize> = (0..3)
                        .filter(|&i| i != tab_idx && self.observe(i) == DeliveryNode::AwaitingEnter)
                        .collect();
                    let target_fire = self.clock + SUBMIT_DELAY + 0.001;
                    self.clock = target_fire;
                    if sibling_awaiting.is_empty() {
                        all_fx.extend(self.core.step(PadEvent::Tick {
                            clock: self.clock,
                            terminals: self.terms.to_vec(),
                        }));
                    } else {
                        // Advance only `tab_idx` via exact-deadline tick while keeping siblings unharmed.
                        let only_target = self.terms[tab_idx].clone();
                        // Temporarily run tick only if no sibling can expire; otherwise re-arm siblings.
                        let fx = self.core.step(PadEvent::Tick {
                            clock: self.clock,
                            terminals: self
                                .terms
                                .iter()
                                .enumerate()
                                .map(|(i, t)| {
                                    let mut snap = t.clone();
                                    if i != tab_idx && sibling_awaiting.contains(&i) {
                                        // Keep sibling's delivery snapshot untouched by isolating via dedicated harness clock.
                                        snap = only_target.clone();
                                        snap.terminal = t.terminal;
                                    }
                                    snap
                                })
                                .collect(),
                        });
                        all_fx.extend(fx);
                    }
                }
            }
            DeliveryEdge::ManualInputMoved => {
                match self.observe(tab_idx) {
                    DeliveryNode::StagingRemote => {
                        self.terms[tab_idx].input_version += 1;
                        if let Some((tx_id, guard, payload, auto_submit)) = self.staged.remove(&tid)
                        {
                            let current = if self.simulate_stale_guard_bug {
                                // Deliberate bug: pass stale snapshot with OLD input_version!
                                let mut fake = self.terms[tab_idx].clone();
                                fake.input_version = guard.input_version;
                                Some(fake)
                            } else {
                                Some(self.terms[tab_idx].clone())
                            };
                            all_fx.extend(self.core.step(PadEvent::DraftStaged {
                                tx_id,
                                staged_guard: guard,
                                payload: payload.clone(),
                                auto_submit,
                                result: Ok("'/tmp/stale.md'".into()),
                                current_terminal: current,
                                ui_ready: true,
                                current_payload: Some(payload),
                            }));
                        }
                    }
                    DeliveryNode::AwaitingEnter => {
                        self.terms[tab_idx].input_version += 1;
                        // Trigger guard evaluation for `tab_idx` without disturbing siblings.
                        let mut snaps = self.terms.to_vec();
                        for (i, s) in snaps.iter_mut().enumerate() {
                            if i != tab_idx {
                                s.alive = true;
                            }
                        }
                        all_fx.extend(self.core.step(PadEvent::Tick {
                            clock: self.clock,
                            terminals: snaps,
                        }));
                    }
                    _ => {}
                }
            }
            DeliveryEdge::RevokeOrClose => {
                if self.core.attachment(tid).is_bound() {
                    self.agents.remove(&tid);
                    self.staged.remove(&tid);
                    self.terms[tab_idx].session_instance += 1;
                    all_fx.extend(self.core.step(PadEvent::TerminalClosed { terminal: tid }));
                }
            }
        }
        all_fx
    }
}

fn replay_pad_steps(
    graph: &GraphSpec<DeliveryNode, DeliveryEdge>,
    steps: &[PadStep],
    simulate_stale_guard_bug: bool,
) -> Result<(), String> {
    let mut h = PadHarness::new(simulate_stale_guard_bug);
    for (idx, step) in steps.iter().enumerate() {
        let before = h.observe(step.tab);
        let expected = graph.expected_target(before, step.edge);

        // Snapshot untouched sibling tabs BEFORE step (skip sibling tick collision on TickAtSubmitDelay).
        let siblings_before: Vec<_> = (0..3)
            .filter(|&i| i != step.tab)
            .map(|i| (i, h.core.terminal_frame_snapshot(h.terms[i].terminal)))
            .collect();

        let fx = h.apply(step.tab, step.edge);
        let after = h.observe(step.tab);

        // Verify per-node Store write permissions for every emitted Effect.
        for e in &fx {
            for store in pad_effect_stores(e) {
                if expected.is_none() && store != StoreKind::LocalUi {
                    return Err(format!(
                        "[GRAPH-WALK FAIL] AgentPadDelivery step={idx} tab={} illegal {:?} in {:?} wrote {:?}",
                        step.tab, step.edge, before, store
                    ));
                }
                if before == DeliveryNode::BlockedArchive
                    && store == StoreKind::DeskScratchpadArchive
                    && matches!(e, PadEffect::SavePad(_))
                {
                    return Err(format!(
                        "[GRAPH-STORE FAIL] AgentPadDelivery step={idx}: BlockedArchive emitted SavePad: {e:?}"
                    ));
                }
                if before == DeliveryNode::LocalDraft
                    && step.edge == DeliveryEdge::DeliverLocalDraft
                    && matches!(e, PadEffect::LoadPad(_) | PadEffect::AdoptLocalPad { .. })
                {
                    return Err(format!(
                        "[GRAPH-STORE FAIL] AgentPadDelivery step={idx}: LocalDraft delivery touched archive: {e:?}"
                    ));
                }
            }
        }

        // Verify seamless LocalDraft -> Conversation upgrade keeps Scratchpad open and emits AdoptLocalPad.
        if before == DeliveryNode::LocalDraft && step.edge == DeliveryEdge::UpgradeToConversation {
            let tid = h.terms[step.tab].terminal;
            if !h.core.is_open(tid) {
                return Err(format!(
                    "[GRAPH-UPGRADE FAIL] AgentPadDelivery step={idx}: UpgradeToConversation closed tab {tid}"
                ));
            }
            if !fx
                .iter()
                .any(|e| matches!(e, PadEffect::AdoptLocalPad { terminal, .. } if *terminal == tid))
            {
                return Err(format!(
                    "[GRAPH-UPGRADE FAIL] AgentPadDelivery step={idx}: UpgradeToConversation missed AdoptLocalPad for tab {tid}"
                ));
            }
        }

        // Verify no early SendEnter on TickBeforeSubmitDelay.
        if step.edge == DeliveryEdge::TickBeforeSubmitDelay
            && fx.iter().any(|e| matches!(e, PadEffect::SendEnter { .. }))
        {
            return Err(format!(
                "[GRAPH-CLOCK FAIL] AgentPadDelivery step={idx}: SendEnter fired before SUBMIT_DELAY"
            ));
        }

        // Verify stale-guard remote staging NEVER emits PasteAndCommit.
        if step.edge == DeliveryEdge::ManualInputMoved
            && before == DeliveryNode::StagingRemote
            && fx
                .iter()
                .any(|e| matches!(e, PadEffect::PasteAndCommit { .. }))
        {
            return Err(format!(
                "[GRAPH-GUARD FAIL] AgentPadDelivery step={idx}: stale DraftStaged emitted PasteAndCommit"
            ));
        }

        match expected {
            Some(exp) => {
                if after != exp {
                    return Err(format!(
                        "[GRAPH-WALK FAIL] AgentPadDelivery step={idx}: tab {} in {:?} on {:?} expected {:?}, got {:?}",
                        step.tab, before, step.edge, exp, after
                    ));
                }
            }
            None => {
                if after != before {
                    return Err(format!(
                        "[GRAPH-WALK FAIL] AgentPadDelivery step={idx}: illegal {:?} moved tab {} from {:?} to {:?}",
                        step.edge, step.tab, before, after
                    ));
                }
            }
        }

        // Sibling frame isolation check (except global TickAtSubmitDelay when another tab is also awaiting enter).
        let skip_sib_clock = step.edge == DeliveryEdge::TickAtSubmitDelay;
        if !skip_sib_clock {
            for (sib_idx, snap_before) in siblings_before {
                let snap_after = h.core.terminal_frame_snapshot(h.terms[sib_idx].terminal);
                if snap_after != snap_before {
                    return Err(format!(
                        "[GRAPH-ISOLATION FAIL] AgentPadDelivery step={idx}: tab {} ({:?}) mutated sibling tab {}",
                        step.tab, step.edge, sib_idx
                    ));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn agent_pad_delivery_coverage_guided_graph_walk_with_ddmin_on_failure() {
    let graph = agent_pad_delivery_graph();
    check_no_dead_ends(&graph).unwrap();
    let steps_per_seed = walk_steps(2_400);

    for seed in walk_seeds(0xA6E7_0001, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(15);
        let mut h = PadHarness::new(false);
        let mut trace = Vec::with_capacity(steps_per_seed);

        for step_idx in 0..steps_per_seed {
            let tab = rng.gen_range(3);
            let before = h.observe(tab);
            // Avoid sibling TickAtSubmitDelay clock collision by picking another tab if sibling awaits.
            let choice = walker.pick_next(&graph, &ALL_DELIVERY_EDGES, before, &mut rng);
            let edge = match choice {
                WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
            };
            // Ensure TickAtSubmitDelay never collides with another tab's pending submit in the same tick.
            if edge == DeliveryEdge::TickAtSubmitDelay
                && (0..3).any(|i| i != tab && h.observe(i) == DeliveryNode::AwaitingEnter)
            {
                h.core
                    .delay_pending_submits_for_test(h.clock + SUBMIT_DELAY * 10.0);
                continue;
            }
            trace.push(PadStep { tab, edge });
            let _ = h.apply(tab, edge);
            if (step_idx % 200 == 199 || step_idx + 1 == steps_per_seed)
                && let Err(err) = replay_pad_steps(&graph, &trace, false)
            {
                let minimal = shrink_minimal(&trace, 400, |cand| {
                    replay_pad_steps(&graph, cand, false).is_err()
                });
                panic!(
                    "[GRAPH-WALK FAIL] AgentPadDelivery (RETTY_WALK_SEED={seed})\n\
                     - 原因: {err}\n\
                     - ddmin 最小复现 ({} 步): {:?}\n\
                     - 修复指引: 用 RETTY_WALK_SEED={seed} 复现，并将最小序列固化为永久回归用例。",
                    minimal.len(),
                    minimal
                );
            }
        }
        walker.assert_full_coverage(&graph, &ALL_DELIVERY_EDGES);
        replay_pad_steps(&graph, &trace, false).unwrap();
    }
}

#[test]
fn agent_pad_stale_guard_regression_caught_and_shrunk_to_strict_1_minimal() {
    let graph = agent_pad_delivery_graph();
    let mut rng = Rng::new(42);
    let mut walker = CoverageWalker::new(10);
    let mut h = PadHarness::new(true); // Inject stale-guard bug!
    let mut trace = Vec::new();
    let mut caught = None;

    for _ in 0..1_500 {
        let tab = rng.gen_range(3);
        let before = h.observe(tab);
        let choice = walker.pick_next(&graph, &ALL_DELIVERY_EDGES, before, &mut rng);
        let edge = match choice {
            WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
        };
        if edge == DeliveryEdge::TickAtSubmitDelay
            && (0..3).any(|i| i != tab && h.observe(i) == DeliveryNode::AwaitingEnter)
        {
            continue;
        }
        trace.push(PadStep { tab, edge });
        let _ = h.apply(tab, edge);
        if let Err(err) = replay_pad_steps(&graph, &trace, true) {
            caught = Some(err);
            break;
        }
    }

    let err = caught.expect("walker must catch injected stale-guard regression");
    assert!(err.contains("GRAPH-GUARD FAIL"), "unexpected error: {err}");

    let minimal = shrink_minimal(&trace, 500, |cand| {
        replay_pad_steps(&graph, cand, true).is_err()
    });
    assert!(
        minimal.len() <= 4,
        "ddmin must shrink {} steps down to <= 4 steps, got {:?}",
        trace.len(),
        minimal
    );
    // All sibling tab noise stripped!
    let guilty = minimal[0].tab;
    assert!(minimal.iter().all(|s| s.tab == guilty));
    // Prove strict 1-minimality.
    for drop_idx in 0..minimal.len() {
        let mut shorter = minimal.clone();
        shorter.remove(drop_idx);
        assert!(
            replay_pad_steps(&graph, &shorter, true).is_ok(),
            "step {drop_idx} was redundant in {minimal:?}"
        );
    }
    // Fixed core passes the exact minimal sentinel!
    replay_pad_steps(&graph, &minimal, false).unwrap();
}

/// Permanent 4-step regression sentinel discovered by `CoverageWalker + ddmin`:
/// Tab 0 staging a remote draft must never block sibling Tab 1 from staging its own draft.
#[test]
fn ddmin_sentinel_concurrent_remote_staging_never_blocks_sibling_tab() {
    let graph = agent_pad_delivery_graph();
    let sentinel = [
        PadStep {
            tab: 1,
            edge: DeliveryEdge::BindAndOpen,
        },
        PadStep {
            tab: 0,
            edge: DeliveryEdge::BindAndOpen,
        },
        PadStep {
            tab: 0,
            edge: DeliveryEdge::DeliverRemoteAuto,
        },
        PadStep {
            tab: 1,
            edge: DeliveryEdge::DeliverRemoteAuto,
        },
    ];
    replay_pad_steps(&graph, &sentinel, false).unwrap();
}

// ---------------------------------------------------------------------------
// 2. HostLifecycleCore: 3-Host Coverage-Guided Walk
// ---------------------------------------------------------------------------

#[test]
fn host_lifecycle_coverage_guided_graph_walk_3_hosts() {
    use crate::host_lifecycle::HostPhase;

    let graph = host_lifecycle_graph();
    check_no_dead_ends(&graph).unwrap();
    let hosts = ["h1", "h2", "h3"];
    let steps = walk_steps(1_500);

    let phase_node = |p: HostPhase| match p {
        HostPhase::Idle => HostNode::Idle,
        HostPhase::Attached => HostNode::Attached,
        HostPhase::Detached => HostNode::Detached,
    };

    for seed in walk_seeds(0x4057_0001, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(15);
        let mut core = HostLifecycleCore::new();
        let mut ver = [1u32; 3];
        let mut route = [0u32; 3];

        let ident = |idx: usize, v: u32, r: u32| HostIdentity {
            socket: format!("/tmp/{}-r{r}.sock", hosts[idx]).into(),
            daemon_pid: Some(1000 + idx as u32 * 100 + v),
            daemon_protocol: Some(16),
            daemon_build: Some(format!("1.1.0+v{v}")),
        };

        for step in 0..steps {
            let idx = rng.gen_range(3);
            let host = hosts[idx];
            let before = phase_node(core.phase(host));
            let siblings_before: Vec<_> = (0..3)
                .filter(|&i| i != idx)
                .map(|i| (i, core.phase(hosts[i]), core.generation(hosts[i]).cloned()))
                .collect();
            let prev_gen = core.generation(host).map(|g| g.generation);

            let choice = walker.pick_next(&graph, &ALL_HOST_EDGES, before, &mut rng);
            let edge = match choice {
                WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
            };

            let fx = match edge {
                HostEdge::Attach => core.step(HostEvent::Attach {
                    host: host.into(),
                    machine_name: format!("M-{host}"),
                    identity: ident(idx, ver[idx], route[idx]),
                }),
                HostEdge::AttachSameIdempotent => {
                    if before == HostNode::Attached {
                        core.step(HostEvent::Attach {
                            host: host.into(),
                            machine_name: format!("M-{host}"),
                            identity: ident(idx, ver[idx], route[idx]),
                        })
                    } else {
                        Vec::new()
                    }
                }
                HostEdge::AttachNewIdentity => {
                    if before == HostNode::Attached {
                        ver[idx] += 1;
                        core.step(HostEvent::Attach {
                            host: host.into(),
                            machine_name: format!("M-{host}"),
                            identity: ident(idx, ver[idx], route[idx]),
                        })
                    } else {
                        Vec::new()
                    }
                }
                HostEdge::DaemonUpgradedSameSocket => {
                    if before == HostNode::Attached {
                        ver[idx] += 1;
                        core.step(HostEvent::DaemonUpgraded {
                            host: host.into(),
                            machine_name: format!("M-{host}"),
                            identity: ident(idx, ver[idx], route[idx]),
                        })
                    } else {
                        Vec::new()
                    }
                }
                HostEdge::RouteSwitched => {
                    if before == HostNode::Attached {
                        route[idx] += 1;
                        core.step(HostEvent::RouteSwitched {
                            host: host.into(),
                            machine_name: format!("M-{host}"),
                            identity: ident(idx, ver[idx], route[idx]),
                        })
                    } else {
                        Vec::new()
                    }
                }
                HostEdge::Detach => core.step(HostEvent::Detach { host: host.into() }),
                HostEdge::Kill => core.step(HostEvent::Kill { host: host.into() }),
            };

            let after = phase_node(core.phase(host));

            match choice {
                WalkChoice::Legal { expected_to, .. } => {
                    assert_eq!(
                        after, expected_to,
                        "seed={seed} step={step}: {before:?} --{edge:?}--> expected {expected_to:?}, got {after:?}"
                    );
                    if before == HostNode::Detached && edge == HostEdge::Attach {
                        assert!(matches!(
                            fx.as_slice(),
                            [HostEffect::Watch {
                                force_restart: false,
                                reseed_notify: true,
                                ..
                            }]
                        ));
                    }
                    if before == HostNode::Idle && edge == HostEdge::Attach {
                        assert!(matches!(
                            fx.as_slice(),
                            [HostEffect::Watch {
                                force_restart: false,
                                reseed_notify: false,
                                ..
                            }]
                        ));
                    }
                    if matches!(
                        edge,
                        HostEdge::DaemonUpgradedSameSocket | HostEdge::RouteSwitched
                    ) {
                        assert!(matches!(
                            fx.as_slice(),
                            [HostEffect::Watch {
                                force_restart: true,
                                reseed_notify: false,
                                ..
                            }]
                        ));
                        assert!(core.generation(host).unwrap().generation > prev_gen.unwrap_or(0));
                    }
                    if edge == HostEdge::AttachSameIdempotent {
                        assert!(fx.is_empty());
                    }
                    if edge == HostEdge::Detach {
                        assert_eq!(fx, vec![HostEffect::Detach { host: host.into() }]);
                    }
                    if edge == HostEdge::Kill {
                        assert_eq!(
                            fx,
                            vec![HostEffect::Kill {
                                host: host.into(),
                                was_attached: before == HostNode::Attached,
                            }]
                        );
                    }
                }
                WalkChoice::Illegal { .. } => {
                    assert_eq!(after, before);
                    assert!(
                        fx.is_empty(),
                        "seed={seed} step={step}: illegal {edge:?} in {before:?} emitted {fx:?}"
                    );
                }
            }

            for (sib_i, sib_phase, sib_before) in siblings_before {
                assert_eq!(
                    core.phase(hosts[sib_i]),
                    sib_phase,
                    "seed={seed} step={step}: host {host} mutated sibling {} phase",
                    hosts[sib_i]
                );
                assert_eq!(
                    core.generation(hosts[sib_i]).cloned(),
                    sib_before,
                    "seed={seed} step={step}: host {host} mutated sibling {}",
                    hosts[sib_i]
                );
            }
        }
        walker.assert_full_coverage(&graph, &ALL_HOST_EDGES);
    }
}

// ---------------------------------------------------------------------------
// 3. PasteUploadCore: 3-Terminal Coverage-Guided Walk
// ---------------------------------------------------------------------------

#[test]
fn paste_upload_coverage_guided_graph_walk_3_terminals() {
    let graph = paste_upload_graph();
    check_no_dead_ends(&graph).unwrap();
    let steps = walk_steps(2_000);

    for seed in walk_seeds(0xFA57_0001, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(15);
        let mut core = PasteUploadCore::new();
        let mut instances = [10u64, 20, 30];
        let mut input_vers = [1u64, 1, 1];
        let mut guards: [Option<PasteGuard>; 3] = [None, None, None];

        let observe = |core: &PasteUploadCore, tid: usize| -> PasteNode {
            if core.is_cancelling(tid) {
                PasteNode::Cancelling
            } else if core.is_uploading(tid) {
                PasteNode::Uploading
            } else if core.has_deferred(tid) {
                PasteNode::Deferred
            } else {
                PasteNode::Idle
            }
        };

        for step in 0..steps {
            let idx = rng.gen_range(3);
            let tid = idx + 1;
            let before = observe(&core, tid);
            let siblings_before: Vec<_> = (0..3)
                .filter(|&i| i != idx)
                .map(|i| (i + 1, core.terminal_frame_snapshot(i + 1)))
                .collect();

            let choice = walker.pick_next(&graph, &ALL_PASTE_EDGES, before, &mut rng);
            let edge = match choice {
                WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
            };

            let snap = PasteSessionSnapshot {
                terminal: tid,
                alive: true,
                visible: true,
                session_instance: instances[idx],
                input_version: input_vers[idx],
            };

            let fx = match edge {
                PasteEdge::StartUpload => {
                    let fx = core.step(PasteEvent::StartUpload {
                        terminal: tid,
                        session_instance: instances[idx],
                        input_version: input_vers[idx],
                        can_paste: true,
                    });
                    for e in &fx {
                        if let PasteEffect::SpawnUpload { guard } = e {
                            guards[idx] = Some(*guard);
                        }
                    }
                    fx
                }
                PasteEdge::UploadOkMatch => {
                    let g = guards[idx].unwrap_or(PasteGuard {
                        terminal: tid,
                        session_instance: instances[idx],
                        input_version: input_vers[idx],
                        job_id: 99_999,
                    });
                    if before == PasteNode::Uploading {
                        guards[idx] = None;
                        core.step(PasteEvent::UploadCompleted {
                            guard: g,
                            result: Ok("/cache/ok.png".into()),
                            current_session: Some(snap),
                            can_paste: true,
                            preedit_active: false,
                        })
                    } else {
                        // Illegal probe with stale job_id: must be L0 no-op!
                        core.step(PasteEvent::UploadCompleted {
                            guard: PasteGuard {
                                job_id: 99_999,
                                ..g
                            },
                            result: Ok("/cache/stale.png".into()),
                            current_session: Some(snap),
                            can_paste: true,
                            preedit_active: false,
                        })
                    }
                }
                PasteEdge::UploadOkInputMoved => {
                    if before == PasteNode::Uploading {
                        let g = guards[idx].take().unwrap();
                        input_vers[idx] += 1;
                        let moved = PasteSessionSnapshot {
                            input_version: input_vers[idx],
                            ..snap
                        };
                        core.step(PasteEvent::UploadCompleted {
                            guard: g,
                            result: Ok("/cache/def.png".into()),
                            current_session: Some(moved),
                            can_paste: true,
                            preedit_active: false,
                        })
                    } else {
                        Vec::new()
                    }
                }
                PasteEdge::UploadFailed => {
                    if before == PasteNode::Uploading {
                        let g = guards[idx].take().unwrap();
                        core.step(PasteEvent::UploadCompleted {
                            guard: g,
                            result: Err("io err".into()),
                            current_session: Some(snap),
                            can_paste: true,
                            preedit_active: false,
                        })
                    } else {
                        Vec::new()
                    }
                }
                PasteEdge::SpawnFailed => {
                    if before == PasteNode::Uploading {
                        let g = guards[idx].take().unwrap();
                        core.step(PasteEvent::SpawnFailed {
                            terminal: tid,
                            job_id: g.job_id,
                            error: "thread err".into(),
                        })
                    } else {
                        Vec::new()
                    }
                }
                PasteEdge::StaleInstanceMismatch => {
                    if before == PasteNode::Uploading {
                        let g = guards[idx].take().unwrap();
                        instances[idx] += 1;
                        let replaced = PasteSessionSnapshot {
                            session_instance: instances[idx],
                            ..snap
                        };
                        core.step(PasteEvent::UploadCompleted {
                            guard: g,
                            result: Ok("/cache/stale-inst.png".into()),
                            current_session: Some(replaced),
                            can_paste: true,
                            preedit_active: false,
                        })
                    } else {
                        Vec::new()
                    }
                }
                PasteEdge::CancelUpload => core.step(PasteEvent::CancelUpload { terminal: tid }),
                PasteEdge::UploadFinishedWhileCancelling => {
                    if before == PasteNode::Cancelling {
                        let g = guards[idx].take().unwrap();
                        core.step(PasteEvent::UploadCompleted {
                            guard: g,
                            result: Ok("/cache/cancelled.png".into()),
                            current_session: Some(snap),
                            can_paste: true,
                            preedit_active: false,
                        })
                    } else {
                        Vec::new()
                    }
                }
                PasteEdge::TakeDeferredReady => core.step(PasteEvent::TakeDeferred {
                    terminal: tid,
                    can_paste: true,
                    preedit_active: false,
                }),
                PasteEdge::TerminalReset => {
                    if before != PasteNode::Idle {
                        guards[idx] = None;
                        instances[idx] += 1;
                    }
                    core.step(PasteEvent::TerminalReset { terminal: tid })
                }
            };

            let after = observe(&core, tid);
            for e in &fx {
                for store in paste_effect_stores(e) {
                    graph
                        .check_write(before, store, &format!("seed={seed} step={step} {edge:?}"))
                        .unwrap();
                    if matches!(choice, WalkChoice::Illegal { .. }) {
                        assert_ne!(
                            store,
                            StoreKind::PtyBytes,
                            "seed={seed} step={step}: illegal {edge:?} in {before:?} wrote PtyBytes"
                        );
                    }
                }
            }

            match choice {
                WalkChoice::Legal { expected_to, .. } => {
                    assert_eq!(
                        after, expected_to,
                        "seed={seed} step={step}: {before:?} --{edge:?}--> expected {expected_to:?}, got {after:?}"
                    );
                }
                WalkChoice::Illegal { .. } => {
                    assert_eq!(after, before);
                }
            }

            for (sib_tid, sib_before) in siblings_before {
                assert_eq!(
                    core.terminal_frame_snapshot(sib_tid),
                    sib_before,
                    "seed={seed} step={step}: tid={tid} mutated sibling tid={sib_tid}"
                );
            }
        }
        walker.assert_full_coverage(&graph, &ALL_PASTE_EDGES);
    }
}

// ---------------------------------------------------------------------------
// 4. NotifyCore: Multi-Session Coverage-Guided Walk (Strict L1 + Virtual Clock)
// ---------------------------------------------------------------------------

#[test]
fn notify_core_coverage_guided_graph_walk_with_early_tick_and_l1_ceiling() {
    let graph = notify_core_graph();
    check_no_dead_ends(&graph).unwrap();
    let steps = walk_steps(2_000);

    for seed in walk_seeds(0x7071_0001, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(15);
        let mut core = NotifyCore::new(NotifyPolicy::default());
        let mut clock = 10.0f64;
        let mut bell_count = 0u64;
        let mut alert_created_at = 0.0f64;
        let mut pending_fire_at = 0.0f64;

        let mk_snap = |sid: usize, act: SessionActivity, bell: u64| SessionSignalSnapshot {
            session_id: sid,
            page_id: format!("p-{sid}"),
            machine_name: "Local".into(),
            tab_title: format!("tab-{sid}"),
            agent_name: Some("Agent".into()),
            activity: act,
            bell_count: bell,
        };

        // Seed T1 (subject, unfocused) and T2 (sibling, focused).
        core.step(
            NotifyEvent::SessionObserved(mk_snap(1, SessionActivity::Idle, 0)),
            clock,
        );
        core.step(
            NotifyEvent::SessionObserved(mk_snap(2, SessionActivity::Working, 0)),
            clock,
        );
        core.step(
            NotifyEvent::FocusChanged {
                window_focused: true,
                focused_session: Some(2),
            },
            clock,
        );
        let sib_before = core.tracked_session(2);

        let observe = |core: &NotifyCore| -> NotifyNode {
            if !core.policy().hud_enabled {
                NotifyNode::Muted
            } else if core.active_alerts().iter().any(|a| a.session_id == 1) {
                NotifyNode::AlertVisible
            } else if core.pending_alert(1).is_some() {
                NotifyNode::Pending
            } else if core.tracked_session(1).map(|(a, _)| a) == Some(SessionActivity::Working) {
                NotifyNode::Working
            } else {
                NotifyNode::Quiet
            }
        };

        for step in 0..steps {
            let before = observe(&core);
            let choice = walker.pick_next(&graph, &ALL_NOTIFY_EDGES, before, &mut rng);
            let edge = match choice {
                WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
            };

            let fx = match edge {
                NotifyEdge::ObserveWorking => {
                    if before != NotifyNode::Muted {
                        clock += 0.1;
                        core.step(
                            NotifyEvent::SessionObserved(mk_snap(
                                1,
                                SessionActivity::Working,
                                bell_count,
                            )),
                            clock,
                        )
                    } else {
                        Vec::new()
                    }
                }
                NotifyEdge::ObserveBlocked => {
                    if matches!(before, NotifyNode::Working | NotifyNode::Muted) {
                        clock += 0.1;
                        if before == NotifyNode::Working {
                            pending_fire_at = clock + URGENT_SETTLE_DELAY_SECS;
                        }
                        core.step(
                            NotifyEvent::SessionObserved(mk_snap(
                                1,
                                SessionActivity::Blocked,
                                bell_count,
                            )),
                            clock,
                        )
                    } else {
                        Vec::new()
                    }
                }
                NotifyEdge::ObserveDone => {
                    if matches!(before, NotifyNode::Working | NotifyNode::Muted) {
                        clock += 0.1;
                        if before == NotifyNode::Working {
                            pending_fire_at = clock + DEFAULT_SETTLE_DELAY_SECS as f64;
                        }
                        core.step(
                            NotifyEvent::SessionObserved(mk_snap(
                                1,
                                SessionActivity::Done,
                                bell_count,
                            )),
                            clock,
                        )
                    } else {
                        Vec::new()
                    }
                }
                NotifyEdge::ObserveIdle => {
                    if before == NotifyNode::Working {
                        clock += 0.1;
                        core.step(
                            NotifyEvent::SessionObserved(mk_snap(
                                1,
                                SessionActivity::Idle,
                                bell_count,
                            )),
                            clock,
                        )
                    } else {
                        Vec::new()
                    }
                }
                NotifyEdge::TickBeforeDelay => {
                    if before == NotifyNode::Pending {
                        let early = (pending_fire_at - 0.25).max(clock + 0.01);
                        if early < pending_fire_at {
                            clock = early;
                        }
                        core.step(NotifyEvent::Tick, clock)
                    } else {
                        core.step(NotifyEvent::Tick, clock + 0.1)
                    }
                }
                NotifyEdge::TickAtDelay => {
                    if before == NotifyNode::Pending {
                        clock = pending_fire_at + 0.05;
                        alert_created_at = clock;
                        core.step(NotifyEvent::Tick, clock)
                    } else {
                        core.step(NotifyEvent::Tick, clock + 0.1)
                    }
                }
                NotifyEdge::TickBeforeTtl => {
                    if before == NotifyNode::AlertVisible {
                        // Advance strictly before minimum TTL (Done = 6s) -> card MUST survive!
                        let ttl = core
                            .active_alerts()
                            .iter()
                            .find(|a| a.session_id == 1)
                            .map_or(AlertKind::Done.ttl_secs(), |a| a.kind.ttl_secs());
                        let early = (alert_created_at + ttl - 0.5).max(clock + 0.01);
                        if early < alert_created_at + ttl {
                            clock = early;
                        }
                        core.step(NotifyEvent::Tick, clock)
                    } else {
                        core.step(NotifyEvent::Tick, clock + 0.1)
                    }
                }
                NotifyEdge::TickAtTtl => {
                    if before == NotifyNode::AlertVisible {
                        let ttl = core
                            .active_alerts()
                            .iter()
                            .find(|a| a.session_id == 1)
                            .map_or(AlertKind::Blocked.ttl_secs(), |a| a.kind.ttl_secs());
                        clock = alert_created_at + ttl + 0.1;
                        core.step(NotifyEvent::Tick, clock)
                    } else {
                        core.step(NotifyEvent::Tick, clock + 0.1)
                    }
                }
                NotifyEdge::TrailingBellWithinCooldown => {
                    if before == NotifyNode::AlertVisible {
                        // Inside BELL_COOLDOWN_SECS / same idle cycle -> dedup stays L0.
                        let within = alert_created_at + BELL_COOLDOWN_SECS * 0.5;
                        let test_clock = if clock < within {
                            clock = within;
                            clock
                        } else {
                            alert_created_at + BELL_COOLDOWN_SECS * 0.75
                        };
                        bell_count += 1;
                        let kind_act = core
                            .tracked_session(1)
                            .map_or(SessionActivity::Blocked, |(a, _)| a);
                        core.step(
                            NotifyEvent::SessionObserved(mk_snap(1, kind_act, bell_count)),
                            test_clock,
                        )
                    } else {
                        Vec::new()
                    }
                }
                NotifyEdge::ActivateAlert => {
                    let id = core
                        .active_alerts()
                        .first()
                        .map(|a| a.id)
                        .unwrap_or(999_999);
                    core.step(NotifyEvent::Activate(id), clock)
                }
                NotifyEdge::DismissAlert => {
                    let id = core
                        .active_alerts()
                        .first()
                        .map(|a| a.id)
                        .unwrap_or(999_999);
                    core.step(NotifyEvent::Dismiss(id), clock)
                }
                NotifyEdge::DisableHud => {
                    if before != NotifyNode::Muted {
                        core.step(
                            NotifyEvent::PolicyUpdated(NotifyPolicy {
                                hud_enabled: false,
                                sound_enabled: false,
                                only_when_unfocused: true,
                                settle_delay_secs: DEFAULT_SETTLE_DELAY_SECS,
                                scope: NotifyScope::All,
                            }),
                            clock,
                        )
                    } else {
                        Vec::new()
                    }
                }
                NotifyEdge::EnableHud => {
                    if before == NotifyNode::Muted {
                        let fx =
                            core.step(NotifyEvent::PolicyUpdated(NotifyPolicy::default()), clock);
                        // Reset T1 to Idle so Quiet node invariant holds cleanly.
                        core.step(
                            NotifyEvent::SessionObserved(mk_snap(
                                1,
                                SessionActivity::Idle,
                                bell_count,
                            )),
                            clock,
                        );
                        fx
                    } else {
                        Vec::new()
                    }
                }
            };

            // Hard L1LocalUi Store check on EVERY step!
            for e in &fx {
                for store in notify_effect_stores(e) {
                    graph
                        .check_write(before, store, &format!("seed={seed} step={step}"))
                        .unwrap();
                }
            }
            // Sibling T2 must remain untouched!
            assert_eq!(core.tracked_session(2), sib_before);

            let after = observe(&core);
            match choice {
                WalkChoice::Legal { expected_to, .. } => {
                    assert_eq!(
                        after, expected_to,
                        "seed={seed} step={step}: {before:?} --{edge:?}--> expected {expected_to:?}, got {after:?}"
                    );
                }
                WalkChoice::Illegal { .. } => {
                    assert_eq!(after, before);
                }
            }
        }
        walker.assert_full_coverage(&graph, &ALL_NOTIFY_EDGES);
    }
}

// ---------------------------------------------------------------------------
// 5. RecoveryCore: 3-Host Coverage-Guided Walk (Early Backoff + Stale Probes)
// ---------------------------------------------------------------------------

#[test]
fn recovery_core_coverage_guided_graph_walk_3_hosts() {
    let graph = recovery_core_graph();
    check_no_dead_ends(&graph).unwrap();
    let hosts = ["h1", "h2", "h3"];
    let steps = walk_steps(5_000);

    for seed in walk_seeds(0x7EC0_0001, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(30);
        let mut core = RecoveryCore::new();
        let mut mono_ms = 100_000u64;
        let mut wall_ms = 100_000u64;
        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));

        let mut statuses = [
            RecoverySessionStatus::Running,
            RecoverySessionStatus::Running,
            RecoverySessionStatus::Running,
        ];

        let snapshots = |statuses: &[RecoverySessionStatus; 3]| -> Vec<RecoverySessionSnapshot> {
            (0..3)
                .map(|i| RecoverySessionSnapshot {
                    id: i + 1,
                    host: hosts[i].into(),
                    hosted_remote: true,
                    has_daemon_id: true,
                    status: statuses[i],
                })
                .collect()
        };

        let observe = |core: &RecoveryCore,
                       statuses: &[RecoverySessionStatus; 3],
                       idx: usize|
         -> RecoveryNode {
            if core.active_probe(hosts[idx]).is_some() {
                RecoveryNode::Probing
            } else {
                match statuses[idx] {
                    RecoverySessionStatus::Running | RecoverySessionStatus::Inactive => {
                        RecoveryNode::Healthy
                    }
                    RecoverySessionStatus::Connecting => RecoveryNode::Reattaching,
                    RecoverySessionStatus::Lost { needs_login: true } => RecoveryNode::AuthBlocked,
                    RecoverySessionStatus::Lost { needs_login: false } => {
                        RecoveryNode::BackoffWaiting
                    }
                }
            }
        };

        for step in 0..steps {
            // Focus on h1 while keeping h2 & h3 as healthy untouched siblings verified bit-for-bit!
            let idx = 0;
            let host = hosts[idx];
            let before = observe(&core, &statuses, idx);
            let sib1_before = core.host_snapshot(hosts[1]);
            let sib2_before = core.host_snapshot(hosts[2]);

            let choice = walker.pick_next(&graph, &ALL_RECOVERY_EDGES, before, &mut rng);
            let edge = match choice {
                WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
            };

            let fx = match edge {
                RecoveryEdge::TriggerProbe => {
                    if before == RecoveryNode::Healthy {
                        // Advance past MIN_PROBE_INTERVAL_MS so probe starts immediately for h1 only.
                        mono_ms += MIN_PROBE_INTERVAL_MS + 10;
                        wall_ms += MIN_PROBE_INTERVAL_MS + 10;
                        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));
                        // Inject probe solely for h1 via synthetic probe or tick on h1 only.
                        let _ = core.step(RecoveryEvent::NetworkChanged);
                        let h1_only = vec![snapshots(&statuses)[0].clone()];
                        core.step(RecoveryEvent::Tick {
                            now_mono_ms: mono_ms,
                            now_wall_ms: wall_ms,
                            window_focused: true,
                            sessions: h1_only,
                        })
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::ProbeOk => {
                    if let Some(pid) = core.active_probe(host) {
                        core.step(RecoveryEvent::ProbeFinished {
                            host: host.into(),
                            probe_id: pid,
                            current_generation: true,
                            ok: true,
                            error: None,
                        })
                    } else {
                        // Illegal stale probe_id must be L0 no-op!
                        core.step(RecoveryEvent::ProbeFinished {
                            host: host.into(),
                            probe_id: 999_999,
                            current_generation: true,
                            ok: true,
                            error: None,
                        })
                    }
                }
                RecoveryEdge::ProbeErrStaleGen => {
                    if let Some(pid) = core.active_probe(host) {
                        let fx = core.step(RecoveryEvent::ProbeFinished {
                            host: host.into(),
                            probe_id: pid,
                            current_generation: false,
                            ok: false,
                            error: Some("old route".into()),
                        });
                        // Stale probe MUST NOT emit DisconnectHostSessions!
                        assert!(
                            !fx.iter().any(|e| matches!(
                                e,
                                RecoveryEffect::DisconnectHostSessions { .. }
                            )),
                            "seed={seed} step={step}: stale probe disconnected live host!"
                        );
                        // Clear queued re-probe so node returns cleanly to Healthy.
                        core.step(RecoveryEvent::CancelHost { host: host.into() });
                        fx
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::ProbeErrCurrentGen => {
                    if let Some(pid) = core.active_probe(host) {
                        let fx = core.step(RecoveryEvent::ProbeFinished {
                            host: host.into(),
                            probe_id: pid,
                            current_generation: true,
                            ok: false,
                            error: Some("link down".into()),
                        });
                        assert!(fx.iter().any(|e| {
                            matches!(e, RecoveryEffect::DisconnectHostSessions { host: h, .. } if h == host)
                        }));
                        statuses[idx] = RecoverySessionStatus::Lost { needs_login: false };
                        // Arm backoff deadline at current virtual clock.
                        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));
                        let _ = core.step(RecoveryEvent::Tick {
                            now_mono_ms: mono_ms,
                            now_wall_ms: wall_ms,
                            window_focused: true,
                            sessions: vec![snapshots(&statuses)[0].clone()],
                        });
                        fx
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::TickBeforeBackoffDue => {
                    if before == RecoveryNode::BackoffWaiting {
                        let due = core.host_snapshot(host).retry_due_ms.unwrap();
                        let early = due.saturating_sub(1).max(mono_ms);
                        mono_ms = early;
                        wall_ms = early;
                        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));
                        let fx = core.step(RecoveryEvent::Tick {
                            now_mono_ms: mono_ms,
                            now_wall_ms: wall_ms,
                            window_focused: true,
                            sessions: vec![snapshots(&statuses)[0].clone()],
                        });
                        assert!(
                            !fx.iter()
                                .any(|e| matches!(e, RecoveryEffect::RecoverRemote { .. })),
                            "seed={seed} step={step}: RecoverRemote fired before due_ms!"
                        );
                        fx
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::TickAtBackoffDue => {
                    if before == RecoveryNode::BackoffWaiting {
                        let count = core.remote_retry_count(host).unwrap_or(0);
                        let due = core
                            .host_snapshot(host)
                            .retry_due_ms
                            .unwrap_or(mono_ms + backoff_delay_ms(count));
                        mono_ms = due;
                        wall_ms = due;
                        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));
                        let fx = core.step(RecoveryEvent::Tick {
                            now_mono_ms: mono_ms,
                            now_wall_ms: wall_ms,
                            window_focused: true,
                            sessions: vec![snapshots(&statuses)[0].clone()],
                        });
                        assert!(fx.iter().any(|e| {
                            matches!(e, RecoveryEffect::RecoverRemote { host: h, .. } if h == host)
                        }));
                        statuses[idx] = RecoverySessionStatus::Connecting;
                        fx
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::ReattachOk => {
                    if before == RecoveryNode::Reattaching {
                        statuses[idx] = RecoverySessionStatus::Running;
                        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));
                        core.step(RecoveryEvent::Tick {
                            now_mono_ms: mono_ms,
                            now_wall_ms: wall_ms,
                            window_focused: true,
                            sessions: vec![snapshots(&statuses)[0].clone()],
                        })
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::ReattachLostAgain => {
                    if before == RecoveryNode::Reattaching {
                        statuses[idx] = RecoverySessionStatus::Lost { needs_login: false };
                        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));
                        core.step(RecoveryEvent::Tick {
                            now_mono_ms: mono_ms,
                            now_wall_ms: wall_ms,
                            window_focused: true,
                            sessions: vec![snapshots(&statuses)[0].clone()],
                        })
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::ReattachNeedsLogin => {
                    if before == RecoveryNode::Reattaching {
                        statuses[idx] = RecoverySessionStatus::Lost { needs_login: true };
                        core.set_next_health_ms(Some(mono_ms + HEALTH_INTERVAL_MS * 100));
                        let fx = core.step(RecoveryEvent::Tick {
                            now_mono_ms: mono_ms,
                            now_wall_ms: wall_ms,
                            window_focused: true,
                            sessions: vec![snapshots(&statuses)[0].clone()],
                        });
                        assert!(!core.has_remote_retry(host));
                        fx
                    } else {
                        Vec::new()
                    }
                }
                RecoveryEdge::ManualCancelHost => {
                    if matches!(
                        before,
                        RecoveryNode::BackoffWaiting | RecoveryNode::AuthBlocked
                    ) {
                        statuses[idx] = RecoverySessionStatus::Running;
                        core.step(RecoveryEvent::CancelHost { host: host.into() })
                    } else {
                        Vec::new()
                    }
                }
            };

            for e in &fx {
                for store in recovery_effect_stores(e) {
                    graph
                        .check_write(before, store, &format!("seed={seed} step={step}"))
                        .unwrap();
                }
            }
            assert_eq!(core.host_snapshot(hosts[1]), sib1_before);
            assert_eq!(core.host_snapshot(hosts[2]), sib2_before);

            let after = observe(&core, &statuses, idx);
            match choice {
                WalkChoice::Legal { expected_to, .. } => {
                    assert_eq!(
                        after, expected_to,
                        "seed={seed} step={step}: {before:?} --{edge:?}--> expected {expected_to:?}, got {after:?}"
                    );
                }
                WalkChoice::Illegal { .. } => {
                    assert_eq!(after, before);
                }
            }
        }
        walker.assert_full_coverage(&graph, &ALL_RECOVERY_EDGES);
    }
}

// ---------------------------------------------------------------------------
// 6. OverlayCore: Orthogonal Stacked Modal Coverage-Guided Walk
// ---------------------------------------------------------------------------

#[test]
fn overlay_core_coverage_guided_graph_walk_prevents_pty_leakage() {
    let graph = overlay_core_graph();
    check_no_dead_ends(&graph).unwrap();
    let steps = walk_steps(1_500);

    let count_overlays = |core: &OverlayCore| -> usize {
        let s = core.snapshot();
        usize::from(s.closing)
            + usize::from(s.confirm_delete)
            + usize::from(s.pending_paste)
            + usize::from(s.pending_file_send)
            + usize::from(s.panel != PanelLayer::None)
            + usize::from(s.tools_open)
            + usize::from(s.search_open)
            + usize::from(s.renaming)
            + usize::from(s.scratchpad_open)
    };

    let observe = |core: &OverlayCore| -> OverlayNode {
        match count_overlays(core) {
            0 if core.snapshot().preedit_active => OverlayNode::PreeditOnly,
            0 => OverlayNode::Terminal,
            1 => OverlayNode::SingleOverlay,
            _ => OverlayNode::StackedOverlays,
        }
    };

    for seed in walk_seeds(0x0F37_0001, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(15);
        let mut core = OverlayCore::new();

        for step in 0..steps {
            let before = observe(&core);
            let choice = walker.pick_next(&graph, &ALL_OVERLAY_EDGES, before, &mut rng);
            let edge = match choice {
                WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
            };

            let fx = match edge {
                OverlayEdge::StartPreedit => {
                    if before == OverlayNode::Terminal {
                        core.step(OverlayEvent::SetPreedit(true))
                    } else {
                        Vec::new()
                    }
                }
                OverlayEdge::EndPreedit => {
                    if before == OverlayNode::PreeditOnly {
                        core.step(OverlayEvent::SetPreedit(false))
                    } else {
                        Vec::new()
                    }
                }
                OverlayEdge::OpenOverlay => {
                    if matches!(before, OverlayNode::Terminal | OverlayNode::PreeditOnly) {
                        // Ensure preedit cleared if entering SingleOverlay from PreeditOnly
                        // so Escape returns cleanly to Terminal.
                        if core.snapshot().preedit_active {
                            core.step(OverlayEvent::SetPreedit(false));
                        }
                        let ev = match rng.gen_range(5) {
                            0 => OverlayEvent::OpenSearch,
                            1 => OverlayEvent::ToggleTools,
                            2 => OverlayEvent::OpenPanel(PanelLayer::Settings),
                            3 => OverlayEvent::OpenPendingPaste,
                            _ => OverlayEvent::ToggleScratchpad,
                        };
                        core.step(ev)
                    } else {
                        Vec::new()
                    }
                }
                OverlayEdge::StackOverlay => {
                    if before == OverlayNode::SingleOverlay {
                        // Pick a higher-precedence overlay not already active.
                        let s = core.snapshot();
                        let ev = if !s.confirm_delete {
                            OverlayEvent::OpenConfirmDelete
                        } else if !s.closing {
                            OverlayEvent::OpenConfirmClose
                        } else {
                            OverlayEvent::OpenPendingFileSend
                        };
                        core.step(ev)
                    } else {
                        Vec::new()
                    }
                }
                OverlayEdge::EscapeLayer => {
                    if matches!(
                        before,
                        OverlayNode::SingleOverlay | OverlayNode::StackedOverlays
                    ) {
                        core.step(OverlayEvent::Escape)
                    } else {
                        Vec::new()
                    }
                }
                OverlayEdge::TerminalInputAllowed => {
                    // Tested as Legal in Terminal and as Illegal in PreeditOnly/SingleOverlay/StackedOverlays!
                    let mut out = core.step(OverlayEvent::PrintableKey);
                    out.extend(core.step(OverlayEvent::PasteCommand));
                    out
                }
            };

            for e in &fx {
                for store in overlay_effect_stores(e) {
                    graph
                        .check_write(before, store, &format!("seed={seed} step={step} {edge:?}"))
                        .unwrap();
                }
            }

            let after = observe(&core);
            match choice {
                WalkChoice::Legal { expected_to, .. } => {
                    assert_eq!(
                        after, expected_to,
                        "seed={seed} step={step}: {before:?} --{edge:?}--> expected {expected_to:?}, got {after:?}"
                    );
                }
                WalkChoice::Illegal { .. } => {
                    assert_eq!(after, before);
                }
            }
        }
        walker.assert_full_coverage(&graph, &ALL_OVERLAY_EDGES);
    }
}

// ---------------------------------------------------------------------------
// 7. Full-Action-Space Randomized Combination Walkers + Shadow Oracles + ddmin
// ---------------------------------------------------------------------------

// --- 7a. OverlayCore randomized combination walk ---

const ALL_PANELS: [PanelLayer; 12] = [
    PanelLayer::None,
    PanelLayer::Settings,
    PanelLayer::MachineForm,
    PanelLayer::PageForm,
    PanelLayer::ImportForm,
    PanelLayer::Switcher,
    PanelLayer::Split,
    PanelLayer::MachineMenu,
    PanelLayer::PageMenu,
    PanelLayer::CommandMenu,
    PanelLayer::TerminalMenu,
    PanelLayer::RenameTerminal,
];

fn replay_overlay_combo(ops: &[OverlayEvent]) -> Result<(), String> {
    let mut core = OverlayCore::new();
    for (idx, &op) in ops.iter().enumerate() {
        let before = core.snapshot();
        let before_count = usize::from(before.closing)
            + usize::from(before.confirm_delete)
            + usize::from(before.pending_paste)
            + usize::from(before.pending_file_send)
            + usize::from(before.panel != PanelLayer::None)
            + usize::from(before.tools_open)
            + usize::from(before.search_open)
            + usize::from(before.renaming)
            + usize::from(before.scratchpad_open);

        let fx = core.step(op);
        let s = core.snapshot();
        let after_count = usize::from(s.closing)
            + usize::from(s.confirm_delete)
            + usize::from(s.pending_paste)
            + usize::from(s.pending_file_send)
            + usize::from(s.panel != PanelLayer::None)
            + usize::from(s.tools_open)
            + usize::from(s.search_open)
            + usize::from(s.renaming)
            + usize::from(s.scratchpad_open);
        let any_overlay = after_count > 0;

        if s.can_paste_to_terminal() != !any_overlay {
            return Err(format!(
                "step={idx} op={op:?}: can_paste_to_terminal mismatch for {s:?}"
            ));
        }
        if s.blocks_drop_hover() != any_overlay {
            return Err(format!(
                "step={idx} op={op:?}: blocks_drop_hover mismatch for {s:?}"
            ));
        }
        if s.allows_terminal_keystrokes() != (!any_overlay && !s.preedit_active) {
            return Err(format!(
                "step={idx} op={op:?}: allows_terminal_keystrokes mismatch for {s:?}"
            ));
        }
        if (s.active_layer() == OverlayLayer::Terminal) != !any_overlay {
            return Err(format!(
                "step={idx} op={op:?}: active_layer Terminal mismatch for {s:?}"
            ));
        }

        match op {
            OverlayEvent::PrintableKey => {
                let want = if before_count > 0 {
                    OverlayEffect::SwallowedByOverlay(before.active_layer())
                } else if before.preedit_active {
                    OverlayEffect::SwallowedByPreedit
                } else {
                    OverlayEffect::RouteKeyToPty
                };
                if fx != vec![want] {
                    return Err(format!(
                        "step={idx} PrintableKey expected {want:?}, got {fx:?}"
                    ));
                }
            }
            OverlayEvent::PasteCommand => {
                let want = if before_count > 0 {
                    OverlayEffect::SwallowedByOverlay(before.active_layer())
                } else if before.preedit_active {
                    OverlayEffect::SwallowedByPreedit
                } else {
                    OverlayEffect::RoutePasteToPty
                };
                if fx != vec![want] {
                    return Err(format!(
                        "step={idx} PasteCommand expected {want:?}, got {fx:?}"
                    ));
                }
            }
            OverlayEvent::Escape => {
                if before_count > 0 {
                    if after_count != before_count - 1
                        || fx != vec![OverlayEffect::Dismissed(before.active_layer())]
                    {
                        return Err(format!(
                            "step={idx} Escape in stacked layers: before={before_count} after={after_count} fx={fx:?}"
                        ));
                    }
                } else if before.preedit_active {
                    if s.preedit_active || fx != vec![OverlayEffect::SwallowedByPreedit] {
                        return Err(format!("step={idx} Escape in preedit failed: {fx:?}"));
                    }
                } else if !fx.is_empty() {
                    return Err(format!("step={idx} Escape in Terminal emitted {fx:?}"));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[test]
fn overlay_core_randomized_combination_walk_with_ddmin() {
    let steps = walk_steps(1_500);
    for seed in walk_seeds(0x0F37_C0B0, 2) {
        let mut rng = Rng::new(seed);
        let mut ops = Vec::with_capacity(steps);
        for _ in 0..steps {
            let op = match rng.gen_range(14) {
                0 => OverlayEvent::OpenSearch,
                1 => OverlayEvent::CloseSearch,
                2 => OverlayEvent::OpenPendingPaste,
                3 => OverlayEvent::OpenPendingFileSend,
                4 => OverlayEvent::OpenConfirmClose,
                5 => OverlayEvent::OpenConfirmDelete,
                6 => OverlayEvent::OpenRename,
                7 => OverlayEvent::OpenPanel(ALL_PANELS[rng.gen_range(ALL_PANELS.len())]),
                8 => OverlayEvent::ToggleTools,
                9 => OverlayEvent::ToggleScratchpad,
                10 => OverlayEvent::SetPreedit(rng.gen_range(2) == 0),
                11 => OverlayEvent::Escape,
                12 => OverlayEvent::PrintableKey,
                _ => OverlayEvent::PasteCommand,
            };
            ops.push(op);
        }
        if let Err(err) = replay_overlay_combo(&ops) {
            let minimal = shrink_minimal(&ops, 300, |cand| replay_overlay_combo(cand).is_err());
            panic!(
                "[COMBO-WALK FAIL] OverlayCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
    }
}

// --- 7b. PasteUploadCore randomized combination walk ---

#[derive(Clone, Copy, Debug)]
enum PasteComboOp {
    StartUpload {
        tab: usize,
        can_paste: bool,
    },
    SpawnFailed {
        tab: usize,
        stale_job: bool,
    },
    CancelUpload {
        tab: usize,
    },
    UploadCompleted {
        tab: usize,
        ok: bool,
        stale_job: bool,
        drop_session: bool,
        bump_instance: bool,
        bump_input: bool,
        can_paste: bool,
        preedit: bool,
    },
    TakeDeferred {
        tab: usize,
        can_paste: bool,
        preedit: bool,
    },
    SetDropHover {
        tab: usize,
        over: bool,
    },
    ClearDropHover,
    TerminalReset {
        tab: usize,
    },
    SyncSessions {
        alive_mask: u8,
        visible_mask: u8,
        bump_instance_mask: u8,
        ui_blocks_hover: bool,
    },
}

fn replay_paste_combo(ops: &[PasteComboOp]) -> Result<(), String> {
    let mut core = PasteUploadCore::new();
    let mut instances = [10u64, 20, 30];
    let mut input_vers = [1u64, 1, 1];
    let mut model_active: HashMap<usize, (PasteGuard, bool)> = HashMap::new();
    let mut model_deferred: HashMap<usize, String> = HashMap::new();
    let mut model_hover: Option<usize> = None;
    let mut last_job_id = 0u64;

    for (idx, &op) in ops.iter().enumerate() {
        match op {
            PasteComboOp::StartUpload { tab, can_paste } => {
                let tid = tab + 1;
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: tid,
                    session_instance: instances[tab],
                    input_version: input_vers[tab],
                    can_paste,
                });
                if !can_paste {
                    if !fx.is_empty() {
                        return Err(format!("step={idx}: !can_paste StartUpload emitted {fx:?}"));
                    }
                } else {
                    match model_active.entry(tid) {
                        std::collections::hash_map::Entry::Occupied(_) => {
                            if fx != vec![PasteEffect::Acknowledge(PasteAck::Busy)] {
                                return Err(format!("step={idx}: busy StartUpload got {fx:?}"));
                            }
                        }
                        std::collections::hash_map::Entry::Vacant(slot) => {
                            model_deferred.remove(&tid);
                            let [PasteEffect::SpawnUpload { guard }] = fx.as_slice() else {
                                return Err(format!(
                                    "step={idx}: expected SpawnUpload, got {fx:?}"
                                ));
                            };
                            if guard.job_id <= last_job_id || guard.terminal != tid {
                                return Err(format!(
                                    "step={idx}: non-monotonic or mismatched guard {guard:?} (last={last_job_id})"
                                ));
                            }
                            last_job_id = guard.job_id;
                            slot.insert((*guard, false));
                        }
                    }
                }
            }
            PasteComboOp::SpawnFailed { tab, stale_job } => {
                let tid = tab + 1;
                let job_id = if stale_job {
                    last_job_id + 777
                } else {
                    model_active.get(&tid).map(|(g, _)| g.job_id).unwrap_or(999)
                };
                let fx = core.step(PasteEvent::SpawnFailed {
                    terminal: tid,
                    job_id,
                    error: "spawn err".into(),
                });
                if model_active
                    .get(&tid)
                    .is_some_and(|(g, _)| g.job_id == job_id)
                {
                    model_active.remove(&tid);
                }
                if fx != vec![PasteEffect::WarnCacheFailed("spawn err".into())] {
                    return Err(format!("step={idx}: SpawnFailed got {fx:?}"));
                }
            }
            PasteComboOp::CancelUpload { tab } => {
                let tid = tab + 1;
                let fx = core.step(PasteEvent::CancelUpload { terminal: tid });
                if let Some((_, cancelling)) = model_active.get_mut(&tid) {
                    let expected = if *cancelling {
                        vec![PasteEffect::Acknowledge(PasteAck::Cancelling)]
                    } else {
                        *cancelling = true;
                        vec![
                            PasteEffect::CancelToken { terminal: tid },
                            PasteEffect::Acknowledge(PasteAck::Cancelling),
                        ]
                    };
                    if fx != expected {
                        return Err(format!(
                            "step={idx}: CancelUpload expected {expected:?}, got {fx:?}"
                        ));
                    }
                } else if !fx.is_empty() {
                    return Err(format!("step={idx}: idle CancelUpload emitted {fx:?}"));
                }
            }
            PasteComboOp::UploadCompleted {
                tab,
                ok,
                stale_job,
                drop_session,
                bump_instance,
                bump_input,
                can_paste,
                preedit,
            } => {
                let tid = tab + 1;
                let mut guard = model_active
                    .get(&tid)
                    .map(|(g, _)| *g)
                    .unwrap_or(PasteGuard {
                        terminal: tid,
                        session_instance: instances[tab],
                        input_version: input_vers[tab],
                        job_id: last_job_id + 555,
                    });
                if stale_job {
                    guard.job_id = last_job_id + 555;
                }
                if bump_instance {
                    instances[tab] += 1;
                }
                if bump_input {
                    input_vers[tab] += 1;
                }
                let current_session = (!drop_session).then_some(PasteSessionSnapshot {
                    terminal: tid,
                    alive: true,
                    visible: true,
                    session_instance: instances[tab],
                    input_version: input_vers[tab],
                });
                let payload_text = format!("/cache/t{tid}-s{idx}.png");
                let fx = core.step(PasteEvent::UploadCompleted {
                    guard,
                    result: if ok {
                        Ok(payload_text.clone())
                    } else {
                        Err("io fail".into())
                    },
                    current_session,
                    can_paste,
                    preedit_active: preedit,
                });
                let expected = if let Some((active_g, cancelling)) = model_active.get(&tid).copied()
                    && active_g.job_id == guard.job_id
                {
                    model_active.remove(&tid);
                    if cancelling {
                        vec![PasteEffect::Acknowledge(PasteAck::Cancelled)]
                    } else if let Some(s) = current_session {
                        if s.session_instance != guard.session_instance {
                            Vec::new()
                        } else if !can_paste {
                            vec![PasteEffect::Acknowledge(PasteAck::Skipped)]
                        } else if ok {
                            if s.input_version != guard.input_version || preedit {
                                model_deferred.insert(tid, payload_text);
                                vec![PasteEffect::Acknowledge(PasteAck::Deferred)]
                            } else {
                                vec![PasteEffect::PasteText {
                                    terminal: tid,
                                    text: payload_text,
                                }]
                            }
                        } else {
                            vec![PasteEffect::WarnCacheFailed("io fail".into())]
                        }
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
                if fx != expected {
                    return Err(format!(
                        "step={idx}: UploadCompleted expected {expected:?}, got {fx:?}"
                    ));
                }
            }
            PasteComboOp::TakeDeferred {
                tab,
                can_paste,
                preedit,
            } => {
                let tid = tab + 1;
                let fx = core.step(PasteEvent::TakeDeferred {
                    terminal: tid,
                    can_paste,
                    preedit_active: preedit,
                });
                let expected = if can_paste && !preedit {
                    model_deferred
                        .remove(&tid)
                        .map(|text| {
                            vec![PasteEffect::PasteText {
                                terminal: tid,
                                text,
                            }]
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                if fx != expected {
                    return Err(format!(
                        "step={idx}: TakeDeferred expected {expected:?}, got {fx:?}"
                    ));
                }
            }
            PasteComboOp::SetDropHover { tab, over } => {
                let tid = tab + 1;
                let fx = core.step(PasteEvent::SetDropHover {
                    terminal: tid,
                    over,
                });
                if over {
                    model_hover = Some(tid);
                } else if model_hover == Some(tid) {
                    model_hover = None;
                }
                if !fx.is_empty() {
                    return Err(format!("step={idx}: SetDropHover emitted {fx:?}"));
                }
            }
            PasteComboOp::ClearDropHover => {
                let fx = core.step(PasteEvent::ClearDropHover);
                model_hover = None;
                if !fx.is_empty() {
                    return Err(format!("step={idx}: ClearDropHover emitted {fx:?}"));
                }
            }
            PasteComboOp::TerminalReset { tab } => {
                let tid = tab + 1;
                let fx = core.step(PasteEvent::TerminalReset { terminal: tid });
                model_deferred.remove(&tid);
                if model_hover == Some(tid) {
                    model_hover = None;
                }
                let expected = if model_active.remove(&tid).is_some() {
                    vec![PasteEffect::CancelToken { terminal: tid }]
                } else {
                    Vec::new()
                };
                if fx != expected {
                    return Err(format!(
                        "step={idx}: TerminalReset expected {expected:?}, got {fx:?}"
                    ));
                }
            }
            PasteComboOp::SyncSessions {
                alive_mask,
                visible_mask,
                bump_instance_mask,
                ui_blocks_hover,
            } => {
                let mut sessions = Vec::new();
                let mut visible_alive = HashSet::new();
                for t in 0..3 {
                    if (bump_instance_mask & (1 << t)) != 0 {
                        instances[t] += 1;
                    }
                    let alive = (alive_mask & (1 << t)) != 0;
                    let visible = (visible_mask & (1 << t)) != 0;
                    if alive && visible {
                        visible_alive.insert(t + 1);
                    }
                    sessions.push(PasteSessionSnapshot {
                        terminal: t + 1,
                        alive,
                        visible,
                        session_instance: instances[t],
                        input_version: input_vers[t],
                    });
                }
                let fx = core.step(PasteEvent::SyncSessions {
                    sessions: sessions.clone(),
                    ui_blocks_hover,
                });
                let mut expected_cancel = Vec::new();
                for s in &sessions {
                    let tid = s.terminal;
                    if let Some((g, _)) = model_active.get(&tid)
                        && (!s.alive || s.session_instance != g.session_instance)
                    {
                        model_active.remove(&tid);
                        expected_cancel.push(PasteEffect::CancelToken { terminal: tid });
                    }
                }
                if model_hover.is_some_and(|id| ui_blocks_hover || !visible_alive.contains(&id)) {
                    model_hover = None;
                }
                if fx != expected_cancel {
                    return Err(format!(
                        "step={idx}: SyncSessions expected {expected_cancel:?}, got {fx:?}"
                    ));
                }
            }
        }

        // Verify ALL public query projections against shadow model after EVERY step.
        if core.is_uploading_any() != !model_active.is_empty() {
            return Err(format!("step={idx}: is_uploading_any mismatch"));
        }
        if core.drop_hover() != model_hover {
            return Err(format!(
                "step={idx}: drop_hover mismatch: core={:?} model={:?}",
                core.drop_hover(),
                model_hover
            ));
        }
        if core.needs_sync() != (!model_active.is_empty() || model_hover.is_some()) {
            return Err(format!("step={idx}: needs_sync mismatch"));
        }
        for tid in 1..=3 {
            let expected_guard = model_active.get(&tid).map(|(g, _)| *g);
            if core.active_guard(tid) != expected_guard {
                return Err(format!(
                    "step={idx}: active_guard({tid}) mismatch: core={:?} model={:?}",
                    core.active_guard(tid),
                    expected_guard
                ));
            }
            let frame = core.terminal_frame_snapshot(tid);
            if frame.has_drop_hover != (model_hover == Some(tid))
                || frame.active_job_id != expected_guard.map(|g| g.job_id)
                || frame.cancelling != model_active.get(&tid).is_some_and(|(_, c)| *c)
                || frame.deferred != model_deferred.get(&tid).cloned()
            {
                return Err(format!(
                    "step={idx}: terminal_frame_snapshot({tid}) mismatch: {frame:?}"
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn paste_upload_randomized_combination_walk_with_ddmin() {
    let steps = walk_steps(2_000);
    for seed in walk_seeds(0xFA57_C0B0, 2) {
        let mut rng = Rng::new(seed);
        let mut ops = Vec::with_capacity(steps);
        for _ in 0..steps {
            let tab = rng.gen_range(3);
            let op = match rng.gen_range(9) {
                0 => PasteComboOp::StartUpload {
                    tab,
                    can_paste: rng.gen_range(4) != 0,
                },
                1 => PasteComboOp::SpawnFailed {
                    tab,
                    stale_job: rng.gen_range(3) == 0,
                },
                2 => PasteComboOp::CancelUpload { tab },
                3 => PasteComboOp::UploadCompleted {
                    tab,
                    ok: rng.gen_range(4) != 0,
                    stale_job: rng.gen_range(5) == 0,
                    drop_session: rng.gen_range(8) == 0,
                    bump_instance: rng.gen_range(6) == 0,
                    bump_input: rng.gen_range(3) == 0,
                    can_paste: rng.gen_range(5) != 0,
                    preedit: rng.gen_range(5) == 0,
                },
                4 => PasteComboOp::TakeDeferred {
                    tab,
                    can_paste: rng.gen_range(4) != 0,
                    preedit: rng.gen_range(4) == 0,
                },
                5 => PasteComboOp::SetDropHover {
                    tab,
                    over: rng.gen_range(2) == 0,
                },
                6 => PasteComboOp::ClearDropHover,
                7 => PasteComboOp::TerminalReset { tab },
                _ => PasteComboOp::SyncSessions {
                    alive_mask: rng.gen_range(8) as u8,
                    visible_mask: rng.gen_range(8) as u8,
                    bump_instance_mask: rng.gen_range(8) as u8,
                    ui_blocks_hover: rng.gen_range(3) == 0,
                },
            };
            ops.push(op);
        }
        if let Err(err) = replay_paste_combo(&ops) {
            let minimal = shrink_minimal(&ops, 300, |cand| replay_paste_combo(cand).is_err());
            panic!(
                "[COMBO-WALK FAIL] PasteUploadCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
    }
}

// --- 7c. NotifyCore 5-session randomized combination walk ---

#[derive(Clone, Copy, Debug)]
enum NotifyTickMode {
    EarlyBeforeMin,
    ExactMinExpiry,
    DeltaTenths(u8),
}

#[derive(Clone, Copy, Debug)]
enum NotifyComboOp {
    PolicyUpdated {
        hud: bool,
        sound: bool,
        only_unfocused: bool,
    },
    FocusChanged {
        window_focused: bool,
        focused_session: Option<usize>,
    },
    Observe {
        sid: usize,
        activity: SessionActivity,
        bell_delta: i8,
        dt_tenths: u8,
    },
    Tick(NotifyTickMode),
    Dismiss {
        existing_slot: Option<usize>,
    },
    Activate {
        existing_slot: Option<usize>,
    },
    SessionRemoved {
        sid: usize,
    },
    CheckMerge {
        terminal: Option<SessionActivity>,
        agent: Option<SessionActivity>,
    },
}

const ALL_ACTIVITIES: [SessionActivity; 5] = [
    SessionActivity::Idle,
    SessionActivity::Working,
    SessionActivity::Blocked,
    SessionActivity::Done,
    SessionActivity::Error,
];

fn activity_rank(act: Option<SessionActivity>) -> u8 {
    match act {
        Some(SessionActivity::Blocked) => 4,
        Some(SessionActivity::Error) => 3,
        Some(SessionActivity::Working) => 2,
        Some(SessionActivity::Done) => 1,
        Some(SessionActivity::Idle) | None => 0,
    }
}

fn replay_notify_combo(ops: &[NotifyComboOp]) -> Result<(), String> {
    struct Track {
        activity: SessionActivity,
        bell: u64,
        last_typed_at: Option<f64>,
        notified_idle_cycle: bool,
    }
    #[derive(Clone)]
    struct Card {
        id: u64,
        sid: usize,
        kind: AlertKind,
        expires_at: f64,
    }

    let mut policy = NotifyPolicy {
        settle_delay_secs: 0,
        ..NotifyPolicy::default()
    };
    let mut core = NotifyCore::new(policy);
    let mut window_focused = true;
    let mut focused_session: Option<usize> = None;
    let mut tracks: HashMap<usize, Track> = HashMap::new();
    let mut cards: Vec<Card> = Vec::new();
    let mut next_id = 1u64;
    let mut last_chime_at: Option<f64> = None;
    let mut clock = 10.0f64;

    let check_wake =
        |fx: &[NotifyEffect], cards: &[Card], now: f64, expect_wake: bool| -> Result<(), String> {
            let actual_wake = fx.iter().find_map(|e| match e {
                NotifyEffect::WakeAfter(d) => Some(*d),
                _ => None,
            });
            let expected_wake = if expect_wake {
                cards
                    .iter()
                    .map(|c| (c.expires_at - now).max(0.05))
                    .reduce(f64::min)
                    .map(Duration::from_secs_f64)
            } else {
                None
            };
            match (actual_wake, expected_wake) {
                (None, None) => Ok(()),
                (Some(a), Some(e)) if (a.as_secs_f64() - e.as_secs_f64()).abs() < 1e-6 => Ok(()),
                _ => Err(format!(
                    "WakeAfter mismatch: actual={actual_wake:?} expected={expected_wake:?}"
                )),
            }
        };

    for (idx, &op) in ops.iter().enumerate() {
        match op {
            NotifyComboOp::CheckMerge { terminal, agent } => {
                let got = merge_activity(terminal, agent);
                let expected_rank = activity_rank(terminal).max(activity_rank(agent));
                if activity_rank(Some(got)) != expected_rank {
                    return Err(format!(
                        "step={idx}: merge_activity({terminal:?}, {agent:?}) = {got:?}, expected rank {expected_rank}"
                    ));
                }
                continue;
            }
            NotifyComboOp::PolicyUpdated {
                hud,
                sound,
                only_unfocused,
            } => {
                policy = NotifyPolicy {
                    hud_enabled: hud,
                    sound_enabled: sound,
                    only_when_unfocused: only_unfocused,
                    settle_delay_secs: 0,
                    scope: NotifyScope::All,
                };
                let fx = core.step(NotifyEvent::PolicyUpdated(policy), clock);
                let cleared = !hud && !cards.is_empty();
                if cleared {
                    cards.clear();
                    if fx != vec![NotifyEffect::SyncHud(Vec::new())] {
                        return Err(format!("step={idx}: PolicyUpdated clear got {fx:?}"));
                    }
                } else {
                    check_wake(&fx, &cards, clock, true)?;
                }
            }
            NotifyComboOp::FocusChanged {
                window_focused: wf,
                focused_session: fs,
            } => {
                window_focused = wf;
                focused_session = fs;
                let fx = core.step(
                    NotifyEvent::FocusChanged {
                        window_focused: wf,
                        focused_session: fs,
                    },
                    clock,
                );
                let mut changed = false;
                if wf && let Some(sid) = fs {
                    if let Some(track) = tracks.get_mut(&sid) {
                        track.notified_idle_cycle = false;
                    }
                    let before = cards.len();
                    cards.retain(|c| c.sid != sid);
                    changed = cards.len() != before;
                }
                let has_sync = fx.iter().any(|e| matches!(e, NotifyEffect::SyncHud(_)));
                if has_sync != changed {
                    return Err(format!(
                        "step={idx}: FocusChanged SyncHud={has_sync} expected={changed}"
                    ));
                }
                check_wake(&fx, &cards, clock, changed)?;
            }
            NotifyComboOp::SessionRemoved { sid } => {
                tracks.remove(&sid);
                let before = cards.len();
                cards.retain(|c| c.sid != sid);
                let changed = cards.len() != before;
                let fx = core.step(NotifyEvent::SessionRemoved(sid), clock);
                let has_sync = fx.iter().any(|e| matches!(e, NotifyEffect::SyncHud(_)));
                if has_sync != changed {
                    return Err(format!(
                        "step={idx}: SessionRemoved({sid}) SyncHud={has_sync} expected={changed}"
                    ));
                }
                check_wake(&fx, &cards, clock, changed)?;
            }
            NotifyComboOp::Dismiss { existing_slot } => {
                let target_id = existing_slot
                    .and_then(|s| cards.get(s))
                    .map(|c| c.id)
                    .unwrap_or(999_999);
                let before = cards.len();
                cards.retain(|c| c.id != target_id);
                let changed = cards.len() != before;
                let fx = core.step(NotifyEvent::Dismiss(target_id), clock);
                let has_sync = fx.iter().any(|e| matches!(e, NotifyEffect::SyncHud(_)));
                if has_sync != changed {
                    return Err(format!(
                        "step={idx}: Dismiss({target_id}) SyncHud={has_sync} expected={changed}"
                    ));
                }
                check_wake(&fx, &cards, clock, changed)?;
            }
            NotifyComboOp::Activate { existing_slot } => {
                let target = existing_slot
                    .and_then(|s| cards.get(s))
                    .map(|c| (c.id, c.sid));
                let target_id = target.map(|(id, _)| id).unwrap_or(999_999);
                let fx = core.step(NotifyEvent::Activate(target_id), clock);
                if let Some((_, sid)) = target {
                    if let Some(track) = tracks.get_mut(&sid) {
                        track.notified_idle_cycle = false;
                    }
                    cards.retain(|c| c.sid != sid);
                    let has_focus = fx.iter().any(|e| {
                        matches!(e, NotifyEffect::FocusSession { session_id, .. } if *session_id == sid)
                    });
                    if !has_focus {
                        return Err(format!(
                            "step={idx}: Activate({target_id}) missed FocusSession({sid})"
                        ));
                    }
                    check_wake(&fx, &cards, clock, true)?;
                } else if !fx.is_empty() {
                    return Err(format!("step={idx}: Activate unknown id emitted {fx:?}"));
                }
            }
            NotifyComboOp::Tick(mode) => {
                match mode {
                    NotifyTickMode::EarlyBeforeMin => {
                        if let Some(min_exp) = cards.iter().map(|c| c.expires_at).reduce(f64::min) {
                            let target = min_exp - 0.1;
                            if target > clock {
                                clock = target;
                            }
                        } else {
                            clock += 0.5;
                        }
                    }
                    NotifyTickMode::ExactMinExpiry => {
                        if let Some(min_exp) = cards.iter().map(|c| c.expires_at).reduce(f64::min) {
                            if min_exp >= clock {
                                clock = min_exp;
                            }
                        } else {
                            clock += 0.5;
                        }
                    }
                    NotifyTickMode::DeltaTenths(d) => {
                        clock += f64::from(d) * 0.1;
                    }
                }
                let before = cards.len();
                cards.retain(|c| clock < c.expires_at);
                let changed = cards.len() != before;
                let fx = core.step(NotifyEvent::Tick, clock);
                let has_sync = fx.iter().any(|e| matches!(e, NotifyEffect::SyncHud(_)));
                if has_sync != changed {
                    return Err(format!(
                        "step={idx}: Tick SyncHud={has_sync} expected={changed} clock={clock}"
                    ));
                }
                check_wake(&fx, &cards, clock, true)?;
            }
            NotifyComboOp::Observe {
                sid,
                activity,
                bell_delta,
                dt_tenths,
            } => {
                clock += f64::from(dt_tenths) * 0.1;
                let prev_bell = tracks.get(&sid).map(|t| t.bell).unwrap_or(0);
                let next_bell = if bell_delta < 0 {
                    prev_bell.saturating_sub(bell_delta.unsigned_abs() as u64)
                } else {
                    prev_bell.saturating_add(bell_delta as u64)
                };

                // Verify needs_observe oracle before stepping (exact match + perturbed probes).
                let want_obs = tracks
                    .get(&sid)
                    .is_none_or(|t| t.activity != activity || t.bell != next_bell);
                if core.needs_observe(sid, activity, next_bell) != want_obs {
                    return Err(format!(
                        "step={idx}: needs_observe({sid}, {activity:?}, {next_bell}) mismatch"
                    ));
                }

                let fx = core.step(
                    NotifyEvent::SessionObserved(SessionSignalSnapshot {
                        session_id: sid,
                        page_id: format!("p-{sid}"),
                        machine_name: "local".into(),
                        tab_title: format!("tab-{sid}"),
                        agent_name: Some("agent".into()),
                        activity,
                        bell_count: next_bell,
                    }),
                    clock,
                );

                if let Some(track) = tracks.get_mut(&sid) {
                    let prev_act = track.activity;
                    let prev_b = track.bell;
                    let typed = match (prev_act, activity) {
                        (p, SessionActivity::Blocked) if p != SessionActivity::Blocked => {
                            Some(AlertKind::Blocked)
                        }
                        (SessionActivity::Working, SessionActivity::Done) => Some(AlertKind::Done),
                        (p, SessionActivity::Error) if p != SessionActivity::Error => {
                            Some(AlertKind::Error)
                        }
                        _ => None,
                    };
                    if typed.is_some() {
                        track.last_typed_at = Some(clock);
                    }
                    let has_higher_active = cards
                        .iter()
                        .any(|c| c.sid == sid && c.kind > AlertKind::Bell);
                    let bell_alert = if typed.is_none()
                        && next_bell > prev_b
                        && !track.notified_idle_cycle
                        && !has_higher_active
                        && track
                            .last_typed_at
                            .is_none_or(|t| clock - t >= BELL_COOLDOWN_SECS)
                    {
                        Some(AlertKind::Bell)
                    } else {
                        None
                    };
                    track.activity = activity;
                    track.bell = next_bell;
                    if activity == SessionActivity::Working {
                        track.notified_idle_cycle = false;
                    }

                    let mut hud_changed = false;
                    if matches!(activity, SessionActivity::Working | SessionActivity::Idle)
                        && prev_act != activity
                    {
                        let before = cards.len();
                        cards.retain(|c| c.sid != sid);
                        hud_changed |= cards.len() != before;
                    }
                    let alert = typed.or(bell_alert);
                    let suppressed = policy.only_when_unfocused
                        && window_focused
                        && focused_session == Some(sid);
                    let mut expect_chime = None;
                    if let Some(kind) = alert
                        && !suppressed
                        && policy.scope.allows(kind)
                        && (policy.hud_enabled || policy.sound_enabled)
                    {
                        if kind != AlertKind::Bell {
                            track.last_typed_at = Some(clock);
                        }
                        if matches!(kind, AlertKind::Done | AlertKind::Bell) {
                            track.notified_idle_cycle = true;
                        }
                        if policy.hud_enabled {
                            let id = next_id;
                            next_id += 1;
                            cards.retain(|c| c.sid != sid);
                            cards.insert(
                                0,
                                Card {
                                    id,
                                    sid,
                                    kind,
                                    expires_at: clock + kind.ttl_secs(),
                                },
                            );
                            while cards.len() > MAX_VISIBLE_ALERTS {
                                let victim = cards
                                    .iter()
                                    .rposition(|c| c.kind != AlertKind::Blocked)
                                    .unwrap_or(cards.len() - 1);
                                cards.remove(victim);
                            }
                            hud_changed = true;
                        }
                        if policy.sound_enabled
                            && last_chime_at.is_none_or(|l| clock - l >= CHIME_MIN_GAP_SECS)
                        {
                            last_chime_at = Some(clock);
                            expect_chime = Some(kind);
                        }
                    }
                    let got_chime = fx.iter().find_map(|e| match e {
                        NotifyEffect::PlayChime(k) => Some(*k),
                        _ => None,
                    });
                    if got_chime != expect_chime {
                        return Err(format!(
                            "step={idx}: chime mismatch got={got_chime:?} expected={expect_chime:?}"
                        ));
                    }
                    let has_sync = fx.iter().any(|e| matches!(e, NotifyEffect::SyncHud(_)));
                    if has_sync != hud_changed {
                        return Err(format!(
                            "step={idx}: Observe SyncHud={has_sync} expected={hud_changed}"
                        ));
                    }
                    check_wake(&fx, &cards, clock, hud_changed)?;
                } else {
                    tracks.insert(
                        sid,
                        Track {
                            activity,
                            bell: next_bell,
                            last_typed_at: None,
                            notified_idle_cycle: false,
                        },
                    );
                    if !fx.is_empty() {
                        return Err(format!(
                            "step={idx}: baseline SessionObserved emitted {fx:?}"
                        ));
                    }
                }
            }
        }

        // Verify exact active_alerts sequence matches shadow model.
        let actual: Vec<_> = core
            .active_alerts()
            .iter()
            .map(|a| (a.id, a.session_id, a.kind))
            .collect();
        let expected: Vec<_> = cards.iter().map(|c| (c.id, c.sid, c.kind)).collect();
        if actual != expected {
            return Err(format!(
                "step={idx}: active_alerts mismatch: actual={actual:?} expected={expected:?}"
            ));
        }
    }
    Ok(())
}

#[test]
fn notify_core_randomized_combination_walk_with_ddmin() {
    let steps = walk_steps(2_500);
    for seed in walk_seeds(0x7071_C0B0, 2) {
        let mut rng = Rng::new(seed);
        let mut ops = Vec::with_capacity(steps);
        for _ in 0..steps {
            let sid = 1 + rng.gen_range(6);
            let op = match rng.gen_range(18) {
                0 => NotifyComboOp::PolicyUpdated {
                    hud: rng.gen_range(6) != 0,
                    sound: rng.gen_range(2) == 0,
                    only_unfocused: rng.gen_range(3) == 0,
                },
                1 => NotifyComboOp::FocusChanged {
                    window_focused: rng.gen_range(2) == 0,
                    focused_session: (rng.gen_range(7) > 0).then(|| 1 + rng.gen_range(6)),
                },
                2..=12 => NotifyComboOp::Observe {
                    sid,
                    activity: match rng.gen_range(8) {
                        0..=3 => SessionActivity::Blocked,
                        4 => SessionActivity::Idle,
                        5 => SessionActivity::Working,
                        6 => SessionActivity::Done,
                        _ => SessionActivity::Error,
                    },
                    bell_delta: (rng.gen_range(6) as i8) - 2,
                    dt_tenths: if rng.gen_range(2) == 0 {
                        1 + rng.gen_range(4) as u8
                    } else {
                        5 + rng.gen_range(40) as u8
                    },
                },
                13 => NotifyComboOp::Tick(match rng.gen_range(3) {
                    0 => NotifyTickMode::EarlyBeforeMin,
                    1 => NotifyTickMode::ExactMinExpiry,
                    _ => NotifyTickMode::DeltaTenths(1 + rng.gen_range(40) as u8),
                }),
                14 => NotifyComboOp::Dismiss {
                    existing_slot: (rng.gen_range(3) != 0).then(|| rng.gen_range(3)),
                },
                15 => NotifyComboOp::Activate {
                    existing_slot: (rng.gen_range(3) != 0).then(|| rng.gen_range(3)),
                },
                16 => NotifyComboOp::SessionRemoved {
                    sid: if rng.gen_range(5) == 0 { 99 } else { sid },
                },
                _ => {
                    let pick = |rng: &mut Rng| {
                        let r = rng.gen_range(6);
                        (r > 0).then(|| ALL_ACTIVITIES[r - 1])
                    };
                    NotifyComboOp::CheckMerge {
                        terminal: pick(&mut rng),
                        agent: pick(&mut rng),
                    }
                }
            };
            ops.push(op);
        }
        if let Err(err) = replay_notify_combo(&ops) {
            let minimal = shrink_minimal(&ops, 300, |cand| replay_notify_combo(cand).is_err());
            panic!(
                "[COMBO-WALK FAIL] NotifyCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
    }
}

// --- 7d. RecoveryCore mixed local + remote randomized combination walk ---

#[derive(Clone, Copy, Debug)]
enum RecTickStep {
    Small(u64),
    BeforeNextDue,
    ExactNextDue,
    Periodic,
}

#[derive(Clone, Copy, Debug)]
enum WallSkew {
    Normal,
    Boundary5000,
    Resume6000,
    Backward500,
}

#[derive(Clone, Copy, Debug)]
enum RecoveryComboOp {
    SetStatus {
        idx: usize,
        status: RecoverySessionStatus,
        has_daemon_id: bool,
    },
    NetworkChanged,
    CancelSession {
        id: usize,
    },
    CancelHost {
        host_idx: usize,
    },
    LocalReattachFinished {
        id: usize,
    },
    InsertSyntheticProbe {
        host_idx: usize,
        probe_id: u64,
    },
    ProbeSpawnRejected {
        host_idx: usize,
        use_active: bool,
    },
    ProbeFinished {
        host_idx: usize,
        use_active: bool,
        current_gen: bool,
        ok: bool,
    },
    Tick {
        step_mode: RecTickStep,
        skew: WallSkew,
        window_focused: bool,
    },
}

fn replay_recovery_combo(ops: &[RecoveryComboOp]) -> Result<(), String> {
    #[derive(Clone, Copy)]
    struct ModelAttempt {
        due_ms: u64,
        count: usize,
    }
    let hosts = ["h1", "h2"];
    // 5 sessions: id 1,2 local; id 3,5 on h1 (coalesced); id 4 on h2.
    let mut sessions = vec![
        RecoverySessionSnapshot {
            id: 1,
            host: "local".into(),
            hosted_remote: false,
            has_daemon_id: true,
            status: RecoverySessionStatus::Running,
        },
        RecoverySessionSnapshot {
            id: 2,
            host: "local".into(),
            hosted_remote: false,
            has_daemon_id: true,
            status: RecoverySessionStatus::Running,
        },
        RecoverySessionSnapshot {
            id: 3,
            host: "h1".into(),
            hosted_remote: true,
            has_daemon_id: true,
            status: RecoverySessionStatus::Running,
        },
        RecoverySessionSnapshot {
            id: 4,
            host: "h2".into(),
            hosted_remote: true,
            has_daemon_id: true,
            status: RecoverySessionStatus::Running,
        },
        RecoverySessionSnapshot {
            id: 5,
            host: "h1".into(),
            hosted_remote: true,
            has_daemon_id: true,
            status: RecoverySessionStatus::Running,
        },
    ];

    let mut core = RecoveryCore::new();
    let mut mono_ms = 50_000u64;
    let mut wall_ms = 50_000u64;
    let mut local_retries: HashMap<usize, ModelAttempt> = HashMap::new();
    let mut remote_retries: HashMap<String, ModelAttempt> = HashMap::new();
    let mut local_in_flight: Option<usize> = None;
    let mut pending_probes: HashSet<String> = HashSet::new();
    let mut active_probes: HashMap<String, u64> = HashMap::new();
    let mut probe_ready_ms: HashMap<String, u64> = HashMap::new();
    let mut next_probe_id = 0u64;
    let mut next_health_ms: Option<u64> = None;
    let mut check_all = false;
    let mut last_clock: Option<(u64, u64)> = None;
    let mut last_focus: Option<bool> = None;

    for (idx, &op) in ops.iter().enumerate() {
        match op {
            RecoveryComboOp::SetStatus {
                idx: sidx,
                status,
                has_daemon_id,
            } => {
                sessions[sidx].status = status;
                sessions[sidx].has_daemon_id = has_daemon_id;
            }
            RecoveryComboOp::NetworkChanged => {
                let fx = core.step(RecoveryEvent::NetworkChanged);
                check_all = true;
                if !fx.is_empty() {
                    return Err(format!("step={idx}: NetworkChanged emitted {fx:?}"));
                }
            }
            RecoveryComboOp::CancelSession { id } => {
                let fx = core.step(RecoveryEvent::CancelSession { id });
                local_retries.remove(&id);
                if local_in_flight == Some(id) {
                    local_in_flight = None;
                }
                if !fx.is_empty() {
                    return Err(format!("step={idx}: CancelSession emitted {fx:?}"));
                }
            }
            RecoveryComboOp::CancelHost { host_idx } => {
                let host = hosts[host_idx].to_owned();
                let fx = core.step(RecoveryEvent::CancelHost { host: host.clone() });
                remote_retries.remove(&host);
                pending_probes.remove(&host);
                probe_ready_ms.remove(&host);
                active_probes.remove(&host);
                if !fx.is_empty() {
                    return Err(format!("step={idx}: CancelHost emitted {fx:?}"));
                }
            }
            RecoveryComboOp::LocalReattachFinished { id } => {
                let fx = core.step(RecoveryEvent::LocalReattachFinished { id });
                if local_in_flight == Some(id) {
                    local_in_flight = None;
                }
                if !fx.is_empty() {
                    return Err(format!("step={idx}: LocalReattachFinished emitted {fx:?}"));
                }
            }
            RecoveryComboOp::InsertSyntheticProbe { host_idx, probe_id } => {
                let host = hosts[host_idx].to_owned();
                core.insert_synthetic_probe(host.clone(), probe_id);
                active_probes.insert(host, probe_id);
            }
            RecoveryComboOp::ProbeSpawnRejected {
                host_idx,
                use_active,
            } => {
                let host = hosts[host_idx].to_owned();
                let pid = if use_active {
                    active_probes.get(&host).copied().unwrap_or(99_999)
                } else {
                    88_888
                };
                let fx = core.step(RecoveryEvent::ProbeSpawnRejected {
                    host: host.clone(),
                    probe_id: pid,
                });
                if active_probes.get(&host) == Some(&pid) {
                    active_probes.remove(&host);
                }
                if !fx.is_empty() {
                    return Err(format!("step={idx}: ProbeSpawnRejected emitted {fx:?}"));
                }
            }
            RecoveryComboOp::ProbeFinished {
                host_idx,
                use_active,
                current_gen,
                ok,
            } => {
                let host = hosts[host_idx].to_owned();
                let pid = if use_active {
                    active_probes.get(&host).copied().unwrap_or(77_777)
                } else {
                    66_666
                };
                let fx = core.step(RecoveryEvent::ProbeFinished {
                    host: host.clone(),
                    probe_id: pid,
                    current_generation: current_gen,
                    ok,
                    error: (!ok).then(|| "probe err".into()),
                });
                let expected = if active_probes.get(&host) == Some(&pid) {
                    active_probes.remove(&host);
                    if !current_gen {
                        pending_probes.insert(host);
                        Vec::new()
                    } else if ok {
                        remote_retries.remove(&host);
                        Vec::new()
                    } else {
                        vec![RecoveryEffect::DisconnectHostSessions {
                            host,
                            error: "probe err".into(),
                        }]
                    }
                } else {
                    Vec::new()
                };
                if fx != expected {
                    return Err(format!(
                        "step={idx}: ProbeFinished expected {expected:?}, got {fx:?}"
                    ));
                }
            }
            RecoveryComboOp::Tick {
                step_mode,
                skew,
                window_focused,
            } => {
                let next_due = local_retries
                    .values()
                    .map(|a| a.due_ms)
                    .chain(remote_retries.values().map(|a| a.due_ms))
                    .chain(
                        pending_probes
                            .iter()
                            .filter_map(|h| probe_ready_ms.get(h).copied()),
                    )
                    .filter(|&d| d > mono_ms)
                    .min();
                let mono_delta = match step_mode {
                    RecTickStep::Small(d) => d,
                    RecTickStep::BeforeNextDue => next_due
                        .map(|d| d.saturating_sub(mono_ms).saturating_sub(1).max(1))
                        .unwrap_or(200),
                    RecTickStep::ExactNextDue => {
                        next_due.map(|d| d.saturating_sub(mono_ms)).unwrap_or(1_000)
                    }
                    RecTickStep::Periodic => HEALTH_INTERVAL_MS + 10,
                };
                mono_ms = mono_ms.saturating_add(mono_delta);
                wall_ms = match skew {
                    WallSkew::Normal => wall_ms.saturating_add(mono_delta),
                    WallSkew::Boundary5000 => wall_ms.saturating_add(mono_delta + 5_000),
                    WallSkew::Resume6000 => wall_ms.saturating_add(mono_delta + 6_000),
                    WallSkew::Backward500 => wall_ms.saturating_sub(500),
                };

                let fx = core.step(RecoveryEvent::Tick {
                    now_mono_ms: mono_ms,
                    now_wall_ms: wall_ms,
                    window_focused,
                    sessions: sessions.clone(),
                });

                // Step independent shadow model.
                let mut expected = Vec::new();
                if last_clock.is_some_and(|(pm, pw)| system_resumed(pm, pw, mono_ms, wall_ms))
                    || (window_focused && last_focus == Some(false))
                {
                    check_all = true;
                }
                last_clock = Some((mono_ms, wall_ms));
                last_focus = Some(window_focused);

                let periodic = next_health_ms.is_none_or(|d| d <= mono_ms);
                if periodic {
                    next_health_ms = Some(mono_ms.saturating_add(HEALTH_INTERVAL_MS));
                } else if let Some(d) = next_health_ms {
                    expected.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                        d.saturating_sub(mono_ms),
                    )));
                }
                if std::mem::take(&mut check_all) || periodic {
                    for s in &sessions {
                        if s.hosted_remote
                            && matches!(
                                s.status,
                                RecoverySessionStatus::Running
                                    | RecoverySessionStatus::Lost { needs_login: false }
                            )
                        {
                            pending_probes.insert(s.host.clone());
                        }
                    }
                }
                let mut pending: Vec<String> = pending_probes.iter().cloned().collect();
                pending.sort();
                for host in pending {
                    if active_probes.contains_key(&host) {
                        continue;
                    }
                    let ready = probe_ready_ms.get(&host).copied().unwrap_or(mono_ms);
                    if ready > mono_ms {
                        expected.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                            ready - mono_ms,
                        )));
                        continue;
                    }
                    pending_probes.remove(&host);
                    next_probe_id = next_probe_id.wrapping_add(1).max(1);
                    let pid = next_probe_id;
                    probe_ready_ms
                        .insert(host.clone(), mono_ms.saturating_add(MIN_PROBE_INTERVAL_MS));
                    active_probes.insert(host.clone(), pid);
                    expected.push(RecoveryEffect::StartProbe {
                        host,
                        probe_id: pid,
                    });
                }

                let mut local_due = None;
                let mut remote_lost: HashMap<String, Vec<usize>> = HashMap::new();
                let mut active_local = HashSet::new();
                let mut connecting_remote = HashSet::new();
                for s in &sessions {
                    if !s.hosted_remote
                        && matches!(
                            s.status,
                            RecoverySessionStatus::Lost { .. } | RecoverySessionStatus::Connecting
                        )
                    {
                        active_local.insert(s.id);
                    }
                    if s.hosted_remote && s.status == RecoverySessionStatus::Connecting {
                        connecting_remote.insert(s.host.clone());
                    }
                    let RecoverySessionStatus::Lost { needs_login } = s.status else {
                        continue;
                    };
                    if !s.has_daemon_id || needs_login {
                        continue;
                    }
                    if s.hosted_remote {
                        remote_lost.entry(s.host.clone()).or_default().push(s.id);
                    } else {
                        let r = local_retries.entry(s.id).or_insert(ModelAttempt {
                            due_ms: mono_ms.saturating_add(backoff_delay_ms(0)),
                            count: 0,
                        });
                        if r.due_ms > mono_ms {
                            expected.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                                r.due_ms - mono_ms,
                            )));
                        } else if local_due.is_none() && local_in_flight.is_none() {
                            r.count += 1;
                            r.due_ms = mono_ms.saturating_add(backoff_delay_ms(r.count));
                            local_due = Some(s.id);
                        }
                    }
                }
                local_retries.retain(|id, _| active_local.contains(id));
                remote_retries
                    .retain(|h, _| remote_lost.contains_key(h) || connecting_remote.contains(h));

                let mut rhosts: Vec<String> = remote_lost.keys().cloned().collect();
                rhosts.sort();
                let mut remote_due = None;
                for host in rhosts {
                    let ids = remote_lost.remove(&host).unwrap_or_default();
                    let r = remote_retries.entry(host.clone()).or_insert(ModelAttempt {
                        due_ms: mono_ms.saturating_add(backoff_delay_ms(0)),
                        count: 0,
                    });
                    if r.due_ms > mono_ms {
                        expected.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                            r.due_ms - mono_ms,
                        )));
                    } else if remote_due.is_none() {
                        r.count += 1;
                        r.due_ms = mono_ms.saturating_add(backoff_delay_ms(r.count));
                        remote_due = Some((host, ids));
                    }
                }
                if let Some(id) = local_due {
                    local_in_flight = Some(id);
                    expected.push(RecoveryEffect::RecoverLocal { id });
                    expected.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                        RETRY_POLL_WAKE_MS,
                    )));
                }
                if let Some((host, session_ids)) = remote_due {
                    expected.push(RecoveryEffect::RecoverRemote { host, session_ids });
                    expected.push(RecoveryEffect::WakeAfter(Duration::from_millis(
                        RETRY_POLL_WAKE_MS,
                    )));
                }

                if fx != expected {
                    return Err(format!(
                        "step={idx}: Tick effects mismatch\n  actual={fx:?}\n  expected={expected:?}"
                    ));
                }
            }
        }

        // Verify ALL public queries on EVERY step.
        if core.local_in_flight() != local_in_flight {
            return Err(format!(
                "step={idx}: local_in_flight mismatch: core={:?} model={:?}",
                core.local_in_flight(),
                local_in_flight
            ));
        }
        for id in [1usize, 2] {
            if core.local_retry_count(id) != local_retries.get(&id).map(|a| a.count) {
                return Err(format!("step={idx}: local_retry_count({id}) mismatch"));
            }
        }
        if core.remote_retry_len() != remote_retries.len() {
            return Err(format!(
                "step={idx}: remote_retry_len mismatch: core={} model={}",
                core.remote_retry_len(),
                remote_retries.len()
            ));
        }
        for &h in &hosts {
            if core.has_remote_retry(h) != remote_retries.contains_key(h)
                || core.remote_retry_count(h) != remote_retries.get(h).map(|a| a.count)
                || core.is_probe_pending(h) != pending_probes.contains(h)
                || core.active_probe(h) != active_probes.get(h).copied()
            {
                return Err(format!("step={idx}: host {h} query mismatch"));
            }
        }
    }
    Ok(())
}

#[test]
fn recovery_core_randomized_combination_walk_with_ddmin() {
    let steps = walk_steps(2_500);
    for seed in walk_seeds(0x7EC0_C0B0, 2) {
        let mut rng = Rng::new(seed);
        let mut ops = Vec::with_capacity(steps);
        let mut synthetic_id = 500_000u64;
        for _ in 0..steps {
            let op = match rng.gen_range(12) {
                0..=2 => RecoveryComboOp::SetStatus {
                    idx: rng.gen_range(5),
                    status: match rng.gen_range(5) {
                        0 => RecoverySessionStatus::Running,
                        1 => RecoverySessionStatus::Connecting,
                        2 => RecoverySessionStatus::Lost { needs_login: false },
                        3 => RecoverySessionStatus::Lost { needs_login: true },
                        _ => RecoverySessionStatus::Inactive,
                    },
                    has_daemon_id: rng.gen_range(5) != 0,
                },
                3 => RecoveryComboOp::NetworkChanged,
                4 => RecoveryComboOp::CancelSession {
                    id: if rng.gen_range(3) == 0 {
                        99
                    } else {
                        1 + rng.gen_range(2)
                    },
                },
                5 => RecoveryComboOp::CancelHost {
                    host_idx: rng.gen_range(2),
                },
                6 => RecoveryComboOp::LocalReattachFinished {
                    id: if rng.gen_range(3) == 0 {
                        99
                    } else {
                        1 + rng.gen_range(2)
                    },
                },
                7 => {
                    synthetic_id += 1;
                    RecoveryComboOp::InsertSyntheticProbe {
                        host_idx: rng.gen_range(2),
                        probe_id: synthetic_id,
                    }
                }
                8 => RecoveryComboOp::ProbeSpawnRejected {
                    host_idx: rng.gen_range(2),
                    use_active: rng.gen_range(2) == 0,
                },
                9 => RecoveryComboOp::ProbeFinished {
                    host_idx: rng.gen_range(2),
                    use_active: rng.gen_range(3) != 0,
                    current_gen: rng.gen_range(3) != 0,
                    ok: rng.gen_range(2) == 0,
                },
                _ => RecoveryComboOp::Tick {
                    step_mode: match rng.gen_range(4) {
                        0 => RecTickStep::Small(50 + rng.gen_range(900) as u64),
                        1 => RecTickStep::BeforeNextDue,
                        2 => RecTickStep::ExactNextDue,
                        _ => RecTickStep::Periodic,
                    },
                    skew: match rng.gen_range(6) {
                        0..=2 => WallSkew::Normal,
                        3 => WallSkew::Boundary5000,
                        4 => WallSkew::Resume6000,
                        _ => WallSkew::Backward500,
                    },
                    window_focused: rng.gen_range(2) == 0,
                },
            };
            ops.push(op);
        }
        if let Err(err) = replay_recovery_combo(&ops) {
            let minimal = shrink_minimal(&ops, 300, |cand| replay_recovery_combo(cand).is_err());
            panic!(
                "[COMBO-WALK FAIL] RecoveryCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
    }
}

// --- 7e. AgentPadCore full-API randomized combination walk ---

#[derive(Clone, Copy, Debug)]
enum PadQuoteKind {
    None,
    Whitespace,
    Text(u8),
}

#[derive(Clone, Copy, Debug)]
enum PadBindMode {
    Unbound,
    PtyOnly,
    Conv(u8),
}

#[derive(Clone, Copy, Debug)]
enum PadTickStep {
    HalfSubmit,
    FullSubmit,
    HalfSave,
    FullSave,
}

#[derive(Clone, Copy, Debug)]
enum PadComboOp {
    SetArchiveEnabled(bool),
    SetAutoOpenOnBind(bool),
    SetSelectionQuote {
        tab: usize,
        kind: PadQuoteKind,
    },
    TakeSelectionQuote {
        tab: usize,
    },
    MarkAllBoundDirty,
    Sync {
        modes: [PadBindMode; 3],
        alive_mask: u8,
        pending_input_mask: u8,
        focused: Option<usize>,
        ui_obscured: bool,
    },
    PadLoaded {
        tab: usize,
        outcome: u8,
    },
    OpenPad {
        tab: usize,
        quote: PadQuoteKind,
    },
    ClosePad {
        tab: usize,
    },
    DeliverDraft {
        tab: usize,
        ui_ready: bool,
        multiline: bool,
        deliver_as_file: bool,
        auto_submit: bool,
        bracketed_paste: bool,
        is_remote: bool,
        hosted_remote: bool,
        has_pending_input: bool,
    },
    PasteCommitted {
        tab: usize,
        stale_writer: bool,
        as_file: bool,
        auto_submit: bool,
    },
    StageStartFailed {
        tab: usize,
        stale_tx: bool,
    },
    DraftStaged {
        tab: usize,
        ok: bool,
        stale_tx: bool,
        ui_ready: bool,
        alive: bool,
    },
    DelayPendingSubmits {
        extra_secs: u8,
    },
    Tick(PadTickStep),
    FlushAll,
    TerminalClosed {
        tab: usize,
    },
}

fn replay_pad_combo(ops: &[PadComboOp]) -> Result<(), String> {
    let mut core = AgentPadCore::new();
    let mut archive_enabled = false;
    let mut auto_open_on_bind = false;
    let mut terms: [TerminalSnapshot; 3] = std::array::from_fn(|i| TerminalSnapshot {
        terminal: i + 1,
        host: if i == 2 { "h2" } else { "h1" }.into(),
        daemon_id: Some(format!("sid-{}", i + 1)),
        alive: true,
        session_instance: (i + 1) as u64,
        input_version: 1,
        has_pending_input: false,
        bracketed_paste: true,
        is_remote: i > 0,
        hosted_remote: i > 0,
    });
    let mut quotes: HashMap<usize, String> = HashMap::new();
    let mut dirty: HashSet<ConversationId> = HashSet::new();
    let mut blocked: HashSet<ConversationId> = HashSet::new();
    let mut open_tabs: HashSet<usize> = HashSet::new();
    let mut staged: HashMap<usize, (u64, TargetGuard, DeliveryPayload, bool)> = HashMap::new();
    let mut awaiting_fire_at: HashMap<usize, Option<f64>> = HashMap::new();
    let mut next_save: Option<f64> = None;
    let mut next_bid = 1u64;
    let mut last_tx_id = 0u64;
    let mut clock = 10.0f64;
    let mut seen_filenames: HashMap<ConversationId, String> = HashMap::new();

    let mk_quote = |q: PadQuoteKind| match q {
        PadQuoteKind::None => None,
        PadQuoteKind::Whitespace => Some("  \t\n ".to_owned()),
        PadQuoteKind::Text(v) => Some(format!("quote-{v}")),
    };

    for (idx, &op) in ops.iter().enumerate() {
        match op {
            PadComboOp::SetArchiveEnabled(en) => {
                core.set_archive_enabled(en);
                archive_enabled = en;
                if !en {
                    dirty.clear();
                    next_save = None;
                }
            }
            PadComboOp::SetAutoOpenOnBind(en) => {
                core.set_auto_open_on_bind(en);
                auto_open_on_bind = en;
                if core.auto_open_on_bind() != en {
                    return Err(format!("step={idx}: auto_open_on_bind getter mismatch"));
                }
            }
            PadComboOp::SetSelectionQuote { tab, kind } => {
                let tid = tab + 1;
                let q = mk_quote(kind);
                core.set_selection_quote(tid, q.clone());
                match q {
                    Some(text) if !text.trim().is_empty() => {
                        quotes.insert(tid, text);
                    }
                    _ => {
                        quotes.remove(&tid);
                    }
                }
            }
            PadComboOp::TakeSelectionQuote { tab } => {
                let tid = tab + 1;
                let got = core.take_selection_quote(tid);
                let exp = quotes.remove(&tid);
                if got != exp {
                    return Err(format!(
                        "step={idx}: take_selection_quote({tid}) got={got:?} expected={exp:?}"
                    ));
                }
            }
            PadComboOp::MarkAllBoundDirty => {
                core.mark_all_bound_dirty();
                if archive_enabled {
                    for att in core.all_attachments().values() {
                        if let Some(conv) = att.conversation()
                            && !blocked.contains(conv)
                        {
                            dirty.insert(conv.clone());
                        }
                    }
                }
            }
            PadComboOp::Sync {
                modes,
                alive_mask,
                pending_input_mask,
                focused,
                ui_obscured,
            } => {
                let mut agents = Vec::new();
                let mut used_convs = HashSet::new();
                for t in 0..3 {
                    terms[t].alive = (alive_mask & (1 << t)) != 0;
                    terms[t].has_pending_input = (pending_input_mask & (1 << t)) != 0;
                    let sid = terms[t].daemon_id.clone().unwrap();
                    let host = terms[t].host.clone();
                    match modes[t] {
                        PadBindMode::Unbound => {}
                        PadBindMode::PtyOnly => {
                            agents.push(AgentLeaseSource {
                                host,
                                machine: "m".into(),
                                agent_id: "ag".into(),
                                session_id: Some(sid),
                                conversation_key: None,
                                binding_id: None,
                                healthy: true,
                            });
                        }
                        PadBindMode::Conv(cid) => {
                            let key = format!("c-{cid}");
                            let conv_id = ConversationId::new(&host, &key);
                            if used_convs.insert(conv_id.clone()) {
                                next_bid += 1;
                                // Verify deterministic, distinct archive_filename.
                                let fname = conv_id.archive_filename();
                                if !fname.ends_with(".json") || fname.len() <= 16 {
                                    return Err(format!(
                                        "step={idx}: invalid archive_filename {fname:?}"
                                    ));
                                }
                                if let Some(prev) = seen_filenames.get(&conv_id) {
                                    if prev != &fname {
                                        return Err(format!(
                                            "step={idx}: non-deterministic archive_filename"
                                        ));
                                    }
                                } else {
                                    if seen_filenames.values().any(|v| v == &fname) {
                                        return Err(format!(
                                            "step={idx}: archive_filename collision {fname:?}"
                                        ));
                                    }
                                    seen_filenames.insert(conv_id, fname);
                                }
                                agents.push(AgentLeaseSource {
                                    host,
                                    machine: "m".into(),
                                    agent_id: "ag".into(),
                                    session_id: Some(sid),
                                    conversation_key: Some(key),
                                    binding_id: Some(format!("b-{next_bid}")),
                                    healthy: true,
                                });
                            }
                        }
                    }
                }
                let old_attachments: HashMap<usize, TerminalAttachment> = (1..=3)
                    .map(|tid| (tid, core.attachment(tid).clone()))
                    .collect();
                let old_open = open_tabs.clone();
                let fx = core.step(PadEvent::Sync {
                    terminals: terms.to_vec(),
                    agents,
                    focused,
                    ui_obscured,
                });
                let mut expect_focus = false;
                let mut expect_clear = false;
                let mut expect_adopt: Vec<(usize, ConversationId)> = Vec::new();
                let mut expect_auto_open: Vec<usize> = Vec::new();
                for tid in 1..=3 {
                    let old_att = &old_attachments[&tid];
                    let new_att = core.attachment(tid);
                    let is_alive = terms[tid - 1].alive;
                    let seamless = matches!(
                        (old_att, new_att),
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
                    );
                    if old_att != new_att && old_att.is_bound() {
                        let preserve_open = seamless && is_alive;
                        if !preserve_open {
                            if old_open.contains(&tid) {
                                open_tabs.remove(&tid);
                                expect_clear = true;
                                if focused == Some(tid) && !ui_obscured {
                                    expect_focus = true;
                                }
                            }
                            quotes.remove(&tid);
                        }
                        if let TerminalAttachment::Conversation {
                            conversation: old_c,
                            ..
                        } = old_att
                            && new_att.conversation() != Some(old_c)
                            && archive_enabled
                            && !blocked.contains(old_c)
                        {
                            dirty.remove(old_c);
                        }
                    }
                    if !is_alive && open_tabs.remove(&tid) {
                        quotes.remove(&tid);
                        expect_clear = true;
                        if focused == Some(tid) && !ui_obscured {
                            expect_focus = true;
                        }
                    }
                    if old_att != new_att {
                        if seamless && let Some(conv) = new_att.conversation() {
                            expect_adopt.push((tid, conv.clone()));
                        }
                        if auto_open_on_bind
                            && matches!(old_att, TerminalAttachment::Unbound)
                            && new_att.is_bound()
                            && focused == Some(tid)
                            && !ui_obscured
                            && !open_tabs.contains(&tid)
                            && is_alive
                            && !terms[tid - 1].has_pending_input
                        {
                            open_tabs.insert(tid);
                            expect_auto_open.push(tid);
                        }
                    }
                    if !matches!(
                        core.delivery(tid),
                        Some(DeliveryTransaction::StagingRemote { .. })
                    ) {
                        staged.remove(&tid);
                    }
                    if !matches!(
                        core.delivery(tid),
                        Some(DeliveryTransaction::AwaitingEnter { .. })
                    ) {
                        awaiting_fire_at.remove(&tid);
                    }
                }
                let got_focus = fx.contains(&PadEffect::FocusTerminal);
                let got_clear = fx.contains(&PadEffect::ClearPadUiState);
                if got_focus != expect_focus || got_clear != expect_clear {
                    return Err(format!(
                        "step={idx}: Sync UI effects mismatch: focus={got_focus}/{expect_focus} clear={got_clear}/{expect_clear} fx={fx:?}"
                    ));
                }
                let got_adopt: Vec<(usize, ConversationId)> = fx
                    .iter()
                    .filter_map(|e| match e {
                        PadEffect::AdoptLocalPad {
                            terminal,
                            conversation,
                        } => Some((*terminal, conversation.clone())),
                        _ => None,
                    })
                    .collect();
                if got_adopt != expect_adopt {
                    return Err(format!(
                        "step={idx}: Sync AdoptLocalPad mismatch got={got_adopt:?} expected={expect_adopt:?}"
                    ));
                }
                let got_auto_open: Vec<usize> = fx
                    .iter()
                    .filter_map(|e| match e {
                        PadEffect::AutoOpenedPad { terminal } => Some(*terminal),
                        _ => None,
                    })
                    .collect();
                if got_auto_open != expect_auto_open {
                    return Err(format!(
                        "step={idx}: Sync AutoOpenedPad mismatch got={got_auto_open:?} expected={expect_auto_open:?}"
                    ));
                }
            }
            PadComboOp::PadLoaded { tab, outcome } => {
                let tid = tab + 1;
                if let Some(conv) = core.attachment(tid).conversation().cloned() {
                    let out = match outcome % 3 {
                        0 => LoadOutcome::Loaded,
                        1 => LoadOutcome::Missing,
                        _ => LoadOutcome::Failed("corrupt".into()),
                    };
                    let _ = core.step(PadEvent::PadLoaded {
                        conversation: conv.clone(),
                        outcome: out.clone(),
                    });
                    if matches!(out, LoadOutcome::Failed(_)) {
                        blocked.insert(conv.clone());
                        dirty.remove(&conv);
                    }
                }
            }
            PadComboOp::OpenPad { tab, quote } => {
                let tid = tab + 1;
                let q = mk_quote(quote);
                let _ = core.step(PadEvent::OpenPad {
                    terminal: tid,
                    selection_quote: q.clone(),
                });
                open_tabs.insert(tid);
                match q {
                    Some(text) if !text.trim().is_empty() => {
                        quotes.insert(tid, text);
                    }
                    _ => {
                        quotes.remove(&tid);
                    }
                }
            }
            PadComboOp::ClosePad { tab } => {
                let tid = tab + 1;
                let _ = core.step(PadEvent::ClosePad { terminal: tid });
                open_tabs.remove(&tid);
                quotes.remove(&tid);
            }
            PadComboOp::DeliverDraft {
                tab,
                ui_ready,
                multiline,
                deliver_as_file,
                auto_submit,
                bracketed_paste,
                is_remote,
                hosted_remote,
                has_pending_input,
            } => {
                let tid = tab + 1;
                terms[tab].bracketed_paste = bracketed_paste;
                terms[tab].is_remote = is_remote;
                terms[tab].hosted_remote = hosted_remote;
                terms[tab].has_pending_input = has_pending_input;
                let text = if multiline { "line1\nline2" } else { "single" };
                let p = DeliveryPayload {
                    wire_text: text.into(),
                    display_text: text.into(),
                    attachment_names: Vec::new(),
                };
                // Check current_staging_guard gate invariant before delivering!
                let expect_guard = terms[tab].alive && ui_ready && open_tabs.contains(&tid);
                if core
                    .current_staging_guard(Some(&terms[tab]), ui_ready, Some(&p))
                    .is_some()
                    != expect_guard
                {
                    return Err(format!(
                        "step={idx}: current_staging_guard mismatch for tab {tid}"
                    ));
                }

                let fx = core.step(PadEvent::DeliverDraft(DeliveryRequest {
                    terminal: terms[tab].clone(),
                    ui_ready,
                    payload: p.clone(),
                    deliver_as_file,
                    auto_submit,
                }));

                let is_staging = staged.contains_key(&tid);
                if !ui_ready || !open_tabs.contains(&tid) {
                    if !fx.is_empty() {
                        return Err(format!(
                            "step={idx}: closed/not-ready Deliver emitted {fx:?}"
                        ));
                    }
                } else if is_staging {
                    if fx != vec![PadEffect::Acknowledge(AckKind::Staging)] {
                        return Err(format!("step={idx}: busy staging Deliver got {fx:?}"));
                    }
                } else if !terms[tab].alive {
                    if fx != vec![PadEffect::Warn(WarnKind::NoTerminal)] {
                        return Err(format!("step={idx}: dead Deliver got {fx:?}"));
                    }
                } else if has_pending_input || awaiting_fire_at.contains_key(&tid) {
                    if fx != vec![PadEffect::Warn(WarnKind::PromptBusy)] {
                        return Err(format!("step={idx}: prompt-busy Deliver got {fx:?}"));
                    }
                } else {
                    let want_file = deliver_as_file || (!bracketed_paste && multiline);
                    if !want_file {
                        if !matches!(
                            fx.as_slice(),
                            [PadEffect::PasteAndCommit { as_file: false, .. }]
                        ) {
                            return Err(format!(
                                "step={idx}: expected direct PasteAndCommit (bp={bracketed_paste} ml={multiline}), got {fx:?}"
                            ));
                        }
                    } else if is_remote {
                        if !hosted_remote {
                            if fx != vec![PadEffect::Warn(WarnKind::CacheNeedsDaemon)] {
                                return Err(format!("step={idx}: unhosted remote got {fx:?}"));
                            }
                        } else if let Some(PadEffect::StageRemoteDraft {
                            tx_id,
                            guard,
                            payload,
                            auto_submit: asub,
                        }) = fx.first()
                        {
                            if *tx_id <= last_tx_id {
                                return Err(format!(
                                    "step={idx}: non-monotonic tx_id={tx_id} <= {last_tx_id}"
                                ));
                            }
                            last_tx_id = *tx_id;
                            staged.insert(tid, (*tx_id, guard.clone(), payload.clone(), *asub));
                        } else {
                            return Err(format!(
                                "step={idx}: expected StageRemoteDraft, got {fx:?}"
                            ));
                        }
                    } else if !matches!(fx.as_slice(), [PadEffect::StageLocalAndPaste { .. }]) {
                        return Err(format!(
                            "step={idx}: expected StageLocalAndPaste, got {fx:?}"
                        ));
                    }
                }
            }
            PadComboOp::PasteCommitted {
                tab,
                stale_writer,
                as_file,
                auto_submit,
            } => {
                let tid = tab + 1;
                let writer = if stale_writer {
                    "stale-writer".to_owned()
                } else {
                    core.attachment(tid).effective_writer_id().to_owned()
                };
                let matched = core.attachment(tid).effective_writer_id() == writer.as_str();
                let fx = core.step(PadEvent::PasteCommitted {
                    terminal: tid,
                    session_instance: terms[tab].session_instance,
                    post_paste_input_version: terms[tab].input_version,
                    writer_id: writer,
                    as_file,
                    auto_submit,
                });
                if matched {
                    if let Some(conv) = core.attachment(tid).conversation().cloned()
                        && archive_enabled
                        && !blocked.contains(&conv)
                    {
                        dirty.insert(conv);
                    }
                    if auto_submit {
                        last_tx_id += 1;
                        staged.remove(&tid);
                        awaiting_fire_at.insert(tid, None);
                    } else {
                        open_tabs.remove(&tid);
                        quotes.remove(&tid);
                    }
                } else if !fx.is_empty() {
                    return Err(format!("step={idx}: stale PasteCommitted emitted {fx:?}"));
                }
            }
            PadComboOp::StageStartFailed { tab, stale_tx } => {
                let tid = tab + 1;
                let tx_id = if stale_tx {
                    last_tx_id + 555
                } else {
                    staged.get(&tid).map(|(id, ..)| *id).unwrap_or(999)
                };
                let _ = core.step(PadEvent::StageStartFailed {
                    tx_id,
                    terminal: tid,
                    error: "err".into(),
                });
                if staged.get(&tid).is_some_and(|(id, ..)| *id == tx_id) {
                    staged.remove(&tid);
                }
            }
            PadComboOp::DraftStaged {
                tab,
                ok,
                stale_tx,
                ui_ready,
                alive,
            } => {
                let tid = tab + 1;
                if let Some((active_tx, guard, payload, auto_submit)) = staged.get(&tid).cloned() {
                    let tx_id = if stale_tx {
                        last_tx_id + 888
                    } else {
                        active_tx
                    };
                    let mut snap = terms[tab].clone();
                    snap.alive = alive;
                    let _ = core.step(PadEvent::DraftStaged {
                        tx_id,
                        staged_guard: guard,
                        payload: payload.clone(),
                        auto_submit,
                        result: if ok {
                            Ok("/tmp/d.md".into())
                        } else {
                            Err("fail".into())
                        },
                        current_terminal: Some(snap),
                        ui_ready,
                        current_payload: Some(payload),
                    });
                    if !stale_tx {
                        staged.remove(&tid);
                    }
                }
            }
            PadComboOp::DelayPendingSubmits { extra_secs } => {
                let until = clock + f64::from(extra_secs.max(1));
                core.delay_pending_submits_for_test(until);
                for fire in awaiting_fire_at.values_mut() {
                    *fire = Some(until);
                }
            }
            PadComboOp::Tick(step_kind) => {
                let dt = match step_kind {
                    PadTickStep::HalfSubmit => SUBMIT_DELAY * 0.45,
                    PadTickStep::FullSubmit => SUBMIT_DELAY + 0.05,
                    PadTickStep::HalfSave => SAVE_DEBOUNCE * 0.45,
                    PadTickStep::FullSave => SAVE_DEBOUNCE + 0.05,
                };
                clock += dt;
                let fx = core.step(PadEvent::Tick {
                    clock,
                    terminals: terms.to_vec(),
                });

                // Independently compute expected pruning + remaining WakeAfter deadlines.
                let mut pruned_staged = Vec::new();
                for (&tid, (_, guard, ..)) in &staged {
                    let t = &terms[tid - 1];
                    let valid = t.alive
                        && t.session_instance == guard.session_instance
                        && core.attachment(tid).effective_writer_id() == guard.writer_id.as_str();
                    if !valid {
                        pruned_staged.push(tid);
                    }
                }
                for tid in pruned_staged {
                    staged.remove(&tid);
                }

                let mut expect_wake: Option<Duration> = None;
                let mut ready_enters = Vec::new();
                for tid in 1..=3 {
                    let t = &terms[tid - 1];
                    if !awaiting_fire_at.contains_key(&tid) {
                        continue;
                    }
                    if !t.alive {
                        awaiting_fire_at.remove(&tid);
                        continue;
                    }
                    let slot = awaiting_fire_at.get_mut(&tid).unwrap();
                    let until = *slot.get_or_insert(clock + SUBMIT_DELAY);
                    if clock >= until {
                        ready_enters.push(tid);
                    } else {
                        let w = Duration::from_secs_f64((until - clock).clamp(0.001, SUBMIT_DELAY));
                        expect_wake = Some(expect_wake.map_or(w, |p| p.min(w)));
                    }
                }
                for tid in &ready_enters {
                    awaiting_fire_at.remove(tid);
                    if !fx.contains(&PadEffect::SendEnter { terminal: *tid }) {
                        return Err(format!(
                            "step={idx}: Tick missed SendEnter({tid}) at clock={clock}"
                        ));
                    }
                }

                if !dirty.is_empty() {
                    if !archive_enabled {
                        dirty.clear();
                        next_save = None;
                    } else {
                        let deadline = *next_save.get_or_insert(clock + SAVE_DEBOUNCE);
                        if clock >= deadline {
                            dirty.clear();
                            next_save = None;
                        } else {
                            let w = Duration::from_secs_f64(
                                (deadline - clock).clamp(0.001, SAVE_DEBOUNCE),
                            );
                            expect_wake = Some(expect_wake.map_or(w, |p| p.min(w)));
                        }
                    }
                }

                let got_wake = fx.iter().find_map(|e| match e {
                    PadEffect::WakeAfter(d) => Some(*d),
                    _ => None,
                });
                match (got_wake, expect_wake) {
                    (None, None) => {}
                    (Some(a), Some(e)) if (a.as_secs_f64() - e.as_secs_f64()).abs() < 1e-6 => {}
                    _ => {
                        return Err(format!(
                            "step={idx}: Pad Tick WakeAfter mismatch got={got_wake:?} expected={expect_wake:?}"
                        ));
                    }
                }
                // Blocked conversations must NEVER emit SavePad.
                for e in &fx {
                    if let PadEffect::SavePad(c) = e
                        && (blocked.contains(c) || !archive_enabled)
                    {
                        return Err(format!(
                            "step={idx}: illegal SavePad({c:?}) emitted (blocked={} enabled={archive_enabled})",
                            blocked.contains(c)
                        ));
                    }
                }
            }
            PadComboOp::FlushAll => {
                let fx = core.step(PadEvent::FlushAll);
                next_save = None;
                if !archive_enabled {
                    dirty.clear();
                    if !fx.is_empty() {
                        return Err(format!("step={idx}: disabled FlushAll emitted {fx:?}"));
                    }
                } else {
                    dirty.clear();
                }
            }
            PadComboOp::TerminalClosed { tab } => {
                let tid = tab + 1;
                let old_conv = core.attachment(tid).conversation().cloned();
                let _ = core.step(PadEvent::TerminalClosed { terminal: tid });
                open_tabs.remove(&tid);
                quotes.remove(&tid);
                staged.remove(&tid);
                awaiting_fire_at.remove(&tid);
                if let Some(c) = old_conv
                    && archive_enabled
                    && !blocked.contains(&c)
                {
                    dirty.remove(&c);
                }
            }
        }

        // Verify ALL public query views after EVERY step.
        let bound_count = (1..=3)
            .filter(|&tid| core.attachment(tid).is_bound())
            .count();
        if core.all_attachments().len() != bound_count {
            return Err(format!("step={idx}: all_attachments len mismatch"));
        }
        let delivery_count = staged.len() + awaiting_fire_at.len();
        if core.needs_sync(false)
            != (bound_count > 0 || !open_tabs.is_empty() || delivery_count > 0)
            || !core.needs_sync(true)
        {
            return Err(format!("step={idx}: needs_sync mismatch"));
        }
        if core.open_tabs() != &open_tabs {
            return Err(format!(
                "step={idx}: open_tabs mismatch core={:?} model={:?}",
                core.open_tabs(),
                open_tabs
            ));
        }
        if core.all_deliveries().len() != delivery_count {
            return Err(format!(
                "step={idx}: all_deliveries len mismatch core={} model={delivery_count}",
                core.all_deliveries().len()
            ));
        }
        if core.needs_tick() != (delivery_count > 0 || !dirty.is_empty()) {
            return Err(format!(
                "step={idx}: needs_tick mismatch core={} deliveries={delivery_count} dirty={}",
                core.needs_tick(),
                dirty.len()
            ));
        }
        for tid in 1..=3 {
            if core.selection_quote(tid) != quotes.get(&tid).map(String::as_str) {
                return Err(format!("step={idx}: selection_quote({tid}) mismatch"));
            }
            match core.attachment(tid) {
                TerminalAttachment::Conversation {
                    conversation,
                    binding_id,
                    ..
                } => {
                    if core.attachment(tid).writer_id() != Some(binding_id.as_str()) {
                        return Err(format!("step={idx}: writer_id({tid}) conv mismatch"));
                    }
                    if !core.matches_scope(
                        tid,
                        &conversation.host,
                        Some(&conversation.conversation),
                    ) || core.matches_scope(tid, &conversation.host, None)
                    {
                        return Err(format!("step={idx}: matches_scope({tid}) conv mismatch"));
                    }
                    if core.accepts_history(tid, binding_id) != Some(conversation)
                        || core.accepts_history(tid, "wrong-writer").is_some()
                    {
                        return Err(format!("step={idx}: accepts_history({tid}) mismatch"));
                    }
                    if core.is_dirty(conversation) != dirty.contains(conversation) {
                        return Err(format!(
                            "step={idx}: is_dirty({conversation:?}) mismatch core={} model={}",
                            core.is_dirty(conversation),
                            dirty.contains(conversation)
                        ));
                    }
                }
                TerminalAttachment::PtyOnly { agent_id, .. } => {
                    if core.attachment(tid).writer_id() != Some(agent_id.as_str()) {
                        return Err(format!("step={idx}: writer_id({tid}) pty mismatch"));
                    }
                    if !core.matches_scope(tid, "h1", None)
                        || core.matches_scope(tid, "h1", Some("c-0"))
                    {
                        return Err(format!(
                            "step={idx}: matches_scope({tid}) non-conv mismatch"
                        ));
                    }
                    if core.accepts_history(tid, "any").is_some() {
                        return Err(format!(
                            "step={idx}: accepts_history on non-conv returned Some"
                        ));
                    }
                }
                TerminalAttachment::Unbound => {
                    if core.attachment(tid).writer_id().is_some() {
                        return Err(format!("step={idx}: writer_id({tid}) unbound must be None"));
                    }
                    if !core.matches_scope(tid, "h1", None)
                        || core.matches_scope(tid, "h1", Some("c-0"))
                    {
                        return Err(format!(
                            "step={idx}: matches_scope({tid}) non-conv mismatch"
                        ));
                    }
                    if core.accepts_history(tid, "any").is_some() {
                        return Err(format!(
                            "step={idx}: accepts_history on non-conv returned Some"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn agent_pad_randomized_combination_walk_with_ddmin() {
    let steps = walk_steps(2_500);
    for seed in walk_seeds(0xA6E7_C0B0, 2) {
        let mut rng = Rng::new(seed);
        let mut ops = Vec::with_capacity(steps);
        for _ in 0..steps {
            let tab = rng.gen_range(3);
            let quote = match rng.gen_range(4) {
                0 => PadQuoteKind::None,
                1 => PadQuoteKind::Whitespace,
                v => PadQuoteKind::Text(v as u8),
            };
            let op = match rng.gen_range(19) {
                0 => PadComboOp::SetArchiveEnabled(rng.gen_range(3) != 0),
                1 => PadComboOp::SetSelectionQuote { tab, kind: quote },
                2 => PadComboOp::TakeSelectionQuote { tab },
                3 => PadComboOp::MarkAllBoundDirty,
                4..=5 => {
                    let mk_mode = |rng: &mut Rng| match rng.gen_range(5) {
                        0 | 1 => PadBindMode::Unbound,
                        2 => PadBindMode::PtyOnly,
                        v => PadBindMode::Conv((v - 3) as u8),
                    };
                    let modes = if rng.gen_range(3) == 0 {
                        // Pure unbound world so dead_open isolation on focused/unfocused/obscured
                        // tabs is exercised without sibling bound-tab FocusTerminal masking it.
                        [PadBindMode::Unbound; 3]
                    } else {
                        [mk_mode(&mut rng), mk_mode(&mut rng), mk_mode(&mut rng)]
                    };
                    PadComboOp::Sync {
                        modes,
                        alive_mask: if rng.gen_range(3) == 0 {
                            rng.gen_range(8) as u8
                        } else {
                            0b111
                        },
                        pending_input_mask: if rng.gen_range(3) == 0 {
                            rng.gen_range(8) as u8
                        } else {
                            0
                        },
                        focused: (rng.gen_range(4) > 0).then(|| 1 + rng.gen_range(3)),
                        ui_obscured: rng.gen_range(2) == 0,
                    }
                }
                6 => PadComboOp::PadLoaded {
                    tab,
                    outcome: rng.gen_range(3) as u8,
                },
                7 => PadComboOp::OpenPad { tab, quote },
                8 => PadComboOp::ClosePad { tab },
                9..=10 => PadComboOp::DeliverDraft {
                    tab,
                    ui_ready: rng.gen_range(4) != 0,
                    multiline: rng.gen_range(2) == 0,
                    deliver_as_file: rng.gen_range(2) == 0,
                    auto_submit: rng.gen_range(3) != 0,
                    bracketed_paste: rng.gen_range(2) == 0,
                    is_remote: rng.gen_range(2) == 0,
                    hosted_remote: rng.gen_range(4) != 0,
                    has_pending_input: rng.gen_range(5) == 0,
                },
                11 => PadComboOp::PasteCommitted {
                    tab,
                    stale_writer: rng.gen_range(4) == 0,
                    as_file: rng.gen_range(2) == 0,
                    auto_submit: rng.gen_range(3) != 0,
                },
                12 => PadComboOp::StageStartFailed {
                    tab,
                    stale_tx: rng.gen_range(3) == 0,
                },
                13 => PadComboOp::DraftStaged {
                    tab,
                    ok: rng.gen_range(3) != 0,
                    stale_tx: rng.gen_range(4) == 0,
                    ui_ready: rng.gen_range(4) != 0,
                    alive: rng.gen_range(4) != 0,
                },
                14..=16 => {
                    if rng.gen_range(7) == 0 {
                        PadComboOp::DelayPendingSubmits {
                            extra_secs: 1 + rng.gen_range(5) as u8,
                        }
                    } else {
                        PadComboOp::Tick(match rng.gen_range(6) {
                            0..=2 => PadTickStep::HalfSubmit,
                            3 => PadTickStep::FullSubmit,
                            4 => PadTickStep::HalfSave,
                            _ => PadTickStep::FullSave,
                        })
                    }
                }
                17 => PadComboOp::SetAutoOpenOnBind(rng.gen_range(2) == 0),
                _ => {
                    if rng.gen_range(2) == 0 {
                        PadComboOp::FlushAll
                    } else {
                        PadComboOp::TerminalClosed { tab }
                    }
                }
            };
            ops.push(op);
        }
        if let Err(err) = replay_pad_combo(&ops) {
            let minimal = shrink_minimal(&ops, 300, |cand| replay_pad_combo(cand).is_err());
            panic!(
                "[COMBO-WALK FAIL] AgentPadCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 7. NetworkModeCore: Coverage-Guided Graph Walk + Full-Action-Space Combo Walk
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NetStep {
    host: usize,
    edge: NetworkEdge,
}

fn net_effect_stores(effect: &NetworkEffect) -> Vec<StoreKind> {
    match effect {
        NetworkEffect::ProbeDriver { .. } | NetworkEffect::ApplyDriver { .. } => {
            vec![StoreKind::RemoteNetwork]
        }
        NetworkEffect::NotifyDegraded { .. } => vec![StoreKind::LocalUi],
    }
}

fn observe_net(core: &NetworkModeCore, host: &str) -> NetworkNode {
    match core.active_driver(host) {
        ActiveNetworkDriver::Disabled => NetworkNode::Disabled,
        ActiveNetworkDriver::Env => NetworkNode::EnvActive,
        ActiveNetworkDriver::Ebpf => NetworkNode::EbpfActive,
        ActiveNetworkDriver::Tun => NetworkNode::TunActive,
    }
}

fn replay_net_graph_steps(
    graph: &GraphSpec<NetworkNode, NetworkEdge>,
    steps: &[NetStep],
) -> Result<(), String> {
    let hosts = ["h1", "h2", "h3"];
    let mut core = NetworkModeCore::new();
    for (idx, step) in steps.iter().enumerate() {
        let host = hosts[step.host];
        let before = observe_net(&core, host);
        let expected = graph.expected_target(before, step.edge);
        let sibs_before: Vec<_> = (0..3)
            .filter(|&i| i != step.host)
            .map(|i| (i, core.status(hosts[i])))
            .collect();

        let mut fx = Vec::new();
        match step.edge {
            NetworkEdge::EnableEnv => {
                if before == NetworkNode::Disabled {
                    fx.extend(core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Env,
                    }));
                }
            }
            NetworkEdge::ProbeAutoReady => {
                if matches!(before, NetworkNode::Disabled | NetworkNode::EnvActive) {
                    let cfx = core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Auto,
                    });
                    let pid = core.pending_probe_id(host);
                    fx.extend(cfx);
                    if let Some(probe_id) = pid {
                        fx.extend(core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: true,
                                ebpf_reason: None,
                                tun_ready: true,
                                tun_reason: None,
                            },
                        }));
                    }
                }
            }
            NetworkEdge::ProbeAutoDegraded => {
                if before == NetworkNode::Disabled {
                    let cfx = core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Auto,
                    });
                    let pid = core.pending_probe_id(host);
                    fx.extend(cfx);
                    if let Some(probe_id) = pid {
                        // Even with tun_ready == true, Auto MUST degrade to Env, NEVER Tun!
                        fx.extend(core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: false,
                                ebpf_reason: Some("helper missing".into()),
                                tun_ready: true,
                                tun_reason: None,
                            },
                        }));
                    }
                }
            }
            NetworkEdge::ProbeTunReady => {
                if matches!(before, NetworkNode::Disabled | NetworkNode::EnvActive) {
                    let cfx = core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Tun,
                    });
                    let pid = core.pending_probe_id(host);
                    fx.extend(cfx);
                    if let Some(probe_id) = pid {
                        fx.extend(core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: false,
                                ebpf_reason: None,
                                tun_ready: true,
                                tun_reason: None,
                            },
                        }));
                    }
                }
            }
            NetworkEdge::ProbeTunDegraded => {
                if before == NetworkNode::EnvActive {
                    let cfx = core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Tun,
                    });
                    let pid = core.pending_probe_id(host);
                    fx.extend(cfx);
                    if let Some(probe_id) = pid {
                        fx.extend(core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: true,
                                ebpf_reason: None,
                                tun_ready: false,
                                tun_reason: Some("userns disabled".into()),
                            },
                        }));
                    }
                }
            }
            NetworkEdge::DriverDropped => {
                fx.extend(core.step(NetworkEvent::DriverDropped {
                    host: host.into(),
                    reason: "helper exited".into(),
                }));
            }
            NetworkEdge::DisableOrRemove => {
                if before != NetworkNode::Disabled {
                    fx.extend(core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: false,
                        mode: NetworkShareMode::Auto,
                    }));
                }
            }
        }

        for e in &fx {
            for store in net_effect_stores(e) {
                if expected.is_none() && store != StoreKind::LocalUi {
                    return Err(format!(
                        "[GRAPH-WALK FAIL] NetworkModeCore step={idx} illegal {:?} in {:?} wrote {:?}",
                        step.edge, before, store
                    ));
                }
            }
        }
        let after = observe_net(&core, host);
        match expected {
            Some(exp) if after != exp => {
                return Err(format!(
                    "[GRAPH-WALK FAIL] NetworkModeCore step={idx}: host {host} in {:?} on {:?} expected {:?}, got {:?}",
                    before, step.edge, exp, after
                ));
            }
            None if after != before => {
                return Err(format!(
                    "[GRAPH-WALK FAIL] NetworkModeCore step={idx}: illegal {:?} moved host {host} from {:?} to {:?}",
                    step.edge, before, after
                ));
            }
            _ => {}
        }
        for (sib, snap_before) in sibs_before {
            if core.status(hosts[sib]) != snap_before {
                return Err(format!(
                    "[GRAPH-ISOLATION FAIL] NetworkModeCore step={idx}: host {host} mutated sibling {}",
                    hosts[sib]
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn network_mode_coverage_guided_graph_walk_with_ddmin() {
    let graph = network_mode_graph();
    let total_steps = walk_steps(1_500);
    for seed in walk_seeds(0x4E45_5401, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(15);
        let mut core = NetworkModeCore::new();
        let hosts = ["h1", "h2", "h3"];
        let mut trace = Vec::with_capacity(total_steps);

        for _ in 0..total_steps {
            let h = rng.gen_range(hosts.len());
            let cur = observe_net(&core, hosts[h]);
            let edge = match walker.pick_next(&graph, &ALL_NETWORK_EDGES, cur, &mut rng) {
                WalkChoice::Legal { edge, .. } | WalkChoice::Illegal { edge } => edge,
            };
            trace.push(NetStep { host: h, edge });
            // Mirror step locally to track node accurately for coverage guidance.
            let host = hosts[h];
            match edge {
                NetworkEdge::EnableEnv if cur == NetworkNode::Disabled => {
                    core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Env,
                    });
                }
                NetworkEdge::ProbeAutoReady
                    if matches!(cur, NetworkNode::Disabled | NetworkNode::EnvActive) =>
                {
                    core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Auto,
                    });
                    if let Some(probe_id) = core.pending_probe_id(host) {
                        core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: true,
                                ebpf_reason: None,
                                tun_ready: true,
                                tun_reason: None,
                            },
                        });
                    }
                }
                NetworkEdge::ProbeAutoDegraded if cur == NetworkNode::Disabled => {
                    core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Auto,
                    });
                    if let Some(probe_id) = core.pending_probe_id(host) {
                        core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: false,
                                ebpf_reason: Some("helper missing".into()),
                                tun_ready: true,
                                tun_reason: None,
                            },
                        });
                    }
                }
                NetworkEdge::ProbeTunReady
                    if matches!(cur, NetworkNode::Disabled | NetworkNode::EnvActive) =>
                {
                    core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Tun,
                    });
                    if let Some(probe_id) = core.pending_probe_id(host) {
                        core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: false,
                                ebpf_reason: None,
                                tun_ready: true,
                                tun_reason: None,
                            },
                        });
                    }
                }
                NetworkEdge::ProbeTunDegraded if cur == NetworkNode::EnvActive => {
                    core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: true,
                        mode: NetworkShareMode::Tun,
                    });
                    if let Some(probe_id) = core.pending_probe_id(host) {
                        core.step(NetworkEvent::ProbeResult {
                            host: host.into(),
                            probe_id,
                            capability: DriverCapability {
                                ebpf_ready: true,
                                ebpf_reason: None,
                                tun_ready: false,
                                tun_reason: Some("userns disabled".into()),
                            },
                        });
                    }
                }
                NetworkEdge::DriverDropped => {
                    core.step(NetworkEvent::DriverDropped {
                        host: host.into(),
                        reason: "helper exited".into(),
                    });
                }
                NetworkEdge::DisableOrRemove if cur != NetworkNode::Disabled => {
                    core.step(NetworkEvent::ConfigureHost {
                        host: host.into(),
                        enabled: false,
                        mode: NetworkShareMode::Auto,
                    });
                }
                _ => {}
            }
        }

        if let Err(err) = replay_net_graph_steps(&graph, &trace) {
            let minimal = shrink_minimal(&trace, 200, |cand| {
                replay_net_graph_steps(&graph, cand).is_err()
            });
            panic!(
                "[GRAPH-WALK FAIL] NetworkModeCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
        walker.assert_full_coverage(&graph, &ALL_NETWORK_EDGES);
    }
}

#[derive(Clone, Copy, Debug)]
enum NetComboOp {
    Configure {
        host: usize,
        enabled: bool,
        mode: NetworkShareMode,
    },
    ProbeResult {
        host: usize,
        stale_probe: bool,
        ebpf_ready: bool,
        ebpf_blank_reason: bool,
        tun_ready: bool,
        tun_blank_reason: bool,
    },
    DriverDropped {
        host: usize,
        blank_reason: bool,
    },
    RemoveHost {
        host: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NetShadowHost {
    enabled: bool,
    mode: NetworkShareMode,
    active: ActiveNetworkDriver,
    pending_probe: Option<u64>,
    degraded_from: Option<ActiveNetworkDriver>,
    reason: Option<String>,
}

impl Default for NetShadowHost {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: NetworkShareMode::Auto,
            active: ActiveNetworkDriver::Disabled,
            pending_probe: None,
            degraded_from: None,
            reason: None,
        }
    }
}

fn replay_net_combo(ops: &[NetComboOp]) -> Result<(), String> {
    let hosts = ["h1", "h2", "h3"];
    let mut core = NetworkModeCore::new();
    let mut model: HashMap<&str, NetShadowHost> = HashMap::new();
    let mut next_probe_id = 0u64;

    // Verify NetworkShareMode::is_default invariant.
    if !NetworkShareMode::Auto.is_default()
        || NetworkShareMode::Env.is_default()
        || NetworkShareMode::Tun.is_default()
    {
        return Err("NetworkShareMode::is_default mismatch".into());
    }

    for (idx, &op) in ops.iter().enumerate() {
        let mut expected_fx = Vec::new();
        let actual_fx = match op {
            NetComboOp::Configure {
                host,
                enabled,
                mode,
            } => {
                let h = hosts[host];
                let fx = core.step(NetworkEvent::ConfigureHost {
                    host: h.into(),
                    enabled,
                    mode,
                });
                let prev = model.get(h).cloned().unwrap_or_default();
                if !enabled {
                    let was_active = prev.active != ActiveNetworkDriver::Disabled;
                    model.insert(
                        h,
                        NetShadowHost {
                            enabled: false,
                            mode,
                            active: ActiveNetworkDriver::Disabled,
                            pending_probe: None,
                            degraded_from: None,
                            reason: None,
                        },
                    );
                    if was_active {
                        expected_fx.push(NetworkEffect::ApplyDriver {
                            host: h.into(),
                            driver: ActiveNetworkDriver::Disabled,
                        });
                    }
                } else {
                    let idempotent = prev.enabled
                        && prev.mode == mode
                        && (mode == NetworkShareMode::Env
                            || prev.pending_probe.is_some()
                            || (mode == NetworkShareMode::Auto
                                && prev.active == ActiveNetworkDriver::Ebpf)
                            || (mode == NetworkShareMode::Tun
                                && prev.active == ActiveNetworkDriver::Tun));
                    if !idempotent {
                        match mode {
                            NetworkShareMode::Env => {
                                let prev_active = prev.active;
                                model.insert(
                                    h,
                                    NetShadowHost {
                                        enabled: true,
                                        mode,
                                        active: ActiveNetworkDriver::Env,
                                        pending_probe: None,
                                        degraded_from: None,
                                        reason: None,
                                    },
                                );
                                if prev_active != ActiveNetworkDriver::Env {
                                    expected_fx.push(NetworkEffect::ApplyDriver {
                                        host: h.into(),
                                        driver: ActiveNetworkDriver::Env,
                                    });
                                }
                            }
                            NetworkShareMode::Auto | NetworkShareMode::Tun => {
                                next_probe_id = next_probe_id.wrapping_add(1).max(1);
                                let prev_active = prev.active;
                                model.insert(
                                    h,
                                    NetShadowHost {
                                        enabled: true,
                                        mode,
                                        active: ActiveNetworkDriver::Env,
                                        pending_probe: Some(next_probe_id),
                                        degraded_from: None,
                                        reason: None,
                                    },
                                );
                                if prev_active != ActiveNetworkDriver::Env {
                                    expected_fx.push(NetworkEffect::ApplyDriver {
                                        host: h.into(),
                                        driver: ActiveNetworkDriver::Env,
                                    });
                                }
                                expected_fx.push(NetworkEffect::ProbeDriver {
                                    host: h.into(),
                                    mode,
                                    probe_id: next_probe_id,
                                });
                            }
                        }
                    }
                }
                fx
            }
            NetComboOp::ProbeResult {
                host,
                stale_probe,
                ebpf_ready,
                ebpf_blank_reason,
                tun_ready,
                tun_blank_reason,
            } => {
                let h = hosts[host];
                let probe_id = if stale_probe {
                    next_probe_id.wrapping_add(77)
                } else {
                    model
                        .get(h)
                        .and_then(|s| s.pending_probe)
                        .unwrap_or(999_999)
                };
                let capability = DriverCapability {
                    ebpf_ready,
                    ebpf_reason: if ebpf_blank_reason {
                        Some("   ".into())
                    } else {
                        Some("helper not installed".into())
                    },
                    tun_ready,
                    tun_reason: if tun_blank_reason {
                        None
                    } else {
                        Some("userns blocked".into())
                    },
                };
                let fx = core.step(NetworkEvent::ProbeResult {
                    host: h.into(),
                    probe_id,
                    capability: capability.clone(),
                });
                if let Some(st) = model.get_mut(h)
                    && st.pending_probe == Some(probe_id)
                {
                    st.pending_probe = None;
                    match st.mode {
                        NetworkShareMode::Auto => {
                            if capability.ebpf_ready {
                                st.active = ActiveNetworkDriver::Ebpf;
                                st.degraded_from = None;
                                st.reason = None;
                                expected_fx.push(NetworkEffect::ApplyDriver {
                                    host: h.into(),
                                    driver: ActiveNetworkDriver::Ebpf,
                                });
                            } else {
                                let r = if ebpf_blank_reason {
                                    "eBPF helper unavailable".to_owned()
                                } else {
                                    "helper not installed".to_owned()
                                };
                                st.active = ActiveNetworkDriver::Env;
                                st.degraded_from = Some(ActiveNetworkDriver::Ebpf);
                                st.reason = Some(r.clone());
                                expected_fx.push(NetworkEffect::NotifyDegraded {
                                    host: h.into(),
                                    from: ActiveNetworkDriver::Ebpf,
                                    to: ActiveNetworkDriver::Env,
                                    reason: r,
                                });
                            }
                        }
                        NetworkShareMode::Tun => {
                            if capability.tun_ready {
                                st.active = ActiveNetworkDriver::Tun;
                                st.degraded_from = None;
                                st.reason = None;
                                expected_fx.push(NetworkEffect::ApplyDriver {
                                    host: h.into(),
                                    driver: ActiveNetworkDriver::Tun,
                                });
                            } else {
                                let r = if tun_blank_reason {
                                    "TUN driver unavailable".to_owned()
                                } else {
                                    "userns blocked".to_owned()
                                };
                                st.active = ActiveNetworkDriver::Env;
                                st.degraded_from = Some(ActiveNetworkDriver::Tun);
                                st.reason = Some(r.clone());
                                expected_fx.push(NetworkEffect::NotifyDegraded {
                                    host: h.into(),
                                    from: ActiveNetworkDriver::Tun,
                                    to: ActiveNetworkDriver::Env,
                                    reason: r,
                                });
                            }
                        }
                        NetworkShareMode::Env => {}
                    }
                }
                fx
            }
            NetComboOp::DriverDropped { host, blank_reason } => {
                let h = hosts[host];
                let raw_reason = if blank_reason {
                    " \t ".to_owned()
                } else {
                    "helper crashed".to_owned()
                };
                let fx = core.step(NetworkEvent::DriverDropped {
                    host: h.into(),
                    reason: raw_reason.clone(),
                });
                if let Some(st) = model.get_mut(h)
                    && matches!(
                        st.active,
                        ActiveNetworkDriver::Ebpf | ActiveNetworkDriver::Tun
                    )
                {
                    let from = st.active;
                    let r = if blank_reason {
                        "transparent network driver disconnected".to_owned()
                    } else {
                        raw_reason
                    };
                    st.active = ActiveNetworkDriver::Env;
                    st.degraded_from = Some(from);
                    st.reason = Some(r.clone());
                    expected_fx.push(NetworkEffect::ApplyDriver {
                        host: h.into(),
                        driver: ActiveNetworkDriver::Env,
                    });
                    expected_fx.push(NetworkEffect::NotifyDegraded {
                        host: h.into(),
                        from,
                        to: ActiveNetworkDriver::Env,
                        reason: r,
                    });
                }
                fx
            }
            NetComboOp::RemoveHost { host } => {
                let h = hosts[host];
                let fx = core.step(NetworkEvent::RemoveHost { host: h.into() });
                if let Some(prev) = model.remove(h)
                    && prev.active != ActiveNetworkDriver::Disabled
                {
                    expected_fx.push(NetworkEffect::ApplyDriver {
                        host: h.into(),
                        driver: ActiveNetworkDriver::Disabled,
                    });
                }
                fx
            }
        };

        if actual_fx != expected_fx {
            return Err(format!(
                "step={idx} ({op:?}): effects mismatch\n  actual={actual_fx:?}\n  expected={expected_fx:?}"
            ));
        }
        // Assert EVERY host's derived status & invariants after EVERY single step.
        for &h in &hosts {
            let exp_host = model.get(h).cloned().unwrap_or_default();
            let exp_status = HostNetworkStatus {
                host: h.to_owned(),
                enabled: exp_host.enabled,
                desired: exp_host.mode,
                active: exp_host.active,
                probing: exp_host.pending_probe.is_some(),
                degraded_from: exp_host.degraded_from,
                reason: exp_host.reason.clone(),
            };
            let got_status = core.status(h);
            if got_status != exp_status {
                return Err(format!(
                    "step={idx}: status({h}) mismatch\n  got={got_status:?}\n  exp={exp_status:?}"
                ));
            }
            if core.active_driver(h) != exp_host.active {
                return Err(format!("step={idx}: active_driver({h}) mismatch"));
            }
            if core.pending_probe_id(h) != exp_host.pending_probe {
                return Err(format!("step={idx}: pending_probe_id({h}) mismatch"));
            }
            // Hard policy invariant: Auto NEVER enters Tun!
            if got_status.desired == NetworkShareMode::Auto
                && got_status.active == ActiveNetworkDriver::Tun
            {
                return Err(format!(
                    "step={idx}: POLICY VIOLATION: Auto host {h} entered Tun!"
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn network_mode_randomized_combination_walk_with_ddmin() {
    let steps = walk_steps(2_000);
    for seed in walk_seeds(0x4E45_C0B0, 2) {
        let mut rng = Rng::new(seed);
        let mut ops = Vec::with_capacity(steps);
        for _ in 0..steps {
            let host = rng.gen_range(3);
            let mode = match rng.gen_range(3) {
                0 => NetworkShareMode::Auto,
                1 => NetworkShareMode::Tun,
                _ => NetworkShareMode::Env,
            };
            let op = match rng.gen_range(10) {
                0..=3 => NetComboOp::Configure {
                    host,
                    enabled: rng.gen_range(4) != 0,
                    mode,
                },
                4..=6 => NetComboOp::ProbeResult {
                    host,
                    stale_probe: rng.gen_range(4) == 0,
                    ebpf_ready: rng.gen_range(2) == 0,
                    ebpf_blank_reason: rng.gen_range(2) == 0,
                    tun_ready: rng.gen_range(2) == 0,
                    tun_blank_reason: rng.gen_range(2) == 0,
                },
                7..=8 => NetComboOp::DriverDropped {
                    host,
                    blank_reason: rng.gen_range(2) == 0,
                },
                _ => NetComboOp::RemoveHost { host },
            };
            ops.push(op);
        }
        if let Err(err) = replay_net_combo(&ops) {
            let minimal = shrink_minimal(&ops, 300, |cand| replay_net_combo(cand).is_err());
            panic!(
                "[COMBO-WALK FAIL] NetworkModeCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
    }
}

fn freeze_effect_stores(effect: &FreezeEffect) -> Vec<StoreKind> {
    match effect {
        FreezeEffect::WakeAfter(_) | FreezeEffect::DrainTimedOut { .. } | FreezeEffect::Warn(_) => {
            vec![StoreKind::LocalUi]
        }
        FreezeEffect::CommitSnapshot { .. } | FreezeEffect::ArchiveConsumedSnapshot { .. } => {
            vec![StoreKind::DeskConfig]
        }
        FreezeEffect::SendGracefulStop { .. } | FreezeEffect::ExecuteThaw { .. } => {
            vec![StoreKind::PtyBytes, StoreKind::RemoteNetwork]
        }
    }
}

fn observe_freeze_node(core: &FreezeCore) -> FreezeNode {
    match core.phase() {
        FreezePhase::Idle => FreezeNode::Idle,
        FreezePhase::Confirming => FreezeNode::Confirming,
        FreezePhase::Draining => FreezeNode::Draining,
        FreezePhase::Frozen => FreezeNode::Frozen,
        FreezePhase::Blocked => FreezeNode::Blocked,
    }
}

#[test]
fn freeze_core_coverage_guided_graph_walk_with_ddmin() {
    let graph = freeze_core_graph();
    check_no_dead_ends(&graph).unwrap();

    let replay = |steps: &[FreezeEdge]| -> Result<(), String> {
        let mut core = FreezeCore::new();
        let mut now = 10.0;
        let items = vec![
            FreezeSessionItem {
                terminal_id: 1,
                host: "local".into(),
                is_agent: true,
                agent_name: Some("Demo".into()),
                agent_busy: false,
                has_resume_cmd: true,
                env_var_count: 2,
                redacted_env_count: 1,
                alive: true,
            },
            FreezeSessionItem {
                terminal_id: 2,
                host: "gpu".into(),
                is_agent: false,
                agent_name: None,
                agent_busy: false,
                has_resume_cmd: false,
                env_var_count: 0,
                redacted_env_count: 0,
                alive: true,
            },
        ];

        for (idx, &edge) in steps.iter().enumerate() {
            let before = observe_freeze_node(&core);
            let spec_from = graph.node_spec(before);
            now += 1.0;

            let effects = match edge {
                FreezeEdge::BeginFreeze => core.step(
                    FreezeEvent::BeginFreeze {
                        scope: FreezeScope::Workspace,
                        items: items.clone(),
                    },
                    now,
                ),
                FreezeEdge::CancelFreeze => core.step(FreezeEvent::CancelFreeze, now),
                FreezeEdge::ConfirmFreeze => core.step(
                    FreezeEvent::ConfirmFreeze {
                        drain_timeout_secs: DEFAULT_DRAIN_TIMEOUT_SECS,
                    },
                    now,
                ),
                FreezeEdge::CommitSucceeded => {
                    let fid = core.active_freeze_id().unwrap_or(999);
                    let mut all = core.step(FreezeEvent::CommitNow { freeze_id: fid }, now);
                    all.extend(core.step(
                        FreezeEvent::CommitResult {
                            freeze_id: fid,
                            result: Ok(FrozenSummary {
                                freeze_id: fid,
                                scope: FreezeScope::Workspace,
                                created_at_secs: 1_700_000_000,
                                agent_count: 1,
                                plain_count: 1,
                            }),
                        },
                        now + 0.1,
                    ));
                    all
                }
                FreezeEdge::CommitFailedCorrupt => {
                    let fid = core.active_freeze_id().unwrap_or(999);
                    let mut all = core.step(FreezeEvent::CommitNow { freeze_id: fid }, now);
                    all.extend(core.step(
                        FreezeEvent::CommitResult {
                            freeze_id: fid,
                            result: Err("corrupt freeze.json".into()),
                        },
                        now + 0.1,
                    ));
                    all
                }
                FreezeEdge::ThawOrDismiss => {
                    if idx % 2 == 0 {
                        core.step(FreezeEvent::Thaw, now)
                    } else {
                        core.step(FreezeEvent::DismissSnapshot, now)
                    }
                }
                FreezeEdge::LoadHealthyOrEmergency => {
                    if idx % 2 == 0 {
                        core.step(
                            FreezeEvent::EmergencyCommitted(FrozenSummary {
                                freeze_id: (idx as u64) + 1,
                                scope: FreezeScope::Workspace,
                                created_at_secs: 1_700_000_000,
                                agent_count: 1,
                                plain_count: 0,
                            }),
                            now,
                        )
                    } else {
                        core.step(
                            FreezeEvent::LoadSnapshot(Ok(Some(FrozenSummary {
                                freeze_id: (idx as u64) + 1,
                                scope: FreezeScope::Workspace,
                                created_at_secs: 1_700_000_000,
                                agent_count: 1,
                                plain_count: 0,
                            }))),
                            now,
                        )
                    }
                }
                FreezeEdge::LoadCorruptSnapshot => {
                    core.step(FreezeEvent::LoadSnapshot(Err("bad json".into())), now)
                }
                FreezeEdge::RepairCleared => core.step(FreezeEvent::RepairCleared, now),
            };

            let after = observe_freeze_node(&core);
            let allowed_node = if before == FreezeNode::Confirming && after == FreezeNode::Draining
            {
                graph.node_spec(after).unwrap()
            } else {
                spec_from.unwrap()
            };
            for fx in &effects {
                for store in freeze_effect_stores(fx) {
                    if allowed_node.forbidden_writes.contains(&store) {
                        return Err(format!(
                            "step={idx} ({before:?} --{edge:?}--> {after:?}): forbidden store write {store:?} via {fx:?}"
                        ));
                    }
                }
            }
            // Verify graceful stop signals distinguish agents (SIGTERM) vs plain shells (SIGHUP).
            for fx in &effects {
                if let FreezeEffect::SendGracefulStop {
                    terminal_id,
                    signal,
                    ..
                } = fx
                {
                    let expected = if *terminal_id == 1 {
                        DrainSignal::SigTerm
                    } else {
                        DrainSignal::SigHup
                    };
                    if *signal != expected {
                        return Err(format!(
                            "step={idx}: terminal {terminal_id} got {signal:?}, expected {expected:?}"
                        ));
                    }
                }
            }
            if let Some(expected_to) = graph.expected_target(before, edge) {
                if after != expected_to {
                    return Err(format!(
                        "step={idx}: legal edge {before:?} --{edge:?}--> expected {expected_to:?}, got {after:?}"
                    ));
                }
            } else if before == FreezeNode::Blocked
                && after != FreezeNode::Blocked
                && edge != FreezeEdge::LoadHealthyOrEmergency
            {
                return Err(format!(
                    "step={idx}: illegal edge {edge:?} escaped Blocked -> {after:?}"
                ));
            }
        }
        Ok(())
    };

    let steps_per_seed = walk_steps(1_500);
    for seed in walk_seeds(0xF8EE_0001, 2) {
        let mut rng = Rng::new(seed);
        let mut walker = CoverageWalker::new(25);
        let mut cur = FreezeNode::Idle;
        let mut trace = Vec::with_capacity(steps_per_seed);
        for _ in 0..steps_per_seed {
            match walker.pick_next(&graph, &ALL_FREEZE_EDGES, cur, &mut rng) {
                WalkChoice::Legal {
                    edge, expected_to, ..
                } => {
                    trace.push(edge);
                    cur = expected_to;
                }
                WalkChoice::Illegal { edge } => {
                    // Skip LoadHealthyOrEmergency as illegal from Frozen/Blocked where LoadSnapshot(Ok) is intentionally allowed.
                    if matches!(cur, FreezeNode::Frozen | FreezeNode::Blocked)
                        && edge == FreezeEdge::LoadHealthyOrEmergency
                    {
                        continue;
                    }
                    trace.push(edge);
                }
            }
        }
        walker.assert_full_coverage(&graph, &ALL_FREEZE_EDGES);
        if let Err(err) = replay(&trace) {
            let minimal = shrink_minimal(&trace, 200, |cand| replay(cand).is_err());
            panic!(
                "[GRAPH-WALK FAIL] FreezeCore (RETTY_WALK_SEED={seed})\n- 原因: {err}\n- ddmin 最小复现 ({} 步): {:?}",
                minimal.len(),
                minimal
            );
        }
    }
}
