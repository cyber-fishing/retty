use super::*;
#[cfg(unix)]
use crate::app::DrawerTab;
#[cfg(unix)]
use crate::scratchpad::AttachmentStatus;
use crate::scratchpad::{Mode, Pane};

#[test]
fn scratchpad_dual_histories_split_workspace_and_multi_draft_tabs() {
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

    // Measure narrow width vs expanded workspace width (must grow far beyond old 640px).
    let (narrow_rect, _) = rt.presented("drawer").unwrap();
    press_button(&mut rt, "scratchpad-wide-toggle");
    rt.frame(0.5);
    assert!(rt.state.scratchpad.wide);
    let (wide_rect, _) = rt.presented("drawer").unwrap();
    assert!(
        wide_rect[2] > 950.0 && wide_rect[2] > narrow_rect[2] + 500.0,
        "expected expanded workspace ({wide_rect:?}) to fill main workspace far beyond narrow ({narrow_rect:?})"
    );

    // Expanded split-view renders AI Messages AND Multi-Draft Notepad side-by-side!
    assert!(rt.find("scratchpad-messages-pane").is_some());
    assert!(rt.find("scratchpad-drafts-pane").is_some());
    assert!(rt.find("scratchpad-markdown").is_some());
    assert!(rt.find("scratchpad-editor").is_some());

    // Clicking "Copy to draft" forks the AI note into a 3rd Notepad tab without mutating the AI note.
    press_button(&mut rt, "scratchpad-fork-note");
    rt.frame(0.4);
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
    rt.state.scratchpad.active_draft_mut().mode = Mode::Preview;
    rt.frame(0.4);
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
    // Close the forked draft tab and verify count drops cleanly.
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
    rt.state.open_scratchpad();
    rt.frame(0.2);
    rt.state.drop_scratchpad_files(vec![png.clone()]);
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

    rt.state.scratchpad.active_draft_mut().edit = rune::TextEdit::new("CHECK_PURE_INJECT");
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
    rt.state.select_drawer_tab(DrawerTab::Scratchpad);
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
