use super::*;

fn secondary_click(rt: &mut Runtime<AppState>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing tab {key}"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.2);
}

fn has_text(rt: &Runtime<AppState>, expected: &str) -> bool {
    rt.elements()
        .iter()
        .any(|element| !element.exiting && element.text.as_deref() == Some(expected))
}

#[test]
fn inactive_tab_menu_preserves_input_and_keyboard_uses_the_same_actions() {
    let mut state = state_with_terminal();
    let first = state.focused_id().unwrap();
    state.add_terminal();
    state.add_terminal();
    let active = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);

    type_text(&mut rt, "printf MENU_PENDING");
    rt.ime(rune::Ime::Preedit("编辑".into(), None, Vec::new()));
    rt.frame(0.01);
    assert_eq!(rt.state.preedit, "编辑");
    secondary_click(&mut rt, &format!("terminal-tab-{first}"));
    assert!(matches!(rt.state.panel, app::Panel::TerminalMenu(id) if id == first));
    assert_eq!(rt.state.focused_id(), Some(active));
    // Rune finishes the native composition before dispatching a secondary press.
    assert!(rt.state.preedit.is_empty());
    assert!(wait(&mut rt, |s| s
        .session(active)
        .unwrap()
        .contents()
        .contains("MENU_PENDING编辑")));
    let version = rt.state.session(active).unwrap().input_version();
    assert!(!rt.state.session(first).unwrap().contents().contains("编辑"));
    rt.key(Key::Escape.into());
    rt.frame(0.4);
    assert!(matches!(rt.state.panel, app::Panel::None));
    assert_eq!(rt.state.focused_id(), Some(active));
    assert!(rt.state.preedit.is_empty());
    assert_eq!(rt.state.session(active).unwrap().input_version(), version);

    for event in [
        KeyEvent::from(Key::ContextMenu),
        KeyEvent {
            key: Key::Function(10),
            mods: rune::Mods::SHIFT,
        },
    ] {
        let before = rt.state.session(active).unwrap().input_version();
        rt.key(event);
        rt.frame(0.6);
        assert!(matches!(rt.state.panel, app::Panel::TerminalMenu(id) if id == active));
        assert_eq!(rt.state.session(active).unwrap().input_version(), before);
        rt.key(Key::Escape.into());
        rt.frame(0.8);
    }

    // An action chosen from an inactive tab retains that tab's identity.
    secondary_click(&mut rt, &format!("terminal-tab-{first}"));
    press_button(&mut rt, &format!("rename-tab-{first}"));
    rt.frame(1.0);
    assert!(matches!(&rt.state.panel, app::Panel::RenameTerminal(form) if form.terminal == first));
    assert_eq!(focused_key(&rt).as_deref(), Some("form-field-0"));
    type_text(&mut rt, "构建 🚀");
    rt.frame(0.01);
    assert!(
        matches!(&rt.state.panel, app::Panel::RenameTerminal(form) if form.edit.text == "构建 🚀")
    );
    rt.key(Key::Enter.into());
    rt.frame(1.2);
    assert_eq!(rt.state.custom_tab_title(first), Some("构建 🚀"));
    assert_eq!(rt.state.focused_id(), Some(active));
    assert!(has_text(&rt, "构建 🚀"));

    rt.state
        .session(first)
        .unwrap()
        .send("printf '\\033]2;background-title\\007'\n");
    assert!(wait(&mut rt, |state| {
        state.session(first).unwrap().program_title() == Some("background-title")
    }));
    assert_eq!(rt.state.custom_tab_title(first), Some("构建 🚀"));
    assert!(has_text(&rt, "构建 🚀"));

    secondary_click(&mut rt, &format!("terminal-tab-{first}"));
    press_button(&mut rt, &format!("auto-title-tab-{first}"));
    rt.frame(1.4);
    assert_eq!(rt.state.custom_tab_title(first), None);
    assert!(rt.elements().iter().any(|element| {
        !element.exiting
            && element
                .text
                .as_deref()
                .is_some_and(|text| text.starts_with("background-title"))
    }));
}

#[test]
fn pins_sort_stably_and_restart_or_close_move_only_their_own_metadata() {
    let mut state = state_with_terminal();
    for _ in 0..3 {
        state.add_terminal();
    }
    let [a, b, c, d] = state.active_view().tabs[..] else {
        panic!()
    };
    state.toggle_terminal_pin(c);
    state.toggle_terminal_pin(a);
    assert_eq!(state.active_view().tabs, [c, a, b, d]);
    assert!(state.tab_pinned(a) && state.tab_pinned(c));

    let page = state.active_page_id();
    state
        .pages
        .get_mut(&page)
        .unwrap()
        .tab_meta
        .get_mut(&a)
        .unwrap()
        .title = Some("发布 🚀".into());
    state.restart_terminal(a);
    let restarted = state.active_view().tabs[1];
    assert_ne!(restarted, a);
    assert_eq!(state.custom_tab_title(restarted), Some("发布 🚀"));
    assert!(state.tab_pinned(restarted));
    assert!(!state.tab_pinned(b));

    state.close_terminal(c);
    assert_eq!(state.active_view().tabs, [restarted, b, d]);
    assert!(!state.pages.get(&page).unwrap().tab_meta.contains_key(&c));
    state.toggle_terminal_pin(restarted);
    assert_eq!(state.active_view().tabs, [restarted, b, d]);
    assert!(!state.tab_pinned(restarted));
    assert_eq!(state.custom_tab_title(restarted), Some("发布 🚀"));
}

#[test]
fn grouped_rename_and_pin_apply_to_every_member() {
    let mut state = state_with_terminal();
    for _ in 0..3 {
        state.add_terminal();
    }
    let [a, b, c, d] = state.active_view().tabs[..] else {
        panic!()
    };
    state.activate_terminal(b);
    state.open_right();
    let right = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.update(|state, tx| state.start_terminal_rename(b, tx));
    rt.state.form_field(0).text = "共享构建".into();
    assert!(rt.state.save_terminal_rename());
    assert_eq!(rt.state.custom_tab_title(b), Some("共享构建"));
    assert_eq!(rt.state.custom_tab_title(right), Some("共享构建"));
    assert_eq!(rt.state.custom_tab_title(a), None);

    rt.state.toggle_terminal_pin(b);
    assert_eq!(rt.state.active_view().tabs, [b, right, a, c, d]);
    assert!(rt.state.tab_pinned(b) && rt.state.tab_pinned(right));
    rt.state.restore_terminal_title(right);
    assert_eq!(rt.state.custom_tab_title(b), None);
    assert_eq!(rt.state.custom_tab_title(right), None);
    assert!(rt.state.tab_pinned(b) && rt.state.tab_pinned(right));
}

#[cfg(unix)]
#[test]
fn duplicate_is_a_clean_independent_shell_and_falls_back_from_a_deleted_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("gone");
    let fallback = dir.path().join("fallback");
    std::fs::create_dir(&gone).unwrap();
    std::fs::create_dir(&fallback).unwrap();
    let gone = std::fs::canonicalize(&gone).unwrap();
    let fallback = std::fs::canonicalize(&fallback).unwrap();
    let mut config = local_config();
    config.pages[0].cwd = gone.clone();
    config.pages[0].init = vec!["DUP_INIT=from-page-init".into()];
    let mut state = AppState::with_config(config);
    state.add_terminal();
    let source = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    type_text(&mut rt, "printf 'SOURCE_INIT=%s\\n' \"${DUP_INIT-unset}\"");
    rt.key(Key::Enter.into());
    assert!(wait(&mut rt, |state| {
        has_result_line(
            &state.session(source).unwrap().contents(),
            "SOURCE_INIT=from-page-init",
        )
    }));

    type_text(&mut rt, "printf UNCOMMITTED_INPUT");
    assert!(wait(&mut rt, |s| s
        .session(source)
        .unwrap()
        .contents()
        .contains("UNCOMMITTED_INPUT")));
    let input_version = rt.state.session(source).unwrap().input_version();
    let original_screen = rt.state.session(source).unwrap().contents();
    assert!(original_screen.contains("UNCOMMITTED_INPUT"));
    rt.state.duplicate_terminal(source);
    let copy = rt.state.focused_id().unwrap();
    assert_ne!(copy, source);
    assert_eq!(
        rt.state.session(copy).unwrap().page_id,
        rt.state.session(source).unwrap().page_id
    );
    assert_eq!(rt.state.session(copy).unwrap().cwd, gone);
    assert_eq!(
        rt.state.session(source).unwrap().input_version(),
        input_version
    );
    assert_eq!(
        rt.state.session(source).unwrap().contents(),
        original_screen
    );
    assert!(
        !rt.state
            .session(copy)
            .unwrap()
            .contents()
            .contains("SOURCE_INIT")
    );
    assert!(
        !rt.state
            .session(copy)
            .unwrap()
            .contents()
            .contains("UNCOMMITTED_INPUT")
    );
    rt.frame(0.2);
    type_text(&mut rt, "printf 'COPY_INIT=%s\\n' \"${DUP_INIT-unset}\"");
    rt.key(Key::Enter.into());
    assert!(wait(&mut rt, |state| {
        has_result_line(&state.session(copy).unwrap().contents(), "COPY_INIT=unset")
    }));
    assert!(
        !rt.state
            .session(source)
            .unwrap()
            .contents()
            .contains("COPY_INIT")
    );

    // A deleted local directory is never passed to the new PTY. The page root
    // remains the fallback, and the original shell is left alone.
    rt.state.config.pages[0].cwd = fallback.clone();
    std::fs::remove_dir(&gone).unwrap();
    rt.state.duplicate_terminal(copy);
    let recovered = rt.state.focused_id().unwrap();
    assert_ne!(recovered, copy);
    assert_eq!(rt.state.session(recovered).unwrap().cwd, fallback);
    assert!(rt.state.notice.is_none(), "{:?}", rt.state.notice);
    assert!(
        rt.state
            .session(copy)
            .unwrap()
            .contents()
            .contains("COPY_INIT=unset")
    );
}
