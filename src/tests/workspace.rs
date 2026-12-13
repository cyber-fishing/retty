use super::*;

#[cfg(unix)]
#[test]
fn split_keeps_the_right_terminal_while_switching_tabs() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    let first = runtime.state.focused_id().unwrap();
    runtime.state.open_right();
    let right = runtime.state.focused_id().unwrap();
    assert_ne!(first, right);
    runtime.frame(0.1);
    assert!(runtime.find(app::SECONDARY_PANE).is_some());
    // Typing goes to the right pane once it has focus.
    type_text(&mut runtime, "echo RIGHT_$((3*3))");
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut runtime, |state| {
        state
            .session(right)
            .is_some_and(|s| has_result_line(&s.contents(), "RIGHT_9"))
    }));
    // A new main terminal leaves the right one in place.
    runtime.state.add_terminal();
    let third = runtime.state.focused_id().unwrap();
    runtime.frame(0.2);
    assert_eq!(runtime.state.visible(), (Some(third), Some(right)));
    runtime.state.activate_terminal(first);
    assert_eq!(runtime.state.visible(), (Some(first), Some(right)));
    // Closing the right terminal collapses the split.
    runtime.state.close_terminal(right);
    assert_eq!(runtime.state.visible(), (Some(first), None));
    assert_eq!(runtime.state.active_view().tabs, vec![first, third]);
}

#[test]
fn work_pages_keep_their_own_terminals() {
    let mut state = state_with_terminal();
    let first_page = state.active_page_id();
    let first_terminal = state.focused_id();
    state.new_page("local");
    let second_page = state.active_page_id();
    assert_ne!(first_page, second_page);
    assert_eq!(state.terminal_count(&second_page), 1);
    assert_ne!(state.focused_id(), first_terminal);
    state.select_page(&first_page);
    assert_eq!(state.focused_id(), first_terminal);
    state.remove_page(&second_page);
    assert!(state.config.page(&second_page).is_none());
    assert_eq!(state.sessions.len(), 1);
}

#[test]
fn first_frame_contains_the_core_workspace_shell() {
    let state = AppState::with_config(local_config());
    let mut runtime = runtime(state);
    runtime.frame(0.0);
    assert!(runtime.find("sidebar").is_some());
    assert!(runtime.find("machine-local").is_some());
    assert!(runtime.find("page-page-1").is_some());
    assert!(runtime.find("new-page-local").is_some());
    assert!(runtime.find("terminal-tabs").is_some());
    assert!(runtime.find("empty-new-terminal").is_some());
}

#[test]
fn cell_width_is_measured_from_the_monospace_font() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    runtime.frame(0.1);
    let width = runtime.state.cell_width;
    eprintln!("measured cell width: {width}");
    assert!((5.0..12.0).contains(&width), "cell width {width}");
    let (rows, cols) = runtime.state.grid[0];
    assert!(rows > 20 && cols > 80, "grid {rows}x{cols}");
    // The grid follows the measured advance: the columns fill the pane without overflowing.
    let available = 1280.0 - ui::SIDEBAR_WIDTH - 2.0 * app::PANE_PAD_X;
    let used = f32::from(cols) * width;
    assert!(
        used <= available && used + width > available,
        "{cols} cols of {width} in {available}"
    );
    assert_eq!(
        runtime.state.focused_session().unwrap().size(),
        (rows, cols)
    );
}

#[test]
fn zoom_changes_font_and_grid() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    runtime.frame(0.1);
    let (rows, cols) = runtime.state.grid[0];
    runtime.key(KeyEvent::from(Key::Command('=')));
    runtime.key(KeyEvent::from(Key::Command('=')));
    runtime.frame(0.2);
    runtime.frame(0.3);
    assert_eq!(runtime.state.font_size(), 15.0);
    let (zoomed_rows, zoomed_cols) = runtime.state.grid[0];
    assert!(
        zoomed_rows < rows && zoomed_cols < cols,
        "{rows}x{cols} -> {zoomed_rows}x{zoomed_cols}"
    );
    assert_eq!(
        runtime.state.focused_session().unwrap().size(),
        (zoomed_rows, zoomed_cols)
    );
    runtime.key(KeyEvent::from(Key::Command('0')));
    runtime.frame(0.4);
    assert_eq!(runtime.state.font_size(), config::DEFAULT_FONT_SIZE);
}

#[test]
fn pages_rename_inline_and_tabs_drop_onto_the_right_pane() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    let page = runtime.state.active_page_id();
    let key = format!("page-{page}");
    let (x, y) = runtime.find(&key).unwrap();
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    runtime.pointer_down(x, y);
    runtime.pointer_up(x, y);
    runtime.frame(0.1);
    assert!(
        runtime.state.renaming.is_some(),
        "double click starts renaming"
    );
    runtime.frame(0.2);
    type_text(&mut runtime, "Build");
    runtime.key(KeyEvent::from(Key::Enter));
    runtime.frame(0.3);
    assert!(runtime.state.renaming.is_none());
    assert_eq!(runtime.state.config.page(&page).unwrap().name, "Build");

    // Drag the second tab down onto the right half.
    runtime.state.add_terminal();
    let (first, second) = {
        let tabs = runtime.state.active_view().tabs;
        (tabs[0], tabs[1])
    };
    runtime.frame(0.4);
    let (tx, ty) = runtime.find(&format!("terminal-tab-{second}")).unwrap();
    runtime.pointer_down(tx, ty);
    runtime.pointer_move(tx + 300.0, ty + 100.0);
    runtime.pointer_move(1200.0, 400.0);
    runtime.frame(0.5);
    assert!(
        runtime.find("notice").is_some(),
        "drop hint shows while dragging"
    );
    runtime.pointer_up(1200.0, 400.0);
    runtime.frame(0.6);
    assert_eq!(runtime.state.visible(), (Some(first), Some(second)));
}

#[test]
fn settings_focus_stays_in_the_form_then_returns_to_the_shell() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    press_button(&mut rt, "add-machine");
    rt.frame(0.2);
    rt.frame(0.2);
    type_text(&mut rt, "build.example");
    rt.frame(0.2);
    assert_eq!(rt.state.form_field(1).text, "build.example");
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.2);
    assert!(matches!(rt.state.panel, app::Panel::None));
    press_button(&mut rt, "settings");
    rt.frame(0.2);
    rt.frame(0.2);
    type_text(&mut rt, "16");
    rt.frame(0.2);
    assert_eq!(rt.state.form_field(0).text, "16");
    press_button(&mut rt, "setting-motion");
    rt.frame(0.2);
    press_button(&mut rt, "form-save");
    rt.frame(0.2);
    rt.frame(0.2);
    assert!(rt.state.config.reduce_motion);
    assert_eq!(rt.state.font_size(), 16.0);
    type_text(&mut rt, "echo FOCUS_$((10+6))");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "FOCUS_16")),
        "{}",
        screen(&rt.state)
    );
    assert!(!screen(&rt.state).contains("build.example"));
}

#[test]
fn narrow_settings_and_import_are_reachable_and_isolated() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    press_button(&mut rt, "settings");
    rt.frame(0.7);
    assert!(rt.find("setting-motion").is_some());
    assert!(rt.find(app::PRIMARY_PANE).is_none());
    let n = rt.state.sessions.len();
    rt.key(KeyEvent {
        key: Key::Command('t'),
        mods: rune::Mods::CMD,
    });
    assert_eq!(
        rt.state.sessions.len(),
        n,
        "no hidden terminal shortcuts while editing"
    );
    rt.state.form_field(0).text = "33".into();
    assert!(!rt.state.save_settings());
    rt.state.form_field(0).text = "15".into();
    rt.state.form_field(1).text = "42".into();
    rt.set_viewport((520.0, 360.0), 1.0);
    rt.frame(1.7);
    rt.frame(2.5);
    let (x, y) = rt.find("form-save").unwrap();
    assert!(x < 520.0 && y < 360.0, "save clipped: {x},{y}");
    press_button(&mut rt, "form-save");
    rt.frame(3.3);
    assert_eq!(rt.state.config.font_size, 15.0);
    assert_eq!(rt.state.forwards.idle_lease(), Duration::from_secs(42 * 60));
    assert!(rt.find(app::PRIMARY_PANE).is_some());
    let active = rt.state.focused_id();
    let mut form = import::ImportForm {
        input: rune::TextEdit::new("one\nuser@two:2222\none\n-o\n"),
        ..Default::default()
    };
    form.parse(&rt.state.config);
    assert_eq!(form.rows.len(), 2);
    form.rows[0].selected = false;
    rt.state.panel = app::Panel::Import(Box::new(form));
    rt.frame(4.1);
    rt.frame(5.1);
    press_button(&mut rt, "form-save");
    rt.frame(5.8);
    assert_eq!(rt.state.config.machines.len(), 2);
    let machine = &rt.state.config.machines[1];
    assert_eq!(machine.destination().as_deref(), Some("user@two"));
    assert_eq!(machine.port, Some(2222));
    assert_eq!(rt.state.config.pages_of(&machine.id).count(), 1);
    assert_eq!(rt.state.focused_id(), active);
    assert_eq!(rt.state.sessions.len(), 1, "import never logs in");
}

#[test]
fn divider_resizes_both_grids_and_stays_usable_at_extremes() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.state.open_right();
    rt.frame(0.4);
    rt.frame(1.0);
    let cols = rt.state.grid[0].1;
    drag_divider(&mut rt, 110.0);
    rt.frame(1.5);
    rt.frame(2.0);
    let split = rt.state.active_view().split_percent.unwrap();
    assert!((59..=62).contains(&split));
    assert!(rt.state.grid[0].1 > cols + 8, "{:?}", rt.state.grid);
    assert!(rt.state.grid[1].1 < cols - 8);
    drag_divider(&mut rt, -720.0);
    rt.frame(2.5);
    assert_eq!(rt.state.active_view().split_percent, Some(30));
    rt.frame(3.0);
    press_button(&mut rt, "divider");
    press_button(&mut rt, "divider");
    rt.frame(3.5);
    rt.frame(4.0);
    assert_eq!(rt.state.active_view().split_percent, None);
    assert!(rt.state.grid[0].1.abs_diff(rt.state.grid[1].1) <= 1);
}

#[test]
fn narrow_split_keeps_keyboard_focus_and_restores_hidden_tab() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.state.open_right();
    let right = rt.state.focused_id().unwrap();
    rt.frame(0.5);
    rt.set_viewport((660.0, 500.0), 1.0);
    rt.frame(1.0);
    rt.frame(1.6);
    assert_eq!(rt.state.visible(), (Some(right), None));
    rt.state.focus_slot(0);
    assert_eq!(rt.state.focused_id(), Some(right));
    rt.state.toggle_right();
    rt.state.add_terminal();
    rt.state.toggle_right();
    assert_eq!(rt.state.focused_id(), Some(right));
    rt.set_viewport((1300.0, 700.0), 1.0);
    rt.frame(2.5);
    rt.frame(3.1);
    assert_eq!(rt.state.visible().1, Some(right));
}

#[test]
fn import_filter_selects_only_matches_across_pages_without_connecting() {
    let mut rt = runtime(state_with_terminal());
    let original = rt.state.focused_id();
    let n = import::PAGE_SIZE + 3;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config"),
        (0..n)
            .map(|i| format!("Host build-{i}\n"))
            .collect::<String>()
            + "Host GPU-1 GPU-2\n",
    )
    .unwrap();
    let mut form = import::ImportForm::default();
    form.load(dir.path().into(), rt.state.wake.clone());
    rt.state.panel = app::Panel::Import(Box::new(form));
    assert!(wait(
        &mut rt,
        |s| matches!(&s.panel, app::Panel::Import(f) if f.rows.len() == n+2)
    ));
    rt.frame(0.5);
    rt.frame(0.5);
    assert!(rt.find("import-more").is_some());
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: rune::Mods::CMD,
    });
    rt.frame(0.5);
    type_text(&mut rt, "gpu");
    rt.frame(0.5);
    rt.frame(0.5);
    assert!(rt.find("import-more").is_none());
    assert!(rt.find("import-host-0").is_none());
    assert!(rt.find(&format!("import-host-{n}")).is_some());
    press_button(&mut rt, "import-all");
    rt.frame(0.5);
    press_button(&mut rt, "form-save");
    rt.frame(0.5);
    assert_eq!(rt.state.focused_id(), original);
    assert_eq!(rt.state.sessions.len(), 1);
    assert_eq!(rt.state.config.machines.len(), 3);
    assert_eq!(rt.state.config.machines[1].name, "GPU-1");
    assert_eq!(rt.state.config.machines[2].name, "GPU-2");
}

#[test]
fn a_single_tab_stays_compact_and_new_tabs_scroll_into_view() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.frame(0.5);
    let id = rt.state.focused_id().unwrap();
    let (rect, _) = rt.presented(&format!("terminal-tab-{id}")).unwrap();
    assert!(rect[2] <= 196.0, "lone tab stretched to {rect:?}");
    rt.set_viewport((620.0, 400.0), 1.0);
    for _ in 0..8 {
        rt.state.add_terminal();
        rt.frame(0.2);
    }
    rt.frame(0.5);
    rt.frame(0.5);
    let last = rt.state.focused_id().unwrap();
    let (center, _) = rt.find(&format!("terminal-tab-{last}")).unwrap();
    let (close, _) = rt.find(&format!("close-tab-{last}")).unwrap();
    let (plus, _) = rt.find("add-terminal").unwrap();
    assert!(
        0.0 < close && close < center && center < plus && plus < 620.0,
        "newest tab {center} close {close} plus {plus}"
    );
}
