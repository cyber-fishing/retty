use super::*;

#[cfg(unix)]
#[test]
fn terminal_links_open_on_click_but_not_selection_or_cancel() {
    use rune::{Mods, PhysicalInput};

    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let url = "https://example.org/lab?token=a%2Fb#section";
    let line = format!("地址 ({url})。");
    type_text(&mut rt, &format!("echo '{line}'"));
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| row_of(s, &line).is_some()));
    let row = row_of(&rt.state, &line).unwrap();
    let (x, y) = cell_point(&rt, row, 6);
    let (end, _) = cell_point(&rt, row, 6 + url.len() as u16);

    rt.pointer_down(x, y);
    rt.frame(10.0);
    assert!(rt.take_url_requests().is_empty());
    rt.pointer_up(x, y);
    rt.frame(10.1);
    assert_eq!(rt.take_url_requests(), [url]);

    rt.pointer_down(end, y); // Closing parenthesis.
    rt.pointer_up(end, y);
    rt.pointer_down(x, y);
    rt.pointer_move(end, y);
    rt.pointer_up(end, y);
    rt.frame(11.0);
    assert!(rt.take_url_requests().is_empty());
    assert_eq!(rt.state.selected_text().unwrap(), format!("{url})"));

    rt.pointer_down(x, y);
    rt.cancel_pointer();
    rt.frame(12.0);
    assert!(rt.take_url_requests().is_empty());

    rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(13.0);
    assert!(rt.take_url_requests().is_empty());

    let shortcut = if cfg!(target_os = "macos") {
        Mods::CMD
    } else {
        Mods::CTRL
    };
    rt.physical_input(PhysicalInput::Modifiers(shortcut));
    rt.pointer_down(end - rt.state.cell_width, y);
    rt.pointer_up(end - rt.state.cell_width, y);
    rt.frame(14.0);
    assert_eq!(rt.take_url_requests(), [url]);
}

#[cfg(unix)]
#[test]
fn mouse_reporting_keeps_plain_clicks_and_shortcut_opens_the_link() {
    use rune::{Mods, PhysicalInput};

    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let url = "http://localhost:8888/lab?token=abc#x";
    type_text(
        &mut rt,
        &format!("printf '\\033[?1000h\\033[?1006h%s\\n' '{url}'"),
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| row_of(s, url).is_some()));
    let row = row_of(&rt.state, url).unwrap();
    let (x, y) = cell_point(&rt, row, 0);
    rt.pointer_down(x, y);
    rt.frame(10.0);
    assert_eq!(rt.state.mouse_report, Some((0, 0)));
    rt.pointer_up(x, y);
    rt.frame(10.1);
    assert!(rt.state.mouse_report.is_none());
    assert!(rt.take_url_requests().is_empty());

    let (x, y) = cell_point(&rt, row, 8);
    rt.physical_input(PhysicalInput::Modifiers(Mods::CMD));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(11.0);
    assert_eq!(rt.take_url_requests(), [url]);
}

#[cfg(unix)]
#[test]
fn no_button_motion_stays_out_of_press_and_button_motion_modes() {
    use vt100::MouseProtocolMode;

    for (mode, expected, drag_reports) in [
        (1000, MouseProtocolMode::PressRelease, false),
        (1002, MouseProtocolMode::ButtonMotion, true),
    ] {
        let mut rt = runtime(state_with_terminal());
        rt.frame(0.0);
        rt.state
            .focused_session()
            .unwrap()
            .send(format!("printf '\\033[?{mode}h\\033[?1006h'\r"));
        assert!(wait(&mut rt, |s| {
            s.focused_session().is_some_and(|session| {
                session.screen().mouse_protocol_mode() == expected
                    && session.screen().mouse_protocol_encoding()
                        == vt100::MouseProtocolEncoding::Sgr
            })
        }));

        let (x, y) = cell_point(&rt, 2, 3);
        let before = rt.state.focused_session().unwrap().input_version();
        rt.pointer_move(x, y);
        rt.frame(1.0);
        assert_eq!(
            rt.state.focused_session().unwrap().input_version(),
            before,
            "DECSET {mode} must not report no-button motion"
        );
        assert!(rt.state.mouse_hover.is_none());

        rt.pointer_down(x, y);
        rt.frame(1.1);
        let pressed = rt.state.focused_session().unwrap().input_version();
        assert_ne!(pressed, before, "DECSET {mode} lost a mouse press");
        let (drag_x, _) = cell_point(&rt, 2, 5);
        rt.pointer_move(drag_x, y);
        rt.frame(1.2);
        let dragged = rt.state.focused_session().unwrap().input_version();
        if drag_reports {
            assert_ne!(dragged, pressed, "DECSET {mode} lost a mouse drag");
        } else {
            assert_eq!(dragged, pressed, "DECSET {mode} reported a drag");
        }
        rt.pointer_up(drag_x, y);
        rt.frame(1.3);
        assert_ne!(
            rt.state.focused_session().unwrap().input_version(),
            dragged,
            "DECSET {mode} lost a mouse release"
        );
        assert!(rt.state.mouse_report.is_none());
    }
}

#[cfg(unix)]
#[test]
fn any_motion_hover_deduplicates_cells_and_preserves_shift_and_links() {
    use rune::{Mods, PhysicalInput};

    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let id = rt.state.focused_id().unwrap();
    let url = "https://example.org/hover";
    type_text(
        &mut rt,
        &format!("printf '\\033[?1003h\\033[?1006h%s\\n' '{url}'"),
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| row_of(s, url).is_some()));
    let link_row = row_of(&rt.state, url).unwrap();

    let (x, y) = cell_point(&rt, 0, 0);
    let before = rt.state.focused_session().unwrap().input_version();
    rt.pointer_move(x, y);
    rt.frame(2.0);
    let mut last_report = rt.state.focused_session().unwrap().input_version();
    assert_ne!(last_report, before);
    assert_eq!(rt.state.mouse_hover, Some((id, 0, 0)));

    // Pixel motion in the same cell must not flood the program with duplicates.
    rt.pointer_move(
        x + rt.state.cell_width * 0.1,
        y + rt.state.line_height() * 0.1,
    );
    rt.frame(2.1);
    assert_eq!(
        rt.state.focused_session().unwrap().input_version(),
        last_report
    );

    // Leaving and re-entering the cell is a new hover, not a duplicate pixel move.
    rt.pointer_leave();
    rt.frame(2.2);
    assert!(rt.state.mouse_hover.is_none());
    rt.pointer_move(x, y);
    rt.frame(2.3);
    let current = rt.state.focused_session().unwrap().input_version();
    assert_ne!(current, last_report);
    last_report = current;

    let (modified_x, _) = cell_point(&rt, 0, 1);
    rt.physical_input(PhysicalInput::Modifiers(Mods::ALT | Mods::CTRL));
    rt.pointer_move(modified_x, y);
    rt.frame(2.4);
    let current = rt.state.focused_session().unwrap().input_version();
    assert_ne!(current, last_report);
    last_report = current;
    assert_eq!(rt.state.mouse_hover, Some((id, 0, 1)));

    let (shift_x, _) = cell_point(&rt, 0, 2);
    rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
    rt.pointer_move(shift_x, y);
    rt.frame(2.5);
    assert_eq!(
        rt.state.focused_session().unwrap().input_version(),
        last_report,
        "Shift retains terminal mouse selection instead of reporting motion"
    );

    let (link_x, link_y) = cell_point(&rt, link_row, 6);
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    rt.pointer_move(link_x, link_y);
    rt.frame(2.6);
    let current = rt.state.focused_session().unwrap().input_version();
    assert_ne!(current, last_report);
    last_report = current;

    rt.physical_input(PhysicalInput::Modifiers(Mods::SHIFT));
    rt.pointer_down(link_x, link_y);
    rt.pointer_up(link_x, link_y);
    rt.frame(2.7);
    assert_eq!(
        rt.state.focused_session().unwrap().input_version(),
        last_report
    );
    assert!(rt.take_url_requests().is_empty());

    // Let the Shift-click leave Rune's multi-click window before opening the link.
    rt.frame(5.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::CMD));
    rt.pointer_down(link_x, link_y);
    rt.pointer_up(link_x, link_y);
    rt.frame(5.1);
    assert_eq!(
        rt.state.focused_session().unwrap().input_version(),
        last_report,
        "the link shortcut must not also send mouse clicks to the program"
    );
    assert_eq!(rt.take_url_requests(), [url]);
}

#[cfg(unix)]
#[test]
fn clicking_terminal_then_typing_runs_a_shell_command() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    let (x, y) = runtime
        .find(app::PRIMARY_PANE)
        .expect("terminal pane is laid out");
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    type_text(&mut runtime, "echo RETTY_$((40+2))");
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut runtime, |state| has_result_line(
            &screen(state),
            "RETTY_42"
        )),
        "keyboard input did not run in the shell:\n{}",
        screen(&runtime.state)
    );
}

#[cfg(unix)]
#[test]
fn backspace_ctrl_c_and_ime_commit_reach_the_shell() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    // A typo fixed with backspace.
    type_text(&mut runtime, "echo AB_$((1+1))x");
    runtime.key(KeyEvent::from(Key::Backspace));
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut runtime, |state| has_result_line(
            &screen(state),
            "AB_2"
        )),
        "backspace failed:\n{}",
        screen(&runtime.state)
    );
    // Ctrl+C abandons the current line.
    type_text(&mut runtime, "echo NOPE_$((1+1))");
    runtime.key(KeyEvent {
        key: Key::Text("c".into()),
        mods: rune::Mods::CTRL,
    });
    type_text(&mut runtime, "echo AFTER_$((2+2))");
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut runtime, |state| has_result_line(
            &screen(state),
            "AFTER_4"
        )),
        "Ctrl+C failed:\n{}",
        screen(&runtime.state)
    );
    assert!(!has_result_line(&screen(&runtime.state), "NOPE_2"));
    // Text composed by an input method arrives through on_ime.
    type_text(&mut runtime, "printf '%s\\n' ");
    runtime.ime(rune::Ime::Preedit("zhong".into(), None, Vec::new()));
    runtime.frame(10.0);
    assert_eq!(runtime.state.preedit, "zhong");
    runtime.ime(rune::Ime::Commit("中文".into()));
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut runtime, |state| has_result_line(
            &screen(state),
            "中文"
        )),
        "IME commit failed:\n{}",
        screen(&runtime.state)
    );
    assert!(runtime.state.preedit.is_empty());
}

#[cfg(unix)]
#[test]
fn mouse_selection_copies_and_wheel_scrolls_history() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    print_lines(&mut runtime, 120);
    // Drag across one output line selects it.
    let row = row_of(&runtime.state, "L118").expect("line on screen");
    let (x0, y0) = cell_point(&runtime, row, 0);
    let (x1, y1) = cell_point(&runtime, row, 3);
    runtime.pointer_down(x0, y0);
    runtime.pointer_move(x1, y1);
    runtime.pointer_up(x1, y1);
    runtime.frame(10.0);
    assert_eq!(runtime.state.selected_text().as_deref(), Some("L118"));
    // Double-click selects the word.
    let (x, y) = cell_point(&runtime, row, 1);
    for _ in 0..2 {
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
    }
    runtime.frame(10.1);
    assert_eq!(runtime.state.selected_text().as_deref(), Some("L118"));
    let first = runtime.state.focused_id().unwrap();
    runtime.state.add_terminal();
    runtime.frame(0.1);
    assert!(runtime.state.selected_text().is_none());
    runtime.state.activate_terminal(first);
    runtime.frame(0.1);
    assert_eq!(runtime.state.selected_text().as_deref(), Some("L118"));
    // Typing clears the selection.
    type_text(&mut runtime, "x");
    runtime.frame(10.15);
    assert!(runtime.state.selections.is_empty());
    runtime.key(KeyEvent::from(Key::Backspace));

    // The wheel scrolls back through history and forward again.
    let (cx, cy) = runtime.find(app::PRIMARY_PANE).unwrap();
    runtime.wheel_event(rune::WheelEvent::new(0.0, 200.0).at(cx, cy));
    runtime.frame(10.2);
    let offset = runtime.state.focused_session().unwrap().scroll_offset();
    assert!(offset >= 5, "wheel did not scroll: {offset}");
    assert!(runtime.find("scroll-bottom-0").is_some());
    // A selection made in history copies history text.
    runtime.state.select_all();
    let text = runtime.state.selected_text().unwrap();
    assert!(
        text.lines().count() > 10 && !text.contains("L119"),
        "{text}"
    );
    runtime.wheel_event(rune::WheelEvent::new(0.0, -10_000.0).at(cx, cy));
    runtime.frame(10.3);
    assert_eq!(runtime.state.focused_session().unwrap().scroll_offset(), 0);
    // ⌥⌘C copies recent output including history.
    let recent = runtime.state.recent_output(130).unwrap();
    assert!(recent.lines().any(|line| line == "L0") && recent.contains("L119"));
}

#[cfg(unix)]
#[test]
fn find_bar_searches_history_and_scrolls_to_matches() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    print_lines(&mut runtime, 150);
    runtime.key(KeyEvent::from(Key::Command('f')));
    runtime.frame(1.0);
    assert!(runtime.find(interact::SEARCH_FIELD).is_some());
    type_text(&mut runtime, "L7");
    runtime.key(KeyEvent::from(Key::Enter));
    runtime.frame(1.1);
    let search = runtime.state.search.as_ref().unwrap();
    // L7 and L70..L79.
    assert_eq!(search.matches.len(), 11, "{:?}", search.matches);
    assert_eq!(search.current, Some(10));
    let session = runtime.state.focused_session().unwrap();
    assert!(
        session.scroll_offset() > 0,
        "the newest match (L79) is in history"
    );
    assert!(session.contents().contains("L79"));
    // Older matches go further back; the field keeps focus for more Enters.
    for _ in 0..10 {
        runtime.key(KeyEvent::from(Key::Enter));
    }
    runtime.frame(1.2);
    assert_eq!(runtime.state.search.as_ref().unwrap().current, Some(0));
    let session = runtime.state.focused_session().unwrap();
    assert!(has_result_line(&session.contents(), "L7"));
    runtime.key(KeyEvent::from(Key::Escape));
    runtime.frame(1.3);
    assert!(runtime.state.search.is_none());
    assert_eq!(runtime.state.focused_session().unwrap().scroll_offset(), 0);
}

#[cfg(unix)]
#[test]
fn high_output_flood_does_not_starve_frames_or_ctrl_c() {
    let mut window = runtime(state_with_terminal());
    window.frame(0.0);
    type_text(&mut window, "yes 'RETTY_FLOOD_LINE_0123456789'");
    window.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut window, |s| screen(s).contains("RETTY_FLOOD_LINE")),
        "flood output did not appear"
    );
    // A few frames under continuous flood finish quickly and remain responsive to Ctrl+C.
    let start = std::time::Instant::now();
    for _ in 0..5 {
        window.frame(1.0 / 60.0);
    }
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "frames stalled under flood: {:?}",
        start.elapsed()
    );
    window.key(KeyEvent {
        key: Key::Text("c".into()),
        mods: rune::Mods::CTRL,
    });
    // Drain a bit so Ctrl+C reaches the shell and stops `yes`.
    for _ in 0..30 {
        thread::sleep(Duration::from_millis(10));
        window.frame(1.0 / 60.0);
    }
    type_text(&mut window, "echo FLOOD_STOPPED_$((5+5))");
    window.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut window, |s| has_result_line(
            &screen(s),
            "FLOOD_STOPPED_10"
        )),
        "Ctrl+C did not interrupt flood:\n{}",
        screen(&window.state)
    );
}

#[test]
fn switch_tabs_closes_search_and_restores_input() {
    let mut rt = runtime(state_with_terminal());
    let first = rt.state.focused_id().unwrap();
    rt.frame(0.0);
    rt.state.add_terminal();
    rt.frame(0.4);
    press_button(&mut rt, "find");
    rt.frame(0.4);
    assert!(rt.state.search.is_some());
    press_button(&mut rt, &format!("terminal-tab-{first}"));
    rt.frame(0.4);
    rt.frame(0.2);
    assert_eq!(rt.state.focused_id(), Some(first));
    assert!(rt.state.search.is_none());
    type_text(&mut rt, "echo OK_$((4+3))");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "OK_7")));
}

#[test]
fn multiline_paste_is_held_until_confirmed_and_never_crosses_tabs() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    // Layout handlers apply their measurements on the next frame.
    rt.frame(0.05);
    rt.frame(0.05);
    let original = rt.state.grid[0];
    rt.paste("echo CANCELLED_$((6*7))\n");
    rt.frame(0.1);
    rt.frame(0.1);
    assert!(rt.find("paste-confirm").is_some());
    assert_eq!(
        rt.state.grid[0], original,
        "a paste prompt cannot resize the PTY"
    );
    let (status, _) = rt.presented("status-bar").unwrap();
    assert!(
        status[1] + status[3] <= 801.0,
        "status bar pushed outside the window: {status:?}"
    );
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.1);
    assert!(rt.state.pending_paste.is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.1);
    assert!(rt.state.pending_paste.is_none());
    rt.frame(0.5);
    assert_eq!(rt.state.grid[0], original);
    rt.paste("echo RUN_$((7+8))\r\necho DONE_$((7+9))\n");
    rt.frame(0.2);
    assert_eq!(
        rt.state.pending_paste.as_ref().unwrap().preview,
        ["echo RUN_$((7+8))", "echo DONE_$((7+9))"]
    );
    press_button(&mut rt, "paste-confirm");
    assert!(
        wait(&mut rt, |s| screen(s).contains("DONE_16")),
        "pending={}, screen={}",
        rt.state.pending_paste.is_some(),
        screen(&rt.state)
    );
    assert!(has_result_line(&screen(&rt.state), "RUN_15"));
    assert!(!screen(&rt.state).contains("CANCELLED_42"));
    rt.paste("echo SHORTCUT_$((10+11))\n");
    rt.frame(0.1);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods {
            cmd: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        },
    });
    assert!(wait(&mut rt, |s| has_result_line(
        &screen(s),
        "SHORTCUT_21"
    )));
    rt.paste("echo LOST_$((3+3))\n");
    rt.frame(0.1);
    let previous = rt.state.focused_id().unwrap();
    rt.state.add_terminal();
    rt.state.paste_for(previous, "echo DELAYED_$((2*9))\n");
    rt.frame(0.1);
    assert!(rt.state.pending_paste.is_none());
    rt.state.config.confirm_paste = false;
    rt.paste("echo RUN_$((7+10))\n");
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "RUN_17")));
    assert!(!screen(&rt.state).contains("LOST_6"));
    assert!(!screen(&rt.state).contains("DELAYED_18"));
}

#[test]
fn arrow_shortcuts_move_focus_and_resize_without_changing_the_tab_order() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.state.open_right();
    rt.frame(0.2);
    rt.frame(0.2);
    let view = rt.state.active_view();
    let mut mods = rune::Mods {
        cmd: true,
        shift: true,
        ctrl: cfg!(target_os = "linux"),
        ..Default::default()
    };
    rt.key(KeyEvent {
        key: Key::Left,
        mods,
    });
    rt.frame(0.1);
    assert_eq!(rt.state.focused_id(), Some(view.tabs[0]));
    rt.key(KeyEvent {
        key: Key::Right,
        mods,
    });
    rt.frame(0.1);
    assert_eq!(rt.state.focused_id(), Some(view.tabs[1]));
    mods.alt = true;
    rt.key(KeyEvent {
        key: Key::Left,
        mods,
    });
    rt.frame(0.1);
    assert_eq!(
        rt.state
            .active_group()
            .unwrap()
            .sizes
            .weight(split::Axis::Columns, 0),
        900
    );
    assert_eq!(rt.state.active_view().tabs, view.tabs);
    type_text(&mut rt, "echo WHICH_$((6+4))");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "WHICH_10")));
    assert!(
        !rt.state
            .session(view.tabs[0])
            .unwrap()
            .contents()
            .contains("WHICH_10")
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_shift_shortcut_opens_tab_and_ctrl_alone_reaches_pty() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let mut mods = rune::Mods {
        ctrl: true,
        cmd: true,
        ..Default::default()
    };
    rt.key(KeyEvent {
        key: Key::Command('d'),
        mods,
    });
    assert!(wait(&mut rt, |s| !s.focused_session().unwrap().alive()));
    assert_eq!(rt.state.sessions.len(), 1);
    mods.shift = true;
    rt.key(KeyEvent {
        key: Key::Command('t'),
        mods,
    });
    rt.frame(1.0);
    assert_eq!(rt.state.sessions.len(), 2);
}

#[cfg(unix)]
#[test]
fn typing_during_upload_defers_the_path_for_explicit_insertion() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.);
    let s = rt.state.focused_session().unwrap();
    let original = (s.id, s.input_version());
    type_text(&mut rt, "echo typed_");
    rt.frame(0.06);
    assert_ne!(
        rt.state.focused_session().unwrap().input_version(),
        original.1
    );
    rt.state
        .paste_tx
        .send((original.0, original.1, Ok("saved_path".into())))
        .unwrap();
    rt.frame(0.1);
    rt.frame(0.4);
    assert!(rt.find("insert-path").is_some());
    assert!(!screen(&rt.state).contains("saved_path"));
    press_button(&mut rt, "insert-path");
    rt.frame(0.5);
    rt.key(Key::Enter.into());
    assert!(wait(&mut rt, |s| has_result_line(
        &screen(s),
        "typed_saved_path"
    )));
    assert!(rt.find("insert-path").is_none());
}

#[cfg(unix)]
#[test]
fn osc8_login_opens_the_full_target_on_each_hard_line_and_the_label() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let url = format!(
        "https://example.org/authorize?redirect_uri=https%3A%2F%2Fexample.org%2Fcallback&state={}",
        "abcdef".repeat(30)
    );
    let chunks = url
        .as_bytes()
        .chunks(72)
        .map(|s| std::str::from_utf8(s).unwrap())
        .collect::<Vec<_>>();
    let label = "→ Click here to authenticate";
    let mut output = String::from("\x1b[?1049h\x1b[H\x1b[2J");
    for text in chunks.iter().copied().chain([label]) {
        output.push_str(&format!(
            " \x1b[34;4m\x1b]8;id=sign-in;{url}\x07{text}\x1b[m\x1b]8;;\x07\r\n"
        ));
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("login");
    std::fs::write(&file, output).unwrap();
    rt.state
        .focused_session()
        .unwrap()
        .send(format!("cat '{}'; sleep 5\r", file.display()));
    assert!(wait(&mut rt, |s| row_of(s, label).is_some()));
    for row in 0..=chunks.len() as u16 {
        let (x, y) = cell_point(&rt, row, 5);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(20.0 + f64::from(row));
        assert_eq!(rt.take_url_requests(), std::slice::from_ref(&url));
    }
    let (x, y) = cell_point(&rt, chunks.len() as u16, 0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(30.);
    assert!(rt.take_url_requests().is_empty());
}

#[test]
fn copy_soft_wrapped_url_preserves_the_next_hard_break() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let session = rt.state.focused_session().unwrap();
    let url = format!(
        "https://example.org/{}",
        "a".repeat(420.max(usize::from(session.size().1)))
    );
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("output");
    std::fs::write(&file, format!("\x1b[2J\x1b[H{url}\r\nnextline")).unwrap();
    session.send(format!("cat '{}'; sleep 10\r", file.display()));
    assert!(
        wait(&mut rt, |s| row_of(s, "nextline").is_some()),
        "{}",
        screen(&rt.state)
    );
    assert!(rt.state.focused_session().unwrap().screen().row_wrapped(0));
    rt.state.select_all();
    let expected = format!("{url}\nnextline");
    assert!(rt.state.selected_text().unwrap().starts_with(&expected));
    assert_eq!(rt.state.recent_output(2).unwrap(), expected);
}
