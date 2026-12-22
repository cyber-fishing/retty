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

#[test]
fn issue_52_tab_restart_cmd_resume_pill_and_settings_toggles() {
    let state = state_with_terminal();
    let first = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);

    // 1. Open Rename dialog and set only `restart_cmd` (field 1) without altering the title:
    //    auto-title remains unfrozen while `restart_cmd` is persisted.
    secondary_click(&mut rt, &format!("terminal-tab-{first}"));
    press_button(&mut rt, &format!("rename-tab-{first}"));
    rt.frame(0.4);
    assert!(matches!(&rt.state.panel, app::Panel::RenameTerminal(f) if f.terminal == first));
    if let app::Panel::RenameTerminal(form) = &mut rt.state.panel {
        form.restart_cmd = rune::TextEdit::new("echo RESUME_BAD\nrm -rf /");
    }
    assert!(!rt.state.save_terminal_rename());
    assert!(matches!(&rt.state.panel, app::Panel::RenameTerminal(f) if f.error.is_some()));

    if let app::Panel::RenameTerminal(form) = &mut rt.state.panel {
        form.restart_cmd = rune::TextEdit::new("printf 'RESUMED_OK\\n'");
    }
    assert!(rt.state.save_terminal_rename());
    assert_eq!(rt.state.custom_tab_title(first), None);
    assert_eq!(
        rt.state.custom_tab_restart_cmd(first),
        Some("printf 'RESUMED_OK\\n'")
    );

    // 2. Manual Resume pill appears when `pending_resumes` is set and runs command on click.
    rt.state.pending_resumes.insert(
        first,
        config::SessionResume {
            command: "printf 'REBOOT_RESUMED_MARKER\\n'".into(),
            label: Some("Demo Agent".into()),
        },
    );
    rt.frame(0.6);
    assert!(rt.find("session-resume-0").is_some());
    assert!(rt.find("resume-session-0").is_some());
    assert!(rt.find("dismiss-resume-0").is_some());
    press_button(&mut rt, "resume-session-0");
    rt.frame(0.8);
    assert!(!rt.state.pending_resumes.contains_key(&first));
    assert!(wait(&mut rt, |s| {
        has_result_line(
            &s.session(first).unwrap().contents(),
            "REBOOT_RESUMED_MARKER",
        )
    }));

    // 3. Dismiss clears the pill without running the command.
    rt.state.pending_resumes.insert(
        first,
        config::SessionResume {
            command: "printf 'SHOULD_NOT_RUN\\n'".into(),
            label: None,
        },
    );
    rt.frame(1.0);
    assert!(rt.find("dismiss-resume-0").is_some());
    press_button(&mut rt, "dismiss-resume-0");
    rt.frame(1.2);
    assert!(rt.state.pending_resumes.is_empty());
    assert!(
        !rt.state
            .session(first)
            .unwrap()
            .contents()
            .contains("SHOULD_NOT_RUN")
    );

    // 4. Settings -> Behavior exposes both opt-in reboot recovery toggles (default false).
    assert!(!rt.state.config.auto_rebuild_missing_remote);
    assert!(!rt.state.config.auto_resume_sessions);
    rt.state.open_settings();
    if let app::Panel::Settings(form) = &mut rt.state.panel {
        form.tab = crate::manage::SettingsTab::General;
    }
    rt.frame(1.4);
    rt.frame(1.6);
    rt.update(|_, tx| tx.scroll_into_view("setting-auto-resume-sessions"));
    rt.frame(1.8);
    assert!(rt.find("setting-auto-resume-sessions").is_some());
    press_button(&mut rt, "setting-auto-resume-sessions");
    rt.frame(2.0);
    #[cfg(unix)]
    {
        rt.update(|_, tx| tx.scroll_into_view("setting-auto-rebuild-remote"));
        rt.frame(2.2);
        assert!(rt.find("setting-auto-rebuild-remote").is_some());
        press_button(&mut rt, "setting-auto-rebuild-remote");
        rt.frame(2.4);
    }
    assert!(rt.state.save_settings());
    assert!(rt.state.config.auto_resume_sessions);
    #[cfg(unix)]
    assert!(rt.state.config.auto_rebuild_missing_remote);
}

#[cfg(unix)]
#[test]
fn issue_52_reboot_restore_recovers_last_cwd_and_rebuilds_missing_remote_in_place() {
    use std::path::PathBuf;

    // Part A: Local reboot restore uses persisted per-tab `session_cwds` (falling back when deleted)
    // and populates `pending_resumes` (manual by default, auto-run when `auto_resume_sessions` is on).
    let root = tempfile::tempdir().unwrap();
    let page_dir = root.path().join("workspace");
    let sub_dir = page_dir.join("subproject");
    let gone_dir = page_dir.join("deleted");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let page_dir = std::fs::canonicalize(&page_dir).unwrap();
    let sub_dir = std::fs::canonicalize(&sub_dir).unwrap();

    let cfg_dir = tempfile::tempdir().unwrap();
    let sock = cfg_dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let daemon_thread = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    });

    let mut cfg = local_config();
    cfg.persist_sessions = true;
    cfg.pages[0].cwd = page_dir.clone();
    let page_id = cfg.pages[0].id.clone();
    cfg.save(&cfg_dir.path().join("config.json")).unwrap();

    let mut saved_runtime = config::RuntimeState::default();
    let mut pr = config::PageRuntime {
        sessions: vec!["dead-local-1".into(), "dead-local-2".into()],
        active: Some("dead-local-1".into()),
        ..Default::default()
    };
    pr.session_cwds
        .insert("dead-local-1".into(), sub_dir.clone());
    pr.session_cwds.insert("dead-local-2".into(), gone_dir);
    pr.session_resumes.insert(
        "dead-local-1".into(),
        config::SessionResume {
            command: "printf 'LOCAL_REBOOT_RESUME\\n'".into(),
            label: Some("Demo".into()),
        },
    );
    saved_runtime.pages.insert(page_id.clone(), pr);
    saved_runtime
        .save(&cfg_dir.path().join("state.json"))
        .unwrap();

    let connect_sock = sock.clone();
    let state = AppState::open(cfg_dir.path().to_path_buf(), || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(connect_sock.clone()) {
                return Ok(Some(link));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Err("daemon did not start".into())
    });

    let tabs = state.pages.get(&page_id).unwrap().tabs.clone();
    assert_eq!(tabs.len(), 2);
    assert_eq!(state.session(tabs[0]).unwrap().cwd, sub_dir);
    assert_eq!(state.session(tabs[1]).unwrap().cwd, page_dir);
    assert_eq!(
        state
            .pending_resumes
            .get(&tabs[0])
            .map(|r| r.command.as_str()),
        Some("printf 'LOCAL_REBOOT_RESUME\\n'")
    );
    assert!(!state.pending_resumes.contains_key(&tabs[1]));

    // Part B: Remote `SessionStatus::Missing` in-place rebuild preserves tab index, split group,
    // `tab_meta`, last `cwd`, and carries `pending_resumes` to the rebuilt tab.
    let mut remote_cfg = local_config();
    let machine = config::Machine::ssh("gpu", "gpu.invalid");
    let rpage = config::WorkPage::new("train", &machine);
    let rpage_id = rpage.id.clone();
    remote_cfg.active_page_id = rpage_id.clone();
    remote_cfg.upsert_machine(machine);
    remote_cfg.pages.push(rpage);
    let mut rstate = AppState::with_config(remote_cfg);
    let mut s1 = terminal::TerminalSession::pending(
        10,
        rpage_id.clone(),
        PathBuf::from("/srv/a"),
        "ssh gpu".into(),
        Some(retty_daemon::SessionId::new_v4()),
    );
    let mut s2 = terminal::TerminalSession::pending(
        11,
        rpage_id.clone(),
        PathBuf::from("/srv/b"),
        "ssh gpu".into(),
        Some(retty_daemon::SessionId::new_v4()),
    );
    s1.disconnect(terminal::SessionStatus::Missing);
    s2.disconnect(terminal::SessionStatus::Missing);
    rstate.sessions.push(s1);
    rstate.sessions.push(s2);
    rstate.next_id = 12;
    let rview = rstate.pages.entry(rpage_id.clone()).or_default();
    rview.tabs = vec![10, 11];
    rview.active = Some(10);
    rview
        .groups
        .push(split::Group::new(vec![10, 11], 10, split::Layout::Columns));
    rview.tab_meta.insert(
        10,
        config::TabMetadata {
            title: Some("Trainer".into()),
            pinned: true,
            restart_cmd: Some("tmux attach -t train".into()),
        },
    );
    rstate.pending_resumes.insert(
        10,
        config::SessionResume {
            command: "tmux attach -t train".into(),
            label: None,
        },
    );

    let rebuilt = rstate.rebuild_missing_remote_terminal(10, true).unwrap();
    assert_ne!(rebuilt, 10);
    let rview = rstate.pages.get(&rpage_id).unwrap();
    assert_eq!(rview.tabs, vec![rebuilt, 11]);
    assert_eq!(rview.active, Some(rebuilt));
    assert_eq!(rview.groups[0].members, vec![rebuilt, 11]);
    assert_eq!(rview.groups[0].focus, rebuilt);
    assert_eq!(rstate.custom_tab_title(rebuilt), Some("Trainer"));
    assert_eq!(
        rstate.custom_tab_restart_cmd(rebuilt),
        Some("tmux attach -t train")
    );
    assert!(rstate.tab_pinned(rebuilt));
    assert_eq!(
        rstate.session(rebuilt).unwrap().cwd,
        PathBuf::from("/srv/a")
    );
    assert_eq!(
        rstate
            .pending_resumes
            .get(&rebuilt)
            .map(|r| r.command.as_str()),
        Some("tmux attach -t train")
    );

    let _ = retty_daemon::Client::connect(&sock).and_then(|mut c| c.shutdown(true));
    let _ = daemon_thread.join();
}

#[test]
fn issue_55_agent_freeze_modal_corrupt_guard_and_one_click_thaw_ui() {
    let dir = tempfile::tempdir().unwrap();
    let agent_dir = dir.path().join("agent-proj");
    let plain_dir = dir.path().join("plain-proj");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::create_dir_all(&plain_dir).unwrap();
    let agent_dir = std::fs::canonicalize(&agent_dir).unwrap();
    let plain_dir = std::fs::canonicalize(&plain_dir).unwrap();

    // 1. Corrupt freeze.json on disk enters Blocked and refuses overwrite.
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_path = bad_dir.path().join("freeze.json");
    let bad_bytes = b"{ intentionally corrupt freeze snapshot";
    std::fs::write(&bad_path, bad_bytes).unwrap();
    let bad_state = AppState::open(bad_dir.path().to_path_buf(), || Ok(None));
    assert_eq!(
        bad_state.freeze_core.phase(),
        crate::core::freeze::FreezePhase::Blocked
    );
    assert_eq!(std::fs::read(&bad_path).unwrap(), bad_bytes);
    let mut bad_rt = runtime(bad_state);
    bad_rt.frame(0.0);
    assert!(bad_rt.find("freeze-blocked-banner").is_some());

    // 2. Healthy workspace: Freeze modal renders busy Agent + env/redacted summary + plain summary,
    //    blocks PTY keys, and commits cleanly; post-reboot reopen shows Thaw banner and restores
    //    Agent (cwd + env + PATH + auto-resume) and plain tab (cwd + restored notice pill).
    let cfg_dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    cfg.persist_sessions = false;
    cfg.pages[0].cwd = plain_dir.clone();
    let page_id = cfg.pages[0].id.clone();
    cfg.save(&cfg_dir.path().join("config.json")).unwrap();

    let resume_marker = agent_dir.join("desktop-thaw-ok.txt");
    let resume_cmd = format!(
        "printf '%s|%s\\n' \"$VIRTUAL_ENV\" \"$PATH\" > '{}'",
        resume_marker.display()
    );

    let snapshot = config::FreezeSnapshot {
        version: 1,
        freeze_id: 1,
        scope_host: None,
        created_at: 1_797_930_000,
        active_page_id: Some(page_id.clone()),
        tabs: vec![
            config::FrozenTab {
                page_id: page_id.clone(),
                host: "local".into(),
                cwd: agent_dir.clone(),
                title: Some("AI Coder".into()),
                pinned: true,
                restart_cmd: None,
                is_agent: true,
                agent_id: Some("demo".into()),
                agent_name: Some("Demo Agent".into()),
                resume_cmd: Some(resume_cmd),
                runtime_env: Some(config::CapturedRuntimeEnv {
                    path_prepend: vec!["/opt/retty-test-venv/bin".into()],
                    vars: std::collections::BTreeMap::from([(
                        "VIRTUAL_ENV".into(),
                        "/opt/retty-test-venv".into(),
                    )]),
                    redacted_count: 2,
                }),
            },
            config::FrozenTab {
                page_id: page_id.clone(),
                host: "local".into(),
                cwd: plain_dir.clone(),
                title: None,
                pinned: false,
                restart_cmd: None,
                is_agent: false,
                agent_id: None,
                agent_name: None,
                resume_cmd: None,
                runtime_env: None,
            },
        ],
    };
    snapshot.save(&cfg_dir.path().join("freeze.json")).unwrap();

    let state = AppState::open(cfg_dir.path().to_path_buf(), || Ok(None));
    assert_eq!(
        state.freeze_core.phase(),
        crate::core::freeze::FreezePhase::Frozen
    );
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.2);
    assert!(rt.find("freeze-thaw-banner").is_some());
    assert!(rt.find("freeze-thaw-btn").is_some());

    // One-click Thaw restores both tabs, archives freeze.json, auto-runs Agent resume_cmd with env/PATH,
    // and attaches a lightweight restored notice on the plain tab.
    press_button(&mut rt, "freeze-thaw-btn");
    rt.frame(0.4);
    assert_eq!(
        rt.state.freeze_core.phase(),
        crate::core::freeze::FreezePhase::Idle
    );
    assert!(!cfg_dir.path().join("freeze.json").exists());
    assert!(cfg_dir.path().join("freeze.last.json").exists());

    let tabs = rt.state.pages.get(&page_id).unwrap().tabs.clone();
    assert!(tabs.len() >= 3);
    let thawed_agent_id = tabs[tabs.len() - 2];
    let thawed_plain_id = tabs[tabs.len() - 1];
    assert_eq!(rt.state.custom_tab_title(thawed_agent_id), Some("AI Coder"));
    assert!(rt.state.tab_pinned(thawed_agent_id));
    assert_eq!(rt.state.session(thawed_agent_id).unwrap().cwd, agent_dir);
    assert_eq!(rt.state.session(thawed_plain_id).unwrap().cwd, plain_dir);
    assert!(rt.state.restored_notice.contains_key(&thawed_plain_id));

    // Switch to plain tab and verify its lightweight "Restored from freeze" pill renders and dismisses cleanly.
    rt.state.activate_terminal(thawed_plain_id);
    rt.frame(0.6);
    assert!(rt.find("session-restored-0").is_some());
    press_button(&mut rt, "dismiss-restored-0");
    rt.frame(0.8);
    assert!(!rt.state.restored_notice.contains_key(&thawed_plain_id));

    // Verify Agent resume command ran with restored VIRTUAL_ENV and prepended PATH on Unix.
    #[cfg(unix)]
    {
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while !resume_marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "thawed Agent resume_cmd did not execute"
            );
            rt.frame(0.1);
            std::thread::sleep(Duration::from_millis(25));
        }
        let body = std::fs::read_to_string(&resume_marker).unwrap();
        let (venv, path_val) = body.trim().split_once('|').unwrap();
        assert_eq!(venv, "/opt/retty-test-venv");
        assert!(path_val.split(':').any(|p| p == "/opt/retty-test-venv/bin"));
    }

    // 3. Freeze modal opens cleanly, blocks PTY input, and Escape cancels back to Idle.
    rt.state.begin_workspace_freeze();
    rt.frame(1.0);
    assert!(rt.state.freeze_modal_open());
    assert!(!rt.state.pane_unobscured());
    assert!(rt.find("freeze-modal").is_some());
    assert!(rt.find("freeze-confirm").is_some());
    rt.key(Key::Escape.into());
    rt.frame(1.2);
    assert!(!rt.state.freeze_modal_open());
    assert_eq!(
        rt.state.freeze_core.phase(),
        crate::core::freeze::FreezePhase::Idle
    );

    // 4. Emergency shutdown fallback commits freeze.json cleanly while Idle.
    assert!(rt.state.commit_emergency_freeze());
    assert_eq!(
        rt.state.freeze_core.phase(),
        crate::core::freeze::FreezePhase::Frozen
    );
    assert!(cfg_dir.path().join("freeze.json").exists());
}
