use super::*;
#[cfg(unix)]
use crate::app::DrawerTab;
#[cfg(unix)]
use crate::scratchpad::AttachmentStatus;
use crate::scratchpad::Mode;

#[test]
fn scratchpad_drawer_tab_widens_and_renders_markdown_math_mermaid_and_edit() {
    let mut state = state_with_terminal();
    let sample = "# Experiment Report\n\n\
        Inline math $E = mc^2$ and display:\n\n\
        $$\n\\mathcal{L}(\\theta) = \\sum_i y_i \\log \\hat{y}_i\n$$\n\n\
        - [ ] First task\n\
        - [x] Second task\n\n\
        | Run | Score |\n| --- | ---: |\n| A | 91.2 |\n\n\
        ```mermaid\nflowchart LR\n  A[Agent] --> B[Scratchpad]\n```\n";
    state.scratchpad.push_test_note("Experiment Report", sample);
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.3);

    // Open drawer and switch to Scratchpad tab.
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.3);
    press_button(&mut rt, "drawer-tab-scratchpad");
    rt.frame(0.4);
    assert!(rt.state.scratchpad_open());
    assert_eq!(rt.state.scratchpad.mode, Mode::Preview);
    assert!(rt.find("scratchpad-markdown").is_some());

    // Measure default width vs widened width.
    let (narrow_rect, _) = rt.presented("drawer").unwrap();
    press_button(&mut rt, "scratchpad-wide-toggle");
    rt.frame(0.5);
    assert!(rt.state.scratchpad.wide);
    let (wide_rect, _) = rt.presented("drawer").unwrap();
    assert!(
        wide_rect[2] > narrow_rect[2] + 150.0,
        "expected widened drawer ({wide_rect:?}) to grow well beyond narrow ({narrow_rect:?})"
    );

    // Switch to Edit mode and confirm official TextArea mounts cleanly.
    rt.state.scratchpad.mode = Mode::Edit;
    rt.frame(0.4);
    assert!(rt.find("scratchpad-editor").is_some());
}

#[cfg(unix)]
#[test]
fn scratchpad_clean_injection_waits_for_enter_retains_draft_and_handles_long_files() {
    let state = state_with_terminal();
    let mut rt = runtime(state);
    rt.frame(0.0);
    // Start `cat` or wait for shell prompt so pasted bytes stay visible on screen without executing.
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
    assert_eq!(rt.state.scratchpad.attachments.len(), 1);
    assert!(matches!(
        rt.state.scratchpad.attachments[0].status,
        AttachmentStatus::Ready(_)
    ));
    assert!(
        rt.state
            .scratchpad
            .resolve_image(png.to_str().unwrap())
            .is_some(),
        "dropped local PNG should be decoded for Scratchpad preview"
    );

    rt.state.scratchpad.edit = rune::TextEdit::new("CHECK_PURE_INJECT");
    rt.frame(0.2);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);

    // Drawer closes, focus returns to terminal, draft is retained, and no boilerplate or Enter was injected.
    assert!(!rt.state.tools_open);
    assert_eq!(rt.state.scratchpad.edit.text, "CHECK_PURE_INJECT");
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

    // Long draft (> 2048 bytes) stages to a managed `.md` file and injects only its path.
    rt.state.open_scratchpad();
    rt.state.scratchpad.clear_attachments();
    let long_draft = format!("# Long Plan\n\n{}", "detail line\n".repeat(260));
    rt.state.scratchpad.edit = rune::TextEdit::new(&long_draft);
    assert!(rt.state.scratchpad.effective_as_file());
    rt.frame(0.2);
    rt.frame(0.4);
    press_button(&mut rt, "scratchpad-inject");
    rt.frame(0.3);
    assert!(!rt.state.tools_open);
    assert_eq!(rt.state.scratchpad.edit.text, long_draft);
    assert!(
        wait(&mut rt, |s| screen(s).contains("scratchpad.md")),
        "expected staged .md path in terminal:\n{}",
        screen(&rt.state)
    );
}

#[cfg(unix)]
#[test]
fn scratchpad_setup_agent_and_live_daemon_note_delivery_with_image() {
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

    // Selecting Scratchpad marks active note read and fetches the bundled image.
    rt.state.select_drawer_tab(DrawerTab::Scratchpad);
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.unread(), 0);
    assert!(
        wait(&mut rt, |s| s
            .scratchpad
            .resolve_image("./fig.png")
            .is_some()),
        "bundled image was not fetched and decoded for note {}",
        posted.id
    );

    // Setup Agent card injects onboarding prompt cleanly without auto-submitting Enter.
    press_button(&mut rt, "scratchpad-setup-toggle");
    rt.frame(0.2);
    assert!(rt.find("scratchpad-setup-inject").is_some());
    press_button(&mut rt, "scratchpad-setup-inject");
    rt.frame(0.3);
    assert!(!rt.state.tools_open);
    assert!(
        wait(&mut rt, |s| screen(s).contains("RETTY_SKILL")),
        "expected setup prompt pasted into terminal:\n{}",
        screen(&rt.state)
    );

    let _ = retty_daemon::Client::connect(&sock).and_then(|mut c| c.shutdown(true));
    let _ = server.join();
}
