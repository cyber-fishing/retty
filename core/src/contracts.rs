//! State × Command × Blast-Radius contract tests for `src/core/` (see `docs/architecture.md`).
//!
//! Every core state machine is tested against three explicit contracts:
//! 1. **Command Matrix**: For each canonical control-plane state and each command/event variant,
//!    assert whether it is allowed, idempotent no-op, or guarded-rejected, plus its exact next state.
//! 2. **Blast-Radius Taxonomy (`L0`–`L3`)**: Every emitted `Effect` is exhaustively classified
//!    (no wildcard `_ =>` matches) so adding a new effect forces declaring its impact level and
//!    target scope at compile time.
//! 3. **Frame Conditions (Horizontal Isolation)**: Every command runs inside a multi-entity world
//!    (sibling terminals, sibling conversations, sibling hosts). Unrelated siblings are snapshotted
//!    before and after `step()` and must remain bit-for-bit identical, with zero effects targeting them.

use std::collections::{HashMap, HashSet};

use super::agent_pad::{
    AckKind, AgentLeaseSource, AgentPadCore, ConversationId, DeliveryPayload, DeliveryRequest,
    DeliveryTransaction, Effect, Event, LoadOutcome, PadKey, SAVE_DEBOUNCE, SUBMIT_DELAY,
    TargetGuard, TerminalAttachment, TerminalSnapshot, WarnKind,
};
use super::freeze::{
    DEFAULT_DRAIN_TIMEOUT_SECS, DrainSignal, FreezeCore, FreezeEffect, FreezeEvent, FreezePhase,
    FreezeScope, FreezeSessionItem, FreezeWarn, FrozenSummary,
};
use super::host_lifecycle::{HostEffect, HostEvent, HostIdentity, HostLifecycleCore};
use super::notify::{
    AlertKind, BELL_COOLDOWN_SECS, CHIME_MIN_GAP_SECS, DEFAULT_SETTLE_DELAY_SECS,
    MAX_VISIBLE_ALERTS, NotifyCore, NotifyEffect, NotifyEvent, NotifyPolicy, NotifyScope,
    SessionActivity, SessionSignalSnapshot, URGENT_SETTLE_DELAY_SECS, merge_activity,
};
use super::paste_guard::{
    PasteAck, PasteEffect, PasteEvent, PasteGuard, PasteSessionSnapshot, PasteUploadCore,
};

/// Vertical blast-radius hierarchy across the 5-node Retty architecture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BlastRadius {
    /// Pure in-memory state update or idempotent no-op (zero external effects).
    L0MemoryOnly,
    /// Local UI feedback, overlay clearing, focus hint, or frame wake timer only.
    L1LocalUi,
    /// Local single-writer disk persistence (`scratchpads/` archive load/save/upload-cancel).
    L2LocalPersistence,
    /// High-risk external side effects: writing PTY input bytes or remote host/daemon RPC/watchers.
    L3PtyOrRemote,
}

/// Horizontal target touched by an effect.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum EffectTarget {
    Terminal(usize),
    Conversation(ConversationId),
    Host(String),
    GlobalUi,
}

/// Exhaustive blast-radius classification for `AgentPadCore` effects.
/// Intentionally has no wildcard arm so any newly added `Effect` must be classified.
fn agent_pad_effect_radius(effect: &Effect) -> BlastRadius {
    match effect {
        Effect::Acknowledge(_)
        | Effect::Warn(_)
        | Effect::ArchiveError(_)
        | Effect::FocusTerminal
        | Effect::ClearPadUiState
        | Effect::AutoOpenedPad { .. }
        | Effect::WakeAfter(_) => BlastRadius::L1LocalUi,

        Effect::LoadPad(_)
        | Effect::AdoptLocalPad { .. }
        | Effect::SavePad(_)
        | Effect::CancelPadUploads(_) => BlastRadius::L2LocalPersistence,

        Effect::FetchHistory { .. }
        | Effect::StageRemoteDraft { .. }
        | Effect::StageLocalAndPaste { .. }
        | Effect::PasteAndCommit { .. }
        | Effect::SendEnter { .. } => BlastRadius::L3PtyOrRemote,
    }
}

/// Exhaustive horizontal target extraction for `AgentPadCore` effects.
fn agent_pad_effect_targets(effect: &Effect) -> Vec<EffectTarget> {
    match effect {
        Effect::Acknowledge(_)
        | Effect::Warn(_)
        | Effect::ArchiveError(_)
        | Effect::FocusTerminal
        | Effect::ClearPadUiState
        | Effect::WakeAfter(_) => vec![EffectTarget::GlobalUi],

        Effect::AutoOpenedPad { terminal } => vec![EffectTarget::Terminal(*terminal)],

        Effect::LoadPad(c) | Effect::SavePad(c) | Effect::CancelPadUploads(c) => {
            vec![EffectTarget::Conversation(c.clone())]
        }

        Effect::AdoptLocalPad {
            terminal,
            conversation,
        } => vec![
            EffectTarget::Terminal(*terminal),
            EffectTarget::Conversation(conversation.clone()),
        ],

        Effect::FetchHistory {
            terminal,
            conversation,
            ..
        } => vec![
            EffectTarget::Terminal(*terminal),
            EffectTarget::Conversation(conversation.clone()),
        ],

        Effect::StageRemoteDraft { guard, .. } => vec![EffectTarget::Terminal(guard.terminal)],

        Effect::StageLocalAndPaste { terminal, .. }
        | Effect::PasteAndCommit { terminal, .. }
        | Effect::SendEnter { terminal } => vec![EffectTarget::Terminal(*terminal)],
    }
}

fn max_agent_pad_radius(effects: &[Effect]) -> BlastRadius {
    effects
        .iter()
        .map(agent_pad_effect_radius)
        .max()
        .unwrap_or(BlastRadius::L0MemoryOnly)
}

fn assert_agent_pad_invariants(core: &AgentPadCore, context: &str) {
    // 1. Every Unbound terminal keeps PadKey::Pty (never addresses a disk conversation archive).
    for &tab in core.open_tabs() {
        if !core.attachment(tab).is_bound() {
            assert_eq!(
                core.pad_key(tab),
                PadKey::Pty(tab),
                "[{context}] invariant violated: unbound open tab {tab} must stay on PadKey::Pty"
            );
        }
    }
    // 2. Active delivery writer_id always matches its terminal's effective_writer_id.
    for (&term, tx) in core.all_deliveries() {
        let guard = match tx {
            DeliveryTransaction::StagingRemote { guard, .. }
            | DeliveryTransaction::AwaitingEnter { guard, .. } => guard,
        };
        assert_eq!(
            guard.terminal, term,
            "[{context}] invariant violated: delivery guard terminal mismatch on {term}"
        );
    }
    // 3. PadKey addressing always matches TerminalAttachment.
    for (&term, att) in core.all_attachments() {
        match att {
            TerminalAttachment::Conversation { conversation, .. } => {
                assert_eq!(
                    core.pad_key(term),
                    PadKey::Conversation(conversation.clone()),
                    "[{context}] Conversation attachment must address PadKey::Conversation"
                );
            }
            TerminalAttachment::Unbound | TerminalAttachment::PtyOnly { .. } => {
                assert_eq!(
                    core.pad_key(term),
                    PadKey::Pty(term),
                    "[{context}] non-conversation attachment must address PadKey::Pty"
                );
            }
        }
    }
    // 4. No conversation may simultaneously be marked both Blocked and Dirty.
    for att in core.all_attachments().values() {
        if let Some(conv) = att.conversation() {
            assert!(
                !(core.is_blocked(conv) && core.is_dirty(conv)),
                "[{context}] conversation {conv:?} cannot be both blocked and dirty"
            );
        }
    }
}

fn assert_agent_pad_blast_radius(
    effects: &[Effect],
    max_allowed: BlastRadius,
    allowed_targets: &[EffectTarget],
    context: &str,
) {
    let observed = max_agent_pad_radius(effects);
    assert!(
        observed <= max_allowed,
        "[{context}] blast radius exceeded: observed {observed:?} > max {max_allowed:?}; effects={effects:?}"
    );
    for effect in effects {
        for target in agent_pad_effect_targets(effect) {
            if target == EffectTarget::GlobalUi {
                continue;
            }
            assert!(
                allowed_targets.contains(&target),
                "[{context}] effect {effect:?} leaked outside allowed targets {allowed_targets:?}: hit {target:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 1. AgentPadCore: Canonical State × Command × Blast-Radius Matrix
// ---------------------------------------------------------------------------

const T1: usize = 1; // Subject terminal on host "h1"
const T2: usize = 2; // Untouched sibling terminal on SAME host "h1" (Conversation c2, open)
const T3: usize = 3; // Untouched sibling terminal on OTHER host "h2" (Conversation c3, open)

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AgentStateFixture {
    Unbound,
    UnboundOpen,
    PtyOnlyClosed,
    PtyOnlyOpen,
    ConvCleanClosed,
    ConvCleanOpen,
    ConvDirtyOpen,
    ConvBlockedOpen,
    ConvStagingRemote,
    ConvAwaitingEnter,
    ConvDeadTerminal,
}

impl AgentStateFixture {
    const ALL: [Self; 11] = [
        Self::Unbound,
        Self::UnboundOpen,
        Self::PtyOnlyClosed,
        Self::PtyOnlyOpen,
        Self::ConvCleanClosed,
        Self::ConvCleanOpen,
        Self::ConvDirtyOpen,
        Self::ConvBlockedOpen,
        Self::ConvStagingRemote,
        Self::ConvAwaitingEnter,
        Self::ConvDeadTerminal,
    ];
}

struct AgentWorld {
    core: AgentPadCore,
    t1: TerminalSnapshot,
    t2: TerminalSnapshot,
    t3: TerminalSnapshot,
    a2: AgentLeaseSource,
    a3: AgentLeaseSource,
    c1: ConversationId,
    c2: ConversationId,
    c3: ConversationId,
}

fn make_term(terminal: usize, host: &str, sid: &str, remote: bool) -> TerminalSnapshot {
    TerminalSnapshot {
        terminal,
        host: host.into(),
        daemon_id: Some(sid.into()),
        alive: true,
        session_instance: terminal as u64,
        input_version: 10,
        has_pending_input: false,
        bracketed_paste: true,
        is_remote: remote,
        hosted_remote: remote,
    }
}

fn make_agent(
    host: &str,
    sid: &str,
    agent_id: &str,
    conv: Option<&str>,
    bid: Option<&str>,
    healthy: bool,
) -> AgentLeaseSource {
    AgentLeaseSource {
        host: host.into(),
        machine: format!("machine-{host}"),
        agent_id: agent_id.into(),
        session_id: Some(sid.into()),
        conversation_key: conv.map(str::to_owned),
        binding_id: bid.map(str::to_owned),
        healthy,
    }
}

fn make_payload(text: &str) -> DeliveryPayload {
    DeliveryPayload {
        wire_text: text.into(),
        display_text: text.into(),
        attachment_names: Vec::new(),
    }
}

impl AgentWorld {
    fn new(fixture: AgentStateFixture) -> Self {
        let mut core = AgentPadCore::new();
        core.set_archive_enabled(true);

        let is_remote = fixture == AgentStateFixture::ConvStagingRemote;
        let mut t1 = make_term(T1, "h1", "s1", is_remote);
        let t2 = make_term(T2, "h1", "s2", false);
        let t3 = make_term(T3, "h2", "s3", false);

        let c1 = ConversationId::new("h1", "c1");
        let c2 = ConversationId::new("h1", "c2");
        let c3 = ConversationId::new("h2", "c3");

        let a2 = make_agent("h1", "s2", "agent-2", Some("c2"), Some("bid-2"), true);
        let a3 = make_agent("h2", "s3", "agent-3", Some("c3"), Some("bid-3"), true);

        let a1 = match fixture {
            AgentStateFixture::Unbound | AgentStateFixture::UnboundOpen => None,
            AgentStateFixture::PtyOnlyClosed | AgentStateFixture::PtyOnlyOpen => {
                Some(make_agent("h1", "s1", "agent-1", None, None, true))
            }
            AgentStateFixture::ConvCleanClosed
            | AgentStateFixture::ConvCleanOpen
            | AgentStateFixture::ConvDirtyOpen
            | AgentStateFixture::ConvBlockedOpen
            | AgentStateFixture::ConvStagingRemote
            | AgentStateFixture::ConvAwaitingEnter
            | AgentStateFixture::ConvDeadTerminal => Some(make_agent(
                "h1",
                "s1",
                "agent-1",
                Some("c1"),
                Some("bid-1"),
                true,
            )),
        };

        let mut agents = vec![a2.clone(), a3.clone()];
        if let Some(a) = a1 {
            agents.push(a);
        }

        // Initial sync establishes T1, T2, T3 attachments.
        core.step(Event::Sync {
            terminals: vec![t1.clone(), t2.clone(), t3.clone()],
            agents,
            focused: Some(T1),
            ui_obscured: false,
        });
        // Mark siblings loaded & open so we verify they are NEVER disturbed by T1 commands.
        core.step(Event::PadLoaded {
            conversation: c2.clone(),
            outcome: LoadOutcome::Loaded,
        });
        core.step(Event::PadLoaded {
            conversation: c3.clone(),
            outcome: LoadOutcome::Loaded,
        });
        core.step(Event::OpenPad {
            terminal: T2,
            selection_quote: Some("quote-t2".into()),
        });
        core.step(Event::OpenPad {
            terminal: T3,
            selection_quote: Some("quote-t3".into()),
        });

        match fixture {
            AgentStateFixture::Unbound
            | AgentStateFixture::PtyOnlyClosed
            | AgentStateFixture::ConvCleanClosed => {}
            AgentStateFixture::UnboundOpen | AgentStateFixture::PtyOnlyOpen => {
                core.step(Event::OpenPad {
                    terminal: T1,
                    selection_quote: None,
                });
            }
            AgentStateFixture::ConvCleanOpen => {
                core.step(Event::PadLoaded {
                    conversation: c1.clone(),
                    outcome: LoadOutcome::Loaded,
                });
                core.step(Event::OpenPad {
                    terminal: T1,
                    selection_quote: None,
                });
            }
            AgentStateFixture::ConvDirtyOpen => {
                core.step(Event::PadLoaded {
                    conversation: c1.clone(),
                    outcome: LoadOutcome::Loaded,
                });
                core.step(Event::OpenPad {
                    terminal: T1,
                    selection_quote: None,
                });
                core.mark_dirty(c1.clone());
            }
            AgentStateFixture::ConvBlockedOpen => {
                core.step(Event::PadLoaded {
                    conversation: c1.clone(),
                    outcome: LoadOutcome::Failed("corrupt json".into()),
                });
                core.step(Event::OpenPad {
                    terminal: T1,
                    selection_quote: None,
                });
            }
            AgentStateFixture::ConvStagingRemote => {
                core.step(Event::PadLoaded {
                    conversation: c1.clone(),
                    outcome: LoadOutcome::Loaded,
                });
                core.step(Event::OpenPad {
                    terminal: T1,
                    selection_quote: None,
                });
                let fx = core.step(Event::DeliverDraft(DeliveryRequest {
                    terminal: t1.clone(),
                    ui_ready: true,
                    payload: make_payload("remote-draft"),
                    deliver_as_file: true,
                    auto_submit: true,
                }));
                assert!(matches!(fx[0], Effect::StageRemoteDraft { .. }));
            }
            AgentStateFixture::ConvAwaitingEnter => {
                core.step(Event::PadLoaded {
                    conversation: c1.clone(),
                    outcome: LoadOutcome::Loaded,
                });
                core.step(Event::OpenPad {
                    terminal: T1,
                    selection_quote: None,
                });
                t1.input_version += 1;
                core.step(Event::PasteCommitted {
                    terminal: T1,
                    session_instance: t1.session_instance,
                    post_paste_input_version: t1.input_version,
                    writer_id: "bid-1".into(),
                    as_file: false,
                    auto_submit: true,
                });
                // Clear dirty so tests isolate AwaitingEnter from archive debounce unless requested.
                let _ = core.step(Event::FlushAll);
                // Arm fire_at at clock = 10.0 (+ SUBMIT_DELAY).
                let _ = core.step(Event::Tick {
                    clock: 10.0,
                    terminals: vec![t1.clone(), t2.clone(), t3.clone()],
                });
            }
            AgentStateFixture::ConvDeadTerminal => {
                core.step(Event::PadLoaded {
                    conversation: c1.clone(),
                    outcome: LoadOutcome::Loaded,
                });
                core.step(Event::OpenPad {
                    terminal: T1,
                    selection_quote: None,
                });
                t1.alive = false;
            }
        }

        assert_agent_pad_invariants(&core, &format!("setup:{fixture:?}"));
        Self {
            core,
            t1,
            t2,
            t3,
            a2,
            a3,
            c1,
            c2,
            c3,
        }
    }

    fn run_isolated(
        &mut self,
        label: &str,
        event: Event,
        max_radius: BlastRadius,
        allowed_targets: &[EffectTarget],
    ) -> Vec<Effect> {
        let t2_before = self.core.terminal_frame_snapshot(T2);
        let t3_before = self.core.terminal_frame_snapshot(T3);
        let c2_before = self.core.conversation_frame_snapshot(&self.c2);
        let c3_before = self.core.conversation_frame_snapshot(&self.c3);

        let effects = self.core.step(event);

        assert_agent_pad_invariants(&self.core, label);
        assert_agent_pad_blast_radius(&effects, max_radius, allowed_targets, label);
        assert_eq!(
            self.core.terminal_frame_snapshot(T2),
            t2_before,
            "[{label}] sibling terminal T2 (same host) mutated unexpectedly!"
        );
        assert_eq!(
            self.core.terminal_frame_snapshot(T3),
            t3_before,
            "[{label}] sibling terminal T3 (other host) mutated unexpectedly!"
        );
        assert_eq!(
            self.core.conversation_frame_snapshot(&self.c2),
            c2_before,
            "[{label}] sibling conversation c2 mutated unexpectedly!"
        );
        assert_eq!(
            self.core.conversation_frame_snapshot(&self.c3),
            c3_before,
            "[{label}] sibling conversation c3 mutated unexpectedly!"
        );
        effects
    }
}

#[test]
fn agent_pad_state_command_blast_radius_matrix() {
    for fixture in AgentStateFixture::ALL {
        let t1_only = [EffectTarget::Terminal(T1)];
        let t1_and_c1 = [
            EffectTarget::Terminal(T1),
            EffectTarget::Conversation(ConversationId::new("h1", "c1")),
        ];

        // --- Command 1: OpenPad(T1) ---
        {
            let mut w = AgentWorld::new(fixture);
            let fx = w.run_isolated(
                &format!("{fixture:?}::OpenPad"),
                Event::OpenPad {
                    terminal: T1,
                    selection_quote: Some("sel".into()),
                },
                BlastRadius::L0MemoryOnly,
                &t1_only,
            );
            assert!(fx.is_empty());
            assert!(
                w.core.is_open(T1),
                "{fixture:?}::OpenPad must open pad on live terminal"
            );
        }

        // --- Command 2: ClosePad(T1) ---
        {
            let mut w = AgentWorld::new(fixture);
            let fx = w.run_isolated(
                &format!("{fixture:?}::ClosePad"),
                Event::ClosePad { terminal: T1 },
                BlastRadius::L1LocalUi,
                &t1_only,
            );
            assert_eq!(fx, vec![Effect::ClearPadUiState]);
            assert!(!w.core.is_open(T1));
            assert!(w.core.selection_quote(T1).is_none());
        }

        // --- Command 3: DeliverDraft(T1, local direct auto_submit=true) ---
        {
            let mut w = AgentWorld::new(fixture);
            let req = DeliveryRequest {
                terminal: w.t1.clone(),
                ui_ready: true,
                payload: make_payload("hello"),
                deliver_as_file: false,
                auto_submit: true,
            };
            let max_r = match fixture {
                AgentStateFixture::UnboundOpen
                | AgentStateFixture::PtyOnlyOpen
                | AgentStateFixture::ConvCleanOpen
                | AgentStateFixture::ConvDirtyOpen
                | AgentStateFixture::ConvBlockedOpen => BlastRadius::L3PtyOrRemote,
                AgentStateFixture::Unbound
                | AgentStateFixture::PtyOnlyClosed
                | AgentStateFixture::ConvCleanClosed => BlastRadius::L0MemoryOnly,
                AgentStateFixture::ConvStagingRemote
                | AgentStateFixture::ConvAwaitingEnter
                | AgentStateFixture::ConvDeadTerminal => BlastRadius::L1LocalUi,
            };
            let fx = w.run_isolated(
                &format!("{fixture:?}::DeliverDraft(local)"),
                Event::DeliverDraft(req),
                max_r,
                &t1_only,
            );
            match fixture {
                AgentStateFixture::Unbound
                | AgentStateFixture::PtyOnlyClosed
                | AgentStateFixture::ConvCleanClosed => assert!(fx.is_empty()),
                AgentStateFixture::ConvStagingRemote => {
                    assert_eq!(fx, vec![Effect::Acknowledge(AckKind::Staging)]);
                }
                AgentStateFixture::ConvAwaitingEnter => {
                    assert_eq!(fx, vec![Effect::Warn(WarnKind::PromptBusy)]);
                }
                AgentStateFixture::ConvDeadTerminal => {
                    assert_eq!(fx, vec![Effect::Warn(WarnKind::NoTerminal)]);
                }
                AgentStateFixture::UnboundOpen
                | AgentStateFixture::PtyOnlyOpen
                | AgentStateFixture::ConvCleanOpen
                | AgentStateFixture::ConvDirtyOpen
                | AgentStateFixture::ConvBlockedOpen => {
                    assert!(matches!(
                        fx.as_slice(),
                        [Effect::PasteAndCommit {
                            terminal: T1,
                            auto_submit: true,
                            as_file: false,
                            ..
                        }]
                    ));
                }
            }
        }

        // --- Command 4: PasteCommitted with stale/mismatched writer_id ---
        // Must ALWAYS be L0 no-op and never queue AwaitingEnter.
        {
            let mut w = AgentWorld::new(fixture);
            let delivery_before = w.core.delivery(T1).cloned();
            let fx = w.run_isolated(
                &format!("{fixture:?}::PasteCommitted(stale_writer)"),
                Event::PasteCommitted {
                    terminal: T1,
                    session_instance: w.t1.session_instance,
                    post_paste_input_version: w.t1.input_version + 1,
                    writer_id: "stale-writer-id".into(),
                    as_file: false,
                    auto_submit: true,
                },
                BlastRadius::L0MemoryOnly,
                &t1_only,
            );
            assert!(fx.is_empty());
            assert_eq!(w.core.delivery(T1).cloned(), delivery_before);
        }

        // --- Command 5: DraftStaged with mismatched tx_id ---
        // Must NEVER reach L3 (PasteAndCommit) in any state.
        {
            let mut w = AgentWorld::new(fixture);
            let wrong_guard = TargetGuard::for_staging(&w.t1, "wrong-writer", &make_payload("x"));
            let fx = w.run_isolated(
                &format!("{fixture:?}::DraftStaged(wrong_guard_or_tx)"),
                Event::DraftStaged {
                    tx_id: 9999,
                    staged_guard: wrong_guard,
                    payload: make_payload("x"),
                    auto_submit: true,
                    result: Ok("'/tmp/x.md'".into()),
                    current_terminal: Some(w.t1.clone()),
                    ui_ready: true,
                    current_payload: Some(make_payload("x")),
                },
                BlastRadius::L1LocalUi,
                &t1_only,
            );
            assert!(
                !fx.iter()
                    .any(|e| matches!(e, Effect::PasteAndCommit { .. })),
                "{fixture:?}: mismatched DraftStaged must never emit PasteAndCommit"
            );
        }

        // --- Command 6: Tick past both SUBMIT_DELAY and SAVE_DEBOUNCE ---
        {
            let mut w = AgentWorld::new(fixture);
            let max_r = match fixture {
                AgentStateFixture::ConvAwaitingEnter => BlastRadius::L3PtyOrRemote,
                AgentStateFixture::ConvDirtyOpen => BlastRadius::L2LocalPersistence,
                _ => BlastRadius::L0MemoryOnly,
            };
            // First tick arms save timer on Dirty; second tick fires it.
            let fx1 = w.run_isolated(
                &format!("{fixture:?}::Tick(10.06)"),
                Event::Tick {
                    clock: 10.0 + SUBMIT_DELAY + 0.01,
                    terminals: vec![w.t1.clone(), w.t2.clone(), w.t3.clone()],
                },
                if fixture == AgentStateFixture::ConvAwaitingEnter {
                    BlastRadius::L3PtyOrRemote
                } else {
                    BlastRadius::L1LocalUi
                },
                &t1_and_c1,
            );
            let fx2 = w.run_isolated(
                &format!("{fixture:?}::Tick(11.0)"),
                Event::Tick {
                    clock: 10.0 + SAVE_DEBOUNCE + 1.0,
                    terminals: vec![w.t1.clone(), w.t2.clone(), w.t3.clone()],
                },
                max_r,
                &t1_and_c1,
            );
            match fixture {
                AgentStateFixture::ConvAwaitingEnter => {
                    assert_eq!(fx1, vec![Effect::SendEnter { terminal: T1 }]);
                    assert!(fx2.is_empty());
                    assert!(!w.core.has_pending_submit(T1));
                }
                AgentStateFixture::ConvDirtyOpen => {
                    assert!(matches!(fx1.as_slice(), [Effect::WakeAfter(_)]));
                    assert_eq!(fx2, vec![Effect::SavePad(w.c1.clone())]);
                }
                AgentStateFixture::ConvBlockedOpen => {
                    // Blocked archive MUST NEVER save on tick.
                    assert!(fx1.is_empty() && fx2.is_empty());
                }
                _ => {
                    assert!(fx1.is_empty() && fx2.is_empty());
                }
            }
        }

        // --- Command 7: PadLoaded(Failed) blocks any future SavePad ---
        {
            let mut w = AgentWorld::new(fixture);
            let fx = w.run_isolated(
                &format!("{fixture:?}::PadLoaded(Failed)"),
                Event::PadLoaded {
                    conversation: w.c1.clone(),
                    outcome: LoadOutcome::Failed("disk io error".into()),
                },
                BlastRadius::L1LocalUi,
                &t1_and_c1,
            );
            assert!(matches!(fx.as_slice(), [Effect::ArchiveError(_)]));
            assert!(w.core.is_blocked(&w.c1));
            w.core.mark_dirty(w.c1.clone());
            let flush = w.run_isolated(
                &format!("{fixture:?}::FlushAfterBlock"),
                Event::FlushAll,
                BlastRadius::L0MemoryOnly,
                &t1_and_c1,
            );
            assert!(flush.is_empty(), "blocked conversation must never flush");
        }

        // --- Command 8: TerminalClosed(T1) ---
        {
            let mut w = AgentWorld::new(fixture);
            let expects_save = matches!(
                fixture,
                AgentStateFixture::ConvCleanClosed
                    | AgentStateFixture::ConvCleanOpen
                    | AgentStateFixture::ConvDirtyOpen
                    | AgentStateFixture::ConvStagingRemote
                    | AgentStateFixture::ConvAwaitingEnter
                    | AgentStateFixture::ConvDeadTerminal
            );
            let is_conv = expects_save || fixture == AgentStateFixture::ConvBlockedOpen;
            let max_r = if is_conv {
                BlastRadius::L2LocalPersistence
            } else if matches!(
                fixture,
                AgentStateFixture::UnboundOpen | AgentStateFixture::PtyOnlyOpen
            ) {
                BlastRadius::L1LocalUi
            } else {
                BlastRadius::L0MemoryOnly
            };
            let fx = w.run_isolated(
                &format!("{fixture:?}::TerminalClosed"),
                Event::TerminalClosed { terminal: T1 },
                max_r,
                &t1_and_c1,
            );
            assert!(!w.core.attachment(T1).is_bound());
            assert!(!w.core.is_open(T1));
            assert!(w.core.delivery(T1).is_none());
            assert_eq!(
                fx.iter()
                    .any(|e| matches!(e, Effect::SavePad(c) if c == &w.c1)),
                expects_save,
                "{fixture:?}::TerminalClosed SavePad expectation mismatch: {fx:?}"
            );
        }

        // --- Command 9: Sync revoking T1's agent (only T1 drops, siblings stay) ---
        {
            let mut w = AgentWorld::new(fixture);
            let is_conv = matches!(
                fixture,
                AgentStateFixture::ConvCleanClosed
                    | AgentStateFixture::ConvCleanOpen
                    | AgentStateFixture::ConvDirtyOpen
                    | AgentStateFixture::ConvBlockedOpen
                    | AgentStateFixture::ConvStagingRemote
                    | AgentStateFixture::ConvAwaitingEnter
                    | AgentStateFixture::ConvDeadTerminal
            );
            let max_r = if is_conv {
                BlastRadius::L2LocalPersistence
            } else if matches!(
                fixture,
                AgentStateFixture::UnboundOpen | AgentStateFixture::PtyOnlyOpen
            ) {
                BlastRadius::L1LocalUi
            } else {
                BlastRadius::L0MemoryOnly
            };
            let fx = w.run_isolated(
                &format!("{fixture:?}::Sync(revoke_t1)"),
                Event::Sync {
                    terminals: vec![w.t1.clone(), w.t2.clone(), w.t3.clone()],
                    agents: vec![w.a2.clone(), w.a3.clone()],
                    focused: Some(T1),
                    ui_obscured: false,
                },
                max_r,
                &t1_and_c1,
            );
            assert_eq!(w.core.attachment(T1), &TerminalAttachment::Unbound);
            assert_eq!(
                w.core.is_open(T1),
                fixture == AgentStateFixture::UnboundOpen
            );
            assert!(w.core.delivery(T1).is_none());
            if fixture == AgentStateFixture::ConvBlockedOpen {
                assert!(!fx.iter().any(|e| matches!(e, Effect::SavePad(_))));
            }
        }
    }
}

#[test]
fn agent_pad_explicit_handoff_scope_and_non_bracketed_remote_guards() {
    // 1. Conversation handoff T1 -> T4 affects ONLY {T1, T4, c1}; T2 & T3 stay untouched.
    let mut w = AgentWorld::new(AgentStateFixture::ConvDirtyOpen);
    let t4 = make_term(4, "h1", "s4", false);
    let a4 = make_agent("h1", "s4", "agent-1", Some("c1"), Some("bid-4"), true);
    let fx = w.run_isolated(
        "handoff_t1_to_t4",
        Event::Sync {
            terminals: vec![w.t1.clone(), w.t2.clone(), w.t3.clone(), t4],
            agents: vec![w.a2.clone(), w.a3.clone(), a4],
            focused: Some(4),
            ui_obscured: false,
        },
        BlastRadius::L3PtyOrRemote,
        &[
            EffectTarget::Terminal(T1),
            EffectTarget::Terminal(4),
            EffectTarget::Conversation(w.c1.clone()),
        ],
    );
    // Pass 1 saved/cancelled c1 before Pass 2 fetched history for T4.
    let save_idx = fx
        .iter()
        .position(|e| matches!(e, Effect::SavePad(c) if c == &w.c1))
        .expect("old owner must save before handoff");
    let fetch_idx = fx
        .iter()
        .position(|e| matches!(e, Effect::FetchHistory { terminal: 4, .. }))
        .expect("new owner must fetch history");
    assert!(save_idx < fetch_idx);
    assert_eq!(w.core.attachment(T1), &TerminalAttachment::Unbound);
    assert_eq!(w.core.pad_key(4), PadKey::Conversation(w.c1.clone()));

    // 2. Plain (non-hosted) remote terminal + multiline without bracketed paste -> L1 Warn only.
    let mut w2 = AgentWorld::new(AgentStateFixture::ConvCleanOpen);
    w2.t1.is_remote = true;
    w2.t1.hosted_remote = false;
    w2.t1.bracketed_paste = false;
    let fx2 = w2.run_isolated(
        "plain_remote_multiline_reject",
        Event::DeliverDraft(DeliveryRequest {
            terminal: w2.t1.clone(),
            ui_ready: true,
            payload: make_payload("line1\nline2"),
            deliver_as_file: false,
            auto_submit: true,
        }),
        BlastRadius::L1LocalUi,
        &[EffectTarget::Terminal(T1)],
    );
    assert_eq!(fx2, vec![Effect::Warn(WarnKind::CacheNeedsDaemon)]);

    // 3. FlushAll explicitly declares scope = all dirty non-blocked conversations.
    let mut w3 = AgentWorld::new(AgentStateFixture::ConvDirtyOpen);
    w3.core.mark_dirty(w3.c2.clone());
    w3.core.step(Event::PadLoaded {
        conversation: w3.c3.clone(),
        outcome: LoadOutcome::Failed("broken".into()),
    });
    w3.core.mark_dirty(w3.c3.clone());
    let fx3 = w3.core.step(Event::FlushAll);
    assert_agent_pad_blast_radius(
        &fx3,
        BlastRadius::L2LocalPersistence,
        &[
            EffectTarget::Conversation(w3.c1.clone()),
            EffectTarget::Conversation(w3.c2.clone()),
        ],
        "FlushAll_excludes_blocked",
    );
    assert_eq!(
        fx3,
        vec![
            Effect::SavePad(w3.c1.clone()),
            Effect::SavePad(w3.c2.clone())
        ]
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum StateBucket {
    Unbound,
    UnboundOpen,
    PtyOnlyClosed,
    PtyOnlyOpen,
    ConvIdleClosed,
    ConvIdleOpen,
    ConvStaging,
    ConvAwaitingEnter,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CommandKind {
    OpenPad,
    ClosePad,
    DeliverLocal,
    DeliverRemote,
    DraftStaged,
    Tick,
    Sync,
    TerminalClosed,
}

fn bucket_of(core: &AgentPadCore, terminal: usize) -> StateBucket {
    match core.attachment(terminal) {
        TerminalAttachment::Unbound => {
            if core.is_open(terminal) {
                StateBucket::UnboundOpen
            } else {
                StateBucket::Unbound
            }
        }
        TerminalAttachment::PtyOnly { .. } => {
            if core.is_open(terminal) {
                StateBucket::PtyOnlyOpen
            } else {
                StateBucket::PtyOnlyClosed
            }
        }
        TerminalAttachment::Conversation { .. } => match core.delivery(terminal) {
            Some(DeliveryTransaction::StagingRemote { .. }) => StateBucket::ConvStaging,
            Some(DeliveryTransaction::AwaitingEnter { .. }) => StateBucket::ConvAwaitingEnter,
            None => {
                if core.is_open(terminal) {
                    StateBucket::ConvIdleOpen
                } else {
                    StateBucket::ConvIdleClosed
                }
            }
        },
    }
}

#[test]
fn agent_pad_coverage_guided_explorer_enforces_invariants_and_radius_over_12k_steps() {
    let mut core = AgentPadCore::new();
    core.set_archive_enabled(true);
    let mut terms = vec![
        make_term(1, "h1", "s1", true),
        make_term(2, "h1", "s2", false),
        make_term(3, "h2", "s3", true),
        make_term(4, "h2", "s4", false),
    ];
    let mut active_agents: HashMap<usize, AgentLeaseSource> = HashMap::new();
    let mut staged: Vec<(u64, TargetGuard, DeliveryPayload, bool)> = Vec::new();
    let mut covered: HashSet<(StateBucket, CommandKind)> = HashSet::new();

    let mut rng = 0x5EED_C0DE_1234_ABCDu64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    let mut clock = 1.0f64;
    let mut next_bid = 1u64;

    for step in 0..12_000 {
        let t_idx = (next() as usize) % terms.len();
        let tid = terms[t_idx].terminal;
        let bucket = bucket_of(&core, tid);

        let kind = match next() % 10 {
            0 => CommandKind::OpenPad,
            1 => CommandKind::ClosePad,
            2 => CommandKind::DeliverLocal,
            3 => CommandKind::DeliverRemote,
            4 => CommandKind::DraftStaged,
            5 | 6 => CommandKind::Tick,
            7 | 8 => CommandKind::Sync,
            _ => CommandKind::TerminalClosed,
        };
        covered.insert((bucket, kind));

        let effects = match kind {
            CommandKind::OpenPad => core.step(Event::OpenPad {
                terminal: tid,
                selection_quote: None,
            }),
            CommandKind::ClosePad => core.step(Event::ClosePad { terminal: tid }),
            CommandKind::DeliverLocal => {
                let mut t = terms[t_idx].clone();
                t.is_remote = false;
                t.hosted_remote = false;
                core.step(Event::DeliverDraft(DeliveryRequest {
                    terminal: t,
                    ui_ready: true,
                    payload: make_payload("cmd"),
                    deliver_as_file: false,
                    auto_submit: next().is_multiple_of(2),
                }))
            }
            CommandKind::DeliverRemote => {
                let mut t = terms[t_idx].clone();
                t.is_remote = true;
                t.hosted_remote = true;
                core.step(Event::DeliverDraft(DeliveryRequest {
                    terminal: t,
                    ui_ready: true,
                    payload: make_payload("line1\nline2"),
                    deliver_as_file: true,
                    auto_submit: next().is_multiple_of(2),
                }))
            }
            CommandKind::DraftStaged => {
                if let Some((tx_id, guard, payload, auto_submit)) = staged.pop() {
                    let cur = terms.iter().find(|t| t.terminal == guard.terminal).cloned();
                    core.step(Event::DraftStaged {
                        tx_id,
                        staged_guard: guard,
                        payload: payload.clone(),
                        auto_submit,
                        result: if next().is_multiple_of(4) {
                            Err("upload failed".into())
                        } else {
                            Ok("'/tmp/s.md'".into())
                        },
                        current_terminal: cur,
                        ui_ready: true,
                        current_payload: Some(payload),
                    })
                } else {
                    Vec::new()
                }
            }
            CommandKind::Tick => {
                clock += 0.03;
                if next().is_multiple_of(5) {
                    terms[t_idx].input_version += 1;
                }
                core.step(Event::Tick {
                    clock,
                    terminals: terms.clone(),
                })
            }
            CommandKind::Sync => {
                let host = terms[t_idx].host.clone();
                let sid = terms[t_idx].daemon_id.clone().unwrap();
                match next() % 4 {
                    0 => {
                        active_agents.remove(&tid);
                    }
                    1 => {
                        active_agents.insert(tid, make_agent(&host, &sid, "ag", None, None, true));
                    }
                    _ => {
                        let conv_name = match next() % 3 {
                            0 => "conv-0".to_owned(),
                            1 => "conv-1".to_owned(),
                            _ => "conv-blocked".to_owned(),
                        };
                        // Enforce Daemon single-owner invariant per (host, conv)
                        active_agents.retain(|_, a| {
                            !(a.host == host && a.conversation_key.as_deref() == Some(&conv_name))
                        });
                        next_bid += 1;
                        active_agents.insert(
                            tid,
                            make_agent(
                                &host,
                                &sid,
                                "ag",
                                Some(&conv_name),
                                Some(&format!("b-{next_bid}")),
                                true,
                            ),
                        );
                    }
                }
                core.step(Event::Sync {
                    terminals: terms.clone(),
                    agents: active_agents.values().cloned().collect(),
                    focused: Some(tid),
                    ui_obscured: false,
                })
            }
            CommandKind::TerminalClosed => {
                active_agents.remove(&tid);
                terms[t_idx].session_instance += 1;
                core.step(Event::TerminalClosed { terminal: tid })
            }
        };

        // Execute follow-up effects like Shell does for PasteAndCommit / StageRemoteDraft.
        for e in &effects {
            match e {
                Effect::StageRemoteDraft {
                    tx_id,
                    guard,
                    payload,
                    auto_submit,
                } => staged.push((*tx_id, guard.clone(), payload.clone(), *auto_submit)),
                Effect::PasteAndCommit {
                    terminal,
                    writer_id,
                    as_file,
                    auto_submit,
                    ..
                } => {
                    let idx = terms.iter().position(|t| t.terminal == *terminal).unwrap();
                    terms[idx].input_version += 1;
                    let follow = core.step(Event::PasteCommitted {
                        terminal: *terminal,
                        session_instance: terms[idx].session_instance,
                        post_paste_input_version: terms[idx].input_version,
                        writer_id: writer_id.clone(),
                        as_file: *as_file,
                        auto_submit: *auto_submit,
                    });
                    assert!(
                        max_agent_pad_radius(&follow) <= BlastRadius::L1LocalUi,
                        "step {step}: PasteCommitted follow-up must stay <= L1"
                    );
                }
                Effect::LoadPad(conv) => {
                    let outcome = if conv.conversation == "conv-blocked" {
                        LoadOutcome::Failed("bad".into())
                    } else {
                        LoadOutcome::Loaded
                    };
                    let _ = core.step(Event::PadLoaded {
                        conversation: conv.clone(),
                        outcome,
                    });
                }
                Effect::SavePad(conv) => {
                    assert!(
                        !core.is_blocked(conv),
                        "step {step}: blocked conversation {conv:?} must NEVER emit SavePad"
                    );
                }
                _ => {}
            }
        }

        // Closed Unbound terminals must NEVER trigger L2/L3 writes directly via OpenPad/ClosePad/Deliver.
        if bucket == StateBucket::Unbound
            && matches!(
                kind,
                CommandKind::OpenPad
                    | CommandKind::ClosePad
                    | CommandKind::DeliverLocal
                    | CommandKind::DeliverRemote
            )
        {
            assert!(
                max_agent_pad_radius(&effects) <= BlastRadius::L1LocalUi,
                "step {step}: closed Unbound {kind:?} exceeded L1: {effects:?}"
            );
        }
        // Open Unbound (LocalDraft) terminals must NEVER touch disk conversation archives directly.
        if bucket == StateBucket::UnboundOpen
            && matches!(
                kind,
                CommandKind::OpenPad
                    | CommandKind::ClosePad
                    | CommandKind::DeliverLocal
                    | CommandKind::DeliverRemote
            )
        {
            assert!(
                !effects.iter().any(|e| matches!(
                    e,
                    Effect::LoadPad(_) | Effect::SavePad(_) | Effect::AdoptLocalPad { .. }
                )),
                "step {step}: UnboundOpen {kind:?} touched archive: {effects:?}"
            );
        }

        assert_agent_pad_invariants(&core, &format!("explorer_step_{step}"));
    }

    // Coverage gate: verify every major state bucket was exercised across all core command kinds.
    for state in [
        StateBucket::Unbound,
        StateBucket::UnboundOpen,
        StateBucket::PtyOnlyClosed,
        StateBucket::PtyOnlyOpen,
        StateBucket::ConvIdleClosed,
        StateBucket::ConvIdleOpen,
        StateBucket::ConvStaging,
        StateBucket::ConvAwaitingEnter,
    ] {
        for cmd in [
            CommandKind::OpenPad,
            CommandKind::ClosePad,
            CommandKind::DeliverLocal,
            CommandKind::DeliverRemote,
            CommandKind::Tick,
            CommandKind::Sync,
            CommandKind::TerminalClosed,
        ] {
            assert!(
                covered.contains(&(state, cmd)),
                "coverage gap: ({state:?}, {cmd:?}) was never exercised"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 2. HostLifecycleCore: State × Command × Blast-Radius Matrix
// ---------------------------------------------------------------------------

fn host_effect_radius(effect: &HostEffect) -> BlastRadius {
    match effect {
        HostEffect::Watch { .. } | HostEffect::Detach { .. } | HostEffect::Kill { .. } => {
            BlastRadius::L3PtyOrRemote
        }
    }
}

fn host_effect_target(effect: &HostEffect) -> EffectTarget {
    match effect {
        HostEffect::Watch { generation, .. } => EffectTarget::Host(generation.host.clone()),
        HostEffect::Detach { host } | HostEffect::Kill { host, .. } => {
            EffectTarget::Host(host.clone())
        }
    }
}

#[test]
fn host_lifecycle_state_command_blast_radius_matrix() {
    use super::host_lifecycle::HostPhase;

    fn ident(sock: &str, pid: u32, proto: u32, build: &str) -> HostIdentity {
        HostIdentity {
            socket: sock.into(),
            daemon_pid: Some(pid),
            daemon_protocol: Some(proto),
            daemon_build: Some(build.into()),
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum HostStateFixture {
        Idle,
        AttachedV1,
        Detached,
    }

    let h1_id_v1 = ident("/tmp/h1.sock", 100, 15, "1.0.1+p15");
    let h1_id_v2 = ident("/tmp/h1.sock", 200, 16, "1.0.2+p16");
    let h1_id_route = ident("/tmp/h1-route2.sock", 200, 16, "1.0.2+p16");
    let h2_id = ident("/tmp/h2.sock", 900, 16, "1.0.2+p16");

    let setup = |fixture: HostStateFixture| {
        let mut core = HostLifecycleCore::new();
        // Sibling host "h2" is always active and must NEVER be touched by "h1" commands.
        let _ = core.step(HostEvent::Attach {
            host: "h2".into(),
            machine_name: "Sibling".into(),
            identity: h2_id.clone(),
        });
        match fixture {
            HostStateFixture::Idle => {}
            HostStateFixture::AttachedV1 => {
                let _ = core.step(HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v1.clone(),
                });
            }
            HostStateFixture::Detached => {
                let _ = core.step(HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v1.clone(),
                });
                let _ = core.step(HostEvent::Detach { host: "h1".into() });
            }
        }
        core
    };

    let run = |core: &mut HostLifecycleCore,
               label: &str,
               ev: HostEvent,
               max_r: BlastRadius|
     -> Vec<HostEffect> {
        let h2_gen_before = core.generation("h2").cloned();
        let h2_phase_before = core.phase("h2");
        let fx = core.step(ev);
        let observed = fx
            .iter()
            .map(host_effect_radius)
            .max()
            .unwrap_or(BlastRadius::L0MemoryOnly);
        assert!(
            observed <= max_r,
            "[{label}] blast radius {observed:?} > {max_r:?}: {fx:?}"
        );
        for e in &fx {
            assert_eq!(
                host_effect_target(e),
                EffectTarget::Host("h1".into()),
                "[{label}] effect leaked to non-target host: {e:?}"
            );
        }
        assert_eq!(
            core.generation("h2").cloned(),
            h2_gen_before,
            "[{label}] sibling host h2 generation mutated!"
        );
        assert_eq!(
            core.phase("h2"),
            h2_phase_before,
            "[{label}] sibling host h2 phase mutated!"
        );
        fx
    };

    for fixture in [
        HostStateFixture::Idle,
        HostStateFixture::AttachedV1,
        HostStateFixture::Detached,
    ] {
        // 1. Attach(same identity & name)
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation);
            let expected_r = match fixture {
                HostStateFixture::AttachedV1 => BlastRadius::L0MemoryOnly,
                HostStateFixture::Idle | HostStateFixture::Detached => BlastRadius::L3PtyOrRemote,
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Attach(same)"),
                HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v1.clone(),
                },
                expected_r,
            );
            match fixture {
                HostStateFixture::Idle => {
                    assert!(matches!(
                        fx.as_slice(),
                        [HostEffect::Watch {
                            force_restart: false,
                            reseed_notify: false,
                            ..
                        }]
                    ));
                    assert_eq!(core.phase("h1"), HostPhase::Attached);
                }
                HostStateFixture::Detached => {
                    assert!(matches!(
                        fx.as_slice(),
                        [HostEffect::Watch {
                            force_restart: false,
                            reseed_notify: true,
                            ..
                        }]
                    ));
                    assert_eq!(core.phase("h1"), HostPhase::Attached);
                }
                HostStateFixture::AttachedV1 => {
                    assert!(fx.is_empty());
                    assert_eq!(core.generation("h1").map(|g| g.generation), prev_gen);
                }
            }
        }

        // 2. Attach(new identity) -> starts/restarts watcher
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation).unwrap_or(0);
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Attach(new_identity)"),
                HostEvent::Attach {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v2.clone(),
                },
                BlastRadius::L3PtyOrRemote,
            );
            let expect_force = matches!(fixture, HostStateFixture::AttachedV1);
            let expect_reseed = matches!(fixture, HostStateFixture::Detached);
            assert!(matches!(
                fx.as_slice(),
                [HostEffect::Watch {
                    force_restart,
                    reseed_notify,
                    ..
                }] if *force_restart == expect_force && *reseed_notify == expect_reseed
            ));
            assert!(core.generation("h1").unwrap().generation > prev_gen);
            assert_eq!(core.phase("h1"), HostPhase::Attached);
        }

        // 3. DaemonUpgraded(same socket path!) -> ALWAYS forces watcher restart & advances generation
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation).unwrap_or(0);
            let fx = run(
                &mut core,
                &format!("{fixture:?}::DaemonUpgraded(same_socket)"),
                HostEvent::DaemonUpgraded {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_v2.clone(),
                },
                BlastRadius::L3PtyOrRemote,
            );
            assert!(matches!(
                fx.as_slice(),
                [HostEffect::Watch {
                    force_restart: true,
                    reseed_notify: false,
                    ..
                }]
            ));
            assert!(core.generation("h1").unwrap().generation > prev_gen);
            assert_eq!(core.phase("h1"), HostPhase::Attached);
        }

        // 4. RouteSwitched -> ALWAYS forces watcher restart & advances generation
        {
            let mut core = setup(fixture);
            let prev_gen = core.generation("h1").map(|g| g.generation).unwrap_or(0);
            let fx = run(
                &mut core,
                &format!("{fixture:?}::RouteSwitched"),
                HostEvent::RouteSwitched {
                    host: "h1".into(),
                    machine_name: "Target".into(),
                    identity: h1_id_route.clone(),
                },
                BlastRadius::L3PtyOrRemote,
            );
            assert!(matches!(
                fx.as_slice(),
                [HostEffect::Watch {
                    force_restart: true,
                    reseed_notify: false,
                    ..
                }]
            ));
            assert!(core.generation("h1").unwrap().generation > prev_gen);
            assert_eq!(core.phase("h1"), HostPhase::Attached);
        }

        // 5. Detach -> L0 when Idle/Detached, L3 Detach when Attached
        {
            let mut core = setup(fixture);
            let expected_r = match fixture {
                HostStateFixture::AttachedV1 => BlastRadius::L3PtyOrRemote,
                HostStateFixture::Idle | HostStateFixture::Detached => BlastRadius::L0MemoryOnly,
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Detach"),
                HostEvent::Detach { host: "h1".into() },
                expected_r,
            );
            match fixture {
                HostStateFixture::AttachedV1 => {
                    assert_eq!(fx, vec![HostEffect::Detach { host: "h1".into() }]);
                    assert_eq!(core.phase("h1"), HostPhase::Detached);
                }
                HostStateFixture::Idle => {
                    assert!(fx.is_empty());
                    assert_eq!(core.phase("h1"), HostPhase::Idle);
                }
                HostStateFixture::Detached => {
                    assert!(fx.is_empty());
                    assert_eq!(core.phase("h1"), HostPhase::Detached);
                }
            }
            assert!(core.generation("h1").is_none());
        }

        // 6. Kill -> L0 when Idle, L3 Kill(was_attached) when Attached/Detached -> always Idle
        {
            let mut core = setup(fixture);
            let expected_r = match fixture {
                HostStateFixture::Idle => BlastRadius::L0MemoryOnly,
                HostStateFixture::AttachedV1 | HostStateFixture::Detached => {
                    BlastRadius::L3PtyOrRemote
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::Kill"),
                HostEvent::Kill { host: "h1".into() },
                expected_r,
            );
            match fixture {
                HostStateFixture::Idle => assert!(fx.is_empty()),
                HostStateFixture::AttachedV1 => {
                    assert_eq!(
                        fx,
                        vec![HostEffect::Kill {
                            host: "h1".into(),
                            was_attached: true,
                        }]
                    );
                }
                HostStateFixture::Detached => {
                    assert_eq!(
                        fx,
                        vec![HostEffect::Kill {
                            host: "h1".into(),
                            was_attached: false,
                        }]
                    );
                }
            }
            assert_eq!(core.phase("h1"), HostPhase::Idle);
            assert!(core.generation("h1").is_none());
        }
    }
}

// ---------------------------------------------------------------------------
// 3. PasteUploadCore: State × Command × Blast-Radius Matrix
// ---------------------------------------------------------------------------

fn paste_effect_radius(effect: &PasteEffect) -> BlastRadius {
    match effect {
        PasteEffect::Acknowledge(_) | PasteEffect::WarnCacheFailed(_) => BlastRadius::L1LocalUi,
        PasteEffect::SpawnUpload { .. }
        | PasteEffect::CancelToken { .. }
        | PasteEffect::PasteText { .. } => BlastRadius::L3PtyOrRemote,
    }
}

fn paste_effect_target(effect: &PasteEffect) -> EffectTarget {
    match effect {
        PasteEffect::Acknowledge(_) | PasteEffect::WarnCacheFailed(_) => EffectTarget::GlobalUi,
        PasteEffect::SpawnUpload { guard } => EffectTarget::Terminal(guard.terminal),
        PasteEffect::CancelToken { terminal } | PasteEffect::PasteText { terminal, .. } => {
            EffectTarget::Terminal(*terminal)
        }
    }
}

#[test]
fn paste_upload_state_command_blast_radius_matrix() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PasteStateFixture {
        Idle,
        IdleWithDeferred,
        Uploading,
        Cancelling,
        UploadingWithHover,
    }

    fn snap(terminal: usize, instance: u64, input_version: u64) -> PasteSessionSnapshot {
        PasteSessionSnapshot {
            terminal,
            alive: true,
            visible: true,
            session_instance: instance,
            input_version,
        }
    }

    let setup = |fixture: PasteStateFixture| -> (PasteUploadCore, Option<PasteGuard>) {
        let mut core = PasteUploadCore::new();
        // Sibling T2 is actively uploading; sibling T3 holds a deferred path.
        // Neither may ever be disturbed by T1 commands.
        let _ = core.step(PasteEvent::StartUpload {
            terminal: T2,
            session_instance: 20,
            input_version: 2,
            can_paste: true,
        });
        let fx3 = core.step(PasteEvent::StartUpload {
            terminal: T3,
            session_instance: 30,
            input_version: 3,
            can_paste: true,
        });
        let g3 = match fx3[0] {
            PasteEffect::SpawnUpload { guard } => guard,
            _ => panic!("expected T3 SpawnUpload"),
        };
        let _ = core.step(PasteEvent::UploadCompleted {
            guard: g3,
            result: Ok("/cache/t3.png".into()),
            current_session: Some(snap(T3, 30, 4)), // input_version moved -> Deferred
            can_paste: true,
            preedit_active: false,
        });
        assert!(core.is_uploading(T2));
        assert!(core.has_deferred(T3));

        let mut g1 = None;
        match fixture {
            PasteStateFixture::Idle => {}
            PasteStateFixture::IdleWithDeferred => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                let g = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => guard,
                    _ => panic!(),
                };
                let _ = core.step(PasteEvent::UploadCompleted {
                    guard: g,
                    result: Ok("/cache/t1.png".into()),
                    current_session: Some(snap(T1, 10, 2)),
                    can_paste: true,
                    preedit_active: false,
                });
            }
            PasteStateFixture::Uploading => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                g1 = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => Some(guard),
                    _ => None,
                };
            }
            PasteStateFixture::Cancelling => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                g1 = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => Some(guard),
                    _ => None,
                };
                let _ = core.step(PasteEvent::CancelUpload { terminal: T1 });
            }
            PasteStateFixture::UploadingWithHover => {
                let fx = core.step(PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                });
                g1 = match fx[0] {
                    PasteEffect::SpawnUpload { guard } => Some(guard),
                    _ => None,
                };
                let _ = core.step(PasteEvent::SetDropHover {
                    terminal: T1,
                    over: true,
                });
            }
        }
        (core, g1)
    };

    let run = |core: &mut PasteUploadCore,
               label: &str,
               ev: PasteEvent,
               max_r: BlastRadius|
     -> Vec<PasteEffect> {
        let t2_before = core.terminal_frame_snapshot(T2);
        let t3_before = core.terminal_frame_snapshot(T3);
        let fx = core.step(ev);
        let observed = fx
            .iter()
            .map(paste_effect_radius)
            .max()
            .unwrap_or(BlastRadius::L0MemoryOnly);
        assert!(
            observed <= max_r,
            "[{label}] blast radius {observed:?} > {max_r:?}: {fx:?}"
        );
        for e in &fx {
            let target = paste_effect_target(e);
            assert!(
                target == EffectTarget::GlobalUi || target == EffectTarget::Terminal(T1),
                "[{label}] effect leaked to sibling terminal: {e:?}"
            );
        }
        assert_eq!(
            core.terminal_frame_snapshot(T2),
            t2_before,
            "[{label}] sibling T2 mutated!"
        );
        assert_eq!(
            core.terminal_frame_snapshot(T3),
            t3_before,
            "[{label}] sibling T3 mutated!"
        );
        fx
    };

    for fixture in [
        PasteStateFixture::Idle,
        PasteStateFixture::IdleWithDeferred,
        PasteStateFixture::Uploading,
        PasteStateFixture::Cancelling,
        PasteStateFixture::UploadingWithHover,
    ] {
        // 1. StartUpload(can_paste=true)
        {
            let (mut core, _) = setup(fixture);
            let max_r = match fixture {
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L3PtyOrRemote
                }
                PasteStateFixture::Uploading
                | PasteStateFixture::Cancelling
                | PasteStateFixture::UploadingWithHover => BlastRadius::L1LocalUi,
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::StartUpload"),
                PasteEvent::StartUpload {
                    terminal: T1,
                    session_instance: 10,
                    input_version: 1,
                    can_paste: true,
                },
                max_r,
            );
            match fixture {
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    assert!(matches!(fx.as_slice(), [PasteEffect::SpawnUpload { .. }]));
                    assert!(!core.has_deferred(T1));
                }
                _ => assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Busy)]),
            }
        }

        // 2. CancelUpload
        {
            let (mut core, _) = setup(fixture);
            let max_r = match fixture {
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    BlastRadius::L3PtyOrRemote
                }
                PasteStateFixture::Cancelling => BlastRadius::L1LocalUi,
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L0MemoryOnly
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::CancelUpload"),
                PasteEvent::CancelUpload { terminal: T1 },
                max_r,
            );
            match fixture {
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    assert!(fx.is_empty());
                }
                PasteStateFixture::Cancelling => {
                    assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Cancelling)]);
                }
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    assert_eq!(
                        fx,
                        vec![
                            PasteEffect::CancelToken { terminal: T1 },
                            PasteEffect::Acknowledge(PasteAck::Cancelling),
                        ]
                    );
                }
            }
        }

        // 3. UploadCompleted with matching guard & unchanged input -> pastes ONLY when active & not cancelling
        {
            let (mut core, g1) = setup(fixture);
            let guard = g1.unwrap_or(PasteGuard {
                terminal: T1,
                session_instance: 10,
                input_version: 1,
                job_id: 7777,
            });
            let max_r = match fixture {
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    BlastRadius::L3PtyOrRemote
                }
                PasteStateFixture::Cancelling => BlastRadius::L1LocalUi,
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L0MemoryOnly
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::UploadCompleted(ok_match)"),
                PasteEvent::UploadCompleted {
                    guard,
                    result: Ok("/cache/new.png".into()),
                    current_session: Some(snap(T1, 10, 1)),
                    can_paste: true,
                    preedit_active: false,
                },
                max_r,
            );
            match fixture {
                PasteStateFixture::Uploading | PasteStateFixture::UploadingWithHover => {
                    assert_eq!(
                        fx,
                        vec![PasteEffect::PasteText {
                            terminal: T1,
                            text: "/cache/new.png".into(),
                        }]
                    );
                }
                PasteStateFixture::Cancelling => {
                    assert_eq!(fx, vec![PasteEffect::Acknowledge(PasteAck::Cancelled)]);
                }
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    assert!(fx.is_empty());
                }
            }
        }

        // 4. UploadCompleted with instance mismatch (terminal replaced) -> NEVER reaches L3 PTY paste
        {
            let (mut core, g1) = setup(fixture);
            let guard = g1.unwrap_or(PasteGuard {
                terminal: T1,
                session_instance: 10,
                input_version: 1,
                job_id: 7777,
            });
            let fx = run(
                &mut core,
                &format!("{fixture:?}::UploadCompleted(instance_mismatch)"),
                PasteEvent::UploadCompleted {
                    guard,
                    result: Ok("/cache/stale.png".into()),
                    current_session: Some(snap(T1, 999, 1)),
                    can_paste: true,
                    preedit_active: false,
                },
                BlastRadius::L1LocalUi,
            );
            assert!(
                !fx.iter()
                    .any(|e| matches!(e, PasteEffect::PasteText { .. }))
            );
            assert!(
                !core.is_uploading(T1),
                "{fixture:?}: stale completion should leave T1 non-uploading"
            );
        }

        // 5. TakeDeferred(can_paste=true, preedit=false) vs preedit=true
        {
            let (mut core, _) = setup(fixture);
            let fx_preedit = run(
                &mut core,
                &format!("{fixture:?}::TakeDeferred(preedit)"),
                PasteEvent::TakeDeferred {
                    terminal: T1,
                    can_paste: true,
                    preedit_active: true,
                },
                BlastRadius::L0MemoryOnly,
            );
            assert!(fx_preedit.is_empty());

            let max_r = if fixture == PasteStateFixture::IdleWithDeferred {
                BlastRadius::L3PtyOrRemote
            } else {
                BlastRadius::L0MemoryOnly
            };
            let fx_take = run(
                &mut core,
                &format!("{fixture:?}::TakeDeferred(ready)"),
                PasteEvent::TakeDeferred {
                    terminal: T1,
                    can_paste: true,
                    preedit_active: false,
                },
                max_r,
            );
            if fixture == PasteStateFixture::IdleWithDeferred {
                assert_eq!(
                    fx_take,
                    vec![PasteEffect::PasteText {
                        terminal: T1,
                        text: "/cache/t1.png".into(),
                    }]
                );
                assert!(!core.has_deferred(T1));
            } else {
                assert!(fx_take.is_empty());
            }
        }

        // 6. TerminalReset(T1) cancels active upload, clears deferred & hover, zero sibling impact
        {
            let (mut core, _) = setup(fixture);
            let max_r = match fixture {
                PasteStateFixture::Uploading
                | PasteStateFixture::Cancelling
                | PasteStateFixture::UploadingWithHover => BlastRadius::L3PtyOrRemote,
                PasteStateFixture::Idle | PasteStateFixture::IdleWithDeferred => {
                    BlastRadius::L0MemoryOnly
                }
            };
            let fx = run(
                &mut core,
                &format!("{fixture:?}::TerminalReset"),
                PasteEvent::TerminalReset { terminal: T1 },
                max_r,
            );
            assert!(!core.is_uploading(T1));
            assert!(!core.has_deferred(T1));
            assert!(core.active_guard(T1).is_none());
            if matches!(
                fixture,
                PasteStateFixture::Uploading
                    | PasteStateFixture::Cancelling
                    | PasteStateFixture::UploadingWithHover
            ) {
                assert_eq!(fx, vec![PasteEffect::CancelToken { terminal: T1 }]);
            } else {
                assert!(fx.is_empty());
            }
        }
    }
}

/// Exhaustive blast-radius classification for `NotifyCore` effects.
/// `NotifyCore` is strictly bounded to `L1LocalUi` (never disk, never PTY, never network).
fn notify_effect_radius(effect: &NotifyEffect) -> BlastRadius {
    match effect {
        NotifyEffect::SyncHud(_)
        | NotifyEffect::PlayChime(_)
        | NotifyEffect::FocusSession { .. }
        | NotifyEffect::WakeAfter(_) => BlastRadius::L1LocalUi,
    }
}

fn max_notify_radius(effects: &[NotifyEffect]) -> BlastRadius {
    effects
        .iter()
        .map(notify_effect_radius)
        .max()
        .unwrap_or(BlastRadius::L0MemoryOnly)
}

#[test]
fn notify_core_state_command_blast_radius_and_sibling_isolation_matrix() {
    const T1: usize = 1;
    const T2: usize = 2; // Untouched sibling session

    let snap = |sid: usize, activity: SessionActivity, bell: u64| SessionSignalSnapshot {
        session_id: sid,
        page_id: format!("page-{sid}"),
        machine_name: format!("Host-{sid}"),
        tab_title: format!("tab-{sid}"),
        agent_name: Some("Antigravity".into()),
        activity,
        bell_count: bell,
    };

    // 1. merge_activity priority: Blocked > Error > Working > Done > Idle.
    assert_eq!(
        merge_activity(
            Some(SessionActivity::Blocked),
            Some(SessionActivity::Working)
        ),
        SessionActivity::Blocked
    );
    assert_eq!(
        merge_activity(
            Some(SessionActivity::Working),
            Some(SessionActivity::Blocked)
        ),
        SessionActivity::Blocked
    );
    assert_eq!(
        merge_activity(Some(SessionActivity::Error), Some(SessionActivity::Done)),
        SessionActivity::Error
    );
    assert_eq!(
        merge_activity(Some(SessionActivity::Idle), Some(SessionActivity::Done)),
        SessionActivity::Done
    );

    // 2. Startup baseline seeding MUST be L0 no-op (never spams on attach/restore).
    let mut core = NotifyCore::new(NotifyPolicy::default());
    let fx_seed_t1 = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 5)),
        10.0,
    );
    let fx_seed_t2 = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 2)),
        10.0,
    );
    assert_eq!(max_notify_radius(&fx_seed_t1), BlastRadius::L0MemoryOnly);
    assert_eq!(max_notify_radius(&fx_seed_t2), BlastRadius::L0MemoryOnly);
    assert!(core.active_alerts().is_empty());

    // Focus T2 in foreground so T1 is backgrounded (unfocused).
    let fx_focus = core.step(
        NotifyEvent::FocusChanged {
            window_focused: true,
            focused_session: Some(T2),
        },
        10.1,
    );
    assert_eq!(max_notify_radius(&fx_focus), BlastRadius::L0MemoryOnly);

    // Snapshot T2's tracking state before running T1's entire transition lifecycle.
    let sib_before = core.tracked_session(T2);

    // 3. Focused session (T2) transitions Working -> Blocked while window focused: suppressed (L0).
    let fx_suppressed = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Blocked, 2)),
        11.0,
    );
    assert_eq!(max_notify_radius(&fx_suppressed), BlastRadius::L0MemoryOnly);
    assert!(core.active_alerts().is_empty());
    // Restore T2 to Working for subsequent sibling checks.
    core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 2)),
        11.1,
    );
    assert_eq!(core.tracked_session(T2), sib_before);

    // 4. Unfocused T1 transitions Working -> Blocked AND rings BEL in same frame:
    //    enters Pending (1s anti-jitter), deduplicates simultaneous BEL, then fires
    //    exactly ONE Blocked card + ONE Blocked chime at fire_at.
    core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Working, 5)),
        12.0,
    );
    let fx_blk_pending = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 6)),
        13.0,
    );
    assert_eq!(max_notify_radius(&fx_blk_pending), BlastRadius::L1LocalUi);
    assert!(core.active_alerts().is_empty());
    assert_eq!(core.pending_alert(T1), Some(AlertKind::Blocked));
    assert!(
        !fx_blk_pending
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    // Early tick strictly before URGENT_SETTLE_DELAY_SECS (1.0s) keeps alert pending.
    let fx_blk_early = core.step(NotifyEvent::Tick, 13.5);
    assert!(core.active_alerts().is_empty());
    assert!(
        !fx_blk_early
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    // Tick at fire_at emits Blocked card + chime.
    let fx_blocked = core.step(NotifyEvent::Tick, 13.0 + URGENT_SETTLE_DELAY_SECS);
    assert_eq!(max_notify_radius(&fx_blocked), BlastRadius::L1LocalUi);
    assert!(fx_blocked.contains(&NotifyEffect::PlayChime(AlertKind::Blocked)));
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].kind, AlertKind::Blocked);
    assert_eq!(core.active_alerts()[0].session_id, T1);
    assert_eq!(core.tracked_session(T2), sib_before);

    // 5. Trailing BEL within BELL_COOLDOWN_SECS (e.g. `agy` notifications + OSC 9;4;4) is L0 no-op.
    let fx_dedup_bell = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 7)),
        13.0 + URGENT_SETTLE_DELAY_SECS + BELL_COOLDOWN_SECS - 0.5,
    );
    assert_eq!(max_notify_radius(&fx_dedup_bell), BlastRadius::L0MemoryOnly);
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].kind, AlertKind::Blocked);

    // 6. Repeated Blocked -> Blocked is L0 no-op.
    let fx_repeat = core.step(
        NotifyEvent::SessionObserved(snap(T1, SessionActivity::Blocked, 7)),
        16.0,
    );
    assert_eq!(max_notify_radius(&fx_repeat), BlastRadius::L0MemoryOnly);

    // 7. Activating the HUD card dismisses it and emits FocusSession(T1).
    let alert_id = core.active_alerts()[0].id;
    let fx_act = core.step(NotifyEvent::Activate(alert_id), 16.5);
    assert_eq!(max_notify_radius(&fx_act), BlastRadius::L1LocalUi);
    assert!(fx_act.contains(&NotifyEffect::FocusSession {
        session_id: T1,
        page_id: "page-1".into(),
    }));
    assert!(core.active_alerts().is_empty());
    // Stale activation of an already dismissed card is L0 no-op.
    assert!(core.step(NotifyEvent::Activate(alert_id), 16.6).is_empty());

    // 8. Window loses focus -> Done enters 5s settle delay (Herdr quiet confirm):
    //    - Early tick at +4.9s emits WakeAfter only (zero HUD, zero chime).
    //    - Resuming Working cancels silently (zero alert even at +10s).
    //    - Once quiet for full 5s, Done fires HUD + chime, and second BEL in same idle cycle is L0!
    core.step(
        NotifyEvent::FocusChanged {
            window_focused: false,
            focused_session: Some(T2),
        },
        17.0,
    );
    let fx_done_pend = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 2)),
        18.0,
    );
    assert!(core.active_alerts().is_empty());
    assert_eq!(core.pending_alert(T2), Some(AlertKind::Done));
    assert!(
        !fx_done_pend
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    let fx_done_early = core.step(
        NotifyEvent::Tick,
        18.0 + DEFAULT_SETTLE_DELAY_SECS as f64 - 0.1,
    );
    assert!(core.active_alerts().is_empty());
    assert!(
        !fx_done_early
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_) | NotifyEffect::PlayChime(_)))
    );
    // Mid-task resume cancels pending Done silently (L0).
    let fx_quiet_cancel = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 2)),
        23.0,
    );
    assert_eq!(
        max_notify_radius(&fx_quiet_cancel),
        BlastRadius::L0MemoryOnly
    );
    assert_eq!(core.pending_alert(T2), None);
    let fx_after_cancel = core.step(NotifyEvent::Tick, 30.0);
    assert!(core.active_alerts().is_empty());
    assert_eq!(
        max_notify_radius(&fx_after_cancel),
        BlastRadius::L0MemoryOnly
    );

    // Stay quiet for full 5s -> Done fires; regaining focus dismisses it cleanly.
    core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 2)),
        31.0,
    );
    let fx_done = core.step(NotifyEvent::Tick, 31.0 + DEFAULT_SETTLE_DELAY_SECS as f64);
    assert!(fx_done.contains(&NotifyEffect::PlayChime(AlertKind::Done)));
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].kind, AlertKind::Done);

    // Second BEL in same unfocused idle cycle (after cooldown) is STILL suppressed (once per cycle).
    let fx_idle_bell = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 3)),
        40.0,
    );
    assert_eq!(max_notify_radius(&fx_idle_bell), BlastRadius::L0MemoryOnly);

    let fx_regain = core.step(
        NotifyEvent::FocusChanged {
            window_focused: true,
            focused_session: Some(T2),
        },
        41.0,
    );
    assert!(fx_regain.contains(&NotifyEffect::SyncHud(Vec::new())));
    assert!(core.active_alerts().is_empty());

    // 8b. NotifyScope::ImportantOnly suppresses Done/Bell while keeping Blocked/Error.
    core.step(
        NotifyEvent::PolicyUpdated(NotifyPolicy {
            hud_enabled: true,
            sound_enabled: true,
            only_when_unfocused: true,
            settle_delay_secs: 0,
            scope: NotifyScope::ImportantOnly,
        }),
        42.0,
    );
    core.step(
        NotifyEvent::FocusChanged {
            window_focused: false,
            focused_session: None,
        },
        42.0,
    );
    core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Working, 3)),
        42.0,
    );
    let fx_done_filtered = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 3)),
        42.5,
    );
    assert_eq!(
        max_notify_radius(&fx_done_filtered),
        BlastRadius::L0MemoryOnly
    );
    let fx_bell_filtered = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Done, 4)),
        43.0,
    );
    assert_eq!(
        max_notify_radius(&fx_bell_filtered),
        BlastRadius::L0MemoryOnly
    );
    let fx_err_kept = core.step(
        NotifyEvent::SessionObserved(snap(T2, SessionActivity::Error, 4)),
        43.5,
    );
    assert!(fx_err_kept.contains(&NotifyEffect::PlayChime(AlertKind::Error)));
    core.step(NotifyEvent::Dismiss(core.active_alerts()[0].id), 43.6);

    // 9. With settle_delay_secs = 0 (immediate mode), test stack cap (MAX_VISIBLE_ALERTS = 3),
    //    Blocked eviction priority, global chime rate limit, and Tick TTL expiry.
    core.step(
        NotifyEvent::PolicyUpdated(NotifyPolicy {
            hud_enabled: true,
            sound_enabled: true,
            only_when_unfocused: true,
            settle_delay_secs: 0,
            scope: NotifyScope::All,
        }),
        44.0,
    );
    for sid in [10, 11, 12, 13] {
        core.step(
            NotifyEvent::SessionObserved(snap(sid, SessionActivity::Working, 0)),
            44.0,
        );
    }
    let fx_b = core.step(
        NotifyEvent::SessionObserved(snap(10, SessionActivity::Blocked, 0)),
        45.0,
    );
    assert!(fx_b.contains(&NotifyEffect::PlayChime(AlertKind::Blocked)));
    // Second alert inside CHIME_MIN_GAP_SECS shows HUD card but suppresses overlapping chime.
    let fx_d1 = core.step(
        NotifyEvent::SessionObserved(snap(11, SessionActivity::Done, 0)),
        45.0 + CHIME_MIN_GAP_SECS * 0.5,
    );
    assert!(
        !fx_d1
            .iter()
            .any(|e| matches!(e, NotifyEffect::PlayChime(_)))
    );
    core.step(
        NotifyEvent::SessionObserved(snap(12, SessionActivity::Done, 0)),
        46.0,
    );
    core.step(
        NotifyEvent::SessionObserved(snap(13, SessionActivity::Done, 0)),
        47.0,
    );
    assert_eq!(core.active_alerts().len(), MAX_VISIBLE_ALERTS);
    assert!(
        core.active_alerts()
            .iter()
            .any(|a| a.session_id == 10 && a.kind == AlertKind::Blocked),
        "Blocked card must survive eviction ahead of older Done cards"
    );

    // Verify early Tick strictly before Done TTL (6s) keeps all cards intact.
    let fx_tick_early = core.step(NotifyEvent::Tick, 50.5);
    assert!(
        !fx_tick_early
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_))),
        "Tick before Done TTL (45.0 + 6.0 = 51.0) must not expire cards early"
    );
    assert_eq!(core.active_alerts().len(), MAX_VISIBLE_ALERTS);

    // Tick past Done TTL (6s) expires Done cards while Blocked card (15s TTL) remains.
    let fx_tick_mid = core.step(NotifyEvent::Tick, 54.0);
    assert!(
        fx_tick_mid
            .iter()
            .any(|e| matches!(e, NotifyEffect::SyncHud(_)))
    );
    assert_eq!(core.active_alerts().len(), 1);
    assert_eq!(core.active_alerts()[0].session_id, 10);

    // Resuming session 10 to Working auto-dismisses its Blocked card immediately.
    let fx_resume = core.step(
        NotifyEvent::SessionObserved(snap(10, SessionActivity::Working, 0)),
        55.0,
    );
    assert!(fx_resume.contains(&NotifyEffect::SyncHud(Vec::new())));
    assert!(core.active_alerts().is_empty());

    // 10. Policy disabling HUD immediately clears active cards; disabling sound suppresses chimes.
    core.step(
        NotifyEvent::SessionObserved(snap(10, SessionActivity::Blocked, 0)),
        56.0,
    );
    assert_eq!(core.active_alerts().len(), 1);
    let fx_off = core.step(
        NotifyEvent::PolicyUpdated(NotifyPolicy {
            hud_enabled: false,
            sound_enabled: false,
            only_when_unfocused: true,
            settle_delay_secs: DEFAULT_SETTLE_DELAY_SECS,
            scope: NotifyScope::All,
        }),
        56.5,
    );
    assert!(!core.policy().hud_enabled);
    assert!(fx_off.contains(&NotifyEffect::SyncHud(Vec::new())));
    assert!(core.active_alerts().is_empty());
    let fx_muted = core.step(
        NotifyEvent::SessionObserved(snap(11, SessionActivity::Blocked, 0)),
        58.0,
    );
    assert_eq!(max_notify_radius(&fx_muted), BlastRadius::L0MemoryOnly);
}

fn freeze_effect_radius(effect: &FreezeEffect) -> BlastRadius {
    match effect {
        FreezeEffect::WakeAfter(_) | FreezeEffect::DrainTimedOut { .. } | FreezeEffect::Warn(_) => {
            BlastRadius::L1LocalUi
        }
        FreezeEffect::CommitSnapshot { .. } | FreezeEffect::ArchiveConsumedSnapshot { .. } => {
            BlastRadius::L2LocalPersistence
        }
        FreezeEffect::SendGracefulStop { .. } | FreezeEffect::ExecuteThaw { .. } => {
            BlastRadius::L3PtyOrRemote
        }
    }
}

fn max_freeze_radius(effects: &[FreezeEffect]) -> BlastRadius {
    effects
        .iter()
        .map(freeze_effect_radius)
        .max()
        .unwrap_or(BlastRadius::L0MemoryOnly)
}

#[test]
fn freeze_core_state_command_blast_radius_matrix() {
    let sample_items = || {
        vec![
            FreezeSessionItem {
                terminal_id: 1,
                host: "local".into(),
                is_agent: true,
                agent_name: Some("Demo".into()),
                agent_busy: true,
                has_resume_cmd: true,
                env_var_count: 2,
                redacted_env_count: 1,
                alive: true,
            },
            FreezeSessionItem {
                terminal_id: 2,
                host: "local".into(),
                is_agent: false,
                agent_name: None,
                agent_busy: false,
                has_resume_cmd: false,
                env_var_count: 0,
                redacted_env_count: 0,
                alive: true,
            },
        ]
    };
    let sample_summary = |id: u64| FrozenSummary {
        freeze_id: id,
        scope: FreezeScope::Workspace,
        created_at_secs: 1_700_000_000,
        agent_count: 1,
        plain_count: 1,
    };

    // Blocked state MUST NEVER emit L2 persistence or L3 PTY/remote effects.
    let mut blocked = FreezeCore::new();
    let fx = blocked.step(FreezeEvent::LoadSnapshot(Err("corrupt".into())), 1.0);
    assert_eq!(blocked.phase(), FreezePhase::Blocked);
    assert_eq!(max_freeze_radius(&fx), BlastRadius::L1LocalUi);
    for ev in [
        FreezeEvent::BeginFreeze {
            scope: FreezeScope::Workspace,
            items: sample_items(),
        },
        FreezeEvent::ConfirmFreeze {
            drain_timeout_secs: DEFAULT_DRAIN_TIMEOUT_SECS,
        },
        FreezeEvent::CommitNow { freeze_id: 1 },
        FreezeEvent::Thaw,
        FreezeEvent::DismissSnapshot,
        FreezeEvent::EmergencyCommitted(sample_summary(1)),
    ] {
        let out = blocked.step(ev, 2.0);
        assert!(
            max_freeze_radius(&out) <= BlastRadius::L1LocalUi,
            "Blocked FreezeCore emitted >L1 effect: {out:?}"
        );
        assert_eq!(blocked.phase(), FreezePhase::Blocked);
    }

    // Stale freeze_id callbacks in Draining MUST stay L0.
    let mut core = FreezeCore::new();
    core.step(
        FreezeEvent::BeginFreeze {
            scope: FreezeScope::Workspace,
            items: sample_items(),
        },
        10.0,
    );
    let drain_fx = core.step(
        FreezeEvent::ConfirmFreeze {
            drain_timeout_secs: 5.0,
        },
        11.0,
    );
    assert_eq!(max_freeze_radius(&drain_fx), BlastRadius::L3PtyOrRemote);
    assert!(drain_fx.contains(&FreezeEffect::SendGracefulStop {
        freeze_id: 1,
        terminal_id: 1,
        signal: DrainSignal::SigTerm,
    }));
    assert!(drain_fx.contains(&FreezeEffect::SendGracefulStop {
        freeze_id: 1,
        terminal_id: 2,
        signal: DrainSignal::SigHup,
    }));
    let stale_exit = core.step(
        FreezeEvent::SessionExited {
            freeze_id: 99,
            terminal_id: 1,
        },
        12.0,
    );
    assert_eq!(max_freeze_radius(&stale_exit), BlastRadius::L0MemoryOnly);
    let stale_commit = core.step(FreezeEvent::CommitNow { freeze_id: 99 }, 12.5);
    assert_eq!(max_freeze_radius(&stale_commit), BlastRadius::L0MemoryOnly);

    // Timeout surfaces DrainTimedOut (L1), never SIGKILL (L3).
    let timeout_fx = core.step(FreezeEvent::Tick, 16.0);
    assert_eq!(max_freeze_radius(&timeout_fx), BlastRadius::L1LocalUi);
    assert!(matches!(
        timeout_fx.as_slice(),
        [FreezeEffect::DrainTimedOut { freeze_id: 1, .. }]
    ));

    // Explicit CommitNow + Ok moves to Frozen; BeginFreeze warns L1 without clobbering; Thaw emits L3+L2.
    let commit_fx = core.step(FreezeEvent::CommitNow { freeze_id: 1 }, 17.0);
    assert_eq!(
        max_freeze_radius(&commit_fx),
        BlastRadius::L2LocalPersistence
    );
    core.step(
        FreezeEvent::CommitResult {
            freeze_id: 1,
            result: Ok(sample_summary(1)),
        },
        17.5,
    );
    assert_eq!(core.phase(), FreezePhase::Frozen);
    let blocked_re_freeze = core.step(
        FreezeEvent::BeginFreeze {
            scope: FreezeScope::Workspace,
            items: sample_items(),
        },
        18.0,
    );
    assert_eq!(
        blocked_re_freeze,
        vec![FreezeEffect::Warn(FreezeWarn::UnconsumedSnapshot)]
    );
    let thaw_fx = core.step(FreezeEvent::Thaw, 19.0);
    assert_eq!(max_freeze_radius(&thaw_fx), BlastRadius::L3PtyOrRemote);
    assert_eq!(core.phase(), FreezePhase::Idle);
}
