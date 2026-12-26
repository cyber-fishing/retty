use super::*;
use crate::scratchpad::{ArtifactViewMode, CanvasLayout};

#[test]
fn canvas_toggle_button_dock_full_and_close_flow() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let tab_id = rt.state.focused_id().unwrap();

    // Always available in tab bar without any Settings opt-in.
    assert!(rt.find("toggle-canvas").is_some());
    assert!(rt.find("tab-scratchpad-dock").is_none());
    assert!(rt.find("tab-scratchpad-layer").is_none());

    // Clicking toggle-canvas opens Docked split view by default.
    press_button(&mut rt, "toggle-canvas");
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.layout(tab_id), CanvasLayout::Docked);
    assert!(rt.find("tab-scratchpad-dock").is_some());
    assert!(rt.find("scratchpad-composer").is_some());

    // Expand to Full-pane overlay.
    press_button(&mut rt, "canvas-toggle-full");
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.layout(tab_id), CanvasLayout::Full);
    assert!(rt.find("tab-scratchpad-layer").is_some());

    // Shrink back to Docked.
    press_button(&mut rt, "canvas-toggle-full");
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.layout(tab_id), CanvasLayout::Docked);
    assert!(rt.find("tab-scratchpad-dock").is_some());

    // Close button returns to Closed.
    press_button(&mut rt, "canvas-close");
    rt.frame(0.2);
    assert_eq!(rt.state.scratchpad.layout(tab_id), CanvasLayout::Closed);
    assert!(rt.find("tab-scratchpad-dock").is_none());
    assert!(rt.find("tab-scratchpad-layer").is_none());

    // Keyboard shortcut opens Docked directly and toggles Closed.
    rt.update(|s, _| s.toggle_scratchpad());
    rt.frame(0.1);
    assert_eq!(rt.state.scratchpad.layout(tab_id), CanvasLayout::Docked);
    rt.update(|s, _| s.toggle_scratchpad());
    rt.frame(0.1);
    assert_eq!(rt.state.scratchpad.layout(tab_id), CanvasLayout::Closed);
}

#[test]
fn canvas_read_quote_and_source_diff_full_reset_flow() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let tab_id = rt.state.focused_id().unwrap();

    rt.update(|s, _| {
        s.scratchpad.push_artifact(
            tab_id,
            "plan.md".into(),
            "# Plan\n\nFirst paragraph.\n\nSecond paragraph.".into(),
            None,
            true,
        );
    });
    rt.frame(0.2);
    assert!(rt.find("canvas-block-0").is_some());
    assert!(rt.find("canvas-block-1").is_some());
    assert!(rt.find("canvas-quote-1").is_some());

    // Quote block #1 directly into Composer.
    press_button(&mut rt, "canvas-quote-1");
    rt.frame(0.1);
    assert_eq!(
        rt.state.scratchpad.canvas(tab_id).composer.edit.text,
        "> First paragraph.\n\n"
    );

    // Switch to Source mode, edit, send diff, send full, and reset.
    rt.update(|s, _| {
        s.scratchpad.set_view_mode(tab_id, ArtifactViewMode::Source);
    });
    rt.frame(0.2);
    assert!(rt.find("canvas-source-editor").is_some());
    assert!(rt.find("canvas-source-reset").is_none());

    rt.update(|s, _| {
        s.scratchpad
            .active_source_mut(tab_id)
            .unwrap()
            .replace_text_recorded("# Plan\n\nUpdated paragraph.\n\nSecond paragraph.");
    });
    rt.frame(0.2);
    assert!(rt.find("canvas-source-reset").is_some());
    let diff = rt
        .state
        .scratchpad
        .canvas(tab_id)
        .active()
        .unwrap()
        .unified_diff()
        .expect("diff generated");
    assert!(diff.contains("-First paragraph."));
    assert!(diff.contains("+Updated paragraph."));

    press_button(&mut rt, "canvas-source-reset");
    rt.frame(0.1);
    assert!(
        !rt.state
            .scratchpad
            .canvas(tab_id)
            .active()
            .unwrap()
            .is_modified()
    );
    assert!(rt.find("canvas-source-reset").is_none());
}

#[test]
fn canvas_selection_and_file_drop_behavior() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let tab_id = rt.state.focused_id().unwrap();

    rt.update(|s, _| s.open_text_in_canvas(tab_id, "selected terminal output".into()));
    rt.frame(0.2);
    assert!(rt.state.scratchpad_dock_visible());
    assert_eq!(
        rt.state
            .scratchpad
            .canvas(tab_id)
            .active()
            .unwrap()
            .original,
        "selected terminal output"
    );

    let dir = tempfile::tempdir().unwrap();
    let md_path = dir.path().join("notes.md");
    std::fs::write(&md_path, "# Dropped Note\n\nHello canvas.").unwrap();
    rt.update(|s, _| s.drop_scratchpad_files(vec![md_path]));
    rt.frame(0.2);
    assert_eq!(
        rt.state.scratchpad.canvas(tab_id).active().unwrap().title,
        "notes.md"
    );
    assert!(
        rt.state
            .scratchpad
            .canvas(tab_id)
            .composer
            .attachments
            .is_empty()
    );

    let png_path = dir.path().join("shot.png");
    std::fs::write(
        &png_path,
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15c\x89\x00\x00\x00\nIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82",
    )
    .unwrap();
    rt.update(|s, _| s.drop_scratchpad_files(vec![png_path]));
    rt.frame(0.2);
    assert_eq!(
        rt.state
            .scratchpad
            .canvas(tab_id)
            .composer
            .attachments
            .len(),
        1
    );
    assert!(rt.state.scratchpad.canvas(tab_id).composer.attachments[0].is_image);
}

#[cfg(unix)]
#[test]
fn composer_send_stays_docked_and_stale_submit_is_cancelled() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let tab_id = rt.state.focused_id().unwrap();

    rt.update(|s, _| {
        s.open_scratchpad();
        s.scratchpad.canvas_mut(tab_id).composer.edit = rune::TextEdit::new("echo hello");
        s.inject_scratchpad();
    });
    rt.frame(0.02);
    assert!(
        rt.state.scratchpad_dock_visible(),
        "Canvas must stay docked after send"
    );
    assert!(rt.state.scratchpad.canvas(tab_id).composer.is_empty());
    assert!(rt.state.has_pending_submits());

    // Simulate user typing into terminal before 60ms Enter fires -> version fence cancels stale Enter!
    rt.update(|s, _| {
        s.session(tab_id).unwrap().send(b"x");
        assert!(!s.tick_canvas_submits(s.last_clock + 1.0));
    });
    assert!(!rt.state.has_pending_submits());

    // Insert-only never schedules auto-submit.
    rt.update(|s, _| {
        s.scratchpad.canvas_mut(tab_id).composer.edit = rune::TextEdit::new("echo draft");
        s.inject_scratchpad_only();
    });
    assert!(!rt.state.has_pending_submits());
    assert!(rt.state.scratchpad_dock_visible());
}

#[cfg(unix)]
#[test]
fn daemon_note_delivery_auto_opens_focused_and_badges_background_with_lightbox() {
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
    let state = AppState::open(dir.path().to_path_buf(), || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(connect_sock.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err("daemon did not start".to_owned())
    });

    let mut rt = runtime(state);
    rt.frame(0.0);
    let t1 = rt.state.focused_id().unwrap();
    rt.update(|s, _| s.add_terminal());
    let t2 = rt.state.focused_id().unwrap();
    rt.state.activate_terminal(t1);
    rt.frame(0.2);

    let s1 = rt.state.session(t1).unwrap().daemon_id().unwrap();
    let s2 = rt.state.session(t2).unwrap().daemon_id().unwrap();

    let png_path = dir.path().join("plot.png");
    std::fs::write(
        &png_path,
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15c\x89\x00\x00\x00\nIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82",
    )
    .unwrap();
    let img_bytes = std::fs::read(&png_path).unwrap();
    let img_file = std::fs::File::open(&png_path).unwrap();
    let mut images = vec![(
        retty_daemon::NoteImageOffer {
            src: "plot.png".into(),
            name: "plot.png".into(),
            bytes: img_bytes.len() as u64,
        },
        img_file,
    )];

    // Push to focused session s1 -> auto-opens Docked Canvas and fetches bundled image.
    retty_daemon::Client::post_note(
        &sock,
        "Plot Review".into(),
        Some(s1),
        "![plot](plot.png)",
        &mut images,
    )
    .unwrap();
    assert!(wait(&mut rt, |s| {
        s.scratchpad.canvas(t1).active().is_some_and(|a| {
            a.title == "Plot Review" && s.scratchpad.resolve_artifact_image(a, "plot.png").is_some()
        })
    }));
    rt.frame(0.2);
    assert!(rt.state.scratchpad_dock_visible());
    assert!(rt.find("canvas-header").is_some());

    // Push to background session s2 -> increments unread badge without stealing focus.
    retty_daemon::Client::post_note(
        &sock,
        "Bg Update".into(),
        Some(s2),
        "Background summary.",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| s.scratchpad.unread(t2) == 1));
    rt.frame(0.2);
    assert!(rt.find(&format!("tab-scratchpad-unread-{t2}")).is_some());
    assert_eq!(rt.state.focused_id(), Some(t1));

    // Lightbox opens and closes cleanly via Escape.
    let img = rt.state.scratchpad.test_rgba_image(4, 4, vec![255; 64]);
    rt.update(|s, _| s.scratchpad.open_zoom("plot.png", "plot", img));
    rt.frame(0.2);
    assert!(rt.find("image-preview").is_some());
    rt.update(|s, _| s.back());
    rt.frame(0.2);
    assert!(rt.find("image-preview").is_none());

    if let Ok(mut client) = retty_daemon::Client::connect(&sock) {
        let _ = client.shutdown(true);
    }
    let _ = server.join();
}
