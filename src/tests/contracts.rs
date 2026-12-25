//! Shell & Workspace boundary contract tests (State × Command × Blast-Radius).
//!
//! Complements the zero-I/O `src/core/contracts.rs` matrices by verifying:
//! 1. Modal overlays (Search, PendingPaste, ConfirmClose, Settings, Switcher) enforce
//!    strictly zero L3 PTY keystroke leakage to both focused and sibling terminals.
//! 2. Split group dissolve and inactive tab close stay within their declared blast radius
//!    (layout-only / non-focused target only; never kills or steals focus from siblings).
//! 3. Shell adapters (`apply_host_lifecycle`, `PasteUploadCore` execution) preserve
//!    horizontal entity isolation when executing Core `Effect`s.

use super::*;
use crate::split::{Choice, Layout};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TermFrame {
    alive: bool,
    instance: u64,
    input_version: u64,
}

fn term_frame(state: &AppState, id: usize) -> TermFrame {
    let s = state.session(id).expect("terminal must exist");
    TermFrame {
        alive: s.alive(),
        instance: s.instance(),
        input_version: s.input_version(),
    }
}

#[test]
fn workspace_modal_state_command_pty_isolation_matrix() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ModalState {
        TerminalActive,
        SearchOpen,
        PendingMultilinePaste,
        ConfirmCloseOpen,
        SettingsPanelOpen,
        SwitcherOpen,
    }

    let mut state = state_with_terminal();
    let t1 = state.focused_id().unwrap();
    state.add_terminal();
    let t2 = state.focused_id().unwrap();
    state.activate_terminal(t1);
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.3);
    assert_eq!(rt.state.focused_id(), Some(t1));

    for modal in [
        ModalState::TerminalActive,
        ModalState::SearchOpen,
        ModalState::PendingMultilinePaste,
        ModalState::ConfirmCloseOpen,
        ModalState::SettingsPanelOpen,
        ModalState::SwitcherOpen,
    ] {
        // Enter the canonical modal state.
        match modal {
            ModalState::TerminalActive => {}
            ModalState::SearchOpen => {
                rt.update(|s, tx| s.open_search(tx));
                rt.frame(0.1);
                assert!(rt.state.search.is_some());
            }
            ModalState::PendingMultilinePaste => {
                rt.paste("echo LINE_ONE\necho LINE_TWO\n");
                rt.frame(0.1);
                assert!(rt.state.pending_paste.is_some());
            }
            ModalState::ConfirmCloseOpen => {
                rt.state.closing = crate::manage::CloseRequest::new(&rt.state, t1);
                rt.frame(0.1);
                assert!(rt.state.closing.is_some());
            }
            ModalState::SettingsPanelOpen => {
                rt.state.open_settings();
                rt.frame(0.1);
                assert!(!matches!(rt.state.panel, app::Panel::None));
            }
            ModalState::SwitcherOpen => {
                rt.state.open_switcher();
                rt.frame(0.1);
                assert!(matches!(rt.state.panel, app::Panel::Switcher { .. }));
            }
        }

        let t1_before = term_frame(&rt.state, t1);
        let t2_before = term_frame(&rt.state, t2);

        // Issue printable text + Enter while in `modal`.
        rt.key(KeyEvent::from(Key::Text("x".into())));
        rt.frame(0.05);
        if modal != ModalState::ConfirmCloseOpen && modal != ModalState::SwitcherOpen {
            rt.key(KeyEvent::from(Key::Enter));
            rt.frame(0.05);
        }

        let t1_after = term_frame(&rt.state, t1);
        let t2_after = term_frame(&rt.state, t2);

        // Horizontal isolation: sibling T2 must NEVER receive input in ANY state.
        assert_eq!(
            t2_after, t2_before,
            "[{modal:?}] sibling T2 mutated by keystroke on T1"
        );

        match modal {
            ModalState::TerminalActive => {
                assert!(
                    t1_after.input_version > t1_before.input_version,
                    "[TerminalActive] expected focused T1 to receive keystroke"
                );
            }
            _ => {
                // Vertical blast-radius fence: NO modal may leak printable keys to T1 PTY.
                assert_eq!(
                    t1_after, t1_before,
                    "[{modal:?}] keystroke leaked into focused terminal T1 PTY!"
                );
                // Escape cleanly dismisses modal with zero PTY impact.
                rt.key(KeyEvent::from(Key::Escape));
                rt.frame(0.2);
                assert_eq!(
                    term_frame(&rt.state, t1),
                    t1_before,
                    "[{modal:?}] Escape leaked into T1 PTY"
                );
                assert_eq!(
                    term_frame(&rt.state, t2),
                    t2_before,
                    "[{modal:?}] Escape mutated sibling T2"
                );
                assert!(rt.state.search.is_none());
                assert!(rt.state.pending_paste.is_none());
                assert!(rt.state.closing.is_none());
                assert!(matches!(rt.state.panel, app::Panel::None));
            }
        }
    }
}

#[test]
fn workspace_split_dissolve_and_inactive_close_blast_radius() {
    let mut state = state_with_terminal();
    let t1 = state.focused_id().unwrap();
    state.add_terminal();
    let t2 = state.focused_id().unwrap();
    state.add_terminal();
    let t3 = state.focused_id().unwrap();
    state.activate_terminal(t1);

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.3);

    // Combine T1 + T2 into a split group; T3 stays an independent sibling tab.
    rt.state.open_split();
    {
        let draft = rt.state.split_draft().unwrap();
        draft.selected.push(Choice::Tab(t2));
        draft.layout = Layout::Columns;
    }
    rt.state.apply_split();
    rt.frame(0.2);
    assert!(rt.state.current_view().unwrap().group_of(t1).is_some());
    assert!(rt.state.current_view().unwrap().group_of(t3).is_none());

    let t1_before = term_frame(&rt.state, t1);
    let t2_before = term_frame(&rt.state, t2);
    let t3_before = term_frame(&rt.state, t3);

    // 1. Dissolving a split group has blast radius = layout only (never kills PTYs or touches T3).
    rt.state.dissolve(t1);
    rt.frame(0.2);
    assert!(rt.state.current_view().unwrap().group_of(t1).is_none());
    assert_eq!(term_frame(&rt.state, t1), t1_before);
    assert_eq!(term_frame(&rt.state, t2), t2_before);
    assert_eq!(term_frame(&rt.state, t3), t3_before);

    // 2. Closing inactive sibling T3 must never steal focus from T1 or touch T1/T2.
    rt.state.activate_terminal(t1);
    rt.frame(0.1);
    let t1_pre_close = term_frame(&rt.state, t1);
    let t2_pre_close = term_frame(&rt.state, t2);
    rt.state.request_close(t3);
    rt.frame(0.1);
    if rt.state.closing.is_some() {
        assert_eq!(rt.state.focused_id(), Some(t1));
        rt.state.confirm_removal();
        rt.frame(0.2);
    }
    assert_eq!(rt.state.focused_id(), Some(t1));
    assert!(rt.state.session(t3).is_none());
    assert_eq!(term_frame(&rt.state, t1), t1_pre_close);
    assert_eq!(term_frame(&rt.state, t2), t2_pre_close);
}

#[cfg(unix)]
#[test]
fn shell_host_lifecycle_and_paste_guard_effect_wiring_contracts() {
    use crate::core::host_lifecycle::{HostEvent, HostIdentity};
    use crate::core::paste_guard::{PasteEvent, PasteGuard, PasteSessionSnapshot};

    let mut state = state_with_terminal();
    let t1 = state.focused_id().unwrap();
    state.add_terminal();
    let t2 = state.focused_id().unwrap();
    state.activate_terminal(t1);

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.3);

    // 1. HostLifecycle Shell wiring: upgrading h1 on the SAME socket advances h1's generation
    //    while leaving sibling host h2's generation untouched.
    let h1_v1 = HostIdentity {
        socket: std::path::PathBuf::from("/tmp/retty-contract-h1.sock"),
        daemon_pid: Some(1001),
        daemon_protocol: Some(15),
        daemon_build: Some("1.0.1+p15".into()),
    };
    let h1_v2 = HostIdentity {
        socket: std::path::PathBuf::from("/tmp/retty-contract-h1.sock"),
        daemon_pid: Some(2002),
        daemon_protocol: Some(16),
        daemon_build: Some("1.0.2+p16".into()),
    };
    let h2_id = HostIdentity {
        socket: std::path::PathBuf::from("/tmp/retty-contract-h2.sock"),
        daemon_pid: Some(3003),
        daemon_protocol: Some(16),
        daemon_build: Some("1.0.2+p16".into()),
    };
    rt.state.apply_host_lifecycle(HostEvent::Attach {
        host: "h2".into(),
        machine_name: "Sibling".into(),
        identity: h2_id,
    });
    let h2_gen_before = rt.state.host_lifecycle.generation("h2").cloned();

    rt.state.apply_host_lifecycle(HostEvent::Attach {
        host: "h1".into(),
        machine_name: "Primary".into(),
        identity: h1_v1,
    });
    let h1_gen_v1 = rt.state.host_lifecycle.generation("h1").unwrap().generation;

    rt.state.apply_host_lifecycle(HostEvent::DaemonUpgraded {
        host: "h1".into(),
        machine_name: "Primary".into(),
        identity: h1_v2.clone(),
    });
    let h1_after = rt.state.host_lifecycle.generation("h1").unwrap();
    assert!(h1_after.generation > h1_gen_v1);
    assert_eq!(h1_after.identity, h1_v2);
    assert_eq!(
        rt.state.host_lifecycle.generation("h2").cloned(),
        h2_gen_before
    );

    // Cleanly detach h1 without disturbing h2.
    rt.state
        .apply_host_lifecycle(HostEvent::Detach { host: "h1".into() });
    assert!(rt.state.host_lifecycle.generation("h1").is_none());
    assert_eq!(
        rt.state.host_lifecycle.phase("h1"),
        crate::core::host_lifecycle::HostPhase::Detached
    );
    assert_eq!(
        rt.state.host_lifecycle.generation("h2").cloned(),
        h2_gen_before
    );

    // 2. PasteUploadCore Shell wiring: stale instance -> zero PTY write; input-changed ->
    //    defers strictly to T1; TakeDeferred writes ONLY to T1 and leaves T2 untouched.
    let t1_snap = term_frame(&rt.state, t1);
    let t2_snap = term_frame(&rt.state, t2);

    let stale_guard = PasteGuard {
        terminal: t1,
        session_instance: t1_snap.instance + 99,
        input_version: t1_snap.input_version,
        job_id: 41,
    };
    rt.state
        .paste_core
        .step(PasteEvent::RegisterSyntheticJob { guard: stale_guard });
    let t1_cur = Some(PasteSessionSnapshot {
        terminal: t1,
        alive: t1_snap.alive,
        visible: true,
        session_instance: t1_snap.instance,
        input_version: t1_snap.input_version,
    });
    let stale_fx = rt.state.paste_core.step(PasteEvent::UploadCompleted {
        guard: stale_guard,
        result: Ok("'/tmp/stale.png'".into()),
        current_session: t1_cur,
        can_paste: true,
        preedit_active: false,
    });
    rt.state.apply_paste_effects(stale_fx);
    assert_eq!(term_frame(&rt.state, t1), t1_snap);
    assert_eq!(term_frame(&rt.state, t2), t2_snap);
    assert!(!rt.state.has_deferred_paste(t1));

    // Input moved during upload -> deferred to T1 only.
    let moved_guard = PasteGuard {
        terminal: t1,
        session_instance: t1_snap.instance,
        input_version: t1_snap.input_version.saturating_sub(1),
        job_id: 42,
    };
    rt.state
        .paste_core
        .step(PasteEvent::RegisterSyntheticJob { guard: moved_guard });
    let defer_fx = rt.state.paste_core.step(PasteEvent::UploadCompleted {
        guard: moved_guard,
        result: Ok("'/tmp/deferred.png'".into()),
        current_session: t1_cur,
        can_paste: true,
        preedit_active: false,
    });
    rt.state.apply_paste_effects(defer_fx);
    assert!(rt.state.has_deferred_paste(t1));
    assert!(!rt.state.has_deferred_paste(t2));
    assert_eq!(term_frame(&rt.state, t1), t1_snap);
    assert_eq!(term_frame(&rt.state, t2), t2_snap);

    // Explicit TakeDeferred pastes ONLY into T1; T2 stays bit-for-bit identical.
    rt.state.take_deferred_paste(t1);
    assert!(!rt.state.has_deferred_paste(t1));
    assert!(term_frame(&rt.state, t1).input_version > t1_snap.input_version);
    assert_eq!(term_frame(&rt.state, t2), t2_snap);
}

#[test]
fn workspace_stacked_overlays_zero_pty_leakage_and_top_down_unwind() {
    let mut state = state_with_terminal();
    let t1 = state.focused_id().unwrap();
    state.add_terminal();
    let t2 = state.focused_id().unwrap();
    state.activate_terminal(t1);
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.2);

    // Stack 1: Search + ToolsDrawer + ConfirmClose simultaneously active.
    rt.update(|s, tx| s.open_search(tx));
    rt.state.toggle_tools();
    rt.state.closing = crate::manage::CloseRequest::new(&rt.state, t1);
    rt.frame(0.1);
    assert!(!rt.state.overlay_snapshot().can_paste_to_terminal());
    assert!(!rt.state.overlay_snapshot().allows_terminal_keystrokes());
    assert!(!rt.state.can_paste(t1));

    let t1_before = term_frame(&rt.state, t1);
    let t2_before = term_frame(&rt.state, t2);

    // Typing and pasting while stacked MUST NOT touch T1 or sibling T2 PTY!
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.paste("echo MUST_NOT_LEAK");
    rt.frame(0.1);
    assert_eq!(term_frame(&rt.state, t1), t1_before);
    assert_eq!(term_frame(&rt.state, t2), t2_before);

    // Pressing Escape while any overlay is open unwinds top-down with zero PTY leakage.
    let mut unwind_steps = 0usize;
    while !rt.state.overlay_snapshot().allows_terminal_keystrokes() {
        unwind_steps += 1;
        assert!(unwind_steps <= 6, "stacked overlays failed to unwind");
        rt.key(KeyEvent::from(Key::Escape));
        rt.frame(0.1);
        assert_eq!(term_frame(&rt.state, t1), t1_before);
        assert_eq!(term_frame(&rt.state, t2), t2_before);
    }
    assert!(unwind_steps >= 2);
    assert!(rt.state.overlay_snapshot().allows_terminal_keystrokes());

    // Stack 2: Settings panel + PendingMultilinePaste simultaneously.
    rt.state.close_search();
    rt.state.tools_open = false;
    rt.state.close_panel();
    rt.frame(0.1);
    rt.paste("echo L1\necho L2\n");
    rt.state.open_settings();
    rt.frame(0.1);
    assert!(!rt.state.overlay_snapshot().can_paste_to_terminal());
    assert!(!rt.state.can_paste(t1));

    rt.key(KeyEvent::from(Key::Text("z".into())));
    rt.frame(0.1);
    assert_eq!(term_frame(&rt.state, t1), t1_before);
    assert_eq!(term_frame(&rt.state, t2), t2_before);
}
