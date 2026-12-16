use super::*;
#[cfg(unix)]
use crate::scratchpad::AttachmentStatus;
use crate::scratchpad::{Mode, WideLayout};

#[test]
fn tab_owned_scratchpad_embeds_under_tab_bar_preserves_pty_size_and_supports_three_modes() {
    let mut state = state_with_terminal();
    let tab_id = state.focused_id().unwrap();
    let sample = "# Experiment Report\n\n\
        Inline math $E = mc^2$ and display:\n\n\
        $$\n\\mathcal{L}(\\theta) = \\sum_i y_i \\log \\hat{y}_i\n$$\n\n\
        - [ ] First task\n\
        - [x] Second task\n\n\
        | Run | Score |\n| --- | ---: |\n| A | 91.2 |\n\n\
        ```mermaid\nflowchart LR\n  A[Agent] --> B[Scratchpad]\n```\n";
    let first_draft_id = state.scratchpad.pad(tab_id).active_draft;
    state.scratchpad.pad_mut(tab_id).active_draft_mut().edit =
        rune::TextEdit::new("# My Own Draft\n\nDo not overwrite me.");
    state
        .scratchpad
        .push_test_note(tab_id, "Experiment Report", sample);

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.3);

    // Right drawer is strictly Connections / Inbox — Scratchpad no longer lives in the drawer.
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.3);
    assert!(rt.find("drawer-tab-connections").is_some());
    assert!(rt.find("drawer-tab-scratchpad").is_none());
    press_button(&mut rt, "close-panel");
    rt.frame(0.3);

    // Unread AI note lights up directly on THIS tab and on the tab bar's Scratchpad toggle.
    assert!(
        rt.find(&format!("tab-scratchpad-unread-{tab_id}"))
            .is_some()
    );
    assert!(rt.find("tab-view-terminal").is_some());
    assert!(rt.find("tab-view-scratchpad").is_some());
    assert!(rt.find("tab-view-scratchpad-count").is_some());

    let pty_size_before = rt.state.session(tab_id).unwrap().size();

    // Open this tab's embedded Scratchpad workspace via the tab bar switch.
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

    // Default split layout shows AI messages + draggable divider + user drafts side by side.
    assert_eq!(rt.state.scratchpad.pad(tab_id).layout, WideLayout::Split);
    assert!(rt.find("scratchpad-wide-layout").is_some());
    assert!(rt.find("scratchpad-messages-pane").is_some());
    assert!(rt.find("scratchpad-split-divider").is_some());
    assert!(rt.find("scratchpad-drafts-pane").is_some());
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(rt.find("scratchpad-editor").is_some());
    assert!(rt.find("scratchpad-inject-target").is_some());
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).active_draft().edit.text,
        "# My Own Draft\n\nDo not overwrite me."
    );

    // Drag center divider right and verify ratio grows, then double-click to reset to 46%.
    let initial_ratio = rt.state.scratchpad.pad(tab_id).split_ratio;
    let (dx, dy) = rt.find("scratchpad-split-divider").unwrap();
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_move(dx + 160.0, dy);
    rt.pointer_up(dx + 160.0, dy);
    rt.frame(0.2);
    assert!(rt.state.scratchpad.pad(tab_id).split_ratio > initial_ratio + 0.08);
    let (dx2, dy2) = rt.find("scratchpad-split-divider").unwrap();
    rt.pointer_move(dx2, dy2);
    rt.pointer_down(dx2, dy2);
    rt.pointer_up(dx2, dy2);
    rt.frame(0.05);
    rt.pointer_down(dx2, dy2);
    rt.pointer_up(dx2, dy2);
    rt.frame(0.2);
    assert!((rt.state.scratchpad.pad(tab_id).split_ratio - 0.46).abs() < 0.01);

    // Focus ONLY AI Messages full-tab width.
    press_button(&mut rt, "scratchpad-focus-messages");
    rt.frame(0.3);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).layout,
        WideLayout::MessagesOnly
    );
    assert!(!rt.state.scratchpad.can_shortcut_inject(tab_id, true));
    assert!(rt.find("scratchpad-messages-pane").is_some());
    assert!(rt.find("scratchpad-drafts-pane").is_none());

    // Clicking "Copy to draft" restores Split with a forked draft while leaving AI note intact.
    press_button(&mut rt, "scratchpad-fork-note");
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.pad(tab_id).layout, WideLayout::Split);
    assert_eq!(rt.state.scratchpad.pad(tab_id).drafts.len(), 2);
    assert!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .active_draft()
            .edit
            .text
            .contains("Experiment Report")
    );

    // Focus ONLY Drafts full-tab width, switch to Preview, and restore Split.
    press_button(&mut rt, "scratchpad-focus-drafts");
    rt.frame(0.3);
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).layout,
        WideLayout::DraftsOnly
    );
    assert!(rt.find("scratchpad-messages-pane").is_none());
    assert!(rt.find("scratchpad-drafts-pane").is_some());
    press_button(&mut rt, "scratchpad-restore-split-from-drafts");
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.pad(tab_id).layout, WideLayout::Split);
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_id).active_draft_mut().mode = Mode::Preview;
    });
    rt.frame(0.3);
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(rt.find("scratchpad-draft-markdown").is_some());

    // Switch back to Draft #1 and return to Terminal view cleanly.
    press_button(&mut rt, &format!("scratchpad-draft-{first_draft_id}"));
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.pad(tab_id).active_draft, first_draft_id);
    press_button(&mut rt, "scratchpad-close");
    rt.frame(0.3);
    assert!(!rt.state.scratchpad_open());
    assert!(rt.find("tab-scratchpad-layer").is_none());
}

#[cfg(unix)]
#[test]
fn multiple_tabs_isolate_ai_messages_drafts_view_state_and_injection_targets() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let server = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    });
    let mut cfg = local_config();
    cfg.persist_sessions = true;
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

    // Each tab independently displays its own unread badge in the tab bar!
    assert_eq!(rt.state.scratchpad_unread_for_tab(tab_a), 1);
    assert_eq!(rt.state.scratchpad_unread_for_tab(tab_b), 1);
    assert!(rt.find(&format!("tab-scratchpad-unread-{tab_a}")).is_some());
    assert!(rt.find(&format!("tab-scratchpad-unread-{tab_b}")).is_some());

    // Open Tab B's Scratchpad and compose a reply for Agent B.
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.3);
    assert!(rt.state.scratchpad.is_open(tab_b));
    assert!(!rt.state.scratchpad.is_open(tab_a));
    let scope_b = rt.state.session_scope(tab_b).unwrap();
    assert_eq!(rt.state.scratchpad.notes_for(&scope_b).len(), 1);
    assert_eq!(
        rt.state.scratchpad.active_note_for(&scope_b).unwrap().title,
        "Agent B Summary"
    );
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_b).active_draft_mut().edit =
            rune::TextEdit::new("REPLY_ONLY_FOR_B");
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

    // Open Tab A's Scratchpad, verify ONLY Agent A's message is visible, compose & inject to Tab A.
    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.3);
    let scope_a = rt.state.session_scope(tab_a).unwrap();
    assert_eq!(rt.state.scratchpad.notes_for(&scope_a).len(), 1);
    assert_eq!(
        rt.state.scratchpad.active_note_for(&scope_a).unwrap().title,
        "Agent A Summary"
    );
    rt.update(|s, _| {
        s.scratchpad.pad_mut(tab_a).active_draft_mut().edit =
            rune::TextEdit::new("REPLY_ONLY_FOR_A");
    });
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);
    assert!(!rt.state.scratchpad_open());
    assert!(wait(&mut rt, |s| {
        s.session(tab_a)
            .is_some_and(|sess| sess.contents().contains("REPLY_ONLY_FOR_A"))
    }));
    assert!(
        !rt.state
            .session(tab_b)
            .unwrap()
            .contents()
            .contains("REPLY_ONLY_FOR_A"),
        "Tab A injection must never leak into Tab B"
    );

    // Switch back to Tab B: Tab B is STILL open in Scratchpad with its own draft preserved!
    press_button(&mut rt, &format!("terminal-tab-{tab_b}"));
    rt.frame(0.3);
    assert!(rt.state.scratchpad_open());
    assert_eq!(
        rt.state.scratchpad.pad(tab_b).active_draft().edit.text,
        "REPLY_ONLY_FOR_B"
    );
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);
    assert!(!rt.state.scratchpad_open());
    assert!(wait(&mut rt, |s| {
        s.session(tab_b)
            .is_some_and(|sess| sess.contents().contains("REPLY_ONLY_FOR_B"))
    }));
    assert!(
        !rt.state
            .session(tab_a)
            .unwrap()
            .contents()
            .contains("REPLY_ONLY_FOR_B"),
        "Tab B injection must never leak into Tab A"
    );

    let _ = retty_daemon::Client::connect(&sock).and_then(|mut c| c.shutdown(true));
    let _ = server.join();
}

#[cfg(unix)]
#[test]
fn scratchpad_clean_injection_waits_for_enter_retains_draft_history_and_handles_long_files() {
    let state = state_with_terminal();
    let tab_id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    type_text(&mut rt, "printf '\\033[?2004h'");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| {
        s.focused_session()
            .is_some_and(|sess| sess.screen().bracketed_paste())
    }));

    // Drop a real local PNG image into this tab's Scratchpad and compose a clean draft.
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("chart.png");
    std::fs::write(&png, include_bytes!("../../assets/tray-18.png")).unwrap();
    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.2);
    rt.update(|s, _| s.drop_scratchpad_files(vec![png.clone()]));
    rt.frame(0.2);
    assert_eq!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .active_draft()
            .attachments
            .len(),
        1
    );
    assert!(matches!(
        rt.state.scratchpad.pad(tab_id).active_draft().attachments[0].status,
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
        s.scratchpad.pad_mut(tab_id).active_draft_mut().edit =
            rune::TextEdit::new("CHECK_PURE_INJECT");
    });
    rt.frame(0.3);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);

    assert!(!rt.state.scratchpad_open());
    assert_eq!(
        rt.state.scratchpad.pad(tab_id).active_draft().edit.text,
        "CHECK_PURE_INJECT"
    );
    assert_eq!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .active_draft()
            .injected_count,
        1
    );
    assert!(
        wait(&mut rt, |s| screen(s).contains("CHECK_PURE_INJECT")),
        "expected injected text in terminal:\n{}",
        screen(&rt.state)
    );
    let shown = screen(&rt.state);
    assert!(
        !shown.contains("RETTY_CLI"),
        "normal injection must never append boilerplate: {shown}"
    );

    // Long draft (> 2048 bytes) in a second Notepad stages a managed `.md` file and keeps Draft #1.
    let long_draft = format!("# Long Plan\n\n{}", "detail line\n".repeat(260));
    let mut long_id = 0;
    rt.update(|s, _| {
        s.open_scratchpad();
        long_id = s.scratchpad.new_draft(tab_id);
        s.scratchpad.clear_active_attachments(tab_id);
        s.scratchpad.pad_mut(tab_id).active_draft_mut().edit = rune::TextEdit::new(&long_draft);
    });
    assert!(rt.state.scratchpad.effective_as_file(tab_id));
    rt.frame(0.3);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);
    assert!(!rt.state.scratchpad_open());
    assert_eq!(rt.state.scratchpad.pad(tab_id).active_draft, long_id);
    assert_eq!(rt.state.scratchpad.pad(tab_id).drafts.len(), 2);
    assert_eq!(
        rt.state
            .scratchpad
            .pad(tab_id)
            .active_draft()
            .injected_count,
        1
    );
    assert!(
        wait(&mut rt, |s| screen(s).contains("scratchpad.md")),
        "expected staged .md path in terminal:\n{}",
        screen(&rt.state)
    );
}

#[cfg(unix)]
#[test]
fn settings_agent_skill_card_and_live_daemon_note_never_overwrite_user_drafts() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let server = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while retty_daemon::Client::connect(&sock).is_err() {
        assert!(std::time::Instant::now() < deadline, "daemon did not start");
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut state = state_with_terminal();
    let tab_id = state.focused_id().unwrap();
    state.scratchpad.pad_mut(tab_id).active_draft_mut().edit =
        rune::TextEdit::new("WIP user reply");
    state.scratchpad.watch("local", "Local", sock.clone());
    let mut rt = runtime(state);
    rt.frame(0.0);

    // Post a real note with a bundled PNG (no RETTY_SESSION -> host fallback visible on local tab).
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
        None,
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
        rt.state.scratchpad.pad(tab_id).active_draft().edit.text,
        "WIP user reply",
        "incoming daemon note must never overwrite user draft"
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

    // Agent Skill setup in Settings -> Behavior injects onboarding prompt and returns to terminal.
    rt.update(|s, _| s.open_update_settings());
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

    let _ = retty_daemon::Client::connect(&sock).and_then(|mut c| c.shutdown(true));
    let _ = server.join();
}

#[cfg(unix)]
#[test]
fn reply_prefs_sync_live_to_daemon_and_registered_agent_shows_in_settings_and_tab_bar() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let server = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while retty_daemon::Client::connect(&sock).is_err() {
        assert!(std::time::Instant::now() < deadline, "daemon did not start");
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut state = state_with_terminal();
    state.scratchpad.watch("local", "Local", sock.clone());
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

    // Editing reply preferences in Settings -> General saves and live-syncs to daemon.
    rt.update(|s, _| {
        s.open_update_settings();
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

    // Self-registering an Agent on the daemon streams live to Desktop UI (Tab badge + Settings).
    retty_daemon::Client::connect(&sock)
        .unwrap()
        .register_agent(retty_daemon::AgentProfile {
            id: String::new(),
            name: "Antigravity".into(),
            version: Some("2.0".into()),
            session_id: None,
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
    assert!(rt.find("settings-agent-row-local-antigravity").is_some());

    // Removing the agent updates both local UI and daemon store.
    rt.update(|s, _| s.scratchpad.delete_agent("local", "antigravity"));
    rt.frame(0.2);
    assert!(rt.state.scratchpad.agents.is_empty());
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

    let _ = retty_daemon::Client::connect(&sock).and_then(|mut c| c.shutdown(true));
    let _ = server.join();
}

#[test]
fn reply_prefs_default_reset_and_registered_agent_warning_render_cleanly() {
    let mut state = state_with_terminal();
    state
        .scratchpad
        .push_test_agent(crate::scratchpad::RegisteredAgent {
            host: "local".into(),
            machine: "Local".into(),
            id: "demo-agent".into(),
            name: "Demo Agent".into(),
            version: Some("1.0".into()),
            session_id: None,
            hook_mode: "manual-note".into(),
            prefs_mode: "skill-read".into(),
            skill_path: None,
            hook_path: None,
            capabilities: vec!["note".into()],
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
            updated_at: 1,
        });
    let mut rt = runtime(state);
    rt.frame(0.0);

    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.3);
    assert!(rt.find("scratchpad-agent-badge").is_some());

    rt.update(|s, _| {
        s.open_update_settings();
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
