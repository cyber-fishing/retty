use super::*;

#[cfg(unix)]
#[test]
fn exited_shell_shows_its_status_and_enter_closes_it() {
    let mut runtime = runtime(state_with_terminal());
    runtime.frame(0.0);
    type_text(&mut runtime, "exit 3");
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut runtime, |state| state
        .focused_session()
        .is_some_and(
            |s| *s.status() == terminal::SessionStatus::Exited(Some(3))
        )));
    assert!(runtime.find("session-status-0").is_some());
    runtime.key(KeyEvent::from(Key::Enter));
    runtime.frame(20.0);
    assert!(runtime.state.active_view().tabs.is_empty());
    assert!(runtime.find("empty-new-terminal").is_some());
}

#[cfg(unix)]
#[test]
fn closing_the_window_keeps_daemon_terminals_and_reopening_reattaches_them() {
    let dir = std::env::temp_dir().join(config::unique_id("retty-gui"));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("daemon.sock");
    {
        let socket = socket.clone();
        thread::spawn(move || retty_daemon::run_blocking(&socket));
    }
    let mut config = local_config();
    config.persist_sessions = true;
    config.save(&dir.join("config.json")).unwrap();
    let connect = || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(socket.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err("daemon did not start".to_owned())
    };

    // First window: a shell with some state, plus a terminal on the right.
    let state = AppState::open(dir.clone(), connect);
    assert!(state.uses_daemon(), "{:?}", state.notice);
    let mut window = runtime(state);
    window.frame(0.0);
    type_text(&mut window, "X=$((6*7)); echo FIRST_$X");
    window.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut window, |state| has_result_line(
            &screen(state),
            "FIRST_42"
        )),
        "daemon terminal did not run input:\n{}",
        screen(&window.state)
    );
    let main_daemon_id = window.state.focused_session().unwrap().daemon_id().unwrap();
    window.state.open_right();
    window.frame(1.0);
    let right_daemon_id = window.state.focused_session().unwrap().daemon_id().unwrap();
    assert_ne!(main_daemon_id, right_daemon_id);
    drop(window); // The window closes; the shells stay in the daemon.

    // A two-pane state written by the previous release must upgrade in place.
    let state_file = dir.join("state.json");
    let mut saved = config::RuntimeState::load_from(&state_file).unwrap();
    let layout = saved.pages.get_mut(&config.active_page_id).unwrap();
    assert_eq!(layout.groups.len(), 1);
    layout.groups.clear();
    layout.active = Some(main_daemon_id.to_string());
    layout.secondary = Some(right_daemon_id.to_string());
    layout.focus_secondary = true;
    layout.split_percent = Some(61);
    saved.save(&state_file).unwrap();

    // Second window: the same shells come back in the same places.
    let state = AppState::open(dir.clone(), connect);
    assert_eq!(state.sessions.len(), 2, "{:?}", state.notice);
    assert_eq!(state.visible_ids().len(), 2);
    assert_eq!(
        state
            .active_group()
            .unwrap()
            .sizes
            .weight(split::Axis::Columns, 0),
        1220
    );
    let (primary, secondary) = (Some(state.visible_ids()[0]), Some(state.visible_ids()[1]));
    let daemon_id = |id: Option<usize>| state.session(id.unwrap()).unwrap().daemon_id().unwrap();
    assert_eq!(daemon_id(primary), main_daemon_id);
    assert_eq!(daemon_id(secondary), right_daemon_id);
    assert_eq!(
        state.focused_id(),
        secondary,
        "the right pane was focused when the window closed"
    );
    let mut window = runtime(state);
    window.state.activate_terminal(primary.unwrap());
    window.frame(0.0);
    assert!(
        wait(&mut window, |state| has_result_line(
            &screen(state),
            "FIRST_42"
        )),
        "reattached screen lost earlier output:\n{}",
        screen(&window.state)
    );
    type_text(&mut window, "echo AGAIN_$((X+1))");
    window.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut window, |state| has_result_line(
            &screen(state),
            "AGAIN_43"
        )),
        "the reattached shell lost its variable:\n{}",
        screen(&window.state)
    );

    // Editing the old pair does not recreate a PTY. A third member's
    // identity, both proportions and zoom must round-trip through disk.
    window.state.open_right();
    window.frame(2.0);
    window.frame(2.4);
    let third = window.state.focused_id().unwrap();
    let third_daemon_id = window.state.focused_session().unwrap().daemon_id().unwrap();
    drag_divider(&mut window, 100.);
    let (x, y) = window.find("divider-1-row-0").unwrap();
    window.pointer_down(x, y);
    window.pointer_move(x, y - 55.);
    window.pointer_up(x, y - 55.);
    window.frame(2.9);
    let proportions = window.state.active_group().unwrap().sizes.clone();
    assert!(proportions.weight(split::Axis::Columns, 0) > 1000);
    assert!(proportions.weight(split::Axis::Rows(1), 0) < 1000);
    window.state.toggle_zoom(third);
    drop(window);
    let upgraded = config::RuntimeState::load_from(&state_file).unwrap();
    let saved_page = &upgraded.pages[&config.active_page_id];
    assert!(saved_page.secondary.is_none());
    assert_eq!(saved_page.groups[0].sizes, proportions);
    let mut window = runtime(AppState::open(dir.clone(), connect));
    window.frame(3.0);
    assert_eq!(window.state.visible_ids().len(), 1);
    assert_eq!(
        window.state.focused_session().unwrap().daemon_id(),
        Some(third_daemon_id)
    );
    let focused = window.state.focused_id().unwrap();
    window.state.toggle_zoom(focused);
    window.frame(3.5);
    let ids: Vec<_> = window
        .state
        .visible_ids()
        .iter()
        .map(|&id| window.state.session(id).unwrap().daemon_id().unwrap())
        .collect();
    assert_eq!(ids, [main_daemon_id, right_daemon_id, third_daemon_id]);
    assert_eq!(window.state.active_group().unwrap().sizes, proportions);

    // Closing tabs ends the daemon sessions.
    for id in window.state.active_view().tabs {
        window.state.close_terminal(id);
    }
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    for _ in 0..200 {
        if client.list().unwrap().is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("closed terminals are still in the daemon");
}

#[cfg(unix)]
#[test]
fn page_env_and_init_apply_to_new_terminals_and_restart_reuses_the_tab() {
    let mut config = local_config();
    config.pages[0]
        .env
        .insert("RETTY_PAGE_VAR".into(), "from-page".into());
    config.pages[0].init = vec!["PAGE_INIT=$((20+1))".into()];
    let mut state = AppState::with_config(config);
    state.add_terminal();
    let mut runtime = runtime(state);
    runtime.frame(0.0);
    type_text(&mut runtime, "echo \"V=$RETTY_PAGE_VAR I=$PAGE_INIT\"");
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut runtime, |state| has_result_line(
            &screen(state),
            "V=from-page I=21"
        )),
        "{}",
        screen(&runtime.state)
    );
    // `exit` then R starts a new shell in the same tab.
    let first = runtime.state.focused_id().unwrap();
    type_text(&mut runtime, "exit 255");
    runtime.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut runtime, |state| state
        .focused_session()
        .is_some_and(|s| !s.alive())));
    runtime.key(KeyEvent::from(Key::Text("r".into())));
    runtime.frame(10.0);
    let second = runtime.state.focused_id().unwrap();
    assert_ne!(first, second);
    assert_eq!(runtime.state.active_view().tabs, vec![second]);
    assert!(runtime.state.focused_session().unwrap().alive());
}

#[test]
fn local_links_open_as_they_are() {
    let mut state = state_with_terminal();
    let id = state.focused_id().unwrap();
    let url = "http://localhost:8888/lab?token=abc#x";
    assert_eq!(state.resolve_link(id, url).unwrap(), url);
    assert!(state.forwards.list().is_empty());
}

#[cfg(unix)]
#[test]
fn daemon_restart_rebuilds_lost_sessions_from_page_config() {
    let dir = std::env::temp_dir().join(config::unique_id("retty-rebuild"));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("daemon.sock");
    {
        let socket = socket.clone();
        thread::spawn(move || retty_daemon::run_blocking(&socket));
    }
    let mut cfg = local_config();
    cfg.persist_sessions = true;
    let page_id = cfg.pages[0].id.clone();
    cfg.pages[0]
        .env
        .insert("RETTY_REBUILT".into(), "yes".into());
    cfg.pages[0].init = vec!["REBUILT_INIT=$((10+5))".into()];
    cfg.save(&dir.join("config.json")).unwrap();

    let lost_id = "00000000-0000-0000-0000-000000000001".to_owned();
    let mut runtime_state = config::RuntimeState::default();
    runtime_state.pages.insert(
        page_id.clone(),
        config::PageRuntime {
            sessions: vec![lost_id.clone()],
            active: Some(lost_id),
            secondary: None,
            ..config::PageRuntime::default()
        },
    );
    runtime_state.save(&dir.join("state.json")).unwrap();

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
    assert!(state.uses_daemon());
    assert_eq!(state.sessions.len(), 1);
    assert!(
        state
            .notice
            .as_deref()
            .is_some_and(|n| n == plural!("restore.recreated", 1)),
        "{:?}",
        state.notice
    );
    let mut window = runtime(state);
    window.frame(0.0);
    type_text(&mut window, "echo \"$RETTY_REBUILT:$REBUILT_INIT\"");
    window.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut window, |s| has_result_line(&screen(s), "yes:15")),
        "rebuilt terminal lost page config:\n{}",
        screen(&window.state)
    );
    for id in window.state.active_view().tabs {
        window.state.close_terminal(id);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remote_links_create_forwards_and_render_in_tools_panel() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let service_port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4];
            if stream.read_exact(&mut buf).is_ok() {
                let _ = stream.write_all(&buf);
            }
        }
    });

    let mut cfg = local_config();
    let remote_machine = config::Machine {
        port: Some(1),
        share_network: true,
        ..config::Machine::ssh("GPU", "127.0.0.1")
    };
    let machine_id = remote_machine.id.clone();
    cfg.upsert_machine(remote_machine);
    let mut state = AppState::with_config(cfg);
    state.new_page(&machine_id);
    let remote_id = state.focused_id().unwrap();
    assert!(state.session(remote_id).unwrap().is_remote());

    // Remote loopback URL gets a forward mapping and rewrites the URL, reusing it on repeat.
    let url = "http://localhost:18888/lab?token=abc#sec";
    let first = state.resolve_link(remote_id, url).unwrap();
    let second = state.resolve_link(remote_id, url).unwrap();
    assert_eq!(first, second);
    assert!(first.ends_with("/lab?token=abc#sec"), "{first}");
    assert!(first.starts_with("http://127.0.0.1:"), "{first}");
    assert_eq!(state.forwards.list().len(), 1);
    assert!(
        state
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("GPU") && n.contains("18888"))
    );

    // Verify actual data forwarding + tools panel rendering with TcpConnector.
    let mapping = state
        .forwards
        .ensure(
            &machine_id,
            std::sync::Arc::new(retty_net::forward::TcpConnector),
            "127.0.0.1",
            service_port,
        )
        .unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", mapping.local_port)).unwrap();
    client.write_all(b"ping").unwrap();
    let mut reply = [0u8; 4];
    client.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"ping");
    drop(client);
    let _ = server.join();

    let local_page = state.config.pages[0].id.clone();
    state.select_page(&local_page);
    let mut window = runtime(state);
    window.frame(0.0);
    let badge = format!("network-{machine_id}");
    assert!(window.find(&badge).is_some());
    assert!(window.find(&format!("{badge}-forwards")).is_some());
    assert!(window.find(&format!("{badge}-share")).is_none());
    assert!(window.find(&format!("status-{badge}")).is_none());
    assert!(
        window
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(&format!("{badge}-count"))
                && e.text.as_deref() == Some("2"))
    );
    press_button(&mut window, &badge);
    window.frame(0.4);
    window.frame(0.9);
    assert_eq!(window.state.active_page_id(), local_page);
    assert_eq!(
        window.state.tools_machine.as_deref(),
        Some(machine_id.as_str())
    );
    assert!(window.find("tools").is_some());
    assert!(window.find(&format!("forward-{}", mapping.id)).is_some());
    assert!(
        window
            .find(&format!("forward-pin-{}", mapping.id))
            .is_some()
    );
    assert!(
        window
            .find(&format!("forward-close-{}", mapping.id))
            .is_some()
    );
    assert_eq!(window.find("toggle-share").is_some(), cfg!(unix));

    let mappings = window.state.forwards.list();
    for (index, mapping) in mappings.iter().enumerate() {
        press_button(&mut window, &format!("forward-close-{}", mapping.id));
        window.frame(1.5 + index as f64);
        assert_eq!(window.find(&badge).is_some(), index + 1 < mappings.len());
        if index == 0 {
            assert!(
                window
                    .elements()
                    .iter()
                    .any(|e| e.key.as_deref() == Some(&format!("{badge}-count"))
                        && e.text.as_deref() == Some("1"))
            );
        }
    }
    assert!(window.state.forwards.list().is_empty());
    window.state.close_terminal(remote_id);
    window.state.forwards.shutdown();
}

#[test]
fn bad_config_and_unavailable_daemon_do_not_silently_reset_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    for name in ["config.json", "state.json"] {
        let path = dir.path().join(name);
        std::fs::write(&path, b"broken").unwrap();
        let state = AppState::open(dir.path().into(), || {
            panic!("invalid config cannot start the daemon")
        });
        assert!(state.notice.as_deref().is_some_and(|s| s.contains(name)));
        drop(state);
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        std::fs::remove_file(path).unwrap();
    }
    let cfg = AppConfig {
        persist_sessions: true,
        ..AppConfig::default()
    };
    cfg.save(&file).unwrap();
    let state = AppState::open(dir.path().into(), || Err("不可用".into()));
    assert!(
        state
            .notice
            .as_deref()
            .is_some_and(|s| s.contains("不可用"))
    );
    assert!(state.focused_session().unwrap().alive());
}

#[test]
fn missing_page_directory_cannot_run_setup_in_the_wrong_directory() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let missing = dir.path().join("moved");
    let page = cfg.pages.first_mut().unwrap();
    page.cwd = missing;
    page.init.push("echo SHOULD_NOT_RUN".into());
    let mut state = AppState::with_config(cfg);
    state.ensure_terminal();
    assert!(state.notice.as_deref().unwrap().contains("moved"));
    assert!(state.sessions.is_empty());
}

#[cfg(unix)]
#[test]
fn closing_busy_tab_can_cancel_keep_and_restore_the_same_process() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("daemon.sock");
    let path = socket.clone();
    let server = thread::spawn(move || retty_daemon::run_blocking(&path));
    let mut config = local_config();
    config.persist_sessions = true;
    config.save(&dir.path().join("config.json")).unwrap();
    let connect = || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(socket.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err("daemon did not start".into())
    };
    let mut rt = runtime(AppState::open(dir.path().into(), connect));
    rt.frame(0.);
    let tab = rt.state.focused_session().unwrap();
    let original = tab.daemon_id().unwrap();
    let tab_id = tab.id;
    tab.send("sleep 30\r");
    rt.state.select_all();
    let selection = rt.state.selections[&tab_id].range();
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    assert!(wait(&mut rt, |_| client.busy(original).unwrap()));
    rt.state.close_focused();
    assert!(wait(&mut rt, |s| s.closing.is_some()));
    rt.frame(0.2);
    assert!(rt.find("keep-terminal").is_some());
    assert_eq!(focused_key(&rt).as_deref(), Some("confirm-cancel"));
    rt.key(Key::Escape.into());
    rt.frame(0.5);
    assert!(rt.state.closing.is_none());
    assert_eq!(rt.state.selections[&tab_id].range(), selection);
    assert_eq!(focused_key(&rt).as_deref(), Some(app::PRIMARY_PANE));
    assert!(rt.state.focused_session().unwrap().alive());
    rt.state.close_focused();
    assert!(wait(&mut rt, |s| s.closing.is_some()));
    rt.frame(0.7);
    rt.frame(1.);
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: rune::Mods::SHIFT,
    });
    rt.frame(1.1);
    assert_eq!(focused_key(&rt).as_deref(), Some("keep-terminal"));
    rt.key(Key::Enter.into());
    rt.frame(1.3);
    assert!(rt.state.active_view().tabs.is_empty());
    assert!(client.busy(original).unwrap());
    drop(rt);
    let mut rt = runtime(AppState::open(dir.path().into(), connect));
    rt.frame(0.);
    rt.frame(0.4);
    assert_eq!(client.list().unwrap().len(), 1);
    press_button(&mut rt, "restore-tab");
    rt.frame(0.55);
    assert_eq!(
        rt.state.focused_session().unwrap().daemon_id(),
        Some(original)
    );
    rt.state.close_focused();
    assert!(wait(&mut rt, |s| s.closing.is_some()));
    rt.frame(0.6);
    rt.frame(1.);
    press_button(&mut rt, "confirm-remove");
    assert!(wait(&mut rt, |_| client
        .list()
        .unwrap()
        .iter()
        .all(|s| s.id != original)));
    rt.state.add_terminal();
    rt.state.close_focused();
    assert!(wait(&mut rt, |_| client.list().unwrap().is_empty()));
    client.shutdown(false).unwrap();
    server.join().unwrap().unwrap();
}

#[cfg(unix)]
pub(super) fn verify_command_history(rt: &mut Runtime<AppState>) {
    use crate::command_blocks::{Action, CopyKind};
    let id = rt.state.focused_id().unwrap();
    assert!(wait(rt, |s| s.session(id).unwrap().daemon().is_some()
        && s.session(id).unwrap().alive()));
    assert!(
        !rt.state
            .command_available(id, Action::Copy(CopyKind::Output))
    );
    rt.state.session(id).unwrap().send(
        "printf '\\033]133;A\\007$ \\033]133;B\\007echo BLOCK\\r\\n\\033]133;C\\007\\033[32mBLOCK\\033[0m\\r\\n\\033]133;D;0\\007\\033]133;A\\007$ \\033]133;B\\007'\r"
    );
    assert!(
        wait(rt, |s| s
            .command_available(id, Action::Copy(CopyKind::Output))),
        "screen={:?} shell={:?}",
        screen(&rt.state),
        rt.state.session(id).unwrap().shell_state()
    );
    let session = rt.state.session(id).unwrap();
    let daemon = session.daemon().unwrap();
    let (view, command) = rt.state.command_target(id).unwrap();
    let mut client = retty_daemon::Client::connect(&daemon.socket).unwrap();
    for (kind, expected) in [
        (CopyKind::Command, "echo BLOCK"),
        (CopyKind::Output, "BLOCK"),
    ] {
        let range = view.copy_range(&command, kind).unwrap().unwrap();
        let lines = client.history_text(daemon.id(), Some(range), true).unwrap();
        assert_eq!(lines.join("\n"), expected);
    }
}

#[cfg(unix)]
#[test]
fn managed_command_history_and_duplicate_use_distinct_shells() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("daemon.sock");
    let path = socket.clone();
    let server = thread::spawn(move || retty_daemon::run_blocking(&path));
    let mut config = local_config();
    config.persist_sessions = true;
    config.save(&dir.path().join("config.json")).unwrap();
    let state = AppState::open(dir.path().into(), || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(socket.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err("daemon did not start".to_owned())
    });
    let mut rt = runtime(state);
    rt.frame(0.0);
    verify_command_history(&mut rt);
    let original = rt.state.focused_id().unwrap();
    rt.state.duplicate_terminal(original);
    let copy = rt.state.focused_id().unwrap();
    assert!(wait(&mut rt, |s| s
        .session(copy)
        .unwrap()
        .daemon()
        .is_some()));
    assert_ne!(
        rt.state.session(original).unwrap().daemon().unwrap().id(),
        rt.state.session(copy).unwrap().daemon().unwrap().id()
    );
    assert!(!screen(&rt.state).contains("BLOCK"));
    drop(rt);
    retty_daemon::Client::connect(&socket)
        .unwrap()
        .shutdown(true)
        .unwrap();
    server.join().unwrap().unwrap();
}
