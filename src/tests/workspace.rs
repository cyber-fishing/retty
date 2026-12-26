use super::*;

#[cfg(target_os = "linux")]
#[test]
fn chinese_words_use_the_compiled_dictionary() {
    let text = "中文分词测试";
    let ends = rune::text::segmenter::word_ends(text);
    assert_eq!(
        ends,
        vec![6, 12, 18],
        "the Chinese/Japanese dictionary must recognize words, not fall back to single characters"
    );
}

#[cfg(unix)]
#[test]
fn split_is_a_group_that_returns_intact_after_switching_tabs() {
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
    // A new tab is independent. Returning to the group brings both shells back.
    runtime.state.add_terminal();
    let third = runtime.state.focused_id().unwrap();
    runtime.frame(0.2);
    assert_eq!(runtime.state.visible_ids(), &[third]);
    runtime.state.activate_terminal(first);
    assert_eq!(runtime.state.visible_ids(), &[first, right]);
    // Closing the right terminal collapses the split.
    runtime.state.close_terminal(right);
    assert_eq!(runtime.state.visible_ids(), &[first]);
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
    assert!(runtime.find("page-page-1").is_none());
    assert!(runtime.find("menu-machine-local").is_some());
    assert!(runtime.find("add-machine").is_none());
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
    let available = runtime.presented(app::PRIMARY_PANE).unwrap().0[2];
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
    assert_eq!(runtime.state.font_size(), config::DEFAULT_FONT_SIZE + 2.0);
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
    runtime.state.new_page("local");
    runtime.frame(0.01);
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
    assert_eq!(runtime.state.visible_ids(), &[first, second]);
}

#[cfg(unix)]
#[test]
fn settings_focus_stays_in_the_form_then_returns_to_the_shell() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    press_button(&mut rt, "settings");
    rt.frame(0.4);
    press_button(&mut rt, "servers-tab");
    rt.frame(0.9);
    press_button(&mut rt, "add-machine");
    rt.frame(0.2);
    rt.frame(0.2);
    type_text(&mut rt, "build.example");
    rt.frame(0.2);
    assert_eq!(rt.state.form_field(1).text, "build.example");
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.4);
    assert!(
        matches!(&rt.state.panel,app::Panel::Settings(f) if f.tab==manage::SettingsTab::Servers)
    );
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.9);
    assert!(matches!(rt.state.panel, app::Panel::None));
    press_button(&mut rt, "settings");
    rt.frame(0.2);
    rt.frame(0.2);
    type_text(&mut rt, "16");
    rt.frame(0.2);
    assert_eq!(rt.state.form_field(0).text, "16");
    press_button(&mut rt, "general-tab");
    rt.frame(0.8);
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
    assert!(rt.find("general-tab").is_some());
    assert!(rt.find(app::PRIMARY_PANE).is_some());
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
    assert_eq!(rt.state.config.pages_of(&machine.id).count(), 0);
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
    let split = rt
        .state
        .active_group()
        .unwrap()
        .sizes
        .weight(split::Axis::Columns, 0)
        / 20;
    assert!((59..=62).contains(&split));
    assert!(rt.state.grid[0].1 > cols + 8, "{:?}", rt.state.grid);
    assert!(rt.state.grid[1].1 < cols - 8);
    drag_divider(&mut rt, -720.0);
    rt.frame(2.5);
    assert_eq!(
        rt.state
            .active_group()
            .unwrap()
            .sizes
            .weight(split::Axis::Columns, 0),
        600
    );
    rt.frame(3.0);
    press_button(&mut rt, "divider");
    press_button(&mut rt, "divider");
    rt.frame(3.5);
    rt.frame(4.0);
    assert_eq!(
        rt.state.active_group().unwrap().sizes,
        split::Sizes::default()
    );
    assert!(rt.state.grid[0].1.abs_diff(rt.state.grid[1].1) <= 1);
}

#[test]
fn narrow_split_keeps_keyboard_focus_and_restores_hidden_tab() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.state.open_right();
    let right = rt.state.focused_id().unwrap();
    rt.frame(0.5);
    rt.set_viewport((580.0, 500.0), 1.0);
    rt.frame(1.0);
    rt.frame(1.6);
    assert_eq!(rt.state.visible_ids(), &[right]);
    rt.state.focus_slot(0);
    assert_eq!(rt.state.focused_id(), Some(right));
    rt.state.add_terminal();
    rt.state.activate_index(0);
    assert_eq!(rt.state.focused_id(), Some(right));
    rt.set_viewport((1300.0, 700.0), 1.0);
    rt.frame(2.5);
    rt.frame(3.1);
    assert_eq!(rt.state.visible_ids().get(1), Some(&right));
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
    assert!(rect[2] <= 262.0, "lone tab stretched to {rect:?}");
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
        0.0 < center && center < close && close < plus && plus < 620.0,
        "newest tab {center} close {close} plus {plus}"
    );
}

#[cfg(unix)]
#[test]
fn late_osc_title_growth_on_earlier_tab_keeps_focused_tab_in_view() {
    let mut rt = runtime(state_with_terminal());
    rt.set_viewport((620.0, 400.0), 1.0);
    rt.frame(0.0);
    rt.frame(0.5);
    let first = rt.state.focused_id().unwrap();
    for _ in 0..8 {
        rt.state.add_terminal();
        rt.frame(0.2);
    }
    rt.frame(0.5);
    let last = rt.state.focused_id().unwrap();
    // Simulate an earlier tab emitting a long OSC 0 title after the newest tab
    // has already been scrolled into view.
    let session = rt
        .state
        .sessions
        .iter_mut()
        .find(|s| s.id == first)
        .unwrap();
    session.send(b"printf '\\033]0;very-long-program-title-that-widens-first-tab\\007'\r");
    assert!(
        wait(&mut rt, |s| {
            s.session(first)
                .and_then(|s| s.program_title())
                .is_some_and(|t| t.contains("very-long-program-title"))
        }),
        "earlier tab never received OSC 0 title"
    );
    rt.frame(0.5);
    let (center, _) = rt.find(&format!("terminal-tab-{last}")).unwrap();
    let (close, _) = rt.find(&format!("close-tab-{last}")).unwrap();
    let (plus, _) = rt.find("add-terminal").unwrap();
    assert!(
        0.0 < center && center < close && close < plus && plus < 620.0,
        "focused tab pushed out of strip: center {center} close {close} plus {plus}"
    );
}

#[test]
fn disconnected_hosts_stay_hidden_and_connect_from_settings() {
    let mut config = local_config();
    let mut local = config.pages[0].clone();
    local.name = "Build reports".into();
    local.id = "reports".into();
    config.pages.push(local);
    let mut machine = config::Machine::ssh("Studio GPU", "studio.invalid");
    machine.user = Some("research".into());
    let machine_id = machine.id.clone();
    let remote = config::WorkPage::new("Model training", &machine);
    let machine_key = format!("machine-{machine_id}");
    let page_key = format!("page-{}", remote.id);
    let remote_page_key = format!("overview-page-{}", remote.id);
    config.upsert_machine(machine);
    config.pages.push(remote);
    let mut state = AppState::with_config(config);
    state.add_terminal();
    let first = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.);
    rt.frame(0.5);
    assert!(rt.find("connect-machine").is_some());
    assert!(rt.find(&machine_key).is_none());
    assert!(rt.find("toggle-inactive").is_none());
    assert!(rt.find(&page_key).is_none());
    press_button(&mut rt, "connect-machine");
    rt.frame(0.8);
    assert!(rt.find("switch-item-0").is_some());
    assert!(rt.find("switch-item-1").is_none());
    assert!(rt.find("add-machine").is_none());
    assert!(rt.find("import-machines").is_none());
    assert_eq!(rt.state.sessions.len(), 1);
    press_button(&mut rt, "manage-servers");
    rt.frame(0.95);
    assert!(rt.find("add-machine").is_some());
    assert!(rt.find("import-machines").is_some());
    assert!(rt.find(&format!("server-settings-{machine_id}")).is_some());
    assert!(rt.find(&format!("connect-server-{machine_id}")).is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.);
    rt.frame(1.3);
    assert!(rt.find(&machine_key).is_none());

    press_button(&mut rt, "quick-switch");
    rt.frame(1.4);
    rt.frame(2.);
    assert!(rt.find("quick-query").is_none());
    assert!(rt.find(&format!("overview-machine-{machine_id}")).is_none());
    assert!(rt.find(&remote_page_key).is_none());
    type_text(&mut rt, "gpu model research@studio.invalid");
    rt.frame(2.4);
    rt.key(Key::Escape.into());
    rt.frame(2.8);
    assert_eq!(rt.state.sessions.len(), 1);
    assert_eq!(rt.state.focused_id(), Some(first));
    assert!(!screen(&rt.state).contains("gpu model research@studio.invalid"));

    press_button(&mut rt, "connect-machine");
    rt.frame(3.);
    type_text(&mut rt, "gpu");
    rt.frame(3.4);
    assert!(rt.find("switch-item-0").is_some());
    assert!(rt.find("switch-item-1").is_none());
    rt.key(Key::Escape.into());
    rt.frame(3.8);
    assert_eq!(rt.state.sessions.len(), 1);
    assert!(!screen(&rt.state).contains("gpu"));
}

#[cfg(unix)]
#[test]
fn clipboard_feedback_in_a_drawer_expires_without_moving_the_grid() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.);
    rt.frame(0.2);
    let size = rt.state.focused_session().unwrap().size();
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.4);
    press_button(&mut rt, "drawer-tab-inbox");
    rt.frame(0.7);
    press_button(&mut rt, "inbox-servers");
    rt.frame(1.);
    rt.frame(1.4);
    press_button(&mut rt, "copy-send");
    rt.frame(1.5);
    rt.frame(1.9);
    let (drawer, _) = rt.presented("drawer").unwrap();
    let (toast, _) = rt.presented("notice").unwrap();
    assert!(toast[0] >= drawer[0] && toast[0] + toast[2] <= drawer[0] + drawer[2]);
    assert!(toast[2] <= 348. && toast[3] <= 30.);
    assert!(toast[1] < 770.);
    assert_eq!(rt.state.focused_session().unwrap().size(), size);
    rt.frame(6.);
    rt.frame(6.4);
    assert!(rt.find("notice").is_none());
    assert!(rt.find("copy-send").is_some());
    assert_eq!(rt.state.focused_session().unwrap().size(), size);
}

#[cfg(unix)]
#[test]
fn transient_feedback_expires_without_resizing_or_intercepting_input() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.);
    rt.frame(0.4);
    let geometry = rt.presented(app::PRIMARY_PANE).unwrap().0;
    let focused = rt.state.focused_id();
    rt.update(|s, _| s.warn("first"));
    rt.frame(0.1);
    rt.frame(4.);
    rt.update(|s, _| s.warn("replacement"));
    rt.frame(0.1);
    rt.frame(0.8);
    assert_eq!(rt.state.notice.as_deref(), Some("replacement"));
    let (rect, _) = rt.presented("notice").unwrap();
    assert!(rect[0] + rect[2] <= 1280. && rect[1] + rect[3] < 768.);
    assert!(rect[2] < 180. && rect[3] <= 32.);
    assert_eq!(rt.presented(app::PRIMARY_PANE).unwrap().0, geometry);
    type_text(&mut rt, "echo ACTIVE_$((3+8))");
    rt.key(Key::Enter.into());
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "ACTIVE_11")));
    assert_eq!(rt.state.focused_id(), focused);
    rt.frame(4.);
    rt.frame(0.5);
    assert!(rt.find("notice").is_none());
    assert_eq!(rt.presented(app::PRIMARY_PANE).unwrap().0, geometry);
}

#[test]
fn overview_moves_across_cards_and_returns_to_ungrouped_tabs() {
    let mut rt = runtime(state_with_terminal());
    let root = rt.state.focused_id();
    for _ in 0..5 {
        rt.state.new_page("local");
    }
    let pages = rt.state.config.pages.clone();
    rt.state.collapsed.insert("local".into());
    rt.state.sidebar_open = false;
    let original = rt.state.focused_id().unwrap();
    rt.frame(0.);
    rt.frame(0.5);
    let grid = rt.state.grid[0];
    rt.key(Key::Command('k').into());
    rt.frame(1.);
    rt.frame(1.4);
    assert!(rt.find("overview-machine-local").is_some());
    assert!(rt.find(&format!("overview-page-{}", pages[5].id)).is_some());
    assert!(rt.find(&format!("overview-terminal-{original}")).is_some());
    assert_eq!(rt.state.grid[0], grid);
    rt.key(Key::Left.into());
    rt.frame(1.5);
    rt.key(Key::Up.into());
    rt.frame(1.6);
    rt.key(Key::Escape.into());
    rt.frame(1.9);
    assert_eq!(rt.state.focused_id(), Some(original));
    assert!(!rt.state.sidebar_open);
    assert!(rt.state.collapsed.contains("local"));

    rt.key(Key::Command('k').into());
    rt.frame(2.);
    rt.frame(2.4);
    // Focused terminal on pages[5] -> Left selects config pages[5], Up x4 selects pages[1].
    rt.key(Key::Left.into());
    rt.frame(2.45);
    for _ in 0..4 {
        rt.key(Key::Up.into());
        rt.frame(2.5);
    }
    rt.key(Key::Enter.into());
    rt.frame(3.);
    rt.frame(3.4);
    assert_eq!(rt.state.active_page_id(), pages[1].id);
    assert!(rt.state.sidebar_open);
    assert!(!rt.state.collapsed.contains("local"));
    assert!(rt.find(&format!("page-{}", pages[1].id)).is_some());
    press_button(&mut rt, "machine-open-local");
    rt.frame(3.8);
    assert_eq!(rt.state.focused_id(), root);
    assert_eq!(rt.state.sessions.len(), 6);
    assert_eq!(rt.state.config.pages.len(), 6);
}

#[test]
fn overview_horizontal_tree_organizes_machines_configs_and_terminal_titles() {
    let mut cfg = local_config();
    let local_machine = cfg.machines[0].clone();
    let local_root_id = cfg.pages[0].id.clone();
    let work = config::WorkPage::new("Backend", &local_machine);
    let work_id = work.id.clone();
    let remote = config::Machine::ssh("GPU", "gpu.example.invalid");
    let remote_id = remote.id.clone();
    let remote_page = config::WorkPage::new("Training", &remote);
    let remote_page_id = remote_page.id.clone();
    cfg.pages.push(work);
    cfg.upsert_machine(remote);
    cfg.pages.push(remote_page);

    let mut state = AppState::with_config(cfg);
    state.select_page(&local_root_id);
    state.add_terminal();
    state.select_page(&work_id);
    state.add_terminal();
    let t1 = state.focused_id().unwrap();
    state.add_terminal();
    let t2 = state.focused_id().unwrap();
    let view = state.pages.get_mut(&work_id).unwrap();
    view.tab_meta.entry(t1).or_default().title = Some("api-server".into());
    view.tab_meta.entry(t2).or_default().title = Some("log-tail".into());
    state.select_page(&local_root_id);

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.state.open_switcher();
    rt.frame(0.2);

    assert!(rt.find("overview-tree-canvas").is_some());
    let m_local = rt.presented("overview-machine-local").unwrap().0;
    let p_work = rt.presented(&format!("overview-page-{work_id}")).unwrap().0;
    let t1_rect = rt.presented(&format!("overview-terminal-{t1}")).unwrap().0;
    assert!(rt.find(&format!("overview-terminal-{t2}")).is_some());
    assert!(
        rt.find(&format!("overview-machine-{remote_id}")).is_none(),
        "offline remote machine must be hidden from the overview tree"
    );
    assert!(
        rt.find(&format!("overview-page-{remote_page_id}"))
            .is_none(),
        "offline remote page must be hidden from the overview tree"
    );
    assert!(
        m_local[0] + m_local[2] < p_work[0] && p_work[0] + p_work[2] < t1_rect[0],
        "expected left-to-right non-overlapping tree order: machine={m_local:?} page={p_work:?} terminal={t1_rect:?}"
    );
    let page_cy = p_work[1] + p_work[3] * 0.5;
    let work_tabs = rt.state.pages[&work_id].tabs.clone();
    assert_eq!(work_tabs.len(), 3);
    let mut terms_top = f32::MAX;
    let mut terms_bot = f32::MIN;
    for sid in work_tabs {
        let r = rt.presented(&format!("overview-terminal-{sid}")).unwrap().0;
        terms_top = terms_top.min(r[1]);
        terms_bot = terms_bot.max(r[1] + r[3]);
    }
    let terms_mid = (terms_top + terms_bot) * 0.5;
    assert!(
        (page_cy - terms_mid).abs() < 1.0,
        "expected page node vertically centered against all terminals: page_cy={page_cy} terms_mid={terms_mid}"
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.text.as_deref() == Some("api-server"))
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.text.as_deref() == Some("log-tail"))
    );

    // Clicking the terminal leaf jumps directly to that (page_id, session_id).
    let term_wrapper = rt
        .elements()
        .iter()
        .position(|e| e.key.as_deref() == Some(&format!("overview-terminal-{t1}")))
        .unwrap();
    let btn_key = rt
        .elements()
        .iter()
        .find(|e| {
            e.parent == Some(term_wrapper)
                && e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("switch-item-"))
        })
        .and_then(|e| e.key.clone())
        .unwrap();
    press_button(&mut rt, &btn_key);
    rt.frame(0.4);
    assert_eq!(rt.state.active_page_id(), work_id);
    assert_eq!(rt.state.focused_id(), Some(t1));
}

#[test]
fn overview_tree_is_pure_connected_terminal_navigation_without_network_clutter() {
    use crate::network_state::{
        CachedTerminalNet, TerminalNetCapability, TerminalNetDriver, TerminalNetHealth,
        TerminalNetRequested, TerminalNetworkInfo,
    };
    use crate::terminal::{SessionStatus, TerminalSession};

    let mut cfg = local_config();
    let offline = config::Machine::ssh("OfflineGPU", "ops@offline.example.invalid");
    let offline_id = offline.id.clone();
    let offline_page = config::WorkPage::new("IdlePage", &offline);
    cfg.upsert_machine(offline);
    cfg.pages.push(offline_page);

    let mut prod = config::Machine::ssh("Prod", "ops@prod.example.invalid");
    prod.proxy_jump = Some("bastion.example.invalid".into());
    let prod_id = prod.id.clone();
    let prod_page = config::WorkPage::new("Service", &prod);
    let prod_page_id = prod_page.id.clone();
    cfg.upsert_machine(prod);
    cfg.pages.push(prod_page);

    let mut state = AppState::with_config(cfg);
    let sid = state.next_id;
    state.next_id += 1;
    let mut term = TerminalSession::pending(
        sid,
        prod_page_id.clone(),
        std::path::PathBuf::from("/srv/app"),
        "ops@prod.example.invalid".into(),
        None,
    );
    term.disconnect(SessionStatus::Connecting("connecting".into()));
    state.sessions.push(term);
    state
        .pages
        .entry(prod_page_id.clone())
        .or_default()
        .tabs
        .push(sid);
    state.net_ui.session_meta.insert(
        sid,
        CachedTerminalNet {
            info: TerminalNetworkInfo {
                requested: TerminalNetRequested::Auto,
                actual_driver: TerminalNetDriver::Ebpf,
                health: TerminalNetHealth::Working,
                capability: TerminalNetCapability::DualStack,
                reason: None,
                upstream_port: Some(18432),
                upstream_generation: 1,
                cgroup_id: None,
            },
            helper_generation: 0,
        },
    );

    let probe = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let local_port = probe.local_addr().unwrap().port();
    drop(probe);
    state.net_ui.forward_remote = rune::TextEdit::new("127.0.0.1:8080");
    state.net_ui.forward_local = rune::TextEdit::new(local_port.to_string());
    assert!(state.submit_manual_forward(&prod_id));
    let fwd_id = state.forwards.list()[0].id;
    let expected_url = format!("http://127.0.0.1:{local_port}/");

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.state.open_switcher();
    rt.frame(0.2);

    assert!(rt.find("overview-machine-local").is_none());
    assert!(rt.find(&format!("overview-machine-{offline_id}")).is_none());
    assert!(rt.find(&format!("overview-machine-{prod_id}")).is_some());
    assert!(rt.find(&format!("overview-page-{prod_page_id}")).is_some());
    assert!(rt.find(&format!("overview-terminal-{sid}")).is_some());
    assert!(rt.find("overview-status-strip").is_some());
    assert!(rt.find(&format!("overview-net-{prod_id}")).is_none());
    assert!(rt.find(&format!("overview-forward-{fwd_id}")).is_none());
    let overlay_rect = rt.presented("overlay").unwrap().0;
    let dialog_rect = rt.presented("dialog").unwrap().0;
    assert!(
        (dialog_rect[0] - overlay_rect[0]).abs() < 1.0
            && (dialog_rect[2] - overlay_rect[2]).abs() < 1.0
            && (dialog_rect[3] - overlay_rect[3]).abs() < 1.0,
        "overview overlay must cover the full window: overlay={overlay_rect:?} dialog={dialog_rect:?}"
    );

    let elements = rt.elements();
    let overview_root = elements
        .iter()
        .position(|e| e.key.as_deref() == Some("quick-switcher"))
        .unwrap();
    let mut in_overview = vec![false; elements.len()];
    in_overview[overview_root] = true;
    for idx in 0..elements.len() {
        let mut cur = elements[idx].parent;
        while let Some(p) = cur {
            if in_overview[p] {
                in_overview[idx] = true;
                break;
            }
            cur = elements[p].parent;
        }
    }
    let texts: Vec<&str> = elements
        .iter()
        .enumerate()
        .filter(|(idx, e)| in_overview[*idx] && !e.exiting)
        .filter_map(|(_, e)| e.text.as_deref())
        .collect();
    let msgs = rt.state.appearance().language.messages();
    let jump_label = tr!(@get msgs, "servers.routeKindJump");
    let connecting_label = tr!(@get msgs, "switch.treeConnecting");
    let signal_key = format!("overview-term-signal-{sid}");
    let signal_el = elements
        .iter()
        .enumerate()
        .find(|(idx, e)| in_overview[*idx] && !e.exiting && e.key.as_deref() == Some(&signal_key))
        .map(|(_, e)| e)
        .expect("terminal status icon must render inside overview");
    assert_eq!(
        signal_el.label.as_deref(),
        Some(connecting_label),
        "terminal status icon should carry the Connecting accessibility label"
    );
    assert!(
        !texts.contains(&expected_url.as_str()),
        "shared forward URL must not clutter overview: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("127.0.0.1:8080")),
        "forward target must not clutter overview: {texts:?}"
    );
    assert!(
        !texts.contains(&jump_label),
        "route badge must not clutter overview: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("eBPF")),
        "terminal network badge must not clutter overview: {texts:?}"
    );
    rt.state.forwards.shutdown();
}

#[test]
fn settings_servers_topology_shows_configured_servers_route_counts_and_relay_structure() {
    use crate::config::{Machine, RelayRoute, Route, RoutePolicy};

    let mut cfg = local_config();
    let mut multi = Machine::ssh("Cluster", "10.0.0.10");
    multi.route_policy = RoutePolicy::Priority;
    let mut jump_route = Route::new("公网跳板", "203.0.113.9");
    jump_route.proxy_jump = Some("bastion.example.invalid".into());
    multi.routes.push(jump_route);
    let multi_id = multi.id.clone();
    let multi_routes = multi.all_routes();

    let jump_host = Machine::ssh("Bastion", "bastion.example.invalid");
    let jump_id = jump_host.id.clone();

    let mut relay_target = Machine::ssh("Intranet", "192.168.10.20");
    relay_target.unified_routes = true;
    relay_target.routes.push(Route {
        id: "r-relay".into(),
        label: "中继通道".into(),
        host: "192.168.10.20".into(),
        user: None,
        port: None,
        identity_file: None,
        proxy_jump: None,
        relay: Some(RelayRoute {
            jump_machine_id: Some(jump_id.clone()),
            server: "bastion.example.invalid:7443".into(),
            node: "node-a".into(),
            token: "tok-123".into(),
        }),
    });
    let relay_id = relay_target.id.clone();

    cfg.upsert_machine(multi);
    cfg.upsert_machine(jump_host);
    cfg.upsert_machine(relay_target);

    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.state.open_servers_settings();
    rt.frame(0.2);

    assert!(rt.find("servers-topology-metrics").is_some());
    assert!(rt.find("servers-metric-configured").is_some());
    assert!(rt.find("servers-metric-online").is_some());
    assert!(rt.find("servers-metric-routes").is_some());
    assert!(rt.find("servers-metric-indirect").is_some());

    assert!(rt.find("servers-topology-canvas").is_some());
    let local_rect = rt.presented("topo-node-local").unwrap().0;
    let jump_rect = rt.presented(&format!("topo-node-{jump_id}")).unwrap().0;
    let relay_rect = rt.presented(&format!("topo-node-{relay_id}")).unwrap().0;
    let multi_rect = rt.presented(&format!("topo-node-{multi_id}")).unwrap().0;
    assert!(
        local_rect[0] + local_rect[2] < jump_rect[0] && jump_rect[0] + jump_rect[2] < relay_rect[0],
        "expected non-overlapping relay hop ordering: local={local_rect:?} jump={jump_rect:?} relay={relay_rect:?}"
    );
    let local_cy = local_rect[1] + local_rect[3] * 0.5;
    let children_mid = (multi_rect[1].min(jump_rect[1])
        + (multi_rect[1] + multi_rect[3]).max(jump_rect[1] + jump_rect[3]))
        * 0.5;
    assert!(
        (local_cy - children_mid).abs() < 1.0,
        "expected local node vertically centered against roots: local_cy={local_cy} children_mid={children_mid}"
    );

    // Scroll to server directory cards and verify route counts, rows, and policy toggle.
    rt.update(|_, tx| tx.scroll_into_view(format!("server-routes-count-{multi_id}")));
    rt.frame(0.3);
    assert!(
        rt.find(&format!("server-routes-count-{multi_id}"))
            .is_some()
    );
    for route in &multi_routes {
        assert!(
            rt.find(&format!("server-route-{multi_id}-{}", route.id))
                .is_some()
        );
    }
    rt.update(|_, tx| tx.scroll_into_view(format!("server-route-{relay_id}-r-relay")));
    rt.frame(0.35);
    assert!(
        rt.find(&format!("server-route-{relay_id}-r-relay"))
            .is_some()
    );

    rt.update(|_, tx| tx.scroll_into_view(format!("server-route-policy-{multi_id}")));
    rt.frame(0.4);
    press_button(&mut rt, &format!("server-route-policy-{multi_id}"));
    rt.frame(0.45);
    assert_eq!(
        rt.state.config.machine(&multi_id).unwrap().route_policy,
        RoutePolicy::Fastest
    );
}

#[cfg(unix)]
#[test]
fn program_reports_surface_only_on_their_own_tab_page_or_collapsed_machine() {
    let mut rt = runtime(state_with_terminal());
    rt.state.new_page("local");
    let page = rt.state.active_page_id();
    let id = rt.state.focused_id().unwrap();
    rt.state.add_terminal();
    rt.frame(0.);
    rt.state
        .session(id)
        .unwrap()
        .send("printf '\\033]7501;state=blocked:kind=question\\007'\r");
    assert!(wait(&mut rt, |s| s
        .session(id)
        .unwrap()
        .program_signal()
        .is_some()));
    rt.frame(1.);
    assert!(rt.find(&format!("tab-signal-{id}")).is_some());
    assert!(rt.find("notice").is_none());
    rt.state.connect_machine("local");
    rt.frame(1.5);
    rt.frame(1.9);
    assert!(rt.find(&format!("page-signal-{page}")).is_some());
    rt.key(Key::Command('k').into());
    rt.frame(0.25);
    rt.frame(0.4);
    assert!(rt.find(&format!("overview-signal-{page}")).is_some());
    rt.key(Key::Escape.into());
    rt.frame(0.4);
    press_button(&mut rt, "machine-toggle-local");
    rt.frame(2.3);
    rt.frame(2.8);
    assert!(rt.find("machine-signal-local").is_some());
    assert!(rt.state.config.active_page().is_root());
    rt.state
        .session(id)
        .unwrap()
        .send("printf '\\033]7501;state=clear\\007'\r");
    assert!(wait(&mut rt, |s| s
        .session(id)
        .unwrap()
        .program_signal()
        .is_none()));
    rt.frame(3.4);
    assert!(rt.find("machine-signal-local").is_none());
    assert!(rt.find("notice").is_none());
}

#[test]
fn sidebar_delete_confirms_the_chosen_page_without_switching_to_it() {
    let mut state = state_with_terminal();
    state.new_page("local");
    let target = state.active_page_id();
    let target_tab = state.focused_id().unwrap();
    state.new_page("local");
    let active = state.active_page_id();
    let active_tab = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.);
    rt.frame(0.4);
    for cancel in [true, false] {
        press_button(&mut rt, &format!("menu-page-{target}"));
        rt.frame(0.4);
        press_button(&mut rt, &format!("page-delete-{target}"));
        rt.frame(0.4);
        rt.frame(0.4);
        assert!(rt.find("remove-prompt").is_some());
        assert!(rt.find("context-menu").is_none());
        assert!(rt.find("form-save").is_none());
        assert_eq!(focused_key(&rt).as_deref(), Some("confirm-cancel"));
        assert_eq!(rt.state.active_page_id(), active);
        assert!(rt.state.session(target_tab).is_some());
        if cancel {
            rt.key(Key::Escape.into());
        } else {
            press_button(&mut rt, "confirm-remove");
        }
        rt.frame(0.4);
        assert!(matches!(rt.state.panel, app::Panel::None));
        assert_eq!(rt.state.config.page(&target).is_some(), cancel);
        assert_eq!(rt.state.session(target_tab).is_some(), cancel);
        assert_eq!(rt.state.active_page_id(), active);
        assert_eq!(rt.state.focused_id(), Some(active_tab));
    }
}

#[test]
fn sidebar_keeps_the_last_page() {
    let mut state = state_with_terminal();
    let page = state.active_page_id();
    assert!(state.config.rename_page(&page, "only workspace"));
    let mut rt = runtime(state);
    rt.frame(0.);
    rt.frame(0.4);
    press_button(&mut rt, &format!("menu-page-{page}"));
    rt.frame(0.4);
    assert!(rt.find(&format!("page-settings-{page}")).is_some());
    assert!(rt.find(&format!("page-delete-{page}")).is_none());
    rt.state.request_delete();
    assert!(rt.state.confirm_delete.is_none());
}

#[test]
fn removal_prompt_keeps_the_draft_and_requires_a_separate_action() {
    let mut state = state_with_terminal();
    let local = state.config.active_page().machine_id.clone();
    state.new_page(&local);
    let page = state.active_page_id();
    state.open_page_settings(&page);
    state.form_field(0).text = "unsaved".into();
    let mut rt = runtime(state);
    rt.set_viewport((520., 360.), 1.);
    rt.frame(0.);
    rt.frame(0.4);
    rt.update(|state, _| {
        let field = state.form_field(0);
        field.anchor = 2;
        field.focus = 7;
    });
    rt.frame(0.5);
    press_button(&mut rt, "form-delete");
    rt.frame(0.6);
    rt.frame(0.9);
    assert!(rt.find("remove-prompt").is_some());
    assert!(rt.find("form-delete").is_none());
    assert!(rt.find("confirm-remove").is_some());
    assert_eq!(focused_key(&rt).as_deref(), Some("confirm-cancel"));
    rt.key(Key::Enter.into());
    rt.key(KeyEvent {
        key: Key::Command('s'),
        mods: rune::Mods::CMD,
    });
    rt.frame(1.0);
    assert!(rt.state.confirm_delete.is_some());
    assert_ne!(rt.state.config.page(&page).unwrap().name, "unsaved");
    rt.key(Key::Escape.into());
    rt.frame(1.1);
    rt.frame(1.4);
    assert!(rt.state.confirm_delete.is_none());
    assert_eq!(rt.state.form_field(0).text, "unsaved");
    assert_eq!(rt.state.form_field(0).anchor, 2);
    assert_eq!(rt.state.form_field(0).focus, 7);
    assert_eq!(focused_key(&rt).as_deref(), Some("form-field-0"));
    press_button(&mut rt, "form-delete");
    rt.frame(1.6);
    rt.frame(1.9);
    rt.key(Key::Tab.into());
    rt.frame(2.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("confirm-remove"));
    rt.key(Key::Enter.into());
    rt.frame(2.1);
    assert!(rt.state.config.page(&page).is_none());
    assert!(matches!(rt.state.panel, app::Panel::None));
}

#[test]
fn removal_prompt_stays_bounded_in_light_dark_and_narrow_windows() {
    for theme in [
        crate::appearance::Theme::Dark,
        crate::appearance::Theme::Light,
    ] {
        let mut state = state_with_terminal();
        state.config.appearance.theme = theme;
        let local = state.config.active_page().machine_id.clone();
        state.new_page(&local);
        let page = state.active_page_id();
        state.open_page_settings(&page);
        let mut rt = runtime(state);
        rt.set_viewport((520., 360.), 1.);
        rt.frame(0.);
        rt.frame(0.4);
        press_button(&mut rt, "form-delete");
        rt.frame(0.8);
        rt.frame(1.1);
        let (rect, _) = rt.presented("remove-prompt").unwrap();
        assert!(rect[0] >= 0. && rect[1] >= 0., "{theme:?}: {rect:?}");
        assert!(rect[0] + rect[2] <= 520. && rect[1] + rect[3] <= 360.);
        assert_eq!(focused_key(&rt).as_deref(), Some("confirm-cancel"));
        assert!(rt.find("confirm-remove").is_some());
        rt.key(Key::Escape.into());
        rt.frame(1.5);
        assert!(rt.state.config.page(&page).is_some());
    }
}

#[cfg(unix)]
#[test]
fn latency_preview_follows_the_draft_and_picker_without_starting_a_shell() {
    use crate::latency::{Endpoint, Reading};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.);
    assert!(rt.find("status-bar").is_none());
    assert!(rt.find("tools-latency").is_none());
    rt.state.open_machine_form(None);
    rt.state.form_field(1).text = format!("ssh -p {port} demo@127.0.0.1");
    let key = Endpoint::Ssh("demo@127.0.0.1".into(), Some(port));
    assert!(wait(&mut rt, |s| matches!(
        s.probes.get(&key),
        Some(Reading::Timed(_))
    )));
    assert!(rt.find("machine-latency").is_some());
    rt.update(|s, _| s.form_field(3).text = "0".into());
    rt.frame(2.);
    assert!(rt.find("machine-latency").is_none());
    rt.state.form_field(3).text.clear();
    assert!(rt.state.save_machine_form());
    rt.update(|s, _| s.open_connection_picker());
    rt.frame(2.1);
    rt.frame(2.6);
    assert!(rt.find("switch-latency-0").is_some());
    assert_eq!(rt.state.sessions.len(), 1);
    assert!(rt.state.focused_session().is_some_and(|s| !s.is_remote()));
}

#[test]
fn update_badge_opens_behavior_settings_and_persists_auto_check_toggle() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.);
    assert!(rt.find("update-available").is_none());

    rt.state.updater.status = crate::update::Status::Available(crate::update::AvailableUpdate {
        version: crate::update::Version::parse("0.2.0").unwrap(),
        tag: "v0.2.0".into(),
        html_url: "https://github.com/isitlive/retty/releases/tag/v0.2.0".into(),
        notes: "Auto-update support".into(),
        asset: Some(crate::update::ReleaseAsset {
            name: "retty-linux-x86_64.tar.gz".into(),
            download_url:
                "https://github.com/isitlive/retty/releases/download/v0.2.0/retty-linux-x86_64.tar.gz"
                    .into(),
            checksum_url:
                "https://github.com/isitlive/retty/releases/download/v0.2.0/retty-linux-x86_64.tar.gz.sha256"
                    .into(),
            size: 1024,
        }),
        install_mode: crate::update::InstallMode::UnixPortable {
            dir: std::path::PathBuf::from("/tmp/retty"),
        },
    });
    rt.frame(0.5);
    assert!(rt.find("update-available").is_some());

    press_button(&mut rt, "update-available");
    rt.frame(1.0);
    assert!(matches!(
        &rt.state.panel,
        app::Panel::Settings(form) if form.tab == crate::manage::SettingsTab::General
    ));
    assert!(rt.find("update-card").is_some());
    assert!(rt.find("update-install").is_some());
    assert!(rt.find("update-release-page").is_some());
    assert!(rt.state.config.auto_check_updates);

    rt.update(|_, tx| tx.scroll_into_view("setting-updates"));
    rt.frame(1.2);
    press_button(&mut rt, "setting-updates");
    rt.frame(1.4);
    assert!(rt.state.save_settings());
    assert!(!rt.state.config.auto_check_updates);
}

#[test]
fn sidebar_shows_tab_counts_for_workspaces_and_machines() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    // The root (default) workspace under local has 1 tab, shown on the machine row.
    assert!(rt.find("machine-count-local").is_some());
    assert!(rt.find("menu-machine-local").is_some());

    // Adding a second tab to the root workspace keeps the badge present and updates the count.
    rt.state.add_terminal();
    rt.frame(0.2);
    assert_eq!(rt.state.terminal_count("page-1"), 2);
    assert!(rt.find("machine-count-local").is_some());

    // Creating a named workspace adds its own count badge and menu button.
    rt.state.new_page("local");
    let page = rt.state.active_page_id();
    rt.state.add_terminal();
    rt.frame(0.4);
    assert_eq!(rt.state.terminal_count(&page), 2);
    assert!(rt.find(&format!("page-count-{page}")).is_some());
    assert!(rt.find(&format!("menu-page-{page}")).is_some());
    assert!(rt.find("machine-count-local").is_some());

    // Collapsing the machine hides child rows and aggregates the count on the machine header.
    press_button(&mut rt, "machine-toggle-local");
    rt.frame(0.6);
    assert!(rt.find(&format!("page-count-{page}")).is_none());
    assert!(rt.find("machine-count-local").is_some());
}

#[test]
fn multi_route_editor_and_tools_drawer_manage_routes_and_policy() {
    use crate::config::{Machine, RoutePolicy, WorkPage};
    use crate::manage::{ROUTE_FIELD_BASE, ROUTE_FIELD_STRIDE};

    let mut cfg = local_config();
    let mut machine = Machine::ssh("GPU", "10.0.0.10");
    machine.user = Some("dev".into());
    let host_id = machine.id.clone();
    let page = WorkPage::new("训练", &machine);
    #[cfg(unix)]
    let page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);

    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    // Simulate a dormant remote tab on this machine: organizing equal channels
    // must NOT be blocked by form.inUse on hosted daemon machines.
    #[cfg(unix)]
    {
        let mut remote_tab = terminal::TerminalSession::pending(
            state.next_id,
            page_id.clone(),
            std::path::PathBuf::from("~"),
            "dev@10.0.0.10".into(),
            None,
        );
        remote_tab.hosted_remote = true;
        remote_tab.disconnect(terminal::SessionStatus::Dormant);
        state.sessions.push(remote_tab);
        state.next_id += 1;
    }

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.state.open_machine_form(Some(&host_id));
    rt.frame(0.2);
    assert!(rt.find("machine-routes").is_some());
    assert!(rt.find("add-route").is_some());
    // Original first channel is already in the equal channel list and cannot be removed alone.
    assert!(rt.find("route-row-0").is_some());
    assert!(rt.find("route-remove-0").is_none());

    // Name the original first channel ("内网") and add two peer channels ("Tailscale", "公网" with ProxyJump).
    rt.state.form_field(ROUTE_FIELD_BASE).text = "内网".into();
    press_button(&mut rt, "add-route");
    rt.frame(0.3);
    press_button(&mut rt, "add-route");
    rt.frame(0.4);
    assert!(rt.find("route-policy-fastest").is_some());
    assert!(rt.find("route-down-0").is_some());
    assert!(rt.find("route-remove-0").is_some());
    press_button(&mut rt, "route-policy-fastest");
    rt.frame(0.45);

    rt.state
        .form_field(ROUTE_FIELD_BASE + ROUTE_FIELD_STRIDE)
        .text = "Tailscale".into();
    rt.state
        .form_field(ROUTE_FIELD_BASE + ROUTE_FIELD_STRIDE + 1)
        .text = "100.88.1.5".into();
    rt.state
        .form_field(ROUTE_FIELD_BASE + ROUTE_FIELD_STRIDE + 2)
        .text = "2222".into();
    rt.state
        .form_field(ROUTE_FIELD_BASE + 2 * ROUTE_FIELD_STRIDE)
        .text = "公网跳板".into();
    rt.state
        .form_field(ROUTE_FIELD_BASE + 2 * ROUTE_FIELD_STRIDE + 1)
        .text = "ops@203.0.113.9".into();
    rt.state
        .form_field(ROUTE_FIELD_BASE + 2 * ROUTE_FIELD_STRIDE + 3)
        .text = "bastion.example.com".into();

    // Move channel 2 ("公网跳板") all the way above channel 0 ("内网"): no primary hierarchy!
    let (px, py) = rt.find("panel").unwrap();
    rt.wheel_event(rune::WheelEvent::new(0.0, -240.0).at(px, py));
    rt.frame(0.48);
    assert!(rt.find("route-up-2").is_some());
    press_button(&mut rt, "route-up-2");
    rt.frame(0.5);
    rt.wheel_event(rune::WheelEvent::new(0.0, 240.0).at(px, py));
    rt.frame(0.52);
    press_button(&mut rt, "route-up-1");
    rt.frame(0.6);
    assert!(rt.state.save_machine_form());

    let saved = rt.state.config.machine(&host_id).unwrap().clone();
    assert!(saved.unified_routes);
    assert_eq!(saved.route_policy, RoutePolicy::Fastest);
    assert_eq!(saved.routes.len(), 3);
    assert_eq!(saved.routes[0].label, "公网跳板");
    assert_eq!(saved.routes[0].host, "203.0.113.9");
    assert_eq!(saved.routes[0].user.as_deref(), Some("ops"));
    assert_eq!(
        saved.routes[0].proxy_jump.as_deref(),
        Some("bastion.example.com")
    );
    assert_eq!(saved.routes[1].label, "内网");
    assert_eq!(saved.routes[1].host, "10.0.0.10");
    assert_eq!(saved.routes[2].label, "Tailscale");
    assert_eq!(saved.routes[2].host, "100.88.1.5");
    assert_eq!(saved.routes[2].port, Some(2222));

    // Reopening the machine form surfaces the per-channel user@host and proxy_jump cleanly.
    rt.state.open_machine_form(Some(&host_id));
    rt.frame(0.7);
    assert_eq!(rt.state.form_field(ROUTE_FIELD_BASE).text, "公网跳板");
    assert_eq!(
        rt.state.form_field(ROUTE_FIELD_BASE + 1).text,
        "ops@203.0.113.9"
    );
    assert_eq!(
        rt.state.form_field(ROUTE_FIELD_BASE + 3).text,
        "bastion.example.com"
    );
    rt.state.dismiss_panel();
    rt.frame(0.8);

    // Open the tools drawer for this multi-channel machine and toggle route policy live.
    rt.state.tools_machine = Some(host_id.clone());
    rt.state.tools_open = true;
    rt.frame(1.0);
    rt.frame(1.2);
    assert!(rt.find("tools-routes").is_some());
    for route in &saved.routes {
        assert!(rt.find(&format!("tools-route-{}", route.id)).is_some());
    }
    assert!(rt.find("tools-route-policy").is_some());

    press_button(&mut rt, "tools-route-policy");
    rt.frame(1.4);
    assert_eq!(
        rt.state.config.machine(&host_id).unwrap().route_policy,
        RoutePolicy::Priority
    );
}

#[cfg(unix)]
#[test]
fn remote_latency_only_appears_inside_the_tools_drawer() {
    use crate::config::{Machine, WorkPage};
    use crate::latency::{Endpoint, Reading};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut cfg = local_config();
    let mut machine = Machine::ssh("forgets", "127.0.0.1");
    machine.port = Some(port);
    let host_id = machine.id.clone();
    let page = WorkPage::default_for(&machine);
    let page_id = page.id.clone();
    cfg.active_page_id = page_id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);

    let mut state = AppState::with_config(cfg);
    let mut remote_tab = terminal::TerminalSession::pending(
        state.next_id,
        page_id.clone(),
        std::path::PathBuf::from("~"),
        "ssh forgets".into(),
        None,
    );
    remote_tab.hosted_remote = true;
    remote_tab.disconnect(terminal::SessionStatus::Connecting("connecting".into()));
    state.sessions.push(remote_tab);
    let view = state.pages.entry(page_id).or_default();
    view.tabs.push(state.next_id);
    view.active = Some(state.next_id);
    state.next_id += 1;

    let mut rt = runtime(state);
    rt.frame(0.0);
    assert!(rt.find("status-bar").is_none());
    assert!(rt.find("status-size").is_none());
    assert!(rt.find(&format!("machine-connecting-{host_id}")).is_some());

    let key = Endpoint::Ssh("127.0.0.1".into(), Some(port));
    assert!(wait(&mut rt, |s| matches!(
        s.probes.get(&key),
        Some(Reading::Timed(_))
    )));
    assert!(rt.find(&format!("machine-latency-{host_id}")).is_none());
    assert!(rt.find("tools-latency").is_none());
    assert!(rt.find("tools-card-latency").is_none());
    press_button(&mut rt, "toggle-tools");
    rt.frame(1.0);
    assert!(rt.find("tools-card-latency").is_some());
    assert!(rt.state.tools_open);
    assert!(rt.find("tools").is_some());
    assert_eq!(rt.state.config.active_page().machine_id, host_id);

    // Settings -> General displays the desktop's built-in daemon fingerprint & payload status.
    #[cfg(unix)]
    {
        assert_eq!(
            retty_daemon::short_build_id("1.0.0+protocol.12+abcdef0123456789"),
            "1.0.0 · p12 · abcdef01"
        );
        rt.state.open_update_settings();
        rt.key(KeyEvent::from(Key::Function(1))); // trigger frame rebuild cleanly
        rt.frame(1.2);
        assert!(rt.find("update-daemon-version").is_some());
        rt.key(KeyEvent::from(Key::Escape));
        rt.frame(1.3);

        // Sidebar machine menu offers one-click Disconnect for active remote machines.
        assert!(!rt.state.tools_open);
        press_button(&mut rt, &format!("menu-machine-{host_id}"));
        rt.frame(1.5);
        assert!(rt.find(&format!("machine-disconnect-{host_id}")).is_some());
        press_button(&mut rt, &format!("machine-disconnect-{host_id}"));
        rt.frame(1.6);
        assert!(!rt.state.machine_active(&host_id));
    }
}

#[test]
fn relay_route_editor_copies_agent_command_and_probes_live_relay_rtt() {
    use crate::config::{Machine, WorkPage};
    use crate::latency::{Endpoint, Reading};
    use crate::manage::ROUTE_FIELD_BASE;
    use retty_net::relay::{AgentConfig, RelayAgent, RelayServer, generate_token};

    let token = generate_token();
    let server = RelayServer::start("127.0.0.1:0", token.clone()).unwrap();
    let relay_addr = server.local_addr().to_string();
    let mut agent = RelayAgent::start(AgentConfig::new(
        relay_addr.clone(),
        "office-gpu".into(),
        token.clone(),
        "127.0.0.1:1".into(),
    ))
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !agent.is_connected() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(agent.is_connected());

    let mut cfg = local_config();
    let machine = Machine::ssh("Office GPU", "10.0.0.5");
    let host_id = machine.id.clone();
    let page = WorkPage::new("工作区", &machine);
    cfg.upsert_machine(machine);
    cfg.pages.push(page);

    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.state.open_machine_form(Some(&host_id));
    rt.frame(0.2);
    assert!(rt.find("add-relay-route").is_some());

    press_button(&mut rt, "add-relay-route");
    rt.frame(0.3);
    let (px, py) = rt.find("panel").unwrap();
    rt.wheel_event(rune::WheelEvent::new(0.0, -320.0).at(px, py));
    rt.frame(0.35);

    let relay_base = ROUTE_FIELD_BASE + manage::ROUTE_FIELD_STRIDE;
    rt.state.form_field(relay_base).text = "镜面中继".into();
    rt.state.form_field(relay_base + 1).text = relay_addr.clone();
    rt.state.form_field(relay_base + 2).text = "office-gpu".into();
    rt.state.form_field(relay_base + 3).text = token.clone();
    rt.frame(0.4);

    // Clicking copy-relay-cmd-1 copies the one-line intranet agent command.
    press_button(&mut rt, "copy-relay-cmd-1");
    rt.frame(0.45);
    assert!(rt.state.notice.is_some());
    assert!(rt.state.save_machine_form());

    let saved = rt.state.config.machine(&host_id).unwrap().clone();
    assert_eq!(saved.routes.len(), 2);
    let relay_route_id = saved.routes[1].id.clone();
    let saved_relay = saved.routes[1].relay.as_ref().unwrap();
    assert_eq!(saved_relay.server, relay_addr);
    assert_eq!(saved_relay.node, "office-gpu");
    assert_eq!(saved_relay.token, token);

    // Tools drawer probes the relay route end-to-end and shows live RTT.
    rt.state.tools_machine = Some(host_id.clone());
    rt.state.tools_open = true;
    let endpoint = Endpoint::Relay {
        server: relay_addr,
        node: "office-gpu".into(),
        token,
    };
    assert!(wait(&mut rt, |s| matches!(
        s.probes.get(&endpoint),
        Some(Reading::Timed(_))
    )));
    assert!(rt.find(&format!("tools-route-{relay_route_id}")).is_some());
    // Simplified tools drawer omits the verbose legacy telemetry table.
    assert!(rt.find("latency-details").is_none());
    agent.stop();
}

#[test]
fn jump_relay_route_picks_existing_machine_and_shares_token() {
    use crate::config::{Machine, WorkPage};

    let mut cfg = local_config();
    let vps = Machine::ssh("forgets", "203.0.113.10");
    let vps_id = vps.id.clone();
    let gpu = Machine::ssh("office-gpu", "192.168.1.50");
    let gpu_id = gpu.id.clone();
    cfg.upsert_machine(vps);
    cfg.pages.push(WorkPage::default_for(&cfg.machines[1]));
    cfg.upsert_machine(gpu);
    cfg.pages.push(WorkPage::default_for(&cfg.machines[2]));

    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    let mut rt = runtime(state);
    rt.frame(0.0);

    // Open office-gpu settings and click "添加中继通道".
    rt.state.open_machine_form(Some(&gpu_id));
    rt.frame(0.2);
    press_button(&mut rt, "add-relay-route");
    rt.frame(0.3);
    let (px, py) = rt.find("panel").unwrap();
    rt.wheel_event(rune::WheelEvent::new(0.0, -320.0).at(px, py));
    rt.frame(0.35);

    // Automatically picked `forgets` as the Jump Server (channel 1) while still nameable.
    assert!(rt.find("route-jump-1").is_some());
    assert!(rt.find("gen-relay-token-1").is_none());
    rt.state
        .form_field(manage::ROUTE_FIELD_BASE + manage::ROUTE_FIELD_STRIDE)
        .text = "公司跳板".into();

    // Saving persists both equal channels and stores the shared token on the jump machine.
    assert!(rt.state.save_machine_form());
    let saved_gpu = rt.state.config.machine(&gpu_id).unwrap();
    assert_eq!(saved_gpu.routes.len(), 2);
    assert_eq!(saved_gpu.routes[1].label, "公司跳板");
    let relay = saved_gpu.routes[1].relay.as_ref().unwrap();
    assert_eq!(relay.jump_machine_id.as_deref(), Some(vps_id.as_str()));
    assert_eq!(relay.server, "203.0.113.10:7443");
    assert_eq!(relay.node, "office-gpu");
    let saved_vps = rt.state.config.machine(&vps_id).unwrap();
    assert_eq!(saved_vps.relay_token.as_deref(), Some(relay.token.as_str()));

    // Cycling jump selector switches cleanly to custom mode and back.
    rt.state.open_machine_form(Some(&gpu_id));
    rt.frame(0.3);
    rt.frame(0.3);
    assert!(rt.find("route-jump-1").is_some());
    press_button(&mut rt, "route-jump-1");
    rt.frame(0.2);
    assert!(rt.find("gen-relay-token-1").is_some());
    press_button(&mut rt, "route-jump-1");
    rt.frame(0.2);
    assert!(rt.find("gen-relay-token-1").is_none());
}

#[cfg(unix)]
#[test]
fn unified_right_drawer_switches_between_connections_and_inbox_without_left_entry() {
    let mut rt = runtime(state_with_terminal());
    rt.state.sidebar_open = true;
    rt.frame(0.0);

    // No left-sidebar inbox button or duplicate top-bar bell: one compact pure-icon Activity entry.
    assert!(rt.find("inbox").is_none());
    assert!(rt.find("quick-inbox").is_none());
    assert!(rt.find("toggle-notifications").is_none());
    let (toggle_rect, _) = rt.presented("toggle-tools").expect("toggle-tools visible");
    assert!(
        toggle_rect[2] <= 32.0
            && (toggle_rect[2] - 30.0).abs() < 0.5
            && (toggle_rect[3] - 30.0).abs() < 0.5,
        "pure-icon Activity button without unread badge should match SIDE 30x30 chrome: {toggle_rect:?}"
    );

    // Clicking the top-right toggle opens the unified right drawer on Connections.
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.3);
    assert!(rt.state.tools_open);
    assert!(rt.state.connections_open());
    assert!(rt.find("tools").is_some());
    assert!(rt.find("drawer-tab-connections").is_some());
    assert!(rt.find("drawer-tab-inbox").is_some());

    // Switching to Inbox happens in-place inside the same right drawer.
    press_button(&mut rt, "drawer-tab-inbox");
    rt.frame(0.5);
    assert!(rt.state.inbox_open());
    assert!(rt.find("inbox-panel").is_some());
    assert!(rt.find("tools").is_none());

    // Switching back to Connections works seamlessly inside the same drawer.
    press_button(&mut rt, "drawer-tab-connections");
    rt.frame(0.7);
    assert!(rt.state.connections_open());
    assert!(rt.find("tools").is_some());
    assert!(rt.find("inbox-panel").is_none());

    // Cmd+Shift+I jumps to Inbox while open, and pressing it again closes the drawer.
    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods::CMD | rune::Mods::SHIFT,
    });
    rt.frame(0.9);
    assert!(rt.state.inbox_open());

    rt.key(KeyEvent {
        key: Key::Command('i'),
        mods: rune::Mods::CMD | rune::Mods::SHIFT,
    });
    rt.frame(1.1);
    assert!(!rt.state.tools_open);
}

#[test]
fn dimensions_only_appear_on_resize_then_expire() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.);
    rt.frame(0.2);
    assert!(rt.find("terminal-resize-hint").is_none());
    rt.set_viewport((936., 624.), 1.);
    rt.frame(0.1);
    rt.frame(0.1);
    assert!(rt.find("terminal-resize-hint").is_some());
    assert!(rt.state.terminal_active());
    rt.frame(1.);
    assert!(rt.find("terminal-resize-hint").is_none());
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.2);
    assert!(rt.find("tools-session-detail").is_some());
    assert!(rt.find("terminal-resize-hint").is_none());
}

#[test]
fn notification_center_archives_bursts_jumps_to_session_and_clears() {
    use crate::core::notify::{NotifyEvent, SessionActivity, SessionSignalSnapshot};

    let mut state = state_with_terminal();
    let first = state.focused_id().unwrap();
    state.add_terminal();
    let second = state.focused_id().unwrap();
    state.activate_terminal(first);
    let page_id = state.active_page_id();

    let mut rt = runtime(state);
    rt.frame(0.0);

    // Fire 5 alerts across distinct sessions (beyond HUD's 3-card limit).
    for (idx, sid) in [second, 901, 902, 903, 904].into_iter().enumerate() {
        let base = SessionSignalSnapshot {
            session_id: sid,
            page_id: page_id.clone(),
            machine_name: "gpu-box".into(),
            tab_title: format!("worker-{idx}\n/home/hw/work"),
            agent_name: Some(format!("Agent-{idx}")),
            activity: SessionActivity::Working,
            bell_count: 0,
        };
        let fx0 = rt
            .state
            .notify_core
            .step(NotifyEvent::SessionObserved(base.clone()), 1.0 + idx as f64);
        rt.state.apply_notify_effects_for_test(fx0);
        let fx1 = rt.state.notify_core.step(
            NotifyEvent::SessionObserved(SessionSignalSnapshot {
                activity: if idx == 0 {
                    SessionActivity::Blocked
                } else {
                    SessionActivity::Done
                },
                ..base
            }),
            2.0 + idx as f64,
        );
        rt.state.apply_notify_effects_for_test(fx1);
    }
    // Advance virtual clock past Herdr settle delay (1s urgent / 5s Done).
    let fx_tick = rt.state.notify_core.step(NotifyEvent::Tick, 12.0);
    rt.state.apply_notify_effects_for_test(fx_tick);

    // Active HUD caps at 3 cards, but NotificationCenter retains all 5 alerts cleanly.
    assert_eq!(rt.state.notify_core.active_alerts().len(), 3);
    assert_eq!(rt.state.notify_center.records().len(), 5);
    assert_eq!(rt.state.notify_center.unread_count(), 5);
    assert!(
        rt.state
            .notify_center
            .records()
            .iter()
            .all(|r| !r.tab_title.contains('\n'))
    );

    rt.frame(10.0);
    // Unified pure-icon Activity button replaces the duplicate top-bar Bell and shows combined unread count.
    assert!(rt.find("toggle-notifications").is_none());
    assert!(rt.find("toggle-tools").is_some());
    assert!(rt.find("unread-count").is_some());

    // Clicking the unified Activity button smart-routes directly to Notifications when alerts are unread.
    press_button(&mut rt, "toggle-tools");
    rt.frame(10.2);
    assert!(rt.find("drawer-tab-connections").is_some());
    assert!(rt.find("drawer-tab-notifications").is_some());
    assert!(rt.find("drawer-notifications-count").is_some());
    assert!(rt.state.notifications_open());
    assert!(rt.find("notifications-drawer").is_some());

    // Clicking the notification for `second` focuses that session, marks it read, and closes drawer.
    let second_record_id = rt
        .state
        .notify_center
        .records()
        .iter()
        .find(|r| r.session_id == second)
        .unwrap()
        .id;
    assert!(
        rt.find(&format!("notify-item-{second_record_id}"))
            .is_some()
    );
    press_button(&mut rt, &format!("notify-item-{second_record_id}"));
    rt.frame(10.6);
    assert_eq!(rt.state.focused_id(), Some(second));
    assert!(!rt.state.tools_open);
    assert_eq!(rt.state.notify_center.unread_count(), 4);

    // Mark all remaining read, then clear all notifications.
    rt.state.open_notifications();
    rt.frame(10.8);
    press_button(&mut rt, "notify-mark-all-read");
    rt.frame(11.0);
    assert_eq!(rt.state.notify_center.unread_count(), 0);
    assert_eq!(rt.state.notify_center.records().len(), 5);

    press_button(&mut rt, "notify-clear");
    rt.frame(11.2);
    assert!(rt.state.notify_center.records().is_empty());
    assert!(rt.find("notify-center-empty").is_some());
}

#[test]
fn custom_shortcuts_record_validate_conflicts_apply_and_reset() {
    use crate::shortcuts::{KeyBinding, ShortcutAction, ShortcutKey};

    let mut rt = runtime(state_with_terminal());
    rt.state.sidebar_open = true;
    rt.frame(0.0);

    // Open Settings -> Shortcuts.
    rt.state.open_settings();
    rt.frame(0.2);
    press_button(&mut rt, "shortcuts-tab");
    rt.frame(0.3);

    // Scroll to ToggleSidebar if needed and click its keybind button to start recording.
    if let Some((sx, sy)) = rt.find("settings-scroll-Shortcuts") {
        rt.wheel(sx, sy, -260.0);
        rt.frame(0.35);
    }
    assert!(rt.find("shortcut-bind-toggle_sidebar").is_some());
    press_button(&mut rt, "shortcut-bind-toggle_sidebar");
    rt.frame(0.4);

    // Bare character without modifier is rejected with an inline error.
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.frame(0.45);
    if let app::Panel::Settings(form) = &rt.state.panel {
        assert_eq!(form.recording_shortcut, Some(ShortcutAction::ToggleSidebar));
        assert!(form.shortcut_error.is_some());
    } else {
        panic!("expected settings panel");
    }

    // Bare Ctrl+C is rejected to protect terminal SIGINT.
    // On macOS, bare Ctrl+C arrives as Key::Text("c") + Mods::CTRL (without Cmd);
    // off macOS, Ctrl is the primary modifier so it arrives as Key::Command('c') + CTRL|CMD.
    let ctrl_c = if cfg!(target_os = "macos") {
        KeyEvent {
            key: Key::Text("c".into()),
            mods: rune::Mods::CTRL,
        }
    } else {
        KeyEvent {
            key: Key::Command('c'),
            mods: rune::Mods::CTRL | rune::Mods::CMD,
        }
    };
    rt.key(ctrl_c);
    rt.frame(0.5);
    if let app::Panel::Settings(form) = &rt.state.panel {
        assert_eq!(form.recording_shortcut, Some(ShortcutAction::ToggleSidebar));
        assert!(form.shortcut_error.is_some());
    }

    // Recording a conflicting chord (already used by CloseTerminal) is rejected.
    let close_default = ShortcutAction::CloseTerminal.default_binding();
    let conflict_mods = if cfg!(target_os = "macos") {
        rune::Mods::CMD
    } else {
        rune::Mods::CTRL | rune::Mods::CMD | rune::Mods::SHIFT
    };
    assert_eq!(close_default.key, ShortcutKey::Char('w'));
    rt.key(KeyEvent {
        key: Key::Command('w'),
        mods: conflict_mods,
    });
    rt.frame(0.55);
    if let app::Panel::Settings(form) = &rt.state.panel {
        assert_eq!(form.recording_shortcut, Some(ShortcutAction::ToggleSidebar));
        assert!(form.shortcut_error.is_some());
    }

    // Escape cancels recording without closing Settings.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.6);
    assert!(matches!(rt.state.panel, app::Panel::Settings(_)));
    if let app::Panel::Settings(form) = &rt.state.panel {
        assert!(form.recording_shortcut.is_none());
        assert!(form.shortcut_error.is_none());
    }

    // Record F2 for ToggleSidebar and save Settings.
    press_button(&mut rt, "shortcut-bind-toggle_sidebar");
    rt.frame(0.65);
    rt.key(KeyEvent::from(Key::Function(2)));
    rt.frame(0.7);
    if let app::Panel::Settings(form) = &rt.state.panel {
        assert!(form.recording_shortcut.is_none());
        assert_eq!(
            form.shortcuts.get(&ShortcutAction::ToggleSidebar).copied(),
            Some(KeyBinding::new(
                false,
                false,
                false,
                false,
                ShortcutKey::Function(2)
            ))
        );
    }
    assert!(rt.find("shortcut-reset-toggle_sidebar").is_some());
    assert!(rt.state.save_settings());
    rt.frame(0.8);

    // Old default no longer toggles sidebar; F2 now toggles sidebar!
    assert!(rt.state.sidebar_open);
    rt.key(KeyEvent::from(Key::Command('b')));
    rt.frame(0.9);
    assert!(
        rt.state.sidebar_open,
        "old default must not trigger overridden shortcut"
    );

    rt.key(KeyEvent::from(Key::Function(2)));
    rt.frame(1.0);
    assert!(!rt.state.sidebar_open, "custom F2 must toggle sidebar");

    rt.key(KeyEvent::from(Key::Function(2)));
    rt.frame(1.1);
    assert!(rt.state.sidebar_open);

    // Reset all shortcuts restores defaults cleanly.
    rt.state.open_settings();
    if let app::Panel::Settings(form) = &mut rt.state.panel {
        form.tab = manage::SettingsTab::Shortcuts;
    }
    rt.frame(0.4);
    rt.frame(0.4);
    press_button(&mut rt, "reset-shortcuts");
    rt.frame(0.2);
    assert!(rt.state.save_settings());
    rt.frame(1.3);
    assert!(rt.state.config.shortcuts.is_empty());

    rt.key(KeyEvent::from(Key::Command('b')));
    rt.frame(1.4);
    assert!(!rt.state.sidebar_open);
}

#[test]
fn terminal_context_menu_hides_unused_osc133_items_and_runs_core_actions() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.frame(0.2);
    let first = rt.state.focused_id().unwrap();

    // Plain shell without OSC 133 markers: right-click shows standard actions and hides OSC 133 rows.
    let (x, y) = rt.find(app::PRIMARY_PANE).unwrap();
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.4);
    assert!(rt.find("command-block-menu").is_some());
    assert!(rt.find("ctx-copy").is_some());
    assert!(rt.find("ctx-paste").is_some());
    assert!(rt.find("ctx-split-right").is_some());
    assert!(rt.find("ctx-split-down").is_some());
    // Pure-terminal default hides Scratchpad entry and exposes Copy Screen.
    assert!(rt.find("ctx-copy-screen").is_some());
    assert!(rt.find("ctx-scratchpad").is_none());
    assert!(rt.find("ctx-find").is_some());
    assert!(rt.find("ctx-clear").is_some());
    assert!(
        rt.find("command-previous").is_none(),
        "plain shell without OSC 133 must not show disabled command-block items"
    );

    // Split right directly from right-click menu.
    press_button(&mut rt, "ctx-split-right");
    rt.frame(0.5);
    assert!(matches!(rt.state.panel, app::Panel::None));
    assert_eq!(rt.state.visible_ids().len(), 2);
    assert_eq!(rt.state.visible_ids()[0], first);

    // Right-click again and open Find.
    let (x2, y2) = rt.find(app::PRIMARY_PANE).unwrap();
    rt.secondary_down(x2, y2);
    rt.secondary_up(x2, y2);
    rt.frame(0.7);
    press_button(&mut rt, "ctx-find");
    rt.frame(0.8);
    assert!(rt.state.search.is_some());
}

#[test]
fn overview_is_centered_without_search_bar_and_connect_picker_still_filters_servers() {
    let mut cfg = local_config();
    let offline = config::Machine::ssh("gpu-cluster", "ops@gpu-cluster.invalid");
    let offline_id = offline.id.clone();
    cfg.upsert_machine(offline);
    let local_machine = cfg.machines[0].clone();
    let p2 = config::WorkPage::new("Backend", &local_machine);
    let p2_id = p2.id.clone();
    cfg.pages.push(p2);

    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    state.select_page(&p2_id);
    state.add_terminal();
    state.select_page(&state.config.pages[0].id.clone());

    let mut rt = runtime(state);
    rt.frame(0.0);

    // Page Overview has no search bar and centers the forest within its viewport.
    rt.state.open_switcher();
    rt.frame(0.2);
    assert!(rt.find("quick-query").is_none());
    let list = rt.presented("quick-list").unwrap().0;
    let canvas = rt.presented("overview-tree-canvas").unwrap().0;
    let left_margin = canvas[0] - list[0];
    let right_margin = (list[0] + list[2]) - (canvas[0] + canvas[2]);
    let top_margin = canvas[1] - list[1];
    let bottom_margin = (list[1] + list[3]) - (canvas[1] + canvas[3]);
    assert!(
        (left_margin - right_margin).abs() < 2.0,
        "overview should be horizontally centered: left={left_margin} right={right_margin} list={list:?} canvas={canvas:?}"
    );
    assert!(
        (top_margin - bottom_margin).abs() < 4.0,
        "overview should be vertically centered: top={top_margin} bottom={bottom_margin} list={list:?} canvas={canvas:?}"
    );

    // Pressing Cmd/Ctrl+K again toggles Page Overview closed.
    rt.key(KeyEvent::from(Key::Command('k')));
    rt.frame(0.3);
    assert!(matches!(rt.state.panel, app::Panel::None));

    // Connection picker still keeps its search bar and filters saved servers without connecting.
    rt.state.open_connection_picker();
    rt.frame(0.4);
    assert!(rt.find("quick-query").is_some());
    type_text(&mut rt, "gpu-cluster");
    rt.frame(0.5);
    assert!(rt.find("switch-item-0").is_some());
    assert!(!rt.state.machine_active(&offline_id));
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.6);
    assert!(!rt.state.machine_active(&offline_id));
}

#[test]
fn notify_push_settings_round_trip_and_ui_renders() {
    use crate::app::Panel;
    use crate::manage::SettingsTab;
    use crate::notify::push::PushTransport;

    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.state.open_settings();
    if let Panel::Settings(form) = &mut rt.state.panel {
        form.tab = SettingsTab::General;
    }
    rt.frame(0.2);
    rt.update(|_, tx| tx.scroll_into_view("setting-notify-push-enabled"));
    rt.frame(0.2);
    assert!(rt.find("settings-notify-push").is_some());
    press_button(&mut rt, "setting-notify-push-enabled");
    rt.update(|_, tx| tx.scroll_into_view("setting-push-test"));
    rt.frame(0.2);
    assert!(rt.find("setting-push-transport-webhook").is_some());
    assert!(rt.find("setting-push-transport-command").is_some());
    assert!(rt.find("setting-push-target").is_some());
    assert!(rt.find("setting-push-keywords").is_some());
    assert!(rt.find("setting-push-test").is_some());

    rt.update(|_, tx| tx.scroll_into_view("setting-push-transport-command"));
    rt.frame(0.2);
    press_button(&mut rt, "setting-push-transport-command");
    rt.frame(0.2);

    if let Panel::Settings(form) = &mut rt.state.panel {
        form.notify_push.target = rune::TextEdit::new("my-notify-hook");
        form.notify_push.keywords = rune::TextEdit::new("waiting for approval, CUDA OOM");
        form.notify_push.on_done = true;
    }
    rt.update(|_, tx| tx.scroll_into_view("setting-push-cooldown-60"));
    rt.frame(0.2);
    press_button(&mut rt, "setting-push-cooldown-60");
    rt.frame(0.2);
    assert!(rt.state.save_settings());
    let saved = &rt.state.config.notify_push;
    assert!(saved.enabled);
    assert_eq!(saved.transport, PushTransport::Command);
    assert_eq!(saved.target, "my-notify-hook");
    assert!(saved.on_done);
    assert_eq!(saved.cooldown_secs, 60);
    assert_eq!(
        saved.keywords,
        vec!["waiting for approval".to_owned(), "CUDA OOM".to_owned()]
    );
}

#[test]
fn next_attention_prioritizes_blocked_over_error_and_returns_to_origin() {
    use crate::core::notify::{NotifyEvent, SessionActivity, SessionSignalSnapshot};

    let mut cfg = local_config();
    let local_machine = cfg.machines[0].clone();
    let p1_id = cfg.pages[0].id.clone();
    let p2 = config::WorkPage::new("Alerts Page", &local_machine);
    let p2_id = p2.id.clone();
    cfg.pages.push(p2);

    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    let origin = state.focused_id().unwrap();
    state.add_terminal();
    let err_tab = state.focused_id().unwrap();
    state.select_page(&p2_id);
    state.add_terminal();
    let blocked_tab = state.focused_id().unwrap();
    state.select_page(&p1_id);
    state.activate_terminal(origin);

    let mut rt = runtime(state);
    rt.frame(0.0);

    // Seed Error on err_tab (page 1) and Blocked on blocked_tab (page 2).
    let observe = |rt: &mut Runtime<AppState>,
                   sid: usize,
                   pid: &str,
                   activity: SessionActivity,
                   clock: f64| {
        let fx = rt.state.notify_core.step(
            NotifyEvent::SessionObserved(SessionSignalSnapshot {
                session_id: sid,
                page_id: pid.to_owned(),
                machine_name: "Local".into(),
                tab_title: format!("tab-{sid}"),
                agent_name: Some("Agent".into()),
                activity,
                bell_count: 0,
            }),
            clock,
        );
        rt.state.apply_notify_effects_for_test(fx);
    };
    observe(&mut rt, err_tab, &p1_id, SessionActivity::Working, 1.0);
    observe(&mut rt, err_tab, &p1_id, SessionActivity::Error, 2.0);
    observe(&mut rt, blocked_tab, &p2_id, SessionActivity::Working, 1.0);
    observe(&mut rt, blocked_tab, &p2_id, SessionActivity::Blocked, 3.0);
    // Advance past 1.0s urgent anti-jitter delay so both alerts fire.
    let fx_tick = rt.state.notify_core.step(NotifyEvent::Tick, 4.5);
    rt.state.apply_notify_effects_for_test(fx_tick);

    // First jump goes to Blocked (priority 0) even though Error was earlier.
    assert!(rt.state.jump_next_attention());
    assert_eq!(rt.state.active_page_id(), p2_id);
    assert_eq!(rt.state.focused_id(), Some(blocked_tab));

    // Dismissing blocked alert and jumping again visits Error (priority 1).
    let blocked_alert = rt
        .state
        .notify_core
        .active_alerts()
        .iter()
        .find(|a| a.session_id == blocked_tab)
        .map(|a| a.id);
    if let Some(aid) = blocked_alert {
        rt.state.dismiss_notification(aid);
    }
    assert!(rt.state.jump_next_attention());
    assert_eq!(rt.state.active_page_id(), p1_id);
    assert_eq!(rt.state.focused_id(), Some(err_tab));

    // Once all attention alerts are cleared, pressing jump again returns to `origin`!
    let err_alert = rt
        .state
        .notify_core
        .active_alerts()
        .iter()
        .find(|a| a.session_id == err_tab)
        .map(|a| a.id);
    if let Some(aid) = err_alert {
        rt.state.dismiss_notification(aid);
    }
    assert!(rt.state.jump_next_attention());
    assert_eq!(rt.state.active_page_id(), p1_id);
    assert_eq!(rt.state.focused_id(), Some(origin));

    // Trigger a real bell on unfocused `err_tab` (Unix) or synthetic Bell alert and click the top-bar pill.
    #[cfg(unix)]
    {
        rt.state
            .session(err_tab)
            .unwrap()
            .send(b"printf '\\007'\r".to_vec());
        assert!(wait(&mut rt, |s| {
            s.session(err_tab).is_some_and(|sess| sess.bell_count() > 0)
        }));
        rt.frame(0.2);
        rt.frame(0.2);
        assert!(rt.find("top-attention-jump").is_some());
        press_button(&mut rt, "top-attention-jump");
        rt.frame(0.2);
        assert_eq!(rt.state.focused_id(), Some(err_tab));
    }
}

#[test]
fn manual_port_forward_form_creates_pinned_mapping_and_validates_errors() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);

    press_button(&mut rt, "toggle-tools");
    rt.frame(0.2);
    assert!(rt.find("tools-add-forward-toggle").is_some());
    press_button(&mut rt, "tools-add-forward-toggle");
    rt.frame(0.3);
    assert!(rt.find("tools-add-forward-form").is_some());

    // Invalid target sets error without creating a mapping.
    rt.state.net_ui.forward_remote = rune::TextEdit::new("bad:target:abc");
    press_button(&mut rt, "tools-forward-submit");
    rt.frame(0.4);
    assert!(rt.find("tools-forward-error").is_some());
    assert!(rt.state.forwards.list().is_empty());

    // Valid target (using a free ephemeral port) creates a pinned mapping cleanly.
    let probe = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let local_port = probe.local_addr().unwrap().port();
    drop(probe);
    rt.state.net_ui.forward_remote = rune::TextEdit::new("127.0.0.1:5432");
    rt.state.net_ui.forward_local = rune::TextEdit::new(local_port.to_string());
    press_button(&mut rt, "tools-forward-submit");
    rt.frame(0.5);
    assert!(rt.state.net_ui.forward_error.is_none());
    assert!(!rt.state.net_ui.forward_form_open);
    let mappings = rt.state.forwards.list();
    assert_eq!(mappings.len(), 1);
    assert_eq!(mappings[0].remote_port, 5432);
    assert_eq!(mappings[0].local_port, local_port);
    assert!(mappings[0].pinned);
}

#[test]
fn add_server_save_and_connect_offline_sidebar_and_settings_agent_tab() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);

    // 1. Add Server exposes both Save (secondary) and Save & Connect (primary).
    rt.state.open_machine_form(None);
    rt.state.form_field(1).text = "ops@gpu-a.invalid".into();
    rt.frame(0.2);
    assert!(rt.find("form-save").is_some());
    assert!(rt.find("form-save-connect").is_some());
    press_button(&mut rt, "form-save");
    rt.frame(0.2);
    let gpu_a = rt
        .state
        .config
        .machines
        .iter()
        .find(|m| m.host.as_deref() == Some("gpu-a.invalid"))
        .expect("gpu-a saved")
        .id
        .clone();
    assert_eq!(rt.state.config.active_page().machine_id, "local");

    // Offline server appears under the collapsible bottom sidebar section (collapsed by default).
    assert!(rt.find("saved-machines-toggle").is_some());
    assert!(rt.find(&format!("saved-machine-{gpu_a}")).is_none());
    press_button(&mut rt, "saved-machines-toggle");
    rt.frame(0.2);
    assert!(rt.find(&format!("saved-machine-{gpu_a}")).is_some());

    // 2. Save & Connect creates the server and switches to its root page immediately.
    rt.state.open_machine_form(None);
    rt.state.form_field(1).text = "ops@gpu-b.invalid".into();
    rt.frame(0.2);
    press_button(&mut rt, "form-save-connect");
    rt.frame(0.2);
    let gpu_b = rt
        .state
        .config
        .machines
        .iter()
        .find(|m| m.host.as_deref() == Some("gpu-b.invalid"))
        .expect("gpu-b saved")
        .id
        .clone();
    assert_eq!(rt.state.config.active_page().machine_id, gpu_b);

    // 3. Dedicated Settings -> Agent tab defaults to pure terminal mode; enabling shows options.
    assert!(!rt.state.config.agent_integration);
    assert!(!rt.state.config.auto_open_scratchpad);
    rt.state.open_agent_settings();
    rt.frame(0.2);
    assert!(rt.find("agent-tab").is_some());
    assert!(rt.find("setting-agent-integration").is_some());
    assert!(rt.find("settings-pure-terminal-card").is_some());
    assert!(rt.find("setting-auto-open-scratchpad").is_none());
    assert!(rt.find("settings-dirty-pill").is_none());

    press_button(&mut rt, "setting-agent-integration");
    rt.frame(0.2);
    assert!(rt.find("setting-auto-open-scratchpad").is_some());
    assert!(rt.find("settings-agent-skill-card").is_some());
    assert!(rt.find("settings-dirty-pill").is_some());

    // Escape discards uncommitted changes without persisting.
    rt.state.dismiss_panel();
    rt.frame(0.2);
    assert!(!rt.state.config.agent_integration);
    assert!(!rt.state.config.auto_open_scratchpad);
}

#[test]
fn horizontal_tab_drag_reorders_units_and_respects_pin_boundary() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let t1 = rt.state.focused_id().unwrap();
    rt.state.add_terminal();
    let t2 = rt.state.focused_id().unwrap();
    rt.state.split_right();
    let t4 = rt.state.focused_id().unwrap();
    rt.state.add_terminal();
    let t3 = rt.state.focused_id().unwrap();
    rt.frame(0.2);
    assert_eq!(rt.state.active_view().units(), vec![t1, t4, t3]);

    // Moving the split group unit left swaps [t2, t4] before t1 without breaking the group.
    assert!(rt.state.move_tab_unit(t4, -1));
    assert_eq!(rt.state.active_view().units(), vec![t4, t1, t3]);
    assert_eq!(rt.state.active_view().tabs, vec![t2, t4, t1, t3]);

    // Pinning the split group locks the pinned/unpinned boundary.
    rt.state.toggle_terminal_pin(t4);
    assert!(!rt.state.move_tab_unit(t4, 1));
    assert!(!rt.state.move_tab_unit(t1, -1));

    // Horizontal pointer drag reorders unpinned t1 right past t3 without triggering split drop.
    rt.frame(0.2);
    let (x, y) = rt
        .find(&format!("terminal-tab-{t1}"))
        .expect("tab t1 visible");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 70.0, y + 2.0);
    rt.frame(0.05);
    rt.pointer_up(x + 70.0, y + 2.0);
    rt.frame(0.1);
    assert_eq!(rt.state.active_view().units(), vec![t4, t3, t1]);
    assert_eq!(rt.state.active_view().groups.len(), 1);
}

#[test]
fn pure_terminal_default_hides_agent_chrome_and_toggle_off_preserves_reply_prefs() {
    use crate::core::notify::{NotifyEvent, NotifyScope, SessionActivity, SessionSignalSnapshot};

    let defaults = AppConfig::default();
    assert!(!defaults.agent_integration);
    assert!(!defaults.auto_open_scratchpad);
    assert!(!defaults.copy_on_select);
    assert_eq!(defaults.notify_delay_secs, 5);
    assert_eq!(defaults.notify_scope, NotifyScope::All);

    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let t1 = rt.state.focused_id().unwrap();
    let page_id = rt.state.active_page_id();
    assert!(!rt.state.scratchpad_available());
    assert!(!rt.state.scratchpad_dock_enabled());
    assert!(rt.find("tab-view-scratchpad").is_none());

    let (x, y) = rt.find(app::PRIMARY_PANE).unwrap();
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.2);
    assert!(rt.find("ctx-copy-screen").is_some());
    assert!(rt.find("ctx-scratchpad").is_none());
    rt.state.close_panel();
    rt.frame(0.2);

    // Background Blocked/Done notifications must never open or jump to Scratchpad in pure-terminal mode.
    rt.state.add_terminal();
    let t2 = rt.state.focused_id().unwrap();
    rt.state.activate_terminal(t1);
    rt.frame(0.2);
    let fx0 = rt.state.notify_core.step(
        NotifyEvent::SessionObserved(SessionSignalSnapshot {
            session_id: t2,
            page_id: page_id.clone(),
            machine_name: "Local".into(),
            tab_title: "worker".into(),
            agent_name: None,
            activity: SessionActivity::Working,
            bell_count: 0,
        }),
        1.0,
    );
    rt.state.apply_notify_effects_for_test(fx0);
    let fx1 = rt.state.notify_core.step(
        NotifyEvent::SessionObserved(SessionSignalSnapshot {
            session_id: t2,
            page_id,
            machine_name: "Local".into(),
            tab_title: "worker".into(),
            agent_name: None,
            activity: SessionActivity::Blocked,
            bell_count: 0,
        }),
        2.0,
    );
    rt.state.apply_notify_effects_for_test(fx1);
    let fx2 = rt.state.notify_core.step(NotifyEvent::Tick, 3.5);
    rt.state.apply_notify_effects_for_test(fx2);
    let alert_id = rt.state.notify_core.active_alerts()[0].id;
    rt.state.activate_notification(alert_id);
    rt.frame(0.2);
    assert_eq!(rt.state.focused_id(), Some(t2));
    assert!(!rt.state.scratchpad_open());
    assert!(!rt.state.scratchpad_dock_enabled());

    // Opt in, open Scratchpad, set custom reply_prefs, then toggle off.
    rt.state.config.agent_integration = true;
    rt.state.config.reply_prefs = Some("custom style".into());
    rt.state.apply_agent_integration_setting();
    rt.state.open_scratchpad();
    assert!(rt.state.scratchpad_open());

    rt.state.config.agent_integration = false;
    rt.state.apply_agent_integration_setting();
    assert!(!rt.state.scratchpad_open());
    assert!(!rt.state.scratchpad_dock_enabled());
    assert_eq!(rt.state.config.reply_prefs.as_deref(), Some("custom style"));
}

#[test]
fn herdr_settle_delay_quiet_cancels_mid_task_turns_and_respects_scope() {
    use crate::core::notify::{
        AlertKind, NotifyEvent, NotifyScope, SessionActivity, SessionSignalSnapshot,
    };

    let mut state = state_with_terminal();
    let t1 = state.focused_id().unwrap();
    state.add_terminal();
    let t2 = state.focused_id().unwrap();
    state.add_terminal();
    let t3 = state.focused_id().unwrap();
    state.activate_terminal(t1);
    let page_id = state.active_page_id();

    let mut rt = runtime(state);
    rt.frame(0.0);

    let observe = |rt: &mut Runtime<AppState>,
                   sid: usize,
                   activity: SessionActivity,
                   bell_count: u64,
                   clock: f64| {
        let fx = rt.state.notify_core.step(
            NotifyEvent::SessionObserved(SessionSignalSnapshot {
                session_id: sid,
                page_id: page_id.clone(),
                machine_name: "Local".into(),
                tab_title: format!("tab-{sid}"),
                agent_name: None,
                activity,
                bell_count,
            }),
            clock,
        );
        rt.state.apply_notify_effects_for_test(fx);
    };
    let tick = |rt: &mut Runtime<AppState>, clock: f64| {
        let fx = rt.state.notify_core.step(NotifyEvent::Tick, clock);
        rt.state.apply_notify_effects_for_test(fx);
    };

    // Mid-task Working -> Done -> Working inside 5s quiet delay cancels silently.
    observe(&mut rt, t2, SessionActivity::Working, 0, 1.0);
    observe(&mut rt, t2, SessionActivity::Done, 0, 2.0);
    tick(&mut rt, 4.0);
    observe(&mut rt, t2, SessionActivity::Working, 0, 4.5);
    tick(&mut rt, 10.0);
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert!(rt.state.notify_center.records().is_empty());

    // Staying Done past 5s fires exactly 1 alert, and a Bell in the same idle cycle is deduplicated.
    observe(&mut rt, t2, SessionActivity::Done, 0, 11.0);
    tick(&mut rt, 15.9);
    assert!(rt.state.notify_core.active_alerts().is_empty());
    tick(&mut rt, 16.0);
    assert_eq!(rt.state.notify_core.active_alerts().len(), 1);
    assert_eq!(
        rt.state.notify_core.active_alerts()[0].kind,
        AlertKind::Done
    );
    assert_eq!(rt.state.notify_center.records().len(), 1);

    observe(&mut rt, t2, SessionActivity::Done, 1, 17.0);
    tick(&mut rt, 23.0);
    assert_eq!(rt.state.notify_center.records().len(), 1);

    // ImportantOnly suppresses Done/Bell while still firing Blocked after 1s anti-jitter.
    rt.state.config.notify_scope = NotifyScope::ImportantOnly;
    rt.state.sync_notify_policy();
    observe(&mut rt, t3, SessionActivity::Working, 0, 24.0);
    observe(&mut rt, t3, SessionActivity::Done, 0, 25.0);
    tick(&mut rt, 31.0);
    assert_eq!(rt.state.notify_center.records().len(), 1);

    observe(&mut rt, t3, SessionActivity::Working, 0, 32.0);
    observe(&mut rt, t3, SessionActivity::Blocked, 0, 33.0);
    tick(&mut rt, 33.9);
    assert_eq!(rt.state.notify_center.records().len(), 1);
    tick(&mut rt, 34.1);
    assert_eq!(rt.state.notify_center.records().len(), 2);
    assert!(
        rt.state
            .notify_core
            .active_alerts()
            .iter()
            .any(|a| a.session_id == t3 && a.kind == AlertKind::Blocked)
    );
}

#[cfg(unix)]
#[test]
fn host_lifecycle_attach_detach_kill_silence_and_confirmation() {
    use crate::config::{Machine, WorkPage};
    use crate::core::host_lifecycle::{HostEvent, HostIdentity, HostPhase};
    use crate::core::notify::{NotifyEvent, SessionActivity, SessionSignalSnapshot};

    let mut cfg = local_config();
    let local_page_id = cfg.pages[0].id.clone();
    let machine = Machine::ssh("gpu-box", "ops@gpu-box.invalid");
    let host_id = machine.id.clone();
    let page = WorkPage::default_for(&machine);
    let page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);

    let mut state = AppState::with_config(cfg);
    // Create the local fallback shell before switching active_page_id to the mock remote host,
    // so add_terminal() never launches a real SSH task to ops@gpu-box.invalid.
    state.add_terminal();
    state.config.active_page_id = page_id.clone();
    let remote_id = state.next_id;
    state.next_id += 1;
    let mut remote_tab = terminal::TerminalSession::pending(
        remote_id,
        page_id.clone(),
        std::path::PathBuf::from("~"),
        "ssh gpu-box".into(),
        None,
    );
    remote_tab.hosted_remote = true;
    remote_tab.disconnect(terminal::SessionStatus::Running);
    state.sessions.push(remote_tab);
    let view = state.pages.entry(page_id.clone()).or_default();
    view.tabs = vec![remote_id];
    view.active = Some(remote_id);
    state.apply_host_lifecycle(HostEvent::Attach {
        host: host_id.clone(),
        machine_name: "gpu-box".into(),
        identity: HostIdentity {
            socket: "/tmp/retty-test-gpu.sock".into(),
            daemon_pid: Some(42),
            daemon_protocol: Some(retty_daemon::PROTOCOL_VERSION),
            daemon_build: Some("test".into()),
        },
    });
    assert_eq!(state.host_phase(&host_id), HostPhase::Attached);

    let mut rt = runtime(state);
    rt.frame(0.0);

    // 1. Connections drawer no longer duplicates Detach / Kill buttons (#77).
    rt.update(|s, _| {
        s.tools_open = true;
        s.drawer_tab = app::DrawerTab::Connections;
    });
    rt.frame(0.2);
    assert!(rt.find("tools-machine").is_some());
    assert!(rt.find("host-connect").is_none());
    assert!(rt.find("host-kill").is_none());
    rt.update(|s, _| s.tools_open = false);
    rt.frame(0.5);
    rt.frame(0.5);

    //    Settings -> General no longer hides disconnect semantics behind a global mode toggle;
    //    Settings -> Servers shows explicit phase badge and distinct Detach / Kill controls.
    rt.state.open_settings();
    if let app::Panel::Settings(form) = &mut rt.state.panel {
        form.tab = crate::manage::SettingsTab::General;
    }
    rt.frame(0.1);
    assert!(rt.find("settings-disconnect-mode").is_none());
    if let app::Panel::Settings(form) = &mut rt.state.panel {
        form.tab = crate::manage::SettingsTab::Servers;
    }
    rt.frame(0.15);
    rt.update(|_, tx| tx.scroll_into_view(format!("server-phase-{host_id}")));
    rt.frame(0.2);
    assert!(rt.find(&format!("server-phase-{host_id}")).is_some());
    assert!(rt.find(&format!("detach-server-{host_id}")).is_some());
    assert!(rt.find(&format!("kill-server-{host_id}")).is_some());
    rt.state.close_panel();

    // 2. Detach transitions Attached -> Detached, keeps remote tab Dormant, purges & silences
    //    notifications, and HostLifecycleCore emits reseed_notify=true on reattach.
    let observe = |rt: &mut Runtime<AppState>, activity: SessionActivity, bell: u64, t: f64| {
        let fx = rt.state.notify_core.step(
            NotifyEvent::SessionObserved(SessionSignalSnapshot {
                session_id: remote_id,
                page_id: page_id.clone(),
                machine_name: "gpu-box".into(),
                tab_title: "train".into(),
                agent_name: None,
                activity,
                bell_count: bell,
            }),
            t,
        );
        rt.state.apply_notify_effects_for_test(fx);
    };
    rt.state.notify_core.step(
        NotifyEvent::FocusChanged {
            window_focused: false,
            focused_session: None,
        },
        0.5,
    );
    observe(&mut rt, SessionActivity::Working, 0, 1.0);
    observe(&mut rt, SessionActivity::Blocked, 0, 2.0);
    let fx_tick = rt.state.notify_core.step(NotifyEvent::Tick, 3.5);
    rt.state.apply_notify_effects_for_test(fx_tick);
    assert_eq!(rt.state.notify_core.active_alerts().len(), 1);
    assert_eq!(rt.state.notify_center.records().len(), 1);

    rt.state.detach_host(&host_id);
    rt.frame(0.2);
    assert_eq!(rt.state.host_phase(&host_id), HostPhase::Detached);
    assert!(matches!(
        rt.state.session(remote_id).unwrap().status(),
        terminal::SessionStatus::Dormant
    ));
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert!(!rt.state.notify_core.has_pending());
    assert!(rt.state.notify_center.records().is_empty());
    rt.frame(6.0);
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert!(rt.state.notify_center.records().is_empty());

    // Detached host stays visible in the left sidebar with direct Reattach / Kill menu actions,
    // and the right-hand Connections drawer stays free of duplicate host lifecycle buttons.
    rt.update(|s, _| {
        s.tools_open = true;
        s.drawer_tab = app::DrawerTab::Connections;
    });
    rt.frame(0.2);
    assert!(rt.find("tools-machine").is_some());
    assert!(rt.find("host-connect").is_none());
    assert!(rt.find("host-kill").is_none());
    rt.update(|s, _| s.tools_open = false);
    rt.frame(0.5);
    rt.frame(0.5);
    assert!(rt.find("tools-machine").is_none());
    assert!(rt.find(&format!("machine-{host_id}")).is_some());
    press_button(&mut rt, &format!("menu-machine-{host_id}"));
    rt.frame(0.2);
    assert!(rt.find(&format!("machine-attach-{host_id}")).is_some());
    assert!(rt.find(&format!("machine-kill-{host_id}")).is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.15);

    // Kill is also valid directly from Detached (and Escape cancels safely).
    rt.state.open_servers_settings();
    rt.frame(0.15);
    rt.update(|_, tx| tx.scroll_into_view(format!("kill-server-{host_id}")));
    rt.frame(0.2);
    assert!(rt.find(&format!("connect-server-{host_id}")).is_some());
    assert!(rt.find(&format!("kill-server-{host_id}")).is_some());
    press_button(&mut rt, &format!("kill-server-{host_id}"));
    rt.frame(0.2);
    assert!(rt.find("remove-prompt").is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.2);
    assert_eq!(rt.state.host_phase(&host_id), HostPhase::Detached);
    rt.state.close_panel();

    // Reattach from Detached via HostLifecycleCore automatically populates reattaching_notify_seed.
    if let Some(slot) = rt.state.session_mut(remote_id) {
        slot.disconnect(terminal::SessionStatus::Running);
    }
    rt.state.apply_host_lifecycle(HostEvent::Attach {
        host: host_id.clone(),
        machine_name: "gpu-box".into(),
        identity: HostIdentity {
            socket: "/tmp/retty-test-gpu.sock".into(),
            daemon_pid: Some(42),
            daemon_protocol: Some(retty_daemon::PROTOCOL_VERSION),
            daemon_build: Some("test".into()),
        },
    });
    assert!(rt.state.reattaching_notify_seed.contains(&remote_id));
    rt.update(|s, tx| s.poll_notifications(10.0, tx));
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert!(rt.state.notify_center.records().is_empty());

    // Once first snapshot clears the seed gate, baseline is seeded silently with zero alerts.
    rt.state.reattaching_notify_seed.remove(&remote_id);
    observe(&mut rt, SessionActivity::Done, 3, 10.5);
    let fx_seed = rt.state.notify_core.step(NotifyEvent::Tick, 16.5);
    rt.state.apply_notify_effects_for_test(fx_seed);
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert!(rt.state.notify_center.records().is_empty());

    // 3. Kill from Attached via sidebar menu opens confirmation modal and clears back to Idle.
    rt.state.notify_core.step(
        NotifyEvent::FocusChanged {
            window_focused: false,
            focused_session: None,
        },
        16.8,
    );
    observe(&mut rt, SessionActivity::Working, 3, 17.0);
    observe(&mut rt, SessionActivity::Blocked, 3, 18.0);
    let fx_new = rt.state.notify_core.step(NotifyEvent::Tick, 19.5);
    rt.state.apply_notify_effects_for_test(fx_new);
    assert_eq!(rt.state.notify_core.active_alerts().len(), 1);

    rt.frame(0.2);
    press_button(&mut rt, &format!("menu-machine-{host_id}"));
    rt.frame(0.2);
    assert!(rt.find(&format!("machine-disconnect-{host_id}")).is_some());
    assert!(rt.find(&format!("machine-kill-{host_id}")).is_some());
    press_button(&mut rt, &format!("machine-kill-{host_id}"));
    rt.frame(0.2);
    assert!(rt.find("remove-prompt").is_some());
    assert!(rt.find("confirm-remove").is_some());

    // Escape cancels without removing the session.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.2);
    assert!(rt.state.session(remote_id).is_some());
    assert!(rt.state.confirm_delete.is_none());

    // Confirm removes local tabs/sessions, purges notifications, returns to Idle, falls back to local.
    rt.state.request_kill_host(&host_id);
    rt.frame(0.2);
    press_button(&mut rt, "confirm-remove");
    rt.frame(0.2);
    assert_eq!(rt.state.host_phase(&host_id), HostPhase::Idle);
    assert!(rt.state.session(remote_id).is_none());
    assert!(
        rt.state
            .pages
            .get(&page_id)
            .is_none_or(|v| v.tabs.is_empty())
    );
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert!(rt.state.notify_center.records().is_empty());
    assert_eq!(rt.state.active_page_id(), local_page_id);
    assert!(rt.state.focused_id().is_some());
}

#[test]
fn zh_cn_lifecycle_strings_have_no_english_parentheticals_and_working_label_matches_dots() {
    let zh_raw = include_str!("../../i18n/app/zh-CN.json");
    let en_raw = include_str!("../../i18n/app/en.json");
    for forbidden in [
        "(Attach)",
        "(Detach)",
        "(Kill)",
        "(Attached)",
        "(Detached)",
        "(Idle)",
        "（Attach",
        "（Detach",
        "（Kill",
        "旋转加载圈",
    ] {
        assert!(
            !zh_raw.contains(forbidden),
            "zh-CN.json must not contain mixed/inaccurate phrase {forbidden:?}"
        );
    }
    let zh: serde_json::Value = serde_json::from_str(zh_raw).unwrap();
    let en: serde_json::Value = serde_json::from_str(en_raw).unwrap();
    assert_eq!(
        zh["help.badgeWorkingTitle"].as_str(),
        Some("运行中（跳动三点）")
    );
    assert_eq!(
        en["help.badgeWorkingTitle"].as_str(),
        Some("Working (pulsing dots)")
    );
}
