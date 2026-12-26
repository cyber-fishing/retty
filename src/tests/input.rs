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

    rt.pointer_move(x, y);
    rt.frame(9.9);
    assert!(rt.find("link-feedback-0").is_some());
    assert_eq!(
        rt.state.link_hover.as_ref().unwrap().cols,
        6..6 + url.len() as u16
    );
    assert_eq!(rt.state.link_preview(), Some("example.org"));
    assert_eq!(
        rt.elements()
            .iter()
            .find(|element| element.key.as_deref() == Some("link-preview"))
            .and_then(|element| element.text.as_deref()),
        Some("example.org")
    );
    rt.pointer_down(x, y);
    rt.frame(10.0);
    assert!(rt.take_url_requests().is_empty());
    rt.pointer_up(x, y);
    rt.frame(10.1);
    assert_eq!(rt.take_url_requests(), [url]);

    assert!(rt.state.link_hover.as_ref().unwrap().flash_until.is_some());
    rt.frame(10.6);
    assert!(rt.state.link_hover.as_ref().unwrap().flash_until.is_none());
    rt.pointer_move(end, y);
    rt.frame(10.7);
    assert!(rt.find("link-feedback-0").is_none());
    assert!(rt.find("link-preview").is_none());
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
    rt.physical_input(PhysicalInput::Modifiers(shortcut | Mods::SHIFT));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(13.5);
    assert!(
        rt.take_url_requests().is_empty(),
        "Shift must retain selection"
    );

    rt.physical_input(PhysicalInput::Modifiers(shortcut));
    rt.pointer_down(end - rt.state.cell_width, y);
    rt.pointer_up(end - rt.state.cell_width, y);
    rt.frame(14.0);
    assert_eq!(rt.take_url_requests(), [url]);
}

#[cfg(unix)]
#[test]
fn redacted_link_preview_is_cleared_by_tab_switches_and_leave() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let first = rt.state.focused_id().unwrap();
    let url = "https://user:secret@ExAmPle.Org:8443/authorize?token=very-secret#fragment";
    let line = format!("open {url}");
    type_text(&mut rt, &format!("echo '{line}'"));
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| row_of(s, &line).is_some()));
    let row = row_of(&rt.state, &line).unwrap();
    let (x, y) = cell_point(&rt, row, 8);
    rt.pointer_move(x, y);
    rt.frame(1.0);
    assert_eq!(rt.state.link_preview(), Some("example.org:8443"));
    let preview = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("link-preview"))
        .and_then(|element| element.text)
        .unwrap();
    for secret in ["user", "secret", "authorize", "token", "fragment"] {
        assert!(
            !preview.contains(secret),
            "preview leaked {secret}: {preview}"
        );
    }

    rt.state.add_terminal();
    rt.frame(2.0);
    assert!(rt.state.link_hover.is_none());
    assert!(rt.state.link_miss.is_none());
    assert!(rt.state.pressed_link.is_none());
    assert!(rt.find("link-preview").is_none());

    rt.state.activate_terminal(first);
    rt.frame(3.0);
    assert!(rt.state.link_hover.is_none());
    assert!(rt.find("link-preview").is_none());
    rt.pointer_move(x, y);
    rt.frame(4.0);
    assert_eq!(rt.state.link_preview(), Some("example.org:8443"));
    rt.pointer_leave();
    rt.frame(5.0);
    assert!(rt.state.link_hover.is_none());
    assert!(rt.find("link-preview").is_none());
}

#[test]
fn terminal_keyboard_focus_has_no_grid_ring_and_split_keeps_a_thin_marker() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Command('f')));
    rt.frame(1.0);
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(2.0);
    let primary = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(app::PRIMARY_PANE))
        .unwrap();
    assert!(primary.focusable && primary.focused);
    let rect = rt.presented(app::PRIMARY_PANE).unwrap().0;
    let full_grid_ring = rt.instances().iter().any(|instance| {
        instance.params[0] >= 2.0
            && instance.rect[0] < rect[0] - 1.0
            && instance.rect[1] < rect[1] - 1.0
            && instance.rect[2] > rect[2] + 1.0
            && instance.rect[3] > rect[3] + 1.0
            && (instance.rect[0] + instance.rect[2] * 0.5 - (rect[0] + rect[2] * 0.5)).abs() < 1.0
            && (instance.rect[1] + instance.rect[3] * 0.5 - (rect[1] + rect[3] * 0.5)).abs() < 1.0
    });
    assert!(
        !full_grid_ring,
        "terminal grid drew the default outer focus ring"
    );

    rt.state.open_right();
    rt.frame(3.0);
    rt.frame(3.1);
    let focused = rt.state.focused_id().unwrap();
    assert!(rt.find(&format!("pane-focus-{focused}")).is_some());
    let heading_key = format!("pane-heading-{focused}");
    let heading = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(heading_key.as_str()))
        .unwrap();
    assert!(
        heading.border_color.is_some(),
        "focused split has no thin heading rule"
    );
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
    use retty_vt::MouseProtocolMode;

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
                        == retty_vt::MouseProtocolEncoding::Sgr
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
fn ime_owns_candidate_keys_until_composition_is_cancelled() {
    let mut state = state_with_terminal();
    let id = state.focused_id().unwrap();
    state.ime(&rune::Ime::Preedit("zhong".into(), None, Vec::new()));
    let before = state.session(id).unwrap().input_version();
    for key in [
        Key::Enter,
        Key::Backspace,
        Key::Left,
        Key::Right,
        Key::Up,
        Key::Down,
        Key::Escape,
        Key::Text("2".into()),
    ] {
        assert!(state.pane_key(&KeyEvent::from(key), &mut rune::Tx::default()));
        assert_eq!(state.session(id).unwrap().input_version(), before);
    }

    // Escape's empty preedit ends composition. The next Return is a real
    // command submission, not a second candidate confirmation.
    state.ime(&rune::Ime::Preedit(String::new(), None, Vec::new()));
    assert!(state.preedit.is_empty());
    assert!(state.pane_key(&KeyEvent::from(Key::Enter), &mut rune::Tx::default()));
    assert_ne!(state.session(id).unwrap().input_version(), before);
}

#[cfg(unix)]
#[test]
fn ime_commit_cannot_cross_tabs_and_new_composition_still_works() {
    let mut state = state_with_terminal();
    let first = state.focused_id().unwrap();
    state.ime(&rune::Ime::Preedit("jiu".into(), None, Vec::new()));
    let first_before = state.session(first).unwrap().input_version();
    state.add_terminal();
    let second = state.focused_id().unwrap();
    let second_before = state.session(second).unwrap().input_version();

    // Rune can deliver the old OS composition after its caret has moved.
    state.ime(&rune::Ime::Commit("旧终端".into()));
    assert_eq!(state.session(first).unwrap().input_version(), first_before);
    assert_eq!(
        state.session(second).unwrap().input_version(),
        second_before
    );
    assert!(state.preedit.is_empty());

    state.ime(&rune::Ime::Preedit("xin".into(), None, Vec::new()));
    state.ime(&rune::Ime::Commit("新👩\u{200d}💻".into()));
    assert_eq!(state.session(first).unwrap().input_version(), first_before);
    assert_ne!(
        state.session(second).unwrap().input_version(),
        second_before
    );

    // The emoji picker can commit without marked text first.
    let before = state.session(second).unwrap().input_version();
    state.ime(&rune::Ime::Commit("🇨🇳".into()));
    assert_ne!(state.session(second).unwrap().input_version(), before);
}

#[cfg(unix)]
#[test]
fn ime_anchor_uses_the_same_wide_cursor_cell_as_rendering() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    type_text(&mut rt, "printf '\\033[H你\\033[D'; sleep 2");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut rt, |state| {
            state.focused_session().is_some_and(|session| {
                session.screen().cursor_position() == (0, 1)
                    && session
                        .screen()
                        .cell(0, 1)
                        .is_some_and(|cell| cell.is_wide_continuation())
            })
        }),
        "cursor={:?}, cells={:?}, screen={:?}",
        rt.state
            .focused_session()
            .map(|s| s.screen().cursor_position()),
        rt.state
            .focused_session()
            .map(|s| terminal::row_cells(s.screen(), 0)),
        screen(&rt.state)
    );
    rt.frame(0.2);
    let (pane, _) = rt.presented(app::PRIMARY_PANE).unwrap();
    let (anchor, _) = rt.presented("ime-anchor-0").unwrap();
    assert!(
        (anchor[0] - pane[0]).abs() < 0.01,
        "candidate anchor={anchor:?}, pane={pane:?}"
    );
    assert!((anchor[1] - pane[1]).abs() < 0.01);

    rt.ime(rune::Ime::Preedit("中文".into(), Some((6, 6)), Vec::new()));
    rt.frame(0.3);
    let (anchor, _) = rt.presented("ime-anchor-0").unwrap();
    assert!((anchor[0] - pane[0] - 4.0 * rt.state.cell_width).abs() < 1.0);
    assert_eq!(rt.state.preedit, "中文");
}

#[cfg(unix)]
#[test]
fn cjk_wide_glyphs_stay_pinned_to_two_cells_in_headless_layout() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.frame(0.05);
    assert!(
        rt.state.wide_width.is_some(),
        "wide-probe-0 should measure CJK glyph advance"
    );
    let (wide_probe, _) = rt.presented("wide-probe-0").unwrap();
    assert!(wide_probe[2] > 0.0);

    // Changing font size via Cmd+= triggers wide-probe re-layout at the new size.
    let before_wide = rt.state.wide_width.unwrap();
    rt.key(KeyEvent::from(Key::Command('=')));
    rt.frame(0.1);
    rt.frame(0.15);
    assert!(
        rt.state.wide_width.unwrap() > before_wide,
        "wide_width should grow after zoom: before={before_wide}, after={:?}",
        rt.state.wide_width
    );

    // Typical JetBrainsMonoNL (0.60 em = 7.8pt) + PingFang SC / Noto Sans CJK (1.00 em = 13.0pt)
    // yields exact +2.6pt per CJK glyph so 20 CJK chars span 40.00 cells with zero cursor drift.
    rt.state.set_cell_width(7.8);
    rt.state.set_wide_width(13.0);
    assert!((rt.state.wide_letter_spacing() - 2.6).abs() < 0.001);

    // Strict 2:1 dual-width CJK fonts (e.g. Sarasa Mono) need zero extra spacing.
    rt.state.set_wide_width(15.6);
    assert_eq!(rt.state.wide_letter_spacing(), 0.0);
}

#[cfg(unix)]
#[test]
fn multiline_and_long_voice_dictation_wraps_in_place_and_recovers_cleanly() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    // Let the pane apply its measured font metrics before targeting the last row.
    rt.frame(0.1);
    rt.frame(0.1);
    type_text(
        &mut rt,
        "printf '\\033[?1000h\\033[?1006h\\033[?2004h\\033[999;3H'; sleep 10",
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |state| {
        state.focused_session().is_some_and(|session| {
            session.screen().bracketed_paste()
                && session.screen().cursor_position() == (session.size().0 - 1, 2)
        })
    }));
    rt.frame(0.2);
    let rows = rt.state.focused_session().unwrap().size().0;
    let id = rt.state.focused_id().unwrap();
    let before_click = rt.state.session(id).unwrap().input_version();
    let original = screen(&rt.state);
    let grid = rt.state.grid.clone();
    let dictation = "那其实我用这个词去试探其他位置的发音，这个我觉得就很不合理啊。\n那么假设你现在有一个音，它是黄色的，对吧，是橙色。";
    rt.ime(rune::Ime::Preedit(dictation.into(), None, Vec::new()));
    rt.frame(0.25);

    assert!(rt.presented("terminal-preedit-0").is_none());
    assert!(rt.find("preedit-commit-0").is_none());
    assert!(rt.presented("terminal-output-0").is_some());
    let output = {
        let session = rt.state.session(id).unwrap();
        let font = rune::TextStyle::new(rt.state.font_size(), 400.0)
            .mono()
            .lh(rt.state.line_height());
        let mut cache = crate::render::GridRenderCache::default();
        let rendered = crate::render::render_grid(
            session.screen(),
            &crate::render::Palette::default(),
            font,
            crate::render::Overlay {
                preedit: &rt.state.preedit,
                preedit_cursor: rt.state.preedit_cursor,
                ..Default::default()
            },
            &mut cache,
        );
        rendered
            .rows
            .iter()
            .map(|r| r.reading().0)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(output.ends_with(dictation), "{output:?}");
    assert_eq!(output.split('\n').count(), usize::from(rows));
    assert_eq!(rt.state.grid, grid);
    assert_eq!(screen(&rt.state), original);
    assert_eq!(rt.state.session(id).unwrap().input_version(), before_click);
    let (pane, _) = rt.presented(app::PRIMARY_PANE).unwrap();
    let (anchor, _) = rt.presented("ime-anchor-0").unwrap();
    let (caret, _) = rt.presented("preedit-caret-0").unwrap();
    let last_width = retty_vt::display_width(dictation.split_once('\n').unwrap().1);
    let x = pane[0] + last_width as f32 * rt.state.cell_width;
    let y = pane[1] + f32::from(rows - 1) * rt.state.line_height();
    for rect in [anchor, caret] {
        assert!(
            (rect[0] - x).abs() < 1.0 && (rect[1] - y).abs() < 1.0,
            "IME rect={rect:?}, expected ({x}, {y})"
        );
    }

    // The normal pane press finishes the native composition without a separate button.
    let (x, y) = cell_point(&rt, rows - 1, 1);
    rt.pointer_down(x, y);
    assert!(
        rt.state.mouse_report.is_none(),
        "composition click reached the application"
    );
    rt.pointer_up(x, y);
    rt.frame(0.28);
    assert!(rt.state.preedit.is_empty());
    assert_ne!(rt.state.session(id).unwrap().input_version(), before_click);
    assert!(rt.presented("preedit-caret-0").is_none());

    // Keyboard commit via Ctrl+J works even while Rune's AppComposition is active, arms a 1-frame
    // IME reset, and suppresses any delayed duplicate OS commit.
    rt.ime(rune::Ime::Preedit(dictation.into(), None, Vec::new()));
    rt.frame(0.32);
    let before_ctrl_j = rt.state.session(id).unwrap().input_version();
    rt.key(KeyEvent {
        key: Key::Text("j".into()),
        mods: rune::Mods {
            ctrl: true,
            ..rune::Mods::NONE
        },
    });
    rt.frame(0.34);
    assert!(rt.state.preedit.is_empty());
    assert!(rt.state.ime_reset_pending);
    assert!(rt.state.ime_reset_shown.get());
    assert!(rt.presented("terminal-preedit-0").is_none());
    assert_ne!(rt.state.session(id).unwrap().input_version(), before_ctrl_j);

    // A delayed OS commit after manual recovery must not double-send the text.
    let after_commit = rt.state.session(id).unwrap().input_version();
    rt.ime(rune::Ime::Commit(dictation.into()));
    rt.frame(0.36);
    assert_eq!(rt.state.session(id).unwrap().input_version(), after_commit);
    // Subsequent poll clears ime_reset_pending and restores ime_cursor.
    assert!(!rt.state.ime_reset_pending);

    // Keyboard discard via Ctrl+G cancels stuck long dictation without writing to PTY.
    let long_single = "这是一段很长的单行语音听写测试内容".repeat(4);
    rt.ime(rune::Ime::Preedit(long_single.clone(), None, Vec::new()));
    rt.frame(0.45);
    assert!(rt.presented("preedit-caret-0").is_some());
    let before_cancel = rt.state.session(id).unwrap().input_version();
    rt.key(KeyEvent {
        key: Key::Text("g".into()),
        mods: rune::Mods {
            ctrl: true,
            ..rune::Mods::NONE
        },
    });
    rt.frame(0.47);
    assert!(rt.state.preedit.is_empty());
    assert!(rt.state.ime_reset_pending);
    assert_eq!(rt.state.session(id).unwrap().input_version(), before_cancel);
    rt.ime(rune::Ime::Disabled);
    rt.frame(0.50);
    assert!(!rt.state.ime_reset_pending);

    // Direct pane_key multiline Enter / Escape fallback also works when AppComposition is idle.
    let mut direct = state_with_terminal();
    direct.config.confirm_paste = false;
    let did = direct.focused_id().unwrap();
    direct.ime(&rune::Ime::Preedit(
        "第一行\n第二行".into(),
        None,
        Vec::new(),
    ));
    let d_before = direct.session(did).unwrap().input_version();
    assert!(direct.pane_key(&KeyEvent::from(Key::Enter), &mut rune::Tx::default()));
    assert!(direct.preedit.is_empty());
    assert_ne!(direct.session(did).unwrap().input_version(), d_before);

    direct.ime(&rune::Ime::Preedit(
        "第一行\n第二行".into(),
        None,
        Vec::new(),
    ));
    let d_before_esc = direct.session(did).unwrap().input_version();
    assert!(direct.pane_key(&KeyEvent::from(Key::Escape), &mut rune::Tx::default()));
    assert!(direct.preedit.is_empty());
    assert_eq!(direct.session(did).unwrap().input_version(), d_before_esc);
}

#[cfg(unix)]
#[test]
fn preedit_click_cannot_open_a_link_hidden_under_the_draft() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let url = "https://example.org/covered";
    type_text(
        &mut rt,
        &format!("stty -echo; printf '\\033[H\\033[2K{url}\\033[H'; sleep 10"),
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| row_of(s, url) == Some(0)));
    let (x, y) = cell_point(&rt, 0, 2);
    rt.ime(rune::Ime::Preedit("预编辑".into(), None, Vec::new()));
    rt.frame(0.1);
    // AppKit may deliver the commit before mouseDown, in the same frame.
    rt.ime(rune::Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(rune::Ime::Commit("预编辑".into()));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.1);
    assert!(rt.take_url_requests().is_empty());
    assert!(rt.state.preedit.is_empty());

    // A new click outside the double-click interval still opens the visible link.
    rt.frame(1.0);
    let (x, y) = cell_point(&rt, 0, 12);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.1);
    assert_eq!(rt.take_url_requests(), [url]);
}

#[cfg(unix)]
#[test]
fn multiline_dictation_waits_for_confirmation_without_bracketed_paste() {
    let mut state = state_with_terminal();
    let id = state.focused_id().unwrap();
    let before = state.session(id).unwrap().input_version();
    let text = "第一段\r\n第二段";
    state.ime(&rune::Ime::Preedit("初稿".into(), None, Vec::new()));
    state.ime(&rune::Ime::Preedit(String::new(), None, Vec::new()));
    state.ime(&rune::Ime::Commit(text.into()));
    assert!(state.preedit.is_empty());
    let paste = state.pending_paste.as_ref().unwrap();
    assert_eq!(paste.id, id);
    assert_eq!(paste.preview, ["第一段", "第二段"]);
    assert_eq!(state.session(id).unwrap().input_version(), before);
    state.finish_paste(false);
    assert_eq!(state.session(id).unwrap().input_version(), before);

    // Manual recovery must go through the same check as an OS commit.
    state.ime(&rune::Ime::Preedit(text.into(), None, Vec::new()));
    assert!(state.commit_preedit(None));
    assert!(state.pending_paste.is_some());
    assert_eq!(state.session(id).unwrap().input_version(), before);
    state.finish_paste(true);
    let after = state.session(id).unwrap().input_version();
    assert_ne!(after, before);
    state.ime(&rune::Ime::Commit(text.into()));
    assert_eq!(state.session(id).unwrap().input_version(), after);
    assert!(state.pending_paste.is_none());
}

#[cfg(unix)]
#[test]
fn multiline_ime_commit_respects_bracketed_paste() {
    use sha2::{Digest, Sha256};

    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let first = "这是一段很长的语音听写。".repeat(64);
    let expected = format!("\x1b[200~{first}\n第二段定稿。\x1b[201~");
    let digest = format!("RAW={:x}", Sha256::digest(expected.as_bytes()));
    // Signal readiness only after raw mode is enabled. Check the entire PTY
    // payload without echoing a long transcript into a wrapping terminal.
    type_text(
        &mut rt,
        &format!(
            "python3 -c 'import hashlib,os,sys,termios,tty; old=termios.tcgetattr(0); tty.setraw(0); os.write(1,b\"\\033[?2004h\"); data=sys.stdin.buffer.read({}); termios.tcsetattr(0,termios.TCSADRAIN,old); print(\"RAW=\"+hashlib.sha256(data).hexdigest())'",
            expected.len()
        ),
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |state| {
        state
            .focused_session()
            .is_some_and(|session| session.screen().bracketed_paste())
    }));

    // AppKit clears marked text before delivering the revised final transcript.
    rt.ime(rune::Ime::Preedit(
        format!("{first}\n初稿"),
        None,
        Vec::new(),
    ));
    rt.frame(0.1);
    assert!(rt.presented("preedit-caret-0").is_some());
    rt.ime(rune::Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(rune::Ime::Commit(format!("{first}\r\n第二段定稿。")));
    rt.frame(0.1);
    assert!(rt.state.preedit.is_empty());
    assert!(rt.presented("terminal-preedit-0").is_none());
    assert!(rt.state.pending_paste.is_none());
    let after = rt.state.focused_session().unwrap().input_version();
    let (x, y) = cell_point(&rt, 1, 2);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.1);
    assert_eq!(rt.state.focused_session().unwrap().input_version(), after);
    assert!(
        wait(&mut rt, |state| screen(state).contains(&digest)),
        "incorrect bracketed paste bytes in multiline IME commit:\n{}",
        screen(&rt.state)
    );
}

#[cfg(unix)]
#[test]
fn wide_grapheme_selection_from_continuation_copies_the_whole_character() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    type_text(&mut rt, "printf 'A中B\\n'");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |state| row_of(state, "A中B").is_some()));
    let row = row_of(&rt.state, "A中B").unwrap();
    let (x0, y0) = cell_point(&rt, row, 2); // 中's continuation cell.
    let (x1, y1) = cell_point(&rt, row, 3);
    rt.pointer_down(x0, y0);
    rt.pointer_move(x1, y1);
    rt.pointer_up(x1, y1);
    rt.frame(10.0);
    assert_eq!(rt.state.selected_text().as_deref(), Some("中B"));

    // Reverse dragging onto the continuation has the same grapheme boundary.
    rt.pointer_down(x1, y1);
    rt.pointer_move(x0, y0);
    rt.pointer_up(x0, y0);
    rt.frame(10.1);
    assert_eq!(rt.state.selected_text().as_deref(), Some("中B"));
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
    runtime.wheel_event(rune::WheelEvent::new(0.0, -100_000.0).at(cx, cy));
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

#[cfg(unix)]
#[test]
fn history_viewport_is_stable_under_flood_and_can_return_to_live_output() {
    let mut window = runtime(state_with_terminal());
    window.frame(0.0);
    type_text(&mut window, "yes 'HISTORY_FLOOD_0123456789'");
    window.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut window, |s| {
        s.focused_session()
            .is_some_and(|t| screen(s).contains("HISTORY_FLOOD") && t.screen().scrollback_len() > 0)
    }));
    let (cx, cy) = window.find(app::PRIMARY_PANE).unwrap();
    window.wheel_event(rune::WheelEvent::new(0.0, 200.0).at(cx, cy));
    window.frame(1.0 / 60.0);
    let session = window.state.focused_session().unwrap();
    let offset = session.scroll_offset();
    let pinned = session.contents();
    assert!(offset > 0);
    for frame in 0..20 {
        thread::sleep(Duration::from_millis(2));
        window.frame(1.0 / 60.0);
        let session = window.state.focused_session().unwrap();
        assert_eq!(
            session.contents(),
            pinned,
            "history drifted on frame {frame}"
        );
        assert!(session.scroll_offset() >= offset);
    }
    window.wheel_event(rune::WheelEvent::new(0.0, -100_000.0).at(cx, cy));
    window.frame(1.0 / 60.0);
    let session = window.state.focused_session().unwrap();
    assert_eq!(session.scroll_offset(), 0);
    assert!(session.contents().contains("HISTORY_FLOOD"));
}

#[cfg(unix)]
#[test]
fn multi_tab_flood_meets_frame_budget_and_preserves_input_and_bounded_queues() {
    let mut window = runtime(state_with_terminal());
    window.frame(0.0);
    type_text(&mut window, "yes 'TAB_ONE_FLOOD_0123456789'");
    window.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut window, |s| screen(s).contains("TAB_ONE_FLOOD")));
    window.state.add_terminal();
    window.frame(1.0 / 60.0);
    type_text(&mut window, "yes 'TAB_TWO_FLOOD_0123456789'");
    window.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut window, |s| screen(s).contains("TAB_TWO_FLOOD")));
    window.state.add_terminal();
    window.frame(1.0 / 60.0);

    let mut frames = Vec::new();
    let mut peak_queue = 0usize;
    for _ in 0..60 {
        thread::sleep(Duration::from_millis(2));
        let start = std::time::Instant::now();
        window.frame(1.0 / 60.0);
        frames.push(start.elapsed());
        peak_queue = peak_queue.max(
            window
                .state
                .sessions
                .iter()
                .map(|session| session.queued_output_bytes())
                .sum(),
        );
    }
    frames.sort_unstable();
    let percentile = |p: usize| frames[(frames.len() - 1) * p / 100];
    let p50 = percentile(50);
    let p95 = percentile(95);
    let p99 = percentile(99);
    let longest = frames[frames.len() - 1];
    eprintln!(
        "multi-tab flood: frames=60 p50={p50:?} p95={p95:?} p99={p99:?} longest={longest:?} peak_queue={peak_queue}"
    );
    assert!(p95 < Duration::from_millis(50), "p95 frame budget: {p95:?}");
    assert!(
        p99 < Duration::from_millis(100),
        "p99 frame budget: {p99:?}"
    );
    assert!(
        longest < Duration::from_millis(250),
        "longest frame: {longest:?}"
    );
    assert!(
        peak_queue <= 3 * (1024 * 1024 + 16 * 1024),
        "unbounded queue: {peak_queue}"
    );

    type_text(&mut window, "echo MULTI_TAB_INPUT_$((20+22))");
    window.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut window, |s| has_result_line(
            &screen(s),
            "MULTI_TAB_INPUT_42"
        )),
        "input was starved by background output:\n{}",
        screen(&window.state)
    );
}

#[cfg(unix)]
fn performance_percentile(samples: &mut [Duration], percentile: usize) -> f64 {
    samples.sort_unstable();
    samples[(samples.len() * percentile).div_ceil(100) - 1].as_secs_f64() * 1000.0
}

#[cfg(unix)]
fn performance_rss() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .split_whitespace()
        .next()?
        .parse::<usize>()
        .ok()?;
    Some(kb * 1024)
}

#[cfg(unix)]
fn run_output_performance(mut window: rune::Runtime<AppState>, mode: &str) -> serde_json::Value {
    window.frame(0.0);
    assert!(
        wait(&mut window, |state| state
            .focused_session()
            .is_some_and(|s| s.alive())),
        "{} session did not start: {:?}",
        mode,
        window.state.notice
    );
    // A paced, continuous OSC 8 and wide-character stream keeps the computed
    // echo in the viewport long enough to observe a real rendered frame. The
    // separate multi-tab regression covers a completely saturated `yes` queue.
    type_text(
        &mut window,
        "while :; do printf '\\033]8;;https://example.invalid/perf\\033\\\\RETTY_FLOOD_链接_0123456789\\033]8;;\\033\\\\\\n'; sleep 0.002; done & p=$!; trap 'kill $p 2>/dev/null' EXIT; while read x; do printf 'RETTY_ECHO_%s\\n' \"$x\"; done",
    );
    window.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut window, |s| screen(s)
            .lines()
            .any(|line| line.trim() == "RETTY_FLOOD_链接_0123456789")),
        "producer did not start"
    );
    let samples = std::env::var("RETTY_PERF_SAMPLES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value >= 10)
        .unwrap_or(40);
    let started = std::time::Instant::now();
    let start_rss = performance_rss();
    let mut peak_rss = start_rss;
    let mut echo = Vec::with_capacity(samples);
    let mut frames = Vec::new();
    let mut peak_queue = 0usize;
    for sample in 0..samples {
        let marker = format!("RETTY_ECHO_PERF_{sample}");
        type_text(&mut window, &format!("PERF_{sample}"));
        let input_at = std::time::Instant::now();
        window.key(KeyEvent::from(Key::Enter));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            thread::sleep(Duration::from_millis(1));
            let frame_at = std::time::Instant::now();
            window.frame(1.0 / 60.0);
            frames.push(frame_at.elapsed());
            peak_queue = peak_queue.max(
                window
                    .state
                    .sessions
                    .iter()
                    .map(|session| session.queued_output_bytes())
                    .sum(),
            );
            peak_rss = peak_rss.max(performance_rss());
            if has_result_line(&screen(&window.state), &marker) {
                echo.push(input_at.elapsed());
                break;
            }
            assert!(std::time::Instant::now() < deadline, "missing {marker}");
        }
    }
    let elapsed = started.elapsed();
    let history_at = std::time::Instant::now();
    let focused = window.state.focused_id().unwrap();
    let history_rows = window.state.session_mut(focused).unwrap().all_lines().len();
    let history_query_ms = (mode == "direct").then(|| history_at.elapsed().as_secs_f64() * 1000.0);
    window.state.session_mut(focused).unwrap().terminate();
    let frame_count = frames.len();
    let longest_frame_ms = frames.iter().max().unwrap().as_secs_f64() * 1000.0;
    let input_p50_ms = performance_percentile(&mut echo, 50);
    let input_p95_ms = performance_percentile(&mut echo, 95);
    let input_p99_ms = performance_percentile(&mut echo, 99);
    let input_max_ms = echo.iter().max().unwrap().as_secs_f64() * 1000.0;
    let frame_p50_ms = performance_percentile(&mut frames, 50);
    let frame_p95_ms = performance_percentile(&mut frames, 95);
    let frame_p99_ms = performance_percentile(&mut frames, 99);
    let runtime_frames_per_second = frame_count as f64 / elapsed.as_secs_f64();
    let end_rss = performance_rss();
    peak_rss = peak_rss.max(end_rss);
    let debug = cfg!(debug_assertions);
    let limit = |name: &str, fallback: f64| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(fallback)
    };
    let max_input_p95_ms = limit(
        "RETTY_PERF_MAX_INPUT_P95_MS",
        if debug { 500.0 } else { 150.0 },
    );
    let max_input_p99_ms = limit(
        "RETTY_PERF_MAX_INPUT_P99_MS",
        if debug { 1000.0 } else { 350.0 },
    );
    let max_frame_ms = limit("RETTY_PERF_MAX_FRAME_MS", if debug { 250.0 } else { 100.0 });
    let min_refresh_hz = limit("RETTY_PERF_MIN_REFRESH_HZ", if debug { 4.0 } else { 20.0 });
    assert!(
        input_p95_ms <= max_input_p95_ms,
        "{mode} input p95 {input_p95_ms:.3} ms > {max_input_p95_ms} ms"
    );
    assert!(
        input_p99_ms <= max_input_p99_ms,
        "{mode} input p99 {input_p99_ms:.3} ms > {max_input_p99_ms} ms"
    );
    assert!(
        longest_frame_ms <= max_frame_ms,
        "{mode} longest frame {longest_frame_ms:.3} ms > {max_frame_ms} ms"
    );
    assert!(
        runtime_frames_per_second >= min_refresh_hz,
        "{mode} refresh {runtime_frames_per_second:.2} Hz < {min_refresh_hz} Hz"
    );
    if mode == "direct" {
        assert!(
            peak_queue <= 1024 * 1024 + 16 * 1024,
            "direct queue grew to {peak_queue}"
        );
        assert!(history_rows > 0);
    }
    if let (Some(start), Some(end)) = (start_rss, end_rss) {
        assert!(
            end.saturating_sub(start) <= 64 * 1024 * 1024,
            "RSS grew by {} bytes",
            end - start
        );
    }
    serde_json::json!({
        "mode": mode,
        "build": if debug { "debug" } else { "release" },
        "window": {"width": 1280, "height": 800, "scale": 1, "runtime": "headless-rune"},
        "load": {"producer": "synthetic paced OSC 8 and wide-character lines", "samples": samples, "scrollback_rows": 4000},
        "input_echo_ms": {"p50": input_p50_ms, "p95": input_p95_ms, "p99": input_p99_ms, "max": input_max_ms},
        "frame_ms": {"p50": frame_p50_ms, "p95": frame_p95_ms, "p99": frame_p99_ms, "max": longest_frame_ms},
        "runtime_frames_per_second": runtime_frames_per_second,
        "peak_queued_output_bytes": (mode == "direct").then_some(peak_queue),
        "history_query_ms": history_query_ms,
        "rss_bytes": {"start": start_rss, "end": end_rss, "peak": peak_rss},
        "thresholds": {"input_p95_ms": max_input_p95_ms, "input_p99_ms": max_input_p99_ms,
            "longest_frame_ms": max_frame_ms, "min_refresh_hz": min_refresh_hz,
            "max_rss_growth_bytes": 64 * 1024 * 1024},
        "passed": true
    })
}

#[cfg(unix)]
#[test]
#[ignore = "opt-in performance benchmark; use scripts/test-terminal-performance.py"]
fn terminal_output_performance_budget() {
    let mode = std::env::var("RETTY_PERF_MODE").unwrap_or_else(|_| "direct".into());
    let report = match mode.as_str() {
        "direct" => run_output_performance(runtime(state_with_terminal()), &mode),
        "managed" => {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("daemon.sock");
            let server_socket = socket.clone();
            thread::spawn(move || retty_daemon::run_blocking(&server_socket));
            let mut config = local_config();
            config.persist_sessions = true;
            config.save(&dir.path().join("config.json")).unwrap();
            let connect = || {
                for _ in 0..200 {
                    if let Ok(link) = remote::DaemonLink::connect(socket.clone()) {
                        return Ok(Some(link));
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err("daemon did not start".to_owned())
            };
            let report =
                run_output_performance(runtime(AppState::open(dir.path().into(), connect)), &mode);
            if let Ok(mut client) = retty_daemon::Client::connect(&socket) {
                let _ = client.shutdown(true);
            }
            report
        }
        "ssh" => {
            assert!(
                std::env::var_os("RETTY_TEST_SSH_CONFIG").is_some(),
                "isolated SSH fixture required"
            );
            let dir = tempfile::tempdir().unwrap();
            let mut config = local_config();
            let machine = config::Machine::ssh("performance", "retty-test");
            let base = crate::deploy::test_install_dir(&machine).unwrap();
            let mut page = config::WorkPage::new("performance", &machine);
            page.cwd = base.clone();
            config.active_page_id = page.id.clone();
            config.upsert_machine(machine);
            config.pages.push(page);
            config.save(&dir.path().join("config.json")).unwrap();
            let state = AppState::open(dir.path().into(), || Ok(None));
            let report = run_output_performance(runtime(state), &mode);
            if let Ok(mut client) = retty_daemon::Client::connect(&base.join("daemon.sock")) {
                let _ = client.shutdown(true);
            }
            report
        }
        _ => panic!("unknown RETTY_PERF_MODE {mode}"),
    };
    println!("{report}");
    if let Some(path) = std::env::var_os("RETTY_PERF_JSON") {
        std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn switch_tabs_closes_search_and_restores_input() {
    let mut rt = runtime(state_with_terminal());
    let first = rt.state.focused_id().unwrap();
    rt.frame(0.0);
    rt.state.add_terminal();
    rt.frame(0.4);
    assert!(rt.find("find").is_none());
    let active = rt.state.focused_id().unwrap();
    press_button(&mut rt, &format!("tab-options-{active}"));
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

#[cfg(unix)]
#[test]
fn multiline_paste_is_held_until_confirmed_and_never_crosses_tabs() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    // Layout handlers apply their measurements on the next frame.
    rt.frame(0.05);
    rt.frame(0.05);
    let original = rt.state.grid[0];
    rt.state.select_all();
    let terminal = rt.state.focused_id().unwrap();
    let selection = rt.state.selections[&terminal].range();
    rt.paste("echo CANCELLED_$((6*7))\n");
    rt.frame(0.1);
    rt.frame(0.1);
    assert!(rt.find("paste-confirm").is_some());
    assert_eq!(focused_key(&rt).as_deref(), Some("paste-cancel"));
    assert_eq!(
        rt.state.grid[0], original,
        "a paste prompt cannot resize the PTY"
    );
    let (main, _) = rt.presented("main").unwrap();
    assert!(
        main[1] + main[3] <= 801.0,
        "main pane pushed outside the window: {main:?}"
    );
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.1);
    assert!(rt.state.pending_paste.is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.1);
    assert!(rt.state.pending_paste.is_none());
    assert_eq!(rt.state.selections[&terminal].range(), selection);
    assert_eq!(focused_key(&rt).as_deref(), Some(app::PRIMARY_PANE));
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
    rt.paste("echo STALE_INPUT_$((8+9))\n");
    rt.frame(0.1);
    let stale = rt.state.focused_id().unwrap();
    rt.state.session(stale).unwrap().send("\u{3}");
    rt.state.finish_paste(true);
    rt.frame(0.2);
    assert!(rt.state.pending_paste.is_none());
    assert!(!screen(&rt.state).contains("STALE_INPUT"));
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

#[cfg(unix)]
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
    let original = (s.id, s.input_version(), s.instance());
    let job = rt
        .state
        .register_synthetic_upload(original.0, original.2, original.1);
    type_text(&mut rt, "echo typed_");
    rt.frame(0.06);
    assert_ne!(
        rt.state.focused_session().unwrap().input_version(),
        original.1
    );
    rt.state
        .paste_tx
        .send(crate::file_drop::Completion {
            terminal: original.0,
            input_version: original.1,
            session: original.2,
            job,
            result: Ok("saved_path".into()),
        })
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
        if row == chunks.len() as u16 {
            rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::CMD));
        }
        rt.pointer_move(x, y);
        rt.frame(19.9 + f64::from(row));
        let hover = rt.state.link_hover.as_ref().unwrap();
        assert_eq!(hover.row, row);
        assert_eq!(
            hover.cols,
            1..1 + chunks
                .get(usize::from(row))
                .copied()
                .unwrap_or(label)
                .chars()
                .count() as u16
        );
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

#[cfg(unix)]
#[test]
fn osc133_navigation_and_context_copy_do_not_write_to_the_terminal() {
    use crate::command_blocks::{Action, CopyKind, Direction};
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.frame(0.05);
    rt.frame(0.05);
    let id = rt.state.focused_id().unwrap();
    assert!(
        !rt.state
            .command_available(id, Action::Navigate(Direction::Previous))
    );
    assert!(
        !rt.state
            .command_available(id, Action::Copy(CopyKind::Command))
    );
    rt.state.focused_session().unwrap().send(
        b"printf '\\033]133;A\\007$ \\033]133;B\\007echo ONE\\r\\n\\033]133;C\\007ONE\\r\\n\\033]133;D;0\\007\\033]133;A\\007$ \\033]133;B\\007false\\r\\n\\033]133;C\\007\\033]133;D;9\\007\\033]133;A\\007$ \\033]133;B\\007'\r".to_vec(),
    );
    assert!(
        wait(&mut rt, |state| {
            state.focused_session().is_some_and(|session| {
                session.shell_state().is_some_and(|shell| {
                    shell.commands.len() == 3 && shell.commands[1].exit_code == Some(9)
                })
            })
        }),
        "screen={} shell={:?}",
        screen(&rt.state),
        rt.state.focused_session().unwrap().shell_state()
    );
    let id = rt.state.focused_id().unwrap();
    assert!(
        rt.state
            .command_available(id, Action::Copy(CopyKind::Output))
    );
    let session = rt.state.session(id).unwrap();
    let cursor = session.screen().cursor_position();
    let input = session.input_version();
    let (view, _) = rt.state.command_target(id).unwrap();
    let first = view.navigate(None, Direction::Previous).unwrap();
    let previous = view.navigate(Some(view.id(&first)), Direction::Previous);
    assert!(previous.is_some());
    let first = previous.unwrap();
    let range = view.copy_range(&first, CopyKind::Command).unwrap();
    assert_eq!(session.command_text(range).as_deref(), Some("echo ONE"));

    let mods = if cfg!(target_os = "macos") {
        rune::Mods::CMD
    } else {
        rune::Mods::CTRL | rune::Mods::ALT
    };
    rt.key(KeyEvent { key: Key::Up, mods });
    rt.key(KeyEvent { key: Key::Up, mods });
    rt.frame(1.0);
    assert!(rt.state.command_flash_in_view(id).is_some());
    assert!(
        rt.state
            .command_available(id, Action::Navigate(Direction::Next))
    );
    assert_eq!(
        rt.state.session(id).unwrap().screen().cursor_position(),
        cursor
    );
    assert_eq!(rt.state.session(id).unwrap().input_version(), input);
    let (view, _) = rt.state.command_target(id).unwrap();
    let selected = rt.state.command_selection.get(&id).copied();
    let next = view.navigate(selected, Direction::Next).unwrap();
    assert!(view.region(&next).is_some(), "next={next:?}");
    rt.key(KeyEvent {
        key: Key::Down,
        mods,
    });
    rt.frame(1.1);
    assert!(
        !rt.state
            .command_available(id, Action::Navigate(Direction::Next))
    );

    let (x, y) = rt.find(app::PRIMARY_PANE).unwrap();
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(2.0);
    assert!(rt.find("command-block-menu").is_some());
    press_button(&mut rt, "output-copy");
    rt.frame(2.1);
    assert_eq!(
        rt.state.notice.as_deref(),
        Some(tr!("commands.copiedOutput"))
    );
    assert_eq!(rt.state.session(id).unwrap().input_version(), input);
}

#[cfg(unix)]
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

#[cfg(unix)]
#[test]
fn drag_selection_auto_scrolls_up_and_down_across_multiple_pages() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.frame(0.05);
    rt.frame(0.05);
    let rows = usize::from(rt.state.focused_session().unwrap().size().0);
    // Print > 3 pages of numbered lines so we have plenty of scrollback history.
    rt.state
        .focused_session()
        .unwrap()
        .send("i=1; while [ $i -le 140 ]; do printf 'LINE_%03d\\n' $i; i=$((i+1)); done\r");
    assert!(
        wait(&mut rt, |s| screen(s).contains("LINE_140")),
        "screen={}",
        screen(&rt.state)
    );
    let history = rt.state.focused_session().unwrap().history_len();
    assert!(
        history > rows,
        "expected >1 page of scrollback, got {history} vs {rows}"
    );

    let (pane, _) = rt.presented(app::PRIMARY_PANE).unwrap();
    let start_x = pane[0] + 40.0;
    let start_y = pane[1] + pane[3] - 40.0;

    // 1. Drag above the top edge and hold still: must auto-scroll smoothly and select >1 page.
    rt.pointer_down(start_x, start_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(start_x, pane[1] - 40.0);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    let scrolled_up = rt.state.focused_session().unwrap().scroll_offset();
    assert!(
        scrolled_up > rows / 2,
        "expected upward auto-scroll while held above pane, got offset={scrolled_up} (rows={rows})"
    );
    let selected = rt.state.selected_text().unwrap_or_default();
    let selected_lines = selected.lines().count();
    assert!(
        selected_lines > rows,
        "expected multi-page selection (> {rows} lines), got {selected_lines} lines"
    );

    // 2. Drag farther above the top edge: speed must increase.
    let before_fast = rt.state.focused_session().unwrap().scroll_offset();
    rt.pointer_move(start_x, pane[1] - 120.0);
    for _ in 0..15 {
        rt.frame(1.0 / 60.0);
    }
    let fast_delta = rt
        .state
        .focused_session()
        .unwrap()
        .scroll_offset()
        .saturating_sub(before_fast);
    assert!(
        fast_delta > 4 || rt.state.focused_session().unwrap().scroll_offset() == history,
        "expected faster scroll with deeper overshoot, delta={fast_delta}"
    );

    // 3. Drag below the bottom edge and hold still: must auto-scroll back down toward live bottom.
    let before_down = rt.state.focused_session().unwrap().scroll_offset();
    rt.pointer_move(start_x, pane[1] + pane[3] + 60.0);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let after_down = rt.state.focused_session().unwrap().scroll_offset();
    assert!(
        after_down < before_down,
        "expected downward auto-scroll when held below pane: before={before_down}, after={after_down}"
    );

    // 4. Releasing pointer stops auto-scroll cleanly and leaves no active scroll state.
    rt.pointer_up(start_x, pane[1] + pane[3] + 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.selection_scroll.is_none());
    let settled = rt.state.focused_session().unwrap().scroll_offset();
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.focused_session().unwrap().scroll_offset(), settled);
}

#[cfg(unix)]
#[test]
fn wheel_direction_reversal_resets_fractional_accumulation() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    print_lines(&mut rt, 120);
    let (cx, cy) = rt.find(app::PRIMARY_PANE).unwrap();
    let line_height = rt.state.line_height();

    // Scroll up into history first.
    rt.wheel_event(rune::WheelEvent::new(0.0, line_height * 10.0).at(cx, cy));
    rt.frame(1.0);
    let base = rt.state.focused_session().unwrap().scroll_offset();
    assert!(base >= 10, "expected upward scroll >= 10, got {base}");

    // Accumulate sub-line upward movement (+0.85 lines, below 1-line threshold),
    // then immediately reverse downward by -1.05 lines. Without resetting the
    // fractional accumulator on sign flip, +0.85 - 1.05 = -0.20 would swallow
    // the reversal completely.
    rt.wheel_event(rune::WheelEvent::new(0.0, line_height * 0.85).at(cx, cy));
    assert_eq!(rt.state.focused_session().unwrap().scroll_offset(), base);
    rt.wheel_event(rune::WheelEvent::new(0.0, -line_height * 1.05).at(cx, cy));
    rt.frame(1.1);
    assert_eq!(
        rt.state.focused_session().unwrap().scroll_offset(),
        base - 1,
        "direction reversal should not be swallowed by prior opposite fractional wheel delta"
    );
}

#[cfg(unix)]
#[test]
fn inline_status_cursor_stays_with_the_grid() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    verify_inline_status_cursor(&mut rt);
}

#[cfg(unix)]
pub(super) fn verify_inline_status_cursor(rt: &mut Runtime<AppState>) {
    // Gate each frame on input so the same assertions cover direct PTYs
    // and the asynchronous SSH snapshot path without timing a sleep.
    rt.state.focused_session().unwrap().send(concat!(
        "stty -echo -opost; printf '\\033[2J\\033[?5W\\033[?2027h\\033[6;1H> /usage",
        "\\033]7501;state=working\\007'; ",
        "read x; printf '\\033[?2026h\\r\\033[3A⣾  \\033[90mRunning command...\\033[94m 11s",
        "\\033[m\\n\\n\\n\\033[3Z\\033[?2026l'; ",
        "read x; printf '\\033[?2026h中\\033[?2026l'; ",
        "read x; printf '\\033[?2027l\\033]7501;state=done\\007'; stty sane\r",
    ));
    for (marker, col) in [("> /usage", 8), ("Running command...", 8), ("/usage中", 10)] {
        assert!(wait(rt, |s| {
            let term = s.focused_session().unwrap();
            term.steady_inline_cursor() && term.contents().contains(marker)
        }));
        for reduced in [false, true] {
            rt.update(|s, _| s.config.reduce_motion = reduced);
            rt.frame(0.55);
            let term = rt.state.focused_session().unwrap();
            assert_eq!(term.screen().cursor_position(), (5, col));
            assert!(!term.screen().hide_cursor());
            assert!(rt.presented("terminal-output-0").is_some());
            assert!(rt.presented("terminal-cursor-0").is_none());
            let mut cache = crate::render::GridRenderCache::default();
            let font = rune::TextStyle::new(rt.state.font_size(), 400.0)
                .mono()
                .lh(rt.state.line_height());
            let rendered = crate::render::render_grid(
                term.screen(),
                &crate::render::Palette::default(),
                font,
                crate::render::Overlay {
                    cursor: true,
                    cursor_layer: false,
                    cursor_invert: true,
                    cursor_style: term.screen().cursor_style(),
                    ..Default::default()
                },
                &mut cache,
            );
            assert!(
                rendered.rows[5].fill_count() >= 1,
                "static inline block cursor must paint a cell background fill"
            );
        }
        rt.state.focused_session().unwrap().send("\r");
    }
    rt.update(|s, _| s.config.reduce_motion = false);
    assert!(wait(rt, |s| !s
        .focused_session()
        .unwrap()
        .steady_inline_cursor()));
    assert!(rt.presented("terminal-cursor-0").is_some());
}

#[cfg(unix)]
#[test]
fn distant_same_row_motion_does_not_glide_on_pending_input() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    // A read with echo disabled bumps input_version without moving the caret.
    // The next update is a program-directed jump on that same row.
    rt.state.focused_session().unwrap().send(
        "stty -echo; printf '\\033[2J\\033[6;1H> /usage'; read x; printf '\\033[33G'; read x\r",
    );
    let at = |s: &AppState, col| {
        s.focused_session()
            .is_some_and(|session| session.screen().cursor_position() == (5, col))
    };
    assert!(wait(&mut rt, |s| at(s, 8)));
    rt.frame(0.25);
    rt.state.focused_session().unwrap().send("\r");
    assert!(wait(&mut rt, |s| at(s, 32)));
    let (pane, _) = rt.presented(app::PRIMARY_PANE).unwrap();
    let (cursor, _) = rt.presented("terminal-cursor-0").unwrap();
    let x = cursor[0] - pane[0];
    let expected = 32.0 * rt.state.cell_width;
    assert!((x - expected).abs() < 1.0, "expected {expected}, got {x}");
}

#[cfg(unix)]
#[test]
fn program_driven_cursor_jumps_snap_without_spring_lag() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    // Start a delayed cursor move so it fires AFTER the input version has already been consumed.
    type_text(&mut rt, "sh -c 'sleep 0.2; printf \"\\033[12;25H\"' &");
    rt.key(KeyEvent::from(Key::Enter));
    // Wait for the prompt to settle after launching the background command,
    // consuming the user's input_version on the cursor track.
    assert!(wait(&mut rt, |s| {
        s.cursor_tracks.borrow().get(&0).is_some_and(|track| {
            track.was_visible
                && s.focused_session()
                    .is_some_and(|sess| track.last_input_version == sess.input_version())
        })
    }));

    // Wait for the background program to jump the cursor to row 11, col 24 (1-based 12;25).
    assert!(
        wait(&mut rt, |s| {
            s.focused_session()
                .is_some_and(|sess| sess.screen().cursor_position() == (11, 24))
        }),
        "program cursor jump did not arrive"
    );
    // Immediately on the rendered frame, the cursor must snap directly to the target
    // cell rather than being mid-flight on a spring animation.
    let cell = rt.state.cell_width;
    let lh = rt.state.line_height();
    let expected = [24.0 * cell, 11.0 * lh, cell, lh];
    let (pane, _) = rt.presented(app::PRIMARY_PANE).unwrap();
    let (drawn, _) = rt.presented("terminal-cursor-0").unwrap();
    let rel = [drawn[0] - pane[0], drawn[1] - pane[1], drawn[2], drawn[3]];
    assert!(
        (rel[0] - expected[0]).abs() < 1.0 && (rel[1] - expected[1]).abs() < 1.0,
        "expected program cursor jump to snap to {expected:?}, got {rel:?}"
    );
}

#[cfg(unix)]
#[test]
fn highlighted_and_osc8_file_links_require_confirmation_and_queue_via_retty() {
    let dir = std::env::temp_dir().join(config::unique_id("retty-file-link"));
    let work = dir.join("work");
    std::fs::create_dir_all(work.join("notes")).unwrap();
    let payload = b"retty-agent-file-payload";
    let target_file = work.join("notes").join("report.pdf");
    std::fs::write(&target_file, payload).unwrap();

    let socket = dir.join("daemon.sock");
    {
        let socket = socket.clone();
        thread::spawn(move || retty_daemon::run_blocking(&socket));
    }
    let mut cfg = local_config();
    cfg.persist_sessions = true;
    cfg.pages[0].cwd = work.clone();
    cfg.save(&dir.join("config.json")).unwrap();

    let connect = || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(socket.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err("daemon did not start".to_owned())
    };
    let state = AppState::open(dir.clone(), connect);
    assert!(state.uses_daemon(), "{:?}", state.notice);
    let mut rt = runtime(state);
    rt.frame(0.0);

    let shortcut = if cfg!(target_os = "macos") {
        rune::Mods::CMD
    } else {
        rune::Mods::CTRL
    };

    let first_tab = rt.state.focused_id().unwrap();
    let abs_path = target_file.canonicalize().unwrap();
    let abs_str = abs_path.to_string_lossy().into_owned();
    type_text(
        &mut rt,
        &format!(
            "printf 'PLAIN notes/report.pdf\\nCODE (\\033[34msrc/app.rs\\033[0m) LOC (\\033[34mnotes/report.pdf:8\\033[0m)\\nHL (\\033[34mnotes/report.pdf\\033[0m)\\nOSC \\033]8;;file://{abs_str}\\007doc\\033]8;;\\007\\n'"
        ),
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| {
        row_of(s, "PLAIN notes/report.pdf").is_some()
            && row_of(s, "CODE (src/app.rs) LOC (notes/report.pdf:8)").is_some()
            && row_of(s, "HL (notes/report.pdf)").is_some()
            && row_of(s, "OSC doc").is_some()
    }));

    // 1. Plain unstyled path, highlighted source code, and `:line` locators are ignored even with Cmd/Ctrl.
    rt.physical_input(rune::PhysicalInput::Modifiers(shortcut));
    let plain_row = row_of(&rt.state, "PLAIN notes/report.pdf").unwrap();
    let (px, py) = cell_point(&rt, plain_row, 8);
    rt.pointer_move(px, py);
    rt.frame(1.0);
    assert!(rt.state.link_hover.is_none());

    let code_row = row_of(&rt.state, "CODE (src/app.rs) LOC (notes/report.pdf:8)").unwrap();
    let (cx, cy) = cell_point(&rt, code_row, 8);
    rt.pointer_move(cx, cy);
    rt.frame(1.1);
    assert!(
        rt.state.link_hover.is_none(),
        "highlighted source file must not appear as downloadable file link"
    );
    let (lx, ly) = cell_point(&rt, code_row, 25);
    rt.pointer_move(lx, ly);
    rt.frame(1.2);
    assert!(
        rt.state.link_hover.is_none(),
        "highlighted `:line` locator must not appear as downloadable file link"
    );

    // 2. Passive hover & bare click on deliverable file or OSC 8 file:// never flash preview or trigger download.
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::NONE));
    let hl_row = row_of(&rt.state, "HL (notes/report.pdf)").unwrap();
    let (hx, hy) = cell_point(&rt, hl_row, 6);
    rt.pointer_move(hx, hy);
    rt.frame(1.4);
    assert!(rt.state.link_hover.is_none());
    assert!(rt.find("link-preview").is_none());
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(1.5);
    assert!(rt.state.pending_file_send.is_none());

    // Pressing Cmd/Ctrl while resting on the deliverable reveals preview; releasing clears it.
    rt.physical_input(rune::PhysicalInput::Modifiers(shortcut));
    rt.frame(1.6);
    assert!(rt.find("link-feedback-0").is_some());
    assert_eq!(rt.state.link_hover.as_ref().unwrap().cols, 4..20);
    assert!(
        rt.state
            .link_preview()
            .is_some_and(|preview| preview.ends_with("/notes/report.pdf"))
    );
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::NONE));
    rt.frame(1.7);
    assert!(rt.state.link_hover.is_none());
    assert!(rt.find("link-preview").is_none());

    // Cmd/Ctrl + click on deliverable opens confirmation, never open_url.
    rt.physical_input(rune::PhysicalInput::Modifiers(shortcut));
    rt.frame(2.0);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(2.1);
    assert!(rt.take_url_requests().is_empty());
    assert!(rt.state.pending_file_send.is_some());
    assert!(rt.find("file-send-prompt").is_some());
    assert!(rt.find("file-send-preview").is_some());
    assert!(rt.find("file-send-confirm").is_some());
    assert_eq!(focused_key(&rt).as_deref(), Some("file-send-cancel"));

    // Plain Enter must not accidentally send; Escape cancels cleanly.
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::NONE));
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(2.2);
    assert!(rt.state.pending_file_send.is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(2.4);
    assert!(rt.state.pending_file_send.is_none());
    assert!(rt.state.inbox.entries.is_empty());

    // 3. Explicit OSC 8 file:// link stays silent on bare hover/click, opens confirmation on Cmd/Ctrl+Click.
    let osc_row = row_of(&rt.state, "OSC doc").unwrap();
    let (ox, oy) = cell_point(&rt, osc_row, 5);
    rt.pointer_move(ox, oy);
    rt.frame(2.8);
    assert!(rt.state.link_hover.is_none());
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(2.9);
    assert!(rt.state.pending_file_send.is_none());

    rt.physical_input(rune::PhysicalInput::Modifiers(shortcut));
    rt.frame(3.5);
    assert!(
        rt.state
            .link_preview()
            .is_some_and(|preview| preview == abs_str)
    );
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(3.6);
    assert!(rt.take_url_requests().is_empty());
    assert_eq!(
        rt.state.pending_file_send.as_ref().map(|p| p.path.as_str()),
        Some(abs_str.as_str())
    );
    rt.state.add_terminal();
    rt.frame(3.8);
    assert!(rt.state.pending_file_send.is_none());
    rt.state.activate_terminal(first_tab);
    rt.frame(4.0);

    // 4. Confirming sends the file through Retty into the inbox with intact contents.
    rt.physical_input(rune::PhysicalInput::Modifiers(shortcut));
    rt.pointer_move(hx, hy);
    rt.frame(4.5);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(4.6);
    assert!(rt.state.pending_file_send.is_some());
    rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::NONE));
    press_button(&mut rt, "file-send-confirm");
    rt.frame(4.7);
    assert!(rt.state.pending_file_send.is_none());
    assert!(
        wait(&mut rt, |s| {
            s.inbox.entries.iter().any(|entry| {
                entry.record.file.name == "report.pdf"
                    && entry.phase == crate::inbox::Phase::Received
            })
        }),
        "confirmed file link did not arrive in inbox; notice={:?}",
        rt.state.notice
    );
    let entry = rt
        .state
        .inbox
        .entries
        .iter()
        .find(|e| e.record.file.name == "report.pdf")
        .unwrap();
    let received = entry.record.path(&dir.join("inbox"));
    assert_eq!(std::fs::read(&received).unwrap(), payload);

    if let Ok(mut client) = retty_daemon::Client::connect(&socket) {
        let _ = client.shutdown(true);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn alt_drag_bypass_drag_dedup_copy_on_select_and_copy_shortcuts() {
    use rune::{Mods, PhysicalInput};

    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let token = "ANTIGRAVITY_COPY_OK";
    type_text(
        &mut rt,
        &format!("printf '\\033[?1002h\\033[?1006h%s\\n' '{token}'"),
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| {
        row_of(s, token).is_some()
            && s.focused_session().is_some_and(|session| {
                session.screen().mouse_protocol_mode() == retty_vt::MouseProtocolMode::ButtonMotion
            })
    }));
    let row = row_of(&rt.state, token).unwrap();
    let (x0, y0) = cell_point(&rt, row, 0);
    let (x_end, _) = cell_point(&rt, row, token.len() as u16 - 1);

    // 1. Same-cell drag motion deduplicates forwarded SGR drag bytes.
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    let before = rt.state.focused_session().unwrap().input_version();
    rt.pointer_down(x0, y0);
    rt.frame(1.0);
    let pressed = rt.state.focused_session().unwrap().input_version();
    assert_ne!(pressed, before);
    rt.pointer_move(
        x0 + rt.state.cell_width * 0.1,
        y0 + rt.state.line_height() * 0.1,
    );
    rt.frame(1.05);
    assert_eq!(
        rt.state.focused_session().unwrap().input_version(),
        pressed,
        "same-cell pixel drag must not flood TUI with duplicate SGR drag reports"
    );
    let (x_drag, _) = cell_point(&rt, row, 3);
    rt.pointer_move(x_drag, y0);
    rt.frame(1.1);
    let dragged = rt.state.focused_session().unwrap().input_version();
    assert_ne!(dragged, pressed);
    rt.pointer_up(x_drag, y0);
    rt.frame(1.15);
    let released = rt.state.focused_session().unwrap().input_version();
    assert_ne!(released, dragged);

    // 2. Plain Option/Alt + drag bypasses DECSET 1002 mouse reporting and selects natively.
    rt.physical_input(PhysicalInput::Modifiers(Mods::ALT));
    rt.pointer_down(x0, y0);
    rt.pointer_move(x_end, y0);
    rt.pointer_up(x_end, y0);
    rt.frame(1.3);
    assert_eq!(
        rt.state.focused_session().unwrap().input_version(),
        released,
        "Alt/Option+drag must bypass mouse reporting"
    );
    assert_eq!(rt.state.selected_text().as_deref(), Some(token));

    // 3. copy_on_select copies immediately on pointer release and emits terminal.copied toast.
    let lang = rt.state.config.appearance.language.messages();
    let copied_msg = tr!(@get lang, "terminal.copied");
    let hint_msg = tr!(@get lang, "terminal.mouseCopyHint");

    rt.state.config.copy_on_select = true;
    rt.state.selections.clear();
    rt.state.notice = None;
    rt.pointer_down(x0, y0);
    rt.pointer_move(x_end, y0);
    rt.pointer_up(x_end, y0);
    rt.frame(1.5);
    assert_eq!(rt.state.selected_text().as_deref(), Some(token));
    assert_eq!(
        rt.state.notice.as_deref(),
        Some(copied_msg),
        "copy_on_select must copy and acknowledge on pointer release"
    );

    // 4. ⇧⌘C prefers active selection, and falls back to full screen when empty.
    rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    rt.state.notice = None;
    rt.key(KeyEvent {
        key: Key::Command('c'),
        mods: Mods::SHIFT,
    });
    rt.frame(1.7);
    assert_eq!(rt.state.notice.as_deref(), Some(copied_msg));

    rt.state.selections.clear();
    rt.state.notice = None;
    rt.key(KeyEvent {
        key: Key::Command('c'),
        mods: Mods::SHIFT,
    });
    rt.frame(1.9);
    assert_eq!(rt.state.notice.as_deref(), Some(copied_msg));

    // 5. Empty ⌘C while mouse tracking is active displays terminal.mouseCopyHint.
    rt.state.notice = None;
    rt.key(KeyEvent::from(Key::Command('c')));
    rt.frame(2.1);
    assert_eq!(rt.state.notice.as_deref(), Some(hint_msg));
}
