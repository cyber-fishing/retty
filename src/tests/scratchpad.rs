use super::*;
#[cfg(unix)]
use crate::app::DrawerTab;
#[cfg(unix)]
use crate::scratchpad::AttachmentStatus;
use crate::scratchpad::{Mode, Pane, WideLayout};

#[test]
fn scratchpad_dual_histories_full_window_three_modes_and_draggable_divider() {
    let mut state = state_with_terminal();
    let sample = "# Experiment Report\n\n\
        Inline math $E = mc^2$ and display:\n\n\
        $$\n\\mathcal{L}(\\theta) = \\sum_i y_i \\log \\hat{y}_i\n$$\n\n\
        - [ ] First task\n\
        - [x] Second task\n\n\
        | Run | Score |\n| --- | ---: |\n| A | 91.2 |\n\n\
        ```mermaid\nflowchart LR\n  A[Agent] --> B[Scratchpad]\n```\n";
    let first_draft_id = state.scratchpad.active_draft;
    state.scratchpad.active_draft_mut().edit =
        rune::TextEdit::new("# My Own Draft\n\nDo not overwrite me.");
    state.scratchpad.push_test_note("Experiment Report", sample);
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.3);

    // Open drawer and switch to Scratchpad tab: unread AI note lands in Messages pane
    // WITHOUT touching the user's draft!
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.3);
    press_button(&mut rt, "drawer-tab-scratchpad");
    rt.frame(0.4);
    assert!(rt.state.scratchpad_open());
    assert_eq!(rt.state.scratchpad.pane, Pane::Messages);
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(
        rt.find("scratchpad-setup-toggle").is_none(),
        "Agent Skill setup should live in Settings, not Scratchpad toolbar"
    );
    assert!(
        rt.find("scratchpad-inject").is_none(),
        "Read-only AI Messages pane must not offer direct inject"
    );
    assert_eq!(
        rt.state.scratchpad.active_draft().edit.text,
        "# My Own Draft\n\nDo not overwrite me."
    );

    // Clicking "New draft reply" opens a fresh blank Notepad tab without losing Draft #1!
    press_button(&mut rt, "scratchpad-reply-new");
    rt.frame(0.4);
    assert_eq!(rt.state.scratchpad.pane, Pane::Drafts);
    assert_eq!(rt.state.scratchpad.drafts.len(), 2);
    let reply_id = rt.state.scratchpad.active_draft;
    assert_ne!(reply_id, first_draft_id);
    assert!(rt.state.scratchpad.active_draft().is_empty());
    assert!(rt.find("scratchpad-editor").is_some());

    // Expand to full-window workspace (must cover the full 1280px window minus margins).
    let (narrow_rect, _) = rt.presented("drawer").unwrap();
    press_button(&mut rt, "scratchpad-wide-toggle");
    rt.frame(0.5);
    assert!(rt.state.scratchpad.wide);
    assert_eq!(rt.state.scratchpad.wide_layout, WideLayout::Split);
    let (wide_rect, _) = rt.presented("drawer").unwrap();
    assert!(
        wide_rect[2] > 1240.0 && wide_rect[2] > narrow_rect[2] + 800.0,
        "expected full-window workspace ({wide_rect:?}) to span almost entire 1280px window"
    );

    // Split mode mounts BOTH panes, draggable divider, and target-terminal pill!
    assert!(rt.find("scratchpad-wide-layout").is_some());
    assert!(rt.find("scratchpad-messages-pane").is_some());
    assert!(rt.find("scratchpad-drafts-pane").is_some());
    assert!(rt.find("scratchpad-split-divider").is_some());
    assert!(rt.find("scratchpad-inject-target").is_some());
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(rt.find("scratchpad-editor").is_some());

    // Drag the center divider right by +180px and verify split_ratio grows and clamps cleanly.
    let initial_ratio = rt.state.scratchpad.split_ratio;
    let (dx, dy) = rt.find("scratchpad-split-divider").unwrap();
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_move(dx + 180.0, dy);
    rt.pointer_up(dx + 180.0, dy);
    rt.frame(0.2);
    assert!(
        rt.state.scratchpad.split_ratio > initial_ratio + 0.08,
        "expected divider drag to widen left pane: {} -> {}",
        initial_ratio,
        rt.state.scratchpad.split_ratio
    );
    let (left_after, _) = rt.presented("scratchpad-messages-pane").unwrap();
    let (right_after, _) = rt.presented("scratchpad-drafts-pane").unwrap();
    assert!(
        left_after[2] > right_after[2],
        "expected left pane ({left_after:?}) wider than right ({right_after:?}) after rightward drag"
    );

    // Double-clicking the split divider resets the split ratio back to the default 46%.
    let (dx2, dy2) = rt.find("scratchpad-split-divider").unwrap();
    rt.pointer_move(dx2, dy2);
    rt.pointer_down(dx2, dy2);
    rt.pointer_up(dx2, dy2);
    rt.frame(0.05);
    rt.pointer_down(dx2, dy2);
    rt.pointer_up(dx2, dy2);
    rt.frame(0.2);
    assert!(
        (rt.state.scratchpad.split_ratio - 0.46).abs() < 0.01,
        "expected double-click on divider to reset ratio to 0.46, got {}",
        rt.state.scratchpad.split_ratio
    );

    // Focus ONLY AI Messages full-width: hides drafts pane and blocks Cmd+Enter inject shortcut.
    press_button(&mut rt, "scratchpad-focus-messages");
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.wide_layout, WideLayout::MessagesOnly);
    assert!(!rt.state.scratchpad.can_shortcut_inject());
    assert!(rt.find("scratchpad-messages-pane").is_some());
    assert!(rt.find("scratchpad-drafts-pane").is_none());
    let (msg_full, _) = rt.presented("scratchpad-messages-pane").unwrap();
    assert!(
        msg_full[2] > 1200.0,
        "expected MessagesOnly to fill full window width: {msg_full:?}"
    );

    // Clicking "Copy to draft" from MessagesOnly automatically restores Split with forked draft!
    press_button(&mut rt, "scratchpad-fork-note");
    rt.frame(0.4);
    assert_eq!(rt.state.scratchpad.wide_layout, WideLayout::Split);
    assert_eq!(rt.state.scratchpad.drafts.len(), 3);
    let forked_id = rt.state.scratchpad.active_draft;
    assert!(
        rt.state
            .scratchpad
            .active_draft()
            .edit
            .text
            .contains("Experiment Report")
    );

    // Focus ONLY Drafts full-width: hides AI messages pane and gives editor full 1200px+ width!
    press_button(&mut rt, "scratchpad-focus-drafts");
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.wide_layout, WideLayout::DraftsOnly);
    assert!(rt.state.scratchpad.can_shortcut_inject());
    assert!(rt.find("scratchpad-messages-pane").is_none());
    assert!(rt.find("scratchpad-drafts-pane").is_some());
    let (draft_full, _) = rt.presented("scratchpad-drafts-pane").unwrap();
    assert!(
        draft_full[2] > 1200.0,
        "expected DraftsOnly to fill full window width: {draft_full:?}"
    );

    // Restore split via pane button and preview draft side-by-side with AI message.
    press_button(&mut rt, "scratchpad-restore-split-from-drafts");
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.wide_layout, WideLayout::Split);
    rt.update(|s, _| s.scratchpad.active_draft_mut().mode = Mode::Preview);
    rt.frame(0.3);
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(rt.find("scratchpad-draft-markdown").is_some());

    // Switch back to Draft #1 via its tab and verify our original draft is still preserved.
    press_button(&mut rt, &format!("scratchpad-draft-{first_draft_id}"));
    rt.frame(0.3);
    assert_eq!(rt.state.scratchpad.active_draft, first_draft_id);
    assert_eq!(
        rt.state.scratchpad.active_draft().edit.text,
        "# My Own Draft\n\nDo not overwrite me."
    );
    rt.state.scratchpad.close_draft(forked_id);
    assert_eq!(rt.state.scratchpad.drafts.len(), 2);
}

#[cfg(unix)]
#[test]
fn scratchpad_clean_injection_waits_for_enter_retains_draft_history_and_handles_long_files() {
    let state = state_with_terminal();
    let mut rt = runtime(state);
    rt.frame(0.0);
    type_text(&mut rt, "printf '\\033[?2004h'");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| {
        s.focused_session()
            .is_some_and(|sess| sess.screen().bracketed_paste())
    }));

    // Drop a real local PNG image into Scratchpad and compose a clean draft.
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("chart.png");
    std::fs::write(&png, include_bytes!("../../assets/tray-18.png")).unwrap();
    rt.update(|s, _| s.open_scratchpad());
    rt.frame(0.2);
    rt.update(|s, _| s.drop_scratchpad_files(vec![png.clone()]));
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.active_draft().attachments.len(), 1);
    assert!(matches!(
        rt.state.scratchpad.active_draft().attachments[0].status,
        AttachmentStatus::Ready(_)
    ));
    assert!(
        rt.state
            .scratchpad
            .resolve_image(png.to_str().unwrap())
            .is_some(),
        "dropped local PNG should be decoded for Scratchpad preview"
    );

    rt.update(|s, _| {
        s.scratchpad.active_draft_mut().edit = rune::TextEdit::new("CHECK_PURE_INJECT");
    });
    rt.frame(0.2);
    rt.frame(0.4);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);

    // Drawer closes, focus returns to terminal, draft is retained in history with injected_count == 1,
    // and no boilerplate or Enter was injected.
    assert!(!rt.state.tools_open);
    assert_eq!(
        rt.state.scratchpad.active_draft().edit.text,
        "CHECK_PURE_INJECT"
    );
    assert_eq!(rt.state.scratchpad.active_draft().injected_count, 1);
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

    // Start a second Notepad for a long draft (> 2048 bytes); stages `.md` file and keeps Draft #1.
    let long_draft = format!("# Long Plan\n\n{}", "detail line\n".repeat(260));
    let mut long_id = 0;
    rt.update(|s, _| {
        s.open_scratchpad();
        long_id = s.scratchpad.new_draft();
        s.scratchpad.clear_active_attachments();
        s.scratchpad.active_draft_mut().edit = rune::TextEdit::new(&long_draft);
    });
    assert!(rt.state.scratchpad.effective_as_file());
    rt.frame(0.2);
    rt.frame(0.4);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);
    assert!(!rt.state.tools_open);
    assert_eq!(rt.state.scratchpad.active_draft, long_id);
    assert_eq!(rt.state.scratchpad.drafts.len(), 2);
    assert_eq!(rt.state.scratchpad.active_draft().injected_count, 1);
    assert_eq!(rt.state.scratchpad.active_draft().edit.text, long_draft);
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
    state.scratchpad.active_draft_mut().edit = rune::TextEdit::new("WIP user reply");
    state.scratchpad.watch("local", "Local", sock.clone());
    let mut rt = runtime(state);
    rt.frame(0.0);

    // Post a real note with a bundled PNG to the running daemon.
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
    assert_eq!(rt.state.scratchpad.notes[0].title, "Live Note");
    assert_eq!(rt.state.scratchpad.unread(), 1);
    assert_eq!(
        rt.state.scratchpad.active_draft().edit.text,
        "WIP user reply",
        "incoming daemon note must never overwrite user draft"
    );

    // Opening Scratchpad with an unread AI note shows Messages, marks read, and decodes the image.
    rt.update(|s, _| s.select_drawer_tab(DrawerTab::Scratchpad));
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.pane, Pane::Messages);
    assert_eq!(rt.state.scratchpad.unread(), 0);
    assert!(
        wait(&mut rt, |s| s
            .scratchpad
            .resolve_image("./fig.png")
            .is_some()),
        "bundled image was not fetched and decoded for note {}",
        posted.id
    );

    // Agent Skill setup now lives in Settings -> Behavior (General) and injects cleanly.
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
fn scratchpad_target_mismatch_guard_switches_back_to_source_session() {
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

    let tab_a = rt.state.focused_id().unwrap();
    let daemon_a = rt.state.focused_session().unwrap().daemon_id().unwrap();
    rt.update(|s, _| s.add_terminal());
    rt.frame(0.2);
    let tab_b = rt.state.focused_id().unwrap();
    assert_ne!(tab_a, tab_b);

    // Agent in tab_a pushes a note while the user is focused on tab_b.
    retty_daemon::Client::post_note(
        &sock,
        "From Agent A".into(),
        Some(daemon_a),
        "# Report from A\n\nPlease review.",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| s.scratchpad.notes.len() == 1));

    // Open expanded Scratchpad in Split view: mismatch banner appears because tab_b != tab_a.
    rt.update(|s, _| {
        s.open_scratchpad();
        s.scratchpad.wide = true;
        s.scratchpad.set_wide_layout(WideLayout::Split);
    });
    rt.frame(0.2);
    rt.frame(0.4);
    assert!(rt.find("scratchpad-target-mismatch").is_some());
    assert!(rt.find("scratchpad-switch-to-source").is_some());

    // Clicking "Switch to source" focuses tab_a while keeping Scratchpad open and clears warning!
    press_button(&mut rt, "scratchpad-switch-to-source");
    rt.frame(0.3);
    assert_eq!(rt.state.focused_id(), Some(tab_a));
    assert!(rt.state.scratchpad_open());
    assert!(rt.find("scratchpad-target-mismatch").is_none());

    let _ = retty_daemon::Client::connect(&sock).and_then(|mut c| c.shutdown(true));
    let _ = server.join();
}
