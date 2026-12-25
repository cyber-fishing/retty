use super::*;
#[cfg(unix)]
use crate::scratchpad::{AttachmentStatus, Mode, TimelineLayout};

#[cfg(unix)]
struct PadDaemon {
    _dir: tempfile::TempDir,
    sock: std::path::PathBuf,
    server: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl Drop for PadDaemon {
    fn drop(&mut self) {
        if retty_daemon::Client::connect(&self.sock)
            .and_then(|mut c| c.shutdown(true))
            .is_ok()
        {
            let _ = self.server.take().unwrap().join();
        }
    }
}

#[cfg(unix)]
impl PadDaemon {
    fn bind(&self, rt: &mut Runtime<AppState>, id: usize) {
        self.identify(rt, id, None);
    }
    fn identify(
        &self,
        rt: &mut Runtime<AppState>,
        id: usize,
        thread: Option<&str>,
    ) -> retty_daemon::AgentProfile {
        let profile = retty_daemon::Client::connect(&self.sock)
            .unwrap()
            .register_agent(retty_daemon::AgentProfile {
                agent_session_id: thread.map(str::to_owned),
                binding_id: None,
                id: "demo".into(),
                name: "Demo".into(),
                version: None,
                session_id: rt.state.session(id).unwrap().daemon_id(),
                hook_mode: "manual-note".into(),
                prefs_mode: "skill-read".into(),
                skill_path: None,
                hook_path: None,
                capabilities: vec![],
                checks: vec![],
                run_state: None,
                resume_cmd: None,
                cwd: None,
                runtime_env: None,
                updated_at: 0,
            })
            .unwrap();
        assert!(wait(rt, |s| s.registered_scope(id).is_some_and(
            |scope| scope.conversation_key == profile.conversation_key()
        )));
        rt.frame(0.2);
        profile
    }
}

#[cfg(unix)]
fn managed_state() -> (PadDaemon, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let server = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    });
    let mut cfg = local_config();
    cfg.persist_sessions = true;
    cfg.agent_integration = true;
    cfg.auto_open_scratchpad = true;
    cfg.save(&dir.path().join("config.json")).unwrap();
    let connect_sock = sock.clone();
    let connect = || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(connect_sock.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err("daemon did not start".to_owned())
    };
    let state = AppState::open(dir.path().to_path_buf(), connect);
    assert!(state.uses_daemon());
    (
        PadDaemon {
            _dir: dir,
            sock,
            server: Some(server),
        },
        state,
    )
}

#[cfg(unix)]
#[test]
fn tab_owned_timeline_embeds_under_tab_bar_supports_spine_pin_quote_and_three_layouts() {
    let (daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let tab_id = state.focused_id().unwrap();
    let sample = "# Experiment Report\n\n\
        Inline math $E = mc^2$ and display:\n\n\
        $$\n\\mathcal{L}(\\theta) = \\sum_i y_i \\log \\hat{y}_i\n$$\n\n\
        - [ ] First task\n\
        - [x] Second task\n\n\
        | Run | Score |\n| --- | ---: |\n| A | 91.2 |\n\n\
        ```mermaid\nflowchart LR\n  A[Agent] --> B[Scratchpad]\n```\n";
    state.scratchpad.pad_mut(tab_id).composer.edit =
        rune::TextEdit::new("# Next Follow-up\n\nDo not overwrite me.");
    state.scratchpad.push_test_note_with_prompt(
        tab_id,
        "Experiment Report",
        sample,
        Some("Run baseline experiment"),
    );

    let mut rt = runtime(state);
    rt.frame(0.0);
    daemon.bind(&mut rt, tab_id);
    rt.frame(0.3);

    // Right drawer is strictly Connections / Inbox — Scratchpad no longer lives in the drawer.
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.3);
    assert!(rt.find("drawer-tab-connections").is_some());
    assert!(rt.find("drawer-tab-scratchpad").is_none());
    press_button(&mut rt, "close-panel");
    rt.frame(0.3);

    // Show the count only once for the selected session.
    assert!(
        rt.find(&format!("tab-scratchpad-unread-{tab_id}"))
            .is_none()
    );
    assert!(rt.find("tab-view-terminal").is_some());
    assert!(rt.find("tab-view-scratchpad").is_some());
    assert!(rt.find("tab-view-scratchpad-count").is_some());

    let pty_size_before = rt.state.session(tab_id).unwrap().size();

    // Open this tab's embedded Timeline Scratchpad via the tab bar switch.
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.4);
    assert!(rt.state.scratchpad_open());
    assert!(!rt.state.tools_open);
    assert!(rt.find("tab-scratchpad-layer").is_some());

    // Scratchpad embeds cleanly BELOW the persistent tab bar without resizing the PTY!
    let (tab_bar_rect, _) = rt.presented("terminal-tabs").unwrap();
    let (layer_rect, _) = rt.presented("tab-scratchpad-layer").unwrap();
    assert!(
        layer_rect[1] >= tab_bar_rect[1] + tab_bar_rect[3] - 1.0,
        "Scratchpad ({layer_rect:?}) must sit below the tab bar ({tab_bar_rect:?})"
    );
    assert_eq!(
        rt.state.session(tab_id).unwrap().size(),
        pty_size_before,
        "opening tab Scratchpad must never resize the underlying PTY"
    );

    // Default Advance layout shows left Timeline Spine + causal step #1 (You -> Agent) + Composer.
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).layout,
        TimelineLayout::Advance
    );
    assert!(rt.find("scratchpad-layout-switch").is_some());
    assert!(rt.find("scratchpad-spine").is_some());
    assert!(rt.find("scratchpad-step-1").is_some());
    assert!(rt.find("scratchpad-frontier-step").is_some());
    assert!(rt.find("scratchpad-step-user-1").is_some());
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(rt.find("scratchpad-composer").is_some());
    assert!(rt.find("scratchpad-editor").is_some());
    assert!(rt.find("scratchpad-close").is_none());
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "# Next Follow-up\n\nDo not overwrite me."
    );

    // Pin step #1 and quote it into the Composer without overwriting existing text.
    press_button(&mut rt, "scratchpad-pin-step");
    rt.frame(0.2);
    let scope = rt.state.session_scope(tab_id).unwrap();
    assert!(rt.state.scratchpad.timeline_for(&scope)[0].pinned);
    assert!(rt.find("scratchpad-filter-pinned").is_some());

    press_button(&mut rt, "scratchpad-quote-step");
    rt.frame(0.2);
    assert!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .composer
            .edit
            .text
            .contains("# Next Follow-up")
    );
    assert!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .composer
            .edit
            .text
            .contains("#1 · Experiment Report")
    );

    // Toggle left Spine collapsed & back open.
    press_button(&mut rt, "scratchpad-toggle-spine");
    rt.frame(0.2);
    assert!(rt.find("scratchpad-spine").is_none());
    assert!(rt.find("scratchpad-step-strip").is_some());
    press_button(&mut rt, "scratchpad-toggle-spine");
    rt.frame(0.2);
    assert!(rt.find("scratchpad-spine").is_some());

    // Switch to Split layout, drag center divider right, and double-click to reset to 50%.
    rt.update(|s, _| s.scratchpad.set_layout(&scope, TimelineLayout::Split));
    rt.frame(0.3);
    assert!(rt.find("scratchpad-timeline-pane").is_some());
    assert!(rt.find("scratchpad-split-divider").is_some());
    assert!(rt.find("scratchpad-composer-pane").is_some());
    let initial_ratio = rt.state.scratchpad.pad(tab_id).split_ratio;
    let (dx, dy) = rt.find("scratchpad-split-divider").unwrap();
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_move(dx + 140.0, dy);
    rt.pointer_up(dx + 140.0, dy);
    rt.frame(0.2);
    assert!(rt.state.scratchpad.pad(tab_id).split_ratio > initial_ratio + 0.06);
    let (dx2, dy2) = rt.find("scratchpad-split-divider").unwrap();
    rt.pointer_move(dx2, dy2);
    rt.pointer_down(dx2, dy2);
    rt.pointer_up(dx2, dy2);
    rt.frame(0.05);
    rt.pointer_down(dx2, dy2);
    rt.pointer_up(dx2, dy2);
    rt.frame(0.2);
    assert!((rt.state.scratchpad.pad(tab_id).split_ratio - 0.50).abs() < 0.01);

    // Switch Composer to Preview mode cleanly inside Split.
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).composer.mode = Mode::Preview;
    });
    rt.frame(0.3);
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(rt.find("scratchpad-draft-preview").is_some());

    // Switch to Stream mode (hides Composer, disables Cmd+Enter inject shortcut).
    rt.update(|s, _| s.scratchpad.set_layout(&scope, TimelineLayout::Stream));
    rt.frame(0.3);
    assert!(!rt.state.scratchpad.can_shortcut_inject(tab_id));
    assert!(rt.find("scratchpad-stream-scroll").is_some());
    assert!(rt.find("scratchpad-composer").is_none());

    // Clicking "Next reply" in Stream returns cleanly to Advance mode.
    press_button(&mut rt, "scratchpad-stream-advance");
    rt.frame(0.3);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).layout,
        TimelineLayout::Advance
    );
    assert!(rt.find("scratchpad-composer").is_some());

    // Return to Terminal view cleanly.
    press_button(&mut rt, "tab-view-terminal");
    rt.frame(0.3);
    assert!(!rt.state.scratchpad_open());
    assert!(rt.find("tab-scratchpad-layer").is_none());
}

#[cfg(unix)]
#[test]
fn multiple_tabs_isolate_ai_messages_drafts_view_state_and_injection_targets() {
    let (daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let sock = daemon.sock.clone();
    let mut rt = runtime(state);
    rt.frame(0.0);

    // Tab A and Tab B are two separate sessions (e.g. two Agents on the same machine).
    let tab_a = rt.state.focused_id().unwrap();
    let daemon_a = rt.state.session(tab_a).unwrap().daemon_id().unwrap();
    type_text(&mut rt, "printf '\\033[?2004h'");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| {
        s.session(tab_a)
            .is_some_and(|sess| sess.screen().bracketed_paste())
    }));

    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    let tab_b = rt.state.focused_id().unwrap();
    let daemon_b = rt.state.session(tab_b).unwrap().daemon_id().unwrap();
    assert_ne!(tab_a, tab_b);
    assert_ne!(daemon_a, daemon_b);
    type_text(&mut rt, "printf '\\033[?2004h'");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| {
        s.session(tab_b)
            .is_some_and(|sess| sess.screen().bracketed_paste())
    }));

    daemon.bind(&mut rt, tab_a);
    // Option A: live unbound tab_b already exposes the Scratchpad switch even before registration.
    assert!(rt.find("tab-view-scratchpad").is_some());
    assert!(rt.state.registered_scope(tab_b).is_none());
    daemon.bind(&mut rt, tab_b);
    assert!(rt.state.registered_scope(tab_a).is_some());
    // Both Agents push notes tagged with their respective RETTY_SESSION IDs.
    retty_daemon::Client::post_note(
        &sock,
        "Agent A Summary".into(),
        Some(daemon_a),
        "# Report A\n\nExclusive to Tab A.",
        &mut [],
    )
    .unwrap();
    retty_daemon::Client::post_note(
        &sock,
        "Agent B Summary".into(),
        Some(daemon_b),
        "# Report B\n\nExclusive to Tab B.",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| s.scratchpad.notes.len() == 2));
    rt.frame(0.2);

    // Inactive tabs keep individual counts. The selected tab uses the mode switch.
    assert_eq!(rt.state.scratchpad_unread_for_tab(tab_a), 1);
    assert_eq!(rt.state.scratchpad_unread_for_tab(tab_b), 1);
    assert!(rt.find(&format!("tab-scratchpad-unread-{tab_a}")).is_some());
    assert!(rt.find(&format!("tab-scratchpad-unread-{tab_b}")).is_none());
    assert!(rt.find("tab-view-scratchpad-count").is_some());

    // Open Tab B's Scratchpad and compose a reply for Agent B.
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.3);
    assert!(rt.state.scratchpad.is_open(tab_b));
    assert!(!rt.state.scratchpad.is_open(tab_a));
    let scope_b = rt.state.session_scope(tab_b).unwrap();
    assert_eq!(rt.state.scratchpad.timeline_for(&scope_b).len(), 1);
    assert_eq!(
        rt.state
            .scratchpad
            .selected_step_for(&scope_b)
            .unwrap()
            .summary,
        "Agent B Summary"
    );
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_b).composer.edit = rune::TextEdit::new("REPLY_ONLY_FOR_B");
    });
    rt.frame(0.2);

    // Click Tab A directly in the persistent tab bar while Tab B's Scratchpad is open!
    press_button(&mut rt, &format!("terminal-tab-{tab_a}"));
    rt.frame(0.3);
    assert_eq!(rt.state.focused_id(), Some(tab_a));
    assert!(
        !rt.state.scratchpad_open(),
        "Tab A should still be in Terminal view"
    );
    assert!(
        rt.state.scratchpad.is_open(tab_b),
        "Tab B should remember its Scratchpad was open"
    );

    // Open Tab A's Scratchpad, verify ONLY Agent A's step is visible, compose & inject to Tab A.
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.3);
    let scope_a = rt.state.session_scope(tab_a).unwrap();
    assert_eq!(rt.state.scratchpad.timeline_for(&scope_a).len(), 1);
    assert_eq!(
        rt.state
            .scratchpad
            .selected_step_for(&scope_a)
            .unwrap()
            .summary,
        "Agent A Summary"
    );
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_a).composer.edit = rune::TextEdit::new("REPLY_ONLY_FOR_A");
    });
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.1);
    assert!(
        rt.state.scratchpad_open(),
        "sending to a registered Agent should keep Scratchpad open"
    );
    // Sending advances Tab A's timeline to step #2 (waiting for Agent A) and clears Composer!
    assert!(rt.state.scratchpad.pad(tab_a).composer.is_empty());
    assert_eq!(rt.state.scratchpad.timeline_for(&scope_a).len(), 2);
    assert!(wait(&mut rt, |s| {
        s.session(tab_a)
            .is_some_and(|sess| sess.contents().contains("REPLY_ONLY_FOR_A"))
    }));
    assert!(
        wait(&mut rt, |s| {
            !s.has_pending_submits()
                && s.session(tab_a)
                    .is_some_and(|sess| !sess.has_pending_input())
        }),
        "auto-submit should deliver standalone Enter after paste delay"
    );
    assert!(
        !rt.state
            .session(tab_b)
            .unwrap()
            .contents()
            .contains("REPLY_ONLY_FOR_A"),
        "Tab A injection must never leak into Tab B"
    );

    // Agent A finishes replying -> automatically pairs onto Tab A's step #2!
    retty_daemon::Client::post_note_with_prompt(
        &sock,
        "Agent A Follow-up".into(),
        Some(daemon_a),
        Some("REPLY_ONLY_FOR_A".into()),
        "Closed loop on Tab A.",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| {
        let steps = s.scratchpad.timeline_for(&scope_a);
        steps.len() == 2 && !steps[1].notes.is_empty()
    }));

    // Switch back to Tab B: Tab B is STILL open in Scratchpad with its own Composer preserved!
    press_button(&mut rt, &format!("terminal-tab-{tab_b}"));
    rt.frame(0.3);
    assert!(rt.state.scratchpad_open());
    assert_eq!(
        rt.state.scratchpad.pad(tab_b).composer.edit.text,
        "REPLY_ONLY_FOR_B"
    );
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.1);
    assert!(rt.state.scratchpad_open());
    assert!(wait(&mut rt, |s| {
        s.session(tab_b)
            .is_some_and(|sess| sess.contents().contains("REPLY_ONLY_FOR_B"))
            && !s.has_pending_submits()
            && s.session(tab_b)
                .is_some_and(|sess| !sess.has_pending_input())
    }));
    assert!(
        !rt.state
            .session(tab_a)
            .unwrap()
            .contents()
            .contains("REPLY_ONLY_FOR_B"),
        "Tab B injection must never leak into Tab A"
    );
}

#[cfg(unix)]
#[test]
fn scratchpad_clean_injection_waits_for_enter_retains_draft_history_and_handles_long_files() {
    let (daemon, state) = managed_state();
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    type_text(&mut rt, "printf '\\033[?2004h'");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| {
        s.focused_session()
            .is_some_and(|sess| sess.screen().bracketed_paste())
    }));
    daemon.bind(&mut rt, tab_id);
    // Option B: binding an Agent to the focused idle terminal auto-opens Scratchpad.
    assert!(rt.state.scratchpad_open());

    // Drop a real local PNG image into this tab's Scratchpad and compose a clean draft.
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("chart.png");
    std::fs::write(&png, include_bytes!("../../assets/tray-18.png")).unwrap();
    rt.frame(0.2);
    rt.update(|s, _| s.drop_scratchpad_files(vec![png.clone()]));
    rt.frame(0.2);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.attachments.len(),
        1
    );
    assert!(matches!(
        rt.state.scratchpad.pad(tab_id).composer.attachments[0].status,
        AttachmentStatus::Ready(_)
    ));
    let scope = rt.state.session_scope(tab_id).unwrap();
    assert!(
        rt.state
            .scratchpad
            .resolve_image(&scope, png.to_str().unwrap())
            .is_some(),
        "dropped local PNG should be decoded for Scratchpad preview"
    );

    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).composer.edit = rune::TextEdit::new("CHECK_PURE_INJECT");
    });
    rt.frame(0.3);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.1);

    assert!(
        rt.state.scratchpad_open(),
        "registered Agent send keeps Scratchpad open"
    );
    // Committed onto Timeline as Step #1 and Composer cleared for Step #2!
    assert!(rt.state.scratchpad.pad(tab_id).composer.is_empty());
    let steps = rt.state.scratchpad.timeline_for(&scope);
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0].user_text.as_deref(), Some("CHECK_PURE_INJECT"));
    assert_eq!(steps[0].user_attachments, vec!["chart.png"]);
    assert!(
        wait(&mut rt, |s| {
            screen(s).contains("CHECK_PURE_INJECT")
                && !s.has_pending_submits()
                && s.focused_session()
                    .is_some_and(|sess| !sess.has_pending_input())
        }),
        "expected sent text and auto-submit in terminal:\n{}",
        screen(&rt.state)
    );
    let shown = screen(&rt.state);
    assert!(
        !shown.contains("RETTY_CLI"),
        "normal send must never append boilerplate: {shown}"
    );

    // Long draft (> 2048 bytes) stages a managed `.md` file and advances Timeline to Step #2
    // without leaving Scratchpad or manually clearing the terminal when idle.
    let long_draft = format!("# Long Plan\n\n{}", "detail line\n".repeat(260));
    rt.update(|s, _| {
        s.scratchpad.clear_composer_attachments(tab_id);
        s.scratchpad.pad_mut(tab_id).composer.edit = rune::TextEdit::new(&long_draft);
        // Simulate unsent manual input in the terminal: must block sending to avoid corrupting it.
        s.focused_session().unwrap().send(b"half typed".to_vec());
    });
    assert!(rt.state.scratchpad.effective_as_file(tab_id));
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.2);
    assert!(
        rt.state.scratchpad_open(),
        "do not append to pending terminal input"
    );
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        long_draft
    );
    rt.update(|s, _| {
        s.focused_session().unwrap().send(b"\x15".to_vec());
    });
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.1);
    assert!(rt.state.scratchpad_open());
    assert!(rt.state.scratchpad.pad(tab_id).composer.is_empty());
    assert_eq!(rt.state.scratchpad.timeline_for(&scope).len(), 2);
    assert!(
        wait(&mut rt, |s| {
            screen(s).contains("scratchpad.md")
                && !s.has_pending_submits()
                && s.focused_session()
                    .is_some_and(|sess| !sess.has_pending_input())
        }),
        "expected staged .md path auto-submitted in terminal:\n{}",
        screen(&rt.state)
    );
}

#[cfg(unix)]
#[test]
fn settings_agent_skill_card_and_live_daemon_note_never_overwrite_user_drafts() {
    let (daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let sock = daemon.sock.clone();
    let tab_id = state.focused_id().unwrap();
    state.scratchpad.pad_mut(tab_id).composer.edit = rune::TextEdit::new("WIP user reply");
    let mut rt = runtime(state);
    rt.frame(0.0);

    daemon.bind(&mut rt, tab_id);
    let dir = tempfile::tempdir().unwrap();
    let png_bytes = include_bytes!("../../assets/tray-18.png");
    let png_path = dir.path().join("fig.png");
    std::fs::write(&png_path, png_bytes).unwrap();
    let file = std::fs::File::open(&png_path).unwrap();
    let offer = retty_daemon::NoteImageOffer {
        src: "./fig.png".into(),
        name: "fig.png".into(),
        bytes: png_bytes.len() as u64,
    };
    let posted = retty_daemon::Client::post_note(
        &sock,
        "Live Note".into(),
        rt.state.session(tab_id).unwrap().daemon_id(),
        "# Live Note\n\n![Figure](./fig.png)\n",
        &mut [(offer, file)],
    )
    .unwrap();

    assert!(
        wait(&mut rt, |s| s.scratchpad.notes.len() == 1),
        "live daemon note did not arrive in Scratchpad"
    );
    let scope = rt.state.session_scope(tab_id).unwrap();
    assert_eq!(rt.state.scratchpad.unread_for(&scope), 1);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "WIP user reply",
        "incoming daemon note must never overwrite active Composer"
    );

    // Opening this tab's Scratchpad marks note read and fetches the bundled image.
    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.unread_for(&scope), 0);
    assert!(
        wait(&mut rt, |s| s
            .scratchpad
            .resolve_image(&scope, "./fig.png")
            .is_some()),
        "bundled image was not fetched and decoded for note {}",
        posted.id
    );

    // Agent Skill setup in Settings -> Agent injects onboarding prompt and returns to terminal.
    rt.update(|s, _| s.open_agent_settings());
    rt.frame(0.2);
    rt.frame(0.4);
    let (px, py) = rt.find("panel").expect("Settings panel");
    rt.wheel_event(rune::WheelEvent::new(0.0, -480.0).at(px, py));
    rt.frame(0.4);
    assert!(rt.find("settings-agent-skill-card").is_some());
    assert!(rt.find("settings-setup-inject").is_some());
    press_button(&mut rt, "settings-setup-inject");
    rt.frame(0.3);
    assert!(matches!(rt.state.panel, crate::app::Panel::None));
    assert!(!rt.state.scratchpad_open());
    assert!(
        wait(&mut rt, |s| screen(s).contains("RETTY_SKILL")),
        "expected setup prompt pasted into terminal:\n{}",
        screen(&rt.state)
    );
}

#[cfg(unix)]
#[test]
fn reply_prefs_sync_live_to_daemon_and_registered_agent_shows_in_settings_and_tab_bar() {
    let (daemon, state) = managed_state();
    let sock = daemon.sock.clone();
    let mut rt = runtime(state);
    rt.frame(0.0);

    // Initial default reply preferences sync automatically to the watched daemon.
    let expected_default = rt
        .state
        .config
        .effective_reply_prefs(rt.state.config.appearance.language.messages());
    assert!(!expected_default.trim().is_empty());
    let sync_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while retty_daemon::Client::connect(&sock)
        .and_then(|mut c| c.prefs())
        .ok()
        .as_deref()
        != Some(expected_default.trim())
    {
        assert!(
            std::time::Instant::now() < sync_deadline,
            "default reply prefs did not sync to daemon on connect"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    // Editing reply preferences in Settings -> Agent saves and live-syncs to daemon.
    rt.update(|s, _| {
        s.open_agent_settings();
        if let crate::app::Panel::Settings(form) = &mut s.panel {
            form.reply_prefs = rune::TextEdit::new("1. 结论先行\n2. 说人话、不谄媚");
        }
        assert!(s.save_settings());
    });
    let update_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while retty_daemon::Client::connect(&sock)
        .and_then(|mut c| c.prefs())
        .ok()
        .as_deref()
        != Some("1. 结论先行\n2. 说人话、不谄媚")
    {
        assert!(
            std::time::Instant::now() < update_deadline,
            "updated reply prefs did not sync to daemon"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let sid = rt.state.focused_session().unwrap().daemon_id().unwrap();
    // Self-registering an Agent on the daemon streams live to Desktop UI (Tab badge + Settings).
    retty_daemon::Client::connect(&sock)
        .unwrap()
        .register_agent(retty_daemon::AgentProfile {
            id: String::new(),
            name: "Antigravity".into(),
            version: Some("2.0".into()),
            session_id: Some(sid),
            agent_session_id: None,
            binding_id: None,
            hook_mode: "turn-end-hook".into(),
            prefs_mode: "hook-inject".into(),
            skill_path: Some("~/.gemini/config/skills/retty/SKILL.md".into()),
            hook_path: Some("~/.gemini/antigravity-cli/hooks.json".into()),
            capabilities: vec!["capture".into(), "prefs".into()],
            checks: vec![retty_daemon::VerifyCheck {
                name: "hook_capture_in_retty".into(),
                status: retty_daemon::CheckStatus::Pass,
                detail: "verified".into(),
                fix_hint: None,
            }],
            run_state: None,
            resume_cmd: None,
            cwd: None,
            runtime_env: None,
            updated_at: 0,
        })
        .unwrap();

    assert!(
        wait(&mut rt, |s| s.scratchpad.agents.len() == 1),
        "registered agent did not stream to Desktop UI"
    );

    // Tab Scratchpad workspace bar renders the clickable Agent badge.
    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.3);
    assert!(rt.find("scratchpad-agent-badge").is_some());
    press_button(&mut rt, "scratchpad-agent-badge");
    rt.frame(0.3);
    assert!(matches!(rt.state.panel, crate::app::Panel::Settings(_)));

    // Scrolling Settings -> General exposes both Reply Prefs card and Registered Agents card.
    let (px, py) = rt.find("panel").expect("Settings panel");
    for _ in 0..3 {
        rt.wheel_event(rune::WheelEvent::new(0.0, -480.0).at(px, py));
        rt.frame(0.2);
    }
    assert!(rt.find("settings-reply-prefs-card").is_some());
    assert!(rt.find("settings-registered-agents").is_some());
    assert!(
        rt.find(&format!("settings-agent-row-local-antigravity-{sid}"))
            .is_some()
    );

    // Removing the agent updates both local UI and daemon store.
    rt.update(|s, _| {
        s.scratchpad
            .delete_agent("local", "antigravity", Some(sid.to_string()), None)
    });
    assert!(wait(&mut rt, |s| s.scratchpad.agents.is_empty()));
    let del_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !retty_daemon::Client::connect(&sock)
        .and_then(|mut c| c.agents())
        .unwrap_or_default()
        .is_empty()
    {
        assert!(
            std::time::Instant::now() < del_deadline,
            "agent delete did not reach daemon"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn reply_prefs_default_reset_and_registered_agent_warning_render_cleanly() {
    let mut state = state_with_terminal();
    state.config.agent_integration = true;
    state
        .scratchpad
        .push_test_agent(crate::scratchpad::RegisteredAgent {
            host: "local".into(),
            machine: "Local".into(),
            id: "demo-agent".into(),
            name: "Demo Agent".into(),
            version: Some("1.0".into()),
            session_id: None,
            conversation_key: None,
            binding_id: None,
            hook_mode: "manual-note".into(),
            prefs_mode: "skill-read".into(),
            skill_path: None,
            hook_path: None,
            capabilities: vec!["note".into()],
            resume_cmd: None,
            freeze: None,
            checks: vec![
                crate::scratchpad::AgentCheck {
                    name: "note_delivery".into(),
                    status: crate::scratchpad::AgentCheckStatus::Pass,
                    detail: "ok".into(),
                    fix_hint: None,
                },
                crate::scratchpad::AgentCheck {
                    name: "hook_transcript".into(),
                    status: crate::scratchpad::AgentCheckStatus::Warn,
                    detail: "custom schema".into(),
                    fix_hint: Some("wrap extractor".into()),
                },
            ],
            run_state: None,
            updated_at: 1,
        });
    let mut rt = runtime(state);
    rt.frame(0.0);

    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.3);
    assert!(rt.find("scratchpad-agent-badge").is_none());
    assert!(rt.state.scratchpad_open());

    rt.update(|s, _| {
        s.open_agent_settings();
        if let crate::app::Panel::Settings(form) = &mut s.panel {
            form.reply_prefs = rune::TextEdit::new("Custom brief style");
        }
    });
    rt.frame(0.3);
    let (px, py) = rt.find("panel").expect("Settings panel");
    for _ in 0..3 {
        rt.wheel_event(rune::WheelEvent::new(0.0, -480.0).at(px, py));
        rt.frame(0.2);
    }
    assert!(rt.find("settings-reply-prefs-reset").is_some());
    assert!(rt.find("settings-agent-row-local-demo-agent").is_some());
    press_button(&mut rt, "settings-reply-prefs-reset");
    rt.frame(0.2);
    let expected =
        crate::config::default_reply_prefs(rt.state.config.appearance.language.messages());
    let current_text = match &rt.state.panel {
        crate::app::Panel::Settings(f) => f.reply_prefs.text.clone(),
        _ => String::new(),
    };
    assert_eq!(current_text.trim(), expected.trim());
}

#[test]
fn unregistered_terminal_opens_local_scratchpad_without_agent_unread_badge() {
    let mut state = state_with_terminal();
    state.config.agent_integration = true;
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    rt.update(|s, _| {
        s.scratchpad
            .push_test_note(id, "pending", "not a registration");
    });
    rt.frame(0.2);
    // Live unbound terminals expose the Scratchpad switch immediately, while unread
    // badges stay scoped strictly to bound Agents.
    assert!(rt.find("tab-view-scratchpad").is_some());
    assert!(rt.find("tab-view-terminal").is_some());
    assert_eq!(rt.state.scratchpad_unread_for_tab(id), 0);
    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.2);
    assert!(rt.state.scratchpad_open());
    assert!(rt.find("tab-scratchpad-layer").is_some());
    assert!(rt.find("scratchpad-agent-badge").is_none());
}

#[cfg(unix)]
#[test]
fn revoke_closes_only_bound_view_preserves_quote_and_never_submits_multiline() {
    let (daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    let sid = rt.state.session(id).unwrap().daemon_id().unwrap();
    daemon.bind(&mut rt, id);
    type_text(&mut rt, "echo LOCAL_$((5+6))");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| screen(s).contains("LOCAL_11")));
    rt.update(|s, _| {
        s.scratchpad.pad_mut(id).composer.edit = rune::TextEdit::new("WIP");
        s.select_all();
    });
    rt.frame(0.1);
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.3);
    press_button(&mut rt, "scratchpad-quote-selection");
    rt.frame(0.3);
    let saved = rt.state.scratchpad.pad(id).composer.edit.text.clone();
    assert!(
        saved.contains("WIP") && saved.contains("> LOCAL_11"),
        "{saved}"
    );
    retty_daemon::Client::connect(&daemon.sock)
        .unwrap()
        .unregister_agent("demo", sid)
        .unwrap();
    assert!(wait(&mut rt, |s| !s.scratchpad.is_open(id)));
    assert!(rt.find("tab-view-scratchpad").is_some());
    assert!(rt.find("tab-scratchpad-layer").is_none());
    assert!(rt.state.terminal_active());
    daemon.bind(&mut rt, id);
    assert!(!rt.state.scratchpad_open());
    assert_eq!(rt.state.scratchpad.pad(id).composer.edit.text, saved);
    rt.update(|s, _| {
        s.open_scratchpad();
        s.scratchpad.pad_mut(id).composer.edit =
            rune::TextEdit::new("echo MUST_NOT_$((3+4))\nsecond");
        assert!(!s.focused_session().unwrap().screen().bracketed_paste());
        s.inject_scratchpad();
    });
    assert!(wait(&mut rt, |s| screen(s).contains("scratchpad.md")));
    assert!(!screen(&rt.state).contains("MUST_NOT_"));
}

/// Independent state model. Real daemon events may precede or follow focus changes.
#[cfg(unix)]
#[test]
fn randomized_session_transitions_match_the_two_tab_model() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TabModel {
        bound: bool,
        open: bool,
    }
    let (daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let mut rt = runtime(state);
    rt.frame(0.);
    let first = rt.state.focused_id().unwrap();
    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    let tabs = [first, rt.state.focused_id().unwrap()];
    let mut focused = 1;
    let mut auto_open = false;
    let mut model = [TabModel {
        bound: false,
        open: false,
    }; 2];
    let mut drafts = [String::new(), String::new()];
    let seed = std::env::var("RETTY_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0xaf37_1701);
    let steps = std::env::var("RETTY_FUZZ_STEPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(96);
    let mut rng = super::monkey::Rng::new(seed);
    for step in 0..steps {
        let index = rng.range(2);
        let id = tabs[index];
        let action = rng.range(7);
        match action {
            0 => {
                let was_bound = model[index].bound;
                daemon.bind(&mut rt, id);
                model[index].bound = true;
                if auto_open && !was_bound && focused == index {
                    model[index].open = true;
                }
            }
            1 => {
                let sid = rt.state.session(id).unwrap().daemon_id().unwrap();
                retty_daemon::Client::connect(&daemon.sock)
                    .unwrap()
                    .unregister_agent("demo", sid)
                    .unwrap();
                assert!(
                    wait(&mut rt, |s| s.registered_scope(id).is_none()),
                    "seed {seed}, step {step}"
                );
                if model[index].bound {
                    model[index].open = false;
                }
                model[index].bound = false;
            }
            2 => {
                rt.update(|s, _| s.activate_terminal(id));
                focused = index;
            }
            3 => {
                rt.update(|s, _| s.toggle_scratchpad());
                model[focused].open = !model[focused].open;
            }
            4 if model[focused].open => {
                drafts[focused] = format!("tab {focused} step {step}");
                rt.update(|s, _| {
                    s.scratchpad.pad_mut(tabs[focused]).composer.edit =
                        rune::TextEdit::new(&drafts[focused])
                });
            }
            5 => {
                auto_open = !auto_open;
                rt.update(|s, _| {
                    s.config.auto_open_scratchpad = auto_open;
                    s.scratchpad.core.set_auto_open_on_bind(auto_open);
                });
            }
            _ => {
                rt.update(|s, _| s.open_scratchpad());
                model[focused].open = true;
            }
        }
        rt.frame(0.12);
        let trace = format!(
            "seed {seed}, step {step}, action {action}, tab {index}, auto_open {auto_open}, model {model:?}"
        );
        assert_eq!(rt.state.focused_id(), Some(tabs[focused]), "{trace}");
        assert!(rt.find("tab-view-scratchpad").is_some(), "{trace}");
        assert_eq!(rt.state.scratchpad_open(), model[focused].open, "{trace}");
        for (i, &tab) in tabs.iter().enumerate() {
            assert_eq!(rt.state.scratchpad.is_open(tab), model[i].open, "{trace}");
            assert_eq!(
                rt.state.scratchpad.pad(tab).composer.edit.text,
                drafts[i],
                "{trace}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn mode_shortcut_focuses_editor_and_never_routes_draft_keys_to_shell() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    let mode_key = KeyEvent {
        key: Key::Command('e'),
        mods: rune::Mods {
            cmd: true,
            ctrl: !cfg!(target_os = "macos"),
            shift: true,
            ..Default::default()
        },
    };
    let previous = rt.state.focused_session().unwrap().input_version();
    // Binding an Agent auto-opens Scratchpad and focuses its editor.
    daemon.bind(&mut rt, id);
    rt.frame(0.1);
    assert!(rt.state.scratchpad_open());
    // Cmd+Shift+E toggles to terminal and back to Scratchpad cleanly.
    rt.key(mode_key.clone());
    rt.frame(0.2);
    assert!(rt.state.terminal_active());
    rt.key(mode_key.clone());
    rt.frame(0.2);
    rt.frame(0.1);
    assert!(rt.state.scratchpad_open());
    assert!(!rt.state.can_paste(id));
    type_text(&mut rt, "draft42");
    rt.frame(0.2);
    assert_eq!(
        rt.state.focused_session().unwrap().input_version(),
        previous
    );
    assert_eq!(rt.state.scratchpad.pad(id).composer.edit.text, "draft42");
    rt.key(mode_key.clone());
    rt.frame(0.2);
    assert!(rt.state.terminal_active());
    rt.key(mode_key);
    rt.frame(0.2);
    rt.frame(0.1);
    type_text(&mut rt, "!");
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.pad(id).composer.edit.text, "draft42!");
    // Cmd+Enter auto-submits to the registered Agent and keeps Scratchpad open and focused.
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods {
            cmd: true,
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    rt.frame(0.02);
    assert!(rt.state.scratchpad_open());
    assert_eq!(rt.state.pending_submit_count(), 1);
    assert_eq!(
        rt.state.notice.as_ref().unwrap().message,
        tr!("scratchpad.injected")
    );
    assert!(rt.state.focused_session().unwrap().has_pending_input());
    assert!(wait(&mut rt, |s| {
        !s.has_pending_submits()
            && s.focused_session()
                .is_some_and(|sess| !sess.has_pending_input())
            && screen(s).contains("draft42!")
    }));
    assert_eq!(
        rt.state.notice.as_ref().unwrap().message,
        tr!("scratchpad.submitted")
    );

    // Shift+Cmd+Enter inserts without Enter and returns focus to the terminal.
    type_text(&mut rt, "insert_only_99");
    rt.frame(0.1);
    assert_eq!(
        rt.state.scratchpad.pad(id).composer.edit.text,
        "insert_only_99",
        "composer should keep focus after Ctrl+Enter auto-submit"
    );
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods {
            cmd: true,
            ctrl: !cfg!(target_os = "macos"),
            shift: true,
            ..Default::default()
        },
    });
    rt.frame(0.2);
    assert!(rt.state.terminal_active());
    assert!(!rt.state.has_pending_submits());
    assert!(rt.state.focused_session().unwrap().has_pending_input());
    assert!(wait(&mut rt, |s| screen(s).contains("insert_only_99")));
}

#[cfg(unix)]
#[test]
fn delayed_auto_submit_aborts_if_terminal_input_changes_or_agent_unregisters() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    let sid = rt.state.session(id).unwrap().daemon_id().unwrap();
    daemon.bind(&mut rt, id);

    // 1) Manual terminal input during the submit delay cancels the queued Enter.
    rt.update(|s, _| {
        s.open_scratchpad();
        s.scratchpad.pad_mut(id).composer.edit = rune::TextEdit::new("echo CANCEL_BY_EDIT");
        s.inject_scratchpad();
    });
    assert_eq!(rt.state.pending_submit_count(), 1);
    rt.frame(0.01); // stamps fire_at = clock + 0.05
    assert_eq!(rt.state.pending_submit_count(), 1);
    rt.update(|s, _| {
        s.session(id).unwrap().send(b"x".to_vec());
    });
    rt.frame(0.1);
    assert_ne!(
        rt.state.notice.as_ref().unwrap().message,
        tr!("scratchpad.submitted")
    );
    assert!(
        !rt.state.has_pending_submits(),
        "queued Enter must be discarded after manual input"
    );
    assert!(
        rt.state.session(id).unwrap().has_pending_input(),
        "Enter must not have fired after input_version changed"
    );
    rt.update(|s, _| {
        s.session(id).unwrap().send(b"\x15".to_vec());
    });
    rt.frame(0.1);

    // 2) Unregistering the Agent during the submit delay cancels the queued Enter.
    rt.update(|s, _| {
        s.open_scratchpad();
        s.scratchpad.pad_mut(id).composer.edit = rune::TextEdit::new("echo CANCEL_BY_REVOKE");
        s.inject_scratchpad();
    });
    assert_eq!(rt.state.pending_submit_count(), 1);
    rt.frame(0.01);
    retty_daemon::Client::connect(&daemon.sock)
        .unwrap()
        .unregister_agent("demo", sid)
        .unwrap();
    assert!(wait(&mut rt, |s| s.registered_scope(id).is_none()));
    rt.frame(0.1);
    assert!(!rt.state.has_pending_submits());
    assert!(
        rt.state.session(id).unwrap().has_pending_input(),
        "Enter must not have fired after Agent unregistered"
    );
}

#[cfg(unix)]
#[test]
fn delayed_auto_submit_is_cancelled_when_the_same_agent_switches_conversation() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    daemon.identify(&mut rt, id, Some("thread-A"));
    rt.update(|s, _| {
        s.open_scratchpad();
        s.scratchpad.pad_mut(id).composer.edit = rune::TextEdit::new("echo ONLY_A");
        s.inject_scratchpad();
        assert_eq!(s.pending_submit_count(), 1);
        // Keep the timer from firing while the registry update is in flight.
        s.scratchpad.core.delay_pending_submits_for_test(1e6);
    });
    daemon.identify(&mut rt, id, Some("thread-B"));
    assert!(!rt.state.has_pending_submits());
    assert!(rt.state.session(id).unwrap().has_pending_input());
}

#[cfg(unix)]
#[test]
fn delayed_remote_completion_cannot_overwrite_an_edit_or_paste_into_another_tab() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let a = rt.state.focused_id().unwrap();
    daemon.bind(&mut rt, a);
    rt.update(|s, _| {
        s.open_scratchpad();
        s.scratchpad.pad_mut(a).composer.edit = rune::TextEdit::new("Original");
    });
    let input_version = rt.state.session(a).unwrap().input_version();
    // Exercise an active upload on every attempt. A synthetic zero transaction
    // would be discarded before the focus, draft and input checks run.
    let stage = |s: &mut AppState| {
        use crate::core::agent_pad::{DeliveryRequest, Effect, Event};
        let mut terminal = s.terminal_snapshot(a).unwrap();
        terminal.hosted_remote = true;
        terminal.is_remote = true;
        let payload = s.scratchpad.build_injection_payload(a).unwrap();
        let effects = s.scratchpad.core.step(Event::DeliverDraft(DeliveryRequest {
            terminal,
            ui_ready: true,
            payload,
            deliver_as_file: true,
            auto_submit: true,
        }));
        let Effect::StageRemoteDraft {
            tx_id,
            guard,
            payload,
            auto_submit,
        } = effects.into_iter().next().unwrap()
        else {
            panic!("expected an upload")
        };
        crate::scratchpad::StagedInjection {
            tx_id,
            terminal: a,
            session_instance: guard.session_instance,
            input_version: guard.input_version,
            agent_id: guard.writer_id,
            payload,
            auto_submit,
            result: Ok("'/remote/draft.md'".to_owned()),
        }
    };
    let first = stage(&mut rt.state);
    rt.update(|s, _| s.add_terminal());
    let b = rt.state.focused_id().unwrap();
    daemon.bind(&mut rt, b);
    let version_b = rt.state.session(b).unwrap().input_version();
    rt.update(|s, _| {
        s.open_scratchpad();
        s.finish_staged_injection(first);
        assert_eq!(s.session(b).unwrap().input_version(), version_b);
        assert_eq!(s.session(a).unwrap().input_version(), input_version);
        s.activate_terminal(a);
        let second = stage(s);
        s.scratchpad.pad_mut(a).composer.edit = rune::TextEdit::new("Updated");
        s.finish_staged_injection(second);
        assert_eq!(s.session(a).unwrap().input_version(), input_version);
        assert_eq!(s.scratchpad.pad(a).composer.edit.text, "Updated");
        s.scratchpad.pad_mut(a).composer.edit = rune::TextEdit::new("Original");
        let third = stage(s);
        s.session(a).unwrap().send(b"new input".to_vec());
        let latest = s.session(a).unwrap().input_version();
        s.finish_staged_injection(third);
        assert_eq!(s.session(a).unwrap().input_version(), latest);
        assert!(s.scratchpad_open());
    });
}

#[cfg(unix)]
#[test]
fn conversation_rebind_recovers_only_its_own_draft_notes_and_pins() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let a = rt.state.focused_id().unwrap();
    let original = daemon.identify(&mut rt, a, Some("thread-A"));
    rt.update(|s, _| {
        s.open_scratchpad();
        let step = s.scratchpad.commit_injected_step(
            a,
            "question".into(),
            vec!["diagram.png".into()],
            "question",
        );
        s.scratchpad.toggle_pin_step(a, &format!("sent:{step}"));
        s.scratchpad.pad_mut(a).composer.edit = rune::TextEdit::new("secret A");
    });
    retty_daemon::Client::post_bound_note(
        &daemon.sock,
        "answer".into(),
        original.session_id,
        original.binding_id,
        Some("question".into()),
        "only A",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| s.scratchpad.pad(a).sent_steps[0]
        .paired_note_id
        .is_some()));
    let old_scope = rt.state.registered_scope(a).unwrap();
    daemon.identify(&mut rt, a, Some("thread-B"));
    assert!(!rt.state.scratchpad_open());
    assert!(rt.state.scratchpad.pad(a).composer.is_empty());
    assert!(
        rt.state
            .scratchpad
            .timeline_for(&rt.state.registered_scope(a).unwrap())
            .is_empty()
    );
    rt.update(|s, _| {
        s.scratchpad.pad_mut(a).composer.edit = rune::TextEdit::new("secret B");
        s.scratchpad.clear_timeline_for(&old_scope);
        s.add_terminal();
    });
    rt.frame(0.2);
    let b = rt.state.focused_id().unwrap();
    assert_ne!(a, b);
    daemon.identify(&mut rt, b, Some("thread-A"));
    assert_eq!(rt.state.scratchpad.pad(a).composer.edit.text, "secret B");
    assert_eq!(rt.state.scratchpad.pad(b).composer.edit.text, "secret A");
    let history = rt
        .state
        .scratchpad
        .timeline_for(&rt.state.registered_scope(b).unwrap());
    assert_eq!(history.len(), 1);
    assert!(history[0].pinned);
    assert_eq!(history[0].notes[0].body, "only A");
    daemon.identify(&mut rt, a, Some("thread-A"));
    assert!(rt.state.registered_scope(b).is_none());
    assert!(rt.state.scratchpad.pad(b).composer.is_empty());
    assert_eq!(rt.state.scratchpad.pad(a).composer.edit.text, "secret A");
    daemon.bind(&mut rt, a);
    assert!(rt.state.scratchpad.pad(a).composer.is_empty());
    assert!(
        rt.state
            .scratchpad
            .timeline_for(&rt.state.registered_scope(a).unwrap())
            .is_empty()
    );
    daemon.identify(&mut rt, a, Some("thread-B"));
    assert_eq!(rt.state.scratchpad.pad(a).composer.edit.text, "secret B");
}

#[cfg(unix)]
#[test]
fn restart_on_a_different_pty_keeps_an_archived_conversation_after_note_eviction() {
    let (daemon, state) = managed_state();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("draft.md");
    std::fs::write(&path, "work").unwrap();
    let mut rt = runtime(state);
    rt.frame(0.);
    let a = rt.state.focused_id().unwrap();
    let p = daemon.identify(&mut rt, a, Some("opaque/../thread"));
    rt.update(|s, _| {
        s.open_scratchpad();
        let step = s
            .scratchpad
            .commit_injected_step(a, "question".into(), vec![], "question");
        s.scratchpad.toggle_pin_step(a, &format!("sent:{step}"));
        s.scratchpad.pad_mut(a).composer.edit = rune::TextEdit::new("unsent");
        s.scratchpad
            .stage_dropped_files(a, vec![path.clone()], None);
    });
    retty_daemon::Client::post_bound_note(
        &daemon.sock,
        "title".into(),
        p.session_id,
        p.binding_id,
        None,
        "saved reply",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| s.scratchpad.pad(a).sent_steps[0]
        .paired_note_id
        .is_some()));
    for i in 0..retty_daemon::notes::MAX_STORED_NOTES {
        retty_daemon::Client::post_note(
            &daemon.sock,
            format!("other {i}"),
            None,
            "not ours",
            &mut [],
        )
        .unwrap();
    }
    assert!(wait(&mut rt, |s| s
        .scratchpad
        .notes
        .iter()
        .any(|n| n.title == "other 31")));
    rt.update(|s, _| s.close_terminal(a));
    drop(rt);
    let root = daemon._dir.path();
    let files = std::fs::read_dir(root.join("scratchpads"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(files[0].metadata().unwrap().permissions().mode() & 0o077, 0);
    let state = AppState::open(root.to_path_buf(), || {
        remote::DaemonLink::connect(daemon.sock.clone())
            .map(Some)
            .map_err(|e| e.to_string())
    });
    let mut rt = runtime(state);
    rt.frame(0.);
    let b = rt.state.focused_id().unwrap();
    let restored = daemon.identify(&mut rt, b, Some("opaque/../thread"));
    assert_ne!(p.session_id, restored.session_id);
    let pad = rt.state.scratchpad.pad(b);
    assert_eq!(pad.composer.edit.text, "unsent");
    assert_eq!(pad.composer.attachments[0].source_path, path);
    // Option B: resuming a conversation on the focused terminal auto-opens Scratchpad.
    assert!(rt.state.scratchpad.is_open(b));
    let steps = rt
        .state
        .scratchpad
        .timeline_for(&rt.state.registered_scope(b).unwrap());
    assert_eq!(steps.len(), 1);
    assert!(steps[0].pinned);
    assert_eq!(steps[0].notes[0].body, "saved reply");
}

#[cfg(unix)]
#[test]
fn resume_fetches_offline_conversation_beyond_the_live_daemon_window() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    let registered = daemon.identify(&mut rt, id, Some("offline"));
    // No desktop polling during these turns; the final window only has anonymous notes.
    let mut client = retty_daemon::Client::connect(&daemon.sock).unwrap();
    for i in 0..11 {
        retty_daemon::Client::post_bound_note(
            &daemon.sock,
            format!("archived {i}"),
            registered.session_id,
            registered.binding_id,
            None,
            "older",
            &mut [],
        )
        .unwrap();
    }
    for i in 0..retty_daemon::notes::MAX_STORED_NOTES {
        retty_daemon::Client::post_note(
            &daemon.sock,
            format!("other {i}"),
            None,
            "not part of the conversation",
            &mut [],
        )
        .unwrap();
    }
    assert!(
        client
            .notes()
            .unwrap()
            .iter()
            .all(|n| n.conversation_key.is_none())
    );
    // Discard all local state and load into a fresh window and PTY.
    drop(rt);
    let dir = tempfile::tempdir().unwrap();
    let mut config = local_config();
    config.persist_sessions = true;
    config.agent_integration = true;
    config.auto_open_scratchpad = true;
    config.save(&dir.path().join("config.json")).unwrap();
    let state = AppState::open(dir.path().to_path_buf(), || {
        remote::DaemonLink::connect(daemon.sock.clone())
            .map(Some)
            .map_err(|e| e.to_string())
    });
    let mut rt = runtime(state);
    rt.frame(0.);
    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    let next = rt.state.focused_id().unwrap();
    let other = daemon.identify(&mut rt, next, Some("different"));
    assert!(
        client
            .conversation_history(other.session_id.unwrap(), other.binding_id.unwrap(), None)
            .unwrap()
            .is_empty()
    );
    daemon.identify(&mut rt, next, Some("offline"));
    assert!(wait(&mut rt, |s| {
        let scope = s.registered_scope(next).unwrap();
        let steps = s.scratchpad.timeline_for(&scope);
        steps.len() == 1 && steps[0].notes.len() == 11
    }));
    let scope = rt.state.registered_scope(next).unwrap();
    assert_eq!(rt.state.scratchpad.notes_for(&scope).len(), 11);
    assert!(
        rt.state
            .scratchpad
            .notes_for(&scope)
            .iter()
            .all(|n| n.body == "older")
    );
}

#[cfg(unix)]
#[test]
fn scratchpad_renders_text_inside_local_and_daemon_svg_images() {
    let (daemon, state) = managed_state();
    let sock = daemon.sock.clone();
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    daemon.bind(&mut rt, tab_id);

    let svg_bytes =
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="180" height="56" viewBox="0 0 180 56">
        <text x="10" y="38" font-family="sans-serif" font-size="28" fill="#ff3366">Retty SVG</text>
    </svg>"##;

    let dir = tempfile::tempdir().unwrap();
    let local_svg = dir.path().join("dropped-label.svg");
    std::fs::write(&local_svg, svg_bytes).unwrap();

    // 1. Local dropped SVG in Composer must rasterize `<text>` into visible pixels.
    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.2);
    rt.update(|s, _| s.drop_scratchpad_files(vec![local_svg.clone()]));
    rt.frame(0.2);

    let scope = rt.state.session_scope(tab_id).unwrap();
    let dropped_img = rt
        .state
        .scratchpad
        .resolve_image(&scope, local_svg.to_str().unwrap())
        .expect("dropped local SVG should resolve in Scratchpad");
    assert_eq!(dropped_img.wait().expect("dropped SVG decode"), [360, 112]);
    let (_, _, dropped_rgba) = dropped_img
        .mip_to_rgba(0)
        .expect("dropped SVG mip 0 should be readable");
    let dropped_ink = dropped_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 32 && px[0] > 180)
        .count();
    assert!(
        dropped_ink > 250,
        "dropped local SVG <text> must render visible glyph ink, got {dropped_ink} px"
    );

    // 2. Daemon-bundled SVG note image fetched off-thread must also rasterize `<text>`.
    let note_svg = dir.path().join("diagram.svg");
    std::fs::write(&note_svg, svg_bytes).unwrap();
    let file = std::fs::File::open(&note_svg).unwrap();
    let offer = retty_daemon::NoteImageOffer {
        src: "./diagram.svg".into(),
        name: "diagram.svg".into(),
        bytes: svg_bytes.len() as u64,
    };
    retty_daemon::Client::post_note(
        &sock,
        "SVG Diagram".into(),
        rt.state.session(tab_id).unwrap().daemon_id(),
        "# Diagram\n\n![Architecture](./diagram.svg)\n",
        &mut [(offer, file)],
    )
    .unwrap();

    assert!(
        wait(&mut rt, |s| s.scratchpad.notes.len() == 1),
        "daemon SVG note did not arrive"
    );
    rt.update(|s, _| s.scratchpad.prefetch_note_images_for(&scope));
    assert!(
        wait(&mut rt, |s| s
            .scratchpad
            .resolve_image(&scope, "./diagram.svg")
            .is_some()),
        "daemon SVG note image did not finish loading"
    );
    let note_img = rt
        .state
        .scratchpad
        .resolve_image(&scope, "./diagram.svg")
        .unwrap();
    assert_eq!(note_img.wait().expect("daemon SVG decode"), [360, 112]);
    let (_, _, note_rgba) = note_img
        .mip_to_rgba(0)
        .expect("daemon SVG mip 0 should be readable");
    let note_ink = note_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 32 && px[0] > 180)
        .count();
    assert!(
        note_ink > 250,
        "daemon-bundled SVG <text> must render visible glyph ink, got {note_ink} px"
    );

    // 3. Manually typed local SVG path in Composer Preview must also prefetch and render `<text>`.
    let typed_svg = dir.path().join("typed-preview.svg");
    std::fs::write(&typed_svg, svg_bytes).unwrap();
    let typed_src = typed_svg.to_str().unwrap().to_owned();
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).composer.edit =
            rune::TextEdit::new(format!("![Typed]({typed_src})"));
        s.scratchpad.pad_mut(tab_id).composer.mode = Mode::Preview;
        s.scratchpad.prefetch_composer_images(tab_id);
    });
    let typed_img = rt
        .state
        .scratchpad
        .resolve_composer_image(&rt.state.scratchpad.pad(tab_id).composer, &typed_src)
        .expect("typed local SVG should resolve in Composer Preview");
    assert_eq!(typed_img.wait().expect("typed SVG decode"), [360, 112]);
    let (_, _, typed_rgba) = typed_img
        .mip_to_rgba(0)
        .expect("typed SVG mip 0 should be readable");
    let typed_ink = typed_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] > 32 && px[0] > 180)
        .count();
    assert!(
        typed_ink > 250,
        "typed Composer SVG <text> must render visible glyph ink, got {typed_ink} px"
    );
}

#[cfg(unix)]
#[test]
fn unbound_scratchpad_sends_first_prompt_and_seamlessly_adopts_on_agent_bind() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.0);
    let tab_id = rt.state.focused_id().unwrap();
    assert!(rt.state.registered_scope(tab_id).is_none());

    // Option A: live unbound terminal exposes Scratchpad immediately.
    assert!(rt.find("tab-view-scratchpad").is_some());
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.3);
    assert!(rt.state.scratchpad_open());
    assert!(rt.find("tab-scratchpad-layer").is_some());

    // User sends their very first prompt BEFORE any Agent hook has registered.
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).composer.edit = rune::TextEdit::new("echo FIRST_UNBOUND_TURN");
    });
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.1);
    assert!(rt.state.scratchpad_open());
    assert!(wait(&mut rt, |s| {
        !s.has_pending_submits() && screen(s).contains("FIRST_UNBOUND_TURN")
    }));
    // Zero disk archive written while unbound.
    let archive_dir = daemon._dir.path().join("scratchpads");
    assert!(
        !archive_dir.exists() || std::fs::read_dir(&archive_dir).unwrap().next().is_none(),
        "unbound LocalDraft must never write scratchpads/ archive files"
    );

    // User begins typing a follow-up draft while waiting for the Agent to bind.
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).composer.edit = rune::TextEdit::new("WIP_FOLLOWUP_DRAFT");
    });

    // Agent now fires SessionStart (Unbound -> Conversation) after receiving turn #1.
    let bound = daemon.identify(&mut rt, tab_id, Some("conv-seamless"));
    rt.frame(0.2);
    assert!(
        rt.state.scratchpad_open(),
        "upgrading Unbound -> Conversation must keep an already-open Scratchpad OPEN"
    );
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "WIP_FOLLOWUP_DRAFT",
        "pre-bound Composer draft must be adopted seamlessly"
    );
    let scope = rt.state.registered_scope(tab_id).unwrap();
    let steps_before = rt.state.scratchpad.timeline_for(&scope);
    assert_eq!(steps_before.len(), 1);
    assert_eq!(
        steps_before[0].user_text.as_deref(),
        Some("echo FIRST_UNBOUND_TURN")
    );

    // Agent's reply pairs directly onto the adopted Step #1!
    retty_daemon::Client::post_bound_note(
        &daemon.sock,
        "Turn 1 Reply".into(),
        bound.session_id,
        bound.binding_id,
        Some("echo FIRST_UNBOUND_TURN".into()),
        "Adopted seamlessly.",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| {
        let steps = s.scratchpad.timeline_for(&scope);
        steps.len() == 1 && steps[0].notes.len() == 1
    }));
}

#[cfg(unix)]
#[test]
fn scratchpad_binding_during_composition_keeps_the_terminal_caret() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    rt.ime(rune::Ime::Preedit("zhong".into(), None, Vec::new()));
    rt.frame(0.1);
    assert_eq!(rt.state.preedit, "zhong");
    daemon.bind(&mut rt, id);
    assert!(rt.state.terminal_active());
    assert_eq!(rt.state.preedit, "zhong");
    rt.ime(rune::Ime::Commit("中".into()));
    rt.frame(0.2);
    assert!(rt.state.session(id).unwrap().has_pending_input());
    assert!(!rt.state.scratchpad_open());
}

#[cfg(unix)]
#[test]
fn scratchpad_failed_file_keeps_the_entire_draft_out_of_the_pty() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    daemon.bind(&mut rt, id);
    let before = rt.state.session(id).unwrap().input_version();
    rt.update(|s, _| {
        s.scratchpad.pad_mut(id).composer.edit = rune::TextEdit::new("请看附件");
        s.scratchpad
            .stage_dropped_files(id, vec![daemon._dir.path().join("missing.png")], None);
        assert!(matches!(
            s.scratchpad.pad(id).composer.attachments[0].status,
            AttachmentStatus::Failed(_)
        ));
        s.inject_scratchpad();
        assert_eq!(s.session(id).unwrap().input_version(), before);
        assert!(
            s.notice
                .as_ref()
                .is_some_and(|n| n.warning && n.message.contains("missing.png"))
        );
        let pad = s.scratchpad.pad(id);
        assert!(pad.sent_steps.is_empty());
        assert_eq!(pad.composer.edit.text, "请看附件");
        let file = pad.composer.attachments[0].id;
        s.scratchpad.remove_attachment(file);
        assert!(s.scratchpad.build_injection_payload(id).is_ok());
    });
}

#[cfg(unix)]
#[test]
fn scratchpad_live_replies_follow_the_latest_but_leave_history_in_place() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    daemon.bind(&mut rt, id);
    let scope = rt.state.session_scope(id).unwrap();
    let sid = rt.state.session(id).unwrap().daemon_id();
    let post = |rt: &mut Runtime<AppState>, n: usize| {
        retty_daemon::Client::post_note_with_prompt(
            &daemon.sock,
            format!("Answer {n}"),
            sid,
            Some(format!("Question {n}")),
            "reply",
            &mut [],
        )
        .unwrap();
        assert!(wait(rt, |s| s.scratchpad.timeline_for(&scope).len() == n));
    };
    post(&mut rt, 1);
    post(&mut rt, 2);
    assert_eq!(
        rt.state.scratchpad.selected_step_for(&scope).unwrap().index,
        2
    );
    assert_eq!(rt.state.scratchpad.unread_for(&scope), 0);
    rt.update(|s, _| {
        let first = s.scratchpad.timeline_for(&scope)[0].key.clone();
        s.scratchpad.select_step(&scope, &first);
        s.scratchpad.pad_mut(id).composer.edit = rune::TextEdit::new("继续写");
    });
    post(&mut rt, 3);
    assert_eq!(
        rt.state.scratchpad.selected_step_for(&scope).unwrap().index,
        1
    );
    assert_eq!(rt.state.scratchpad.unread_for(&scope), 1);
    assert_eq!(rt.state.scratchpad.pad(id).composer.edit.text, "继续写");
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-jump-unread");
    rt.frame(0.2);
    assert_eq!(
        rt.state.scratchpad.selected_step_for(&scope).unwrap().index,
        3
    );
    assert!(rt.find("scratchpad-jump-unread").is_none());
    post(&mut rt, 4);
    assert_eq!(
        rt.state.scratchpad.selected_step_for(&scope).unwrap().index,
        4
    );
    assert_eq!(rt.state.scratchpad.unread_for(&scope), 0);

    // A reply excluded by the pinned filter has not been seen.
    rt.update(|s, _| s.scratchpad.set_layout(&scope, TimelineLayout::Stream));
    rt.frame(0.3);
    press_button(&mut rt, "scratchpad-pin-step");
    rt.frame(0.3);
    press_button(&mut rt, "scratchpad-filter-pinned");
    rt.frame(0.3);
    assert!(rt.state.scratchpad.pad(id).pinned_only);
    post(&mut rt, 5);
    assert_eq!(rt.state.scratchpad.unread_for(&scope), 1);
    rt.frame(0.3);
    press_button(&mut rt, "scratchpad-jump-unread");
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.pad(id).layout, TimelineLayout::Advance);
    assert_eq!(
        rt.state.scratchpad.selected_step_for(&scope).unwrap().index,
        5
    );
    assert_eq!(rt.state.scratchpad.unread_for(&scope), 0);
    assert_eq!(rt.state.scratchpad.pad(id).composer.edit.text, "继续写");
}

#[cfg(unix)]
#[test]
fn scratchpad_picker_rejects_switched_tabs_and_replaced_conversations() {
    let (daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let a = rt.state.focused_id().unwrap();
    daemon.identify(&mut rt, a, Some("first"));
    let target = rt.state.scratchpad_picker_target().unwrap();
    let file = daemon._dir.path().join("picked.txt");
    std::fs::write(&file, "attachment").unwrap();
    rt.update(|s, _| {
        s.add_terminal();
        s.open_scratchpad();
        let b = s.focused_id().unwrap();
        s.finish_scratchpad_picker(&target, vec![file.clone()]);
        assert!(s.scratchpad.pad(b).composer.is_empty());
        assert!(s.scratchpad.pad(a).composer.is_empty());
        s.activate_terminal(a);
    });
    daemon.identify(&mut rt, a, Some("second"));
    rt.update(|s, _| {
        s.open_scratchpad();
        s.finish_scratchpad_picker(&target, vec![file.clone()]);
        assert!(s.scratchpad.pad(a).composer.is_empty());
        let current = s.scratchpad_picker_target().unwrap();
        s.finish_scratchpad_picker(&current, vec![file.clone()]);
        assert_eq!(
            s.scratchpad.pad(a).composer.attachments[0].source_path,
            file
        );
    });
}

#[cfg(unix)]
#[test]
fn scratchpad_composing_text_prevents_partial_send_and_allows_insert_after_commit() {
    let (_daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.2);
    rt.frame(0.1);
    type_text(&mut rt, "echo ");
    rt.ime(rune::Ime::Preedit("zhong".into(), None, Vec::new()));
    rt.frame(0.1);
    let version = rt.state.session(id).unwrap().input_version();
    assert!(
        rt.state
            .scratchpad
            .pad(id)
            .composer
            .edit
            .preedit()
            .is_some()
    );
    rt.update(|s, _| s.inject_scratchpad());
    assert_eq!(rt.state.session(id).unwrap().input_version(), version);
    assert!(rt.state.scratchpad.pad(id).sent_steps.is_empty());
    rt.ime(rune::Ime::Commit("中".into()));
    rt.frame(0.1);
    assert_eq!(rt.state.scratchpad.pad(id).composer.edit.text, "echo 中");
    press_button(&mut rt, "scratchpad-insert-only");
    rt.frame(0.2);
    assert!(rt.state.terminal_active());
    assert!(!rt.state.has_pending_submits());
    assert!(rt.state.session(id).unwrap().has_pending_input());
}

#[cfg(unix)]
#[test]
fn scratchpad_matching_distinguishes_similar_followups_and_staged_paths() {
    let mut state = state_with_terminal();
    let id = state.focused_id().unwrap();
    let scope = state.session_scope(id).unwrap();
    let pad = &mut state.scratchpad;
    pad.commit_injected_step(id, "继续".into(), vec![], "继续");
    pad.push_test_note_with_prompt(id, "B", "second", Some("继续检查 CI"));
    assert_eq!(pad.timeline_for(&scope).len(), 2);
    pad.push_test_note_with_prompt(id, "A", "first", Some("继续"));
    assert_eq!(pad.timeline_for(&scope)[0].summary, "A");
    pad.push_test_note_with_prompt(id, "C", "third", Some("继续检查 CI 和打包"));
    assert_eq!(pad.timeline_for(&scope).len(), 3);
    pad.commit_injected_step(id, "long draft".into(), vec![], "/tmp/draft.md");
    pad.push_test_note_with_prompt(id, "D", "fourth", Some("/tmp/draft.md"));
    let steps = pad.timeline_for(&scope);
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[3].summary, "D");
    assert_eq!(steps[3].user_text.as_deref(), Some("long draft"));
}

#[cfg(unix)]
#[test]
fn auto_open_scratchpad_opens_on_initial_bind_and_respects_setting_and_focus() {
    let (daemon, state) = managed_state();
    assert!(state.config.auto_open_scratchpad);
    let mut rt = runtime(state);
    rt.frame(0.0);
    let tab_a = rt.state.focused_id().unwrap();
    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    let tab_b = rt.state.focused_id().unwrap();
    assert_eq!(rt.state.focused_id(), Some(tab_b));

    // 1. Background tab binding must NOT steal focus or auto-open the focused tab.
    daemon.bind(&mut rt, tab_a);
    assert!(!rt.state.scratchpad.is_open(tab_a));
    assert!(!rt.state.scratchpad_open());

    // 2. Focused tab binding while obscured by Settings panel must NOT auto-open.
    rt.update(|s, _| s.open_update_settings());
    rt.frame(0.2);
    daemon.bind(&mut rt, tab_b);
    assert!(!rt.state.scratchpad.is_open(tab_b));
    press_button(&mut rt, "close-panel");
    rt.frame(0.2);
    assert!(!rt.state.scratchpad_open());

    // 3. Focused, unobscured idle tab auto-opens Scratchpad immediately on initial bind.
    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    let tab_c = rt.state.focused_id().unwrap();
    daemon.identify(&mut rt, tab_c, Some("conv-auto"));
    assert!(
        rt.state.scratchpad_open(),
        "initial bind on focused unobscured terminal must auto-open Scratchpad"
    );

    // Manually returning to Terminal view stays closed on subsequent frames.
    press_button(&mut rt, "tab-view-terminal");
    rt.frame(0.3);
    assert!(!rt.state.scratchpad_open());

    // 4. Turning off the Settings -> Agent switch disables auto-open on new binds.
    rt.update(|s, _| s.open_agent_settings());
    rt.frame(0.3);
    assert!(rt.find("setting-auto-open-scratchpad").is_some());
    press_button(&mut rt, "setting-auto-open-scratchpad");
    rt.frame(0.2);
    rt.update(|s, _| assert!(s.save_settings()));
    assert!(!rt.state.config.auto_open_scratchpad);

    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    let tab_d = rt.state.focused_id().unwrap();
    daemon.identify(&mut rt, tab_d, Some("conv-manual"));
    assert!(
        !rt.state.scratchpad_open(),
        "disabling auto_open_scratchpad must prevent auto-opening on bind"
    );
}

#[cfg(unix)]
#[test]
fn scratchpad_short_window_keeps_attachment_editor_and_both_actions_on_screen() {
    let (_daemon, state) = managed_state();
    let mut rt = runtime(state);
    rt.frame(0.);
    let id = rt.state.focused_id().unwrap();
    rt.update(|s, _| {
        s.open_scratchpad();
        let scope = s.session_scope(id).unwrap();
        s.scratchpad
            .open_for_with_quote(&scope, Some("selected".to_owned()));
        s.scratchpad.pad_mut(id).composer.edit = rune::TextEdit::new("draft");
    });
    rt.frame(0.2);
    for _ in 0..3 {
        let image =
            rune::ClipboardImage::from_png(include_bytes!("../../assets/tray-18.png").to_vec())
                .unwrap();
        rt.paste_content(rune::ClipboardContent::new("").with_image(image));
        rt.frame(0.2);
    }
    for (w, h) in [(520., 360.), (560., 520.), (1280., 800.), (920., 400.)] {
        if w == 920. {
            rt.update(|s, _| {
                let pad = s.scratchpad.pad_mut(id);
                pad.layout = TimelineLayout::Split;
                pad.split_ratio = 0.72;
            });
        }
        rt.set_viewport((w, h), 1.);
        rt.frame(0.4);
        rt.frame(0.4);
        for key in [
            "scratchpad-editor-wrap",
            "scratchpad-att-preview-1",
            "scratchpad-quote-selection",
            "scratchpad-insert-only",
            "scratchpad-inject",
        ] {
            let (r, _) = rt
                .presented(key)
                .unwrap_or_else(|| panic!("missing {key} at {w} × {h}"));
            assert!(
                r[0] >= 0.
                    && r[1] >= 0.
                    && r[2] > 0.
                    && r[3] > 0.
                    && r[0] + r[2] <= w + 1.
                    && r[1] + r[3] <= h + 1.,
                "{key} outside {w} × {h}: {r:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn scratchpad_clipboard_png_paste_shows_thumbnail_and_opens_interactive_lightbox() {
    let (_daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);

    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.2);
    assert!(rt.find("scratchpad-attach-image").is_some());
    assert!(rt.find("scratchpad-attach-file").is_some());

    // Simulate Cmd+V / Ctrl+V screenshot PNG paste right into the open Scratchpad!
    let image = rune::ClipboardImage::from_png(include_bytes!("../../assets/tray-18.png").to_vec())
        .unwrap();
    rt.paste_content(rune::ClipboardContent::new("").with_image(image));
    assert!(wait(&mut rt, |s| {
        let atts = &s.scratchpad.pad(tab_id).composer.attachments;
        atts.len() == 1 && matches!(atts[0].status, AttachmentStatus::Ready(_))
    }));
    rt.frame(0.2);
    assert!(
        wait(&mut rt, |s| {
            let composer = &s.scratchpad.pad(tab_id).composer;
            let src = composer.attachments[0].source_path.to_str().unwrap();
            s.scratchpad.resolve_composer_image(composer, src).is_some()
        }),
        "pasted screenshot should decode into a live thumbnail"
    );
    rt.frame(0.2);
    assert!(rt.find("scratchpad-att-preview-1").is_some());
    assert!(rt.find("scratchpad-att-insert-1").is_some());

    // Clicking the thumbnail opens the full-viewport Lightbox.
    press_button(&mut rt, "scratchpad-att-preview-1");
    rt.frame(0.2);
    assert!(rt.state.scratchpad.zoom_target.is_some());
    assert!(rt.find("image-preview").is_some());
    assert!(rt.find("image-preview-controls").is_some());

    // Escape closes only the Lightbox and keeps Scratchpad open.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.2);
    assert!(rt.state.scratchpad.zoom_target.is_none());
    assert!(rt.state.scratchpad_open());

    // Clicking insert places Markdown image reference right at cursor.
    press_button(&mut rt, "scratchpad-att-insert-1");
    rt.frame(0.2);
    assert!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .composer
            .edit
            .text
            .contains("![screenshot-"),
        "expected inserted screenshot Markdown, got {:?}",
        rt.state.scratchpad.pad(tab_id).composer.edit.text
    );
}

#[cfg(unix)]
#[test]
fn scratchpad_lightbox_zooms_pans_and_opens_mermaid_diagrams_without_closing_pad() {
    let (_daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);

    rt.update(|s, _| {
        s.open_scratchpad();
        // Open a large 2000x1400 synthetic RGBA screenshot in the Lightbox.
        let big = s
            .scratchpad
            .test_rgba_image(2000, 1400, vec![0x88; 2000 * 1400 * 4]);
        s.scratchpad.open_zoom("screenshot.png", "Wide Report", big);
    });
    assert!(
        wait(&mut rt, |s| s.scratchpad.lightbox.level_percent() < 100),
        "2000x1400 image should auto-fit below 100% once async mip build finishes"
    );
    assert!(rt.find("image-preview").is_some());
    assert!(rt.find("lightbox-fit").is_some());
    assert!(rt.find("lightbox-actual").is_some());

    let fit_pct = rt.state.scratchpad.lightbox.level_percent();
    assert!(
        fit_pct < 100,
        "2000x1400 image should open fitted below 100%, got {fit_pct}%"
    );

    // Plain mouse wheel zooms in smoothly without needing Ctrl.
    let (cx, cy) = rt.find("image-preview").unwrap();
    rt.wheel_event(rune::WheelEvent::new(0.0, -90.0).at(cx, cy));
    rt.frame(0.1);
    assert!(
        rt.state.scratchpad.lightbox.level_percent() > fit_pct,
        "plain wheel must zoom in"
    );

    // 1:1 button switches to 100% original resolution.
    press_button(&mut rt, "lightbox-actual");
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.lightbox.level_percent(), 100);

    // Left-click drag pans freely in both axes without closing Lightbox.
    let pan0 = rt.state.scratchpad.lightbox.pan();
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx - 140.0, cy - 90.0);
    rt.pointer_up(cx - 140.0, cy - 90.0);
    rt.frame(0.1);
    assert!(rt.state.scratchpad.zoom_target.is_some());
    let pan1 = rt.state.scratchpad.lightbox.pan();
    assert!((pan1[0] - (pan0[0] - 140.0)).abs() < 2.0);
    assert!((pan1[1] - (pan0[1] - 90.0)).abs() < 2.0);

    // Fit button re-centers and fits cleanly, and dragging STILL pans at fit scale!
    press_button(&mut rt, "lightbox-fit");
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.lightbox.pan(), [0.0, 0.0]);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx + 80.0, cy + 50.0);
    rt.pointer_up(cx + 80.0, cy + 50.0);
    rt.frame(0.1);
    assert!(rt.state.scratchpad.zoom_target.is_some());
    assert!((rt.state.scratchpad.lightbox.pan()[0] - 80.0).abs() < 2.0);

    // Close via Escape keeps Scratchpad open underneath.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.2);
    assert!(rt.state.scratchpad.zoom_target.is_none());
    assert!(rt.state.scratchpad_open());

    // Mermaid diagram SVG opens in the same zoomable/draggable Lightbox and closes cleanly.
    rt.update(|s, _| {
        let src = "flowchart LR\n  A[Client] --> B[Server]\n";
        let style = rune_kit_core::MarkdownStyle::from_kit(&rune_kit_core::Kit::neutral(true));
        let svg = rune_kit_core::mermaid::svg(src, &style);
        assert!(svg.is_some(), "mermaid::svg should render valid flowchart");
        s.scratchpad.open_mermaid_zoom("Mermaid", src, svg);
    });
    rt.frame(0.2);
    assert!(matches!(
        rt.state.scratchpad.zoom_target.as_ref().map(|t| &t.content),
        Some(crate::scratchpad::ZoomContent::Image(_))
    ));
    press_button(&mut rt, "image-preview-close");
    rt.frame(0.2);
    assert!(rt.state.scratchpad.zoom_target.is_none());
    assert!(rt.state.scratchpad.is_open(tab_id));
}

#[cfg(unix)]
#[test]
fn scratchpad_composer_toolbar_shortcuts_list_enter_and_resize_work_end_to_end() {
    let (_daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);

    rt.update(|s, _| {
        s.open_scratchpad();
        let edit = &mut s.scratchpad.pad_mut(tab_id).composer.edit;
        *edit = rune::TextEdit::new("hello world");
        edit.set_selection(6, 11);
    });
    rt.frame(0.2);

    // Toolbar Bold wraps & unwraps selected text cleanly.
    press_button(&mut rt, "scratchpad-md-bold");
    rt.frame(0.1);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "hello **world**"
    );
    press_button(&mut rt, "scratchpad-md-bold");
    rt.frame(0.1);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "hello world"
    );

    // Editor shortcuts: Cmd+I italicizes selection, Tab / Shift+Tab indents & unindents.
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods {
            cmd: true,
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    rt.frame(0.1);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "hello *world*"
    );

    // Smart Enter continues list items and exits on empty item.
    rt.update(|s, _| {
        let edit = &mut s.scratchpad.pad_mut(tab_id).composer.edit;
        edit.replace_text_recorded("- first item");
        edit.set_caret(edit.text.len());
    });
    rt.frame(0.1);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.1);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "- first item\n- "
    );
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.1);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "- first item\n"
    );

    // Draggable Composer resize handle grows editor height and double-click resets it.
    let initial_h = rt.state.scratchpad.pad(tab_id).composer_height;
    let (rx, ry) = rt.find("scratchpad-composer-resize").unwrap();
    rt.pointer_move(rx, ry);
    rt.pointer_down(rx, ry);
    rt.pointer_move(rx, ry - 110.0);
    rt.pointer_up(rx, ry - 110.0);
    rt.frame(0.2);
    assert!(
        rt.state.scratchpad.pad(tab_id).composer_height > initial_h + 90.0,
        "dragging composer handle upward should enlarge editor"
    );

    // Expand toggle flips composer_expanded.
    press_button(&mut rt, "scratchpad-composer-expand");
    rt.frame(0.2);
    assert!(rt.state.scratchpad.pad(tab_id).composer_expanded);
    press_button(&mut rt, "scratchpad-composer-expand");
    rt.frame(0.2);
    assert!(!rt.state.scratchpad.pad(tab_id).composer_expanded);

    // Clear draft empties composer while preserving Undo recovery.
    press_button(&mut rt, "scratchpad-clear-draft");
    rt.frame(0.2);
    assert!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .composer
            .edit
            .text
            .is_empty()
    );
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).composer.edit.undo();
    });
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).composer.edit.text,
        "- first item\n"
    );
}

#[cfg(unix)]
#[test]
fn docked_scratchpad_coexists_with_live_pty_routes_focus_safely_and_resizes_cleanly() {
    let (_daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.2);

    let full_cols = rt.state.grid[0].1;
    assert!(rt.find("tab-view-dock").is_some());

    // Enter side-by-side Docked mode: live PTY on left, Scratchpad on right.
    press_button(&mut rt, "tab-view-dock");
    rt.frame(0.3);
    rt.frame(0.3);
    assert!(rt.state.scratchpad_dock_visible());
    assert!(!rt.state.scratchpad_open());
    assert!(rt.find("workspace-dock-split").is_some());
    assert!(rt.find("tab-scratchpad-dock").is_some());
    assert!(rt.find("scratchpad-dock-divider").is_some());
    let docked_cols = rt.state.grid[0].1;
    assert!(
        docked_cols < full_cols,
        "docked PTY should reflow to left column ({docked_cols} < {full_cols})"
    );

    // Default dock focus stays on the live PTY: typing runs directly in the left shell!
    assert!(!rt.state.scratchpad_dock_captures_input());
    type_text(&mut rt, "echo DOCK_$((4+5))");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "DOCK_9")));

    // Focusing the docked Scratchpad Composer prevents any keystroke leakage to the PTY.
    let pty_ver = rt.state.session(tab_id).unwrap().input_version();
    rt.state.scratchpad.dock.editor_focused = true;
    rt.frame(0.2);
    assert!(rt.state.scratchpad_dock_captures_input());
    assert!(!rt.state.overlay_snapshot().allows_terminal_keystrokes());
    assert!(!rt.state.overlay_snapshot().can_paste_to_terminal());
    rt.key(KeyEvent::from(Key::Text("x".into())));
    rt.frame(0.1);
    assert_eq!(rt.state.session(tab_id).unwrap().input_version(), pty_ver);

    // Escape returns focus from docked Composer to the left PTY without closing the dock.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.2);
    assert!(rt.state.scratchpad_dock_visible());
    assert!(!rt.state.scratchpad_dock_captures_input());
    assert!(rt.state.overlay_snapshot().allows_terminal_keystrokes());

    // Dragging the dock divider right shrinks the Scratchpad ratio and widens the PTY.
    let before_ratio = rt.state.scratchpad.dock.ratio(tab_id);
    let (dx, dy) = rt.find("scratchpad-dock-divider").unwrap();
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_move(dx + 120.0, dy);
    rt.pointer_up(dx + 120.0, dy);
    rt.frame(0.3);
    assert!(rt.state.scratchpad.dock.ratio(tab_id) < before_ratio - 0.05);

    // Return cleanly to Terminal-only view.
    press_button(&mut rt, "tab-view-terminal");
    rt.frame(0.3);
    assert!(!rt.state.scratchpad_dock_visible());
    assert!(rt.find("tab-scratchpad-dock").is_none());
}

#[cfg(unix)]
#[test]
fn unbound_scratchpad_offers_direct_setup_and_defaults_cmd_enter_to_insert_only() {
    let (_daemon, mut state) = managed_state();
    state.config.auto_open_scratchpad = false;
    state.scratchpad.core.set_auto_open_on_bind(false);
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);

    // Open Scratchpad on an unbound terminal: direct onboarding buttons are visible immediately.
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.3);
    assert!(rt.find("scratchpad-inject-setup").is_some());
    assert!(rt.find("scratchpad-copy-setup").is_some());
    assert!(rt.find("scratchpad-insert-only").is_some());
    assert!(rt.find("scratchpad-inject").is_some());

    // Pressing Cmd+Enter on an unbound terminal safely runs Insert Only (no auto-submit Enter!).
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).composer.edit = rune::TextEdit::new("echo SAFE_UNBOUND");
    });
    rt.frame(0.2);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods::CMD,
    });
    rt.frame(0.2);
    assert!(
        !rt.state.scratchpad_open(),
        "insert-only should return to terminal for manual review"
    );
    assert!(!rt.state.has_pending_submits());
    assert!(rt.state.session(tab_id).unwrap().has_pending_input());

    // Clear pending line, open a fresh unbound tab (empty timeline), and test direct Setup Inject.
    rt.update(|s, _| s.session(tab_id).unwrap().send(b"\x15".to_vec()));
    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-inject-setup");
    rt.frame(0.2);
    assert!(!rt.state.scratchpad_open());
    assert!(
        wait(&mut rt, |s| screen(s).contains("RETTY_SKILL")),
        "direct setup button must paste onboarding prompt into terminal"
    );
}

#[cfg(unix)]
#[test]
fn inbox_gui_path_fetch_queues_file_without_touching_foreground_pty() {
    let (_daemon, state) = managed_state();
    let tab_id = state.focused_id().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let report = tmp.path().join("summary.txt");
    std::fs::write(&report, b"fetched via gui path bar").unwrap();

    let mut rt = runtime(state);
    rt.frame(0.0);
    let pty_ver_before = rt.state.session(tab_id).unwrap().input_version();

    rt.state.open_inbox();
    rt.frame(0.2);
    assert!(rt.find("inbox-fetch-toggle").is_some());
    press_button(&mut rt, "inbox-fetch-toggle");
    rt.frame(0.2);
    assert!(rt.find("inbox-fetch-bar").is_some());

    // Empty submission shows validation error.
    press_button(&mut rt, "inbox-fetch-submit");
    rt.frame(0.2);
    assert!(rt.find("inbox-fetch-error").is_some());

    // Submitting a real path queues and delivers it into Inbox without touching the PTY.
    rt.state.inbox.fetch_path = rune::TextEdit::new(report.to_string_lossy().as_ref());
    press_button(&mut rt, "inbox-fetch-submit");
    rt.frame(0.2);
    assert!(!rt.state.inbox.fetch_open);
    assert!(
        wait(&mut rt, |s| {
            s.inbox
                .entries
                .iter()
                .any(|e| e.record.file.name == "summary.txt")
        }),
        "fetched file did not arrive in inbox"
    );
    assert_eq!(
        rt.state.session(tab_id).unwrap().input_version(),
        pty_ver_before,
        "GUI inbox fetch must never type into the active foreground PTY"
    );
}
