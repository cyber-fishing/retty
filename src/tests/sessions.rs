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
    assert!(runtime.find("exit-banner-0").is_some());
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

    // Second window: the same shells come back in the same places.
    let state = AppState::open(dir.clone(), connect);
    assert_eq!(state.sessions.len(), 2, "{:?}", state.notice);
    let (primary, secondary) = state.visible();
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

    state.tools_open = true;
    let mut window = runtime(state);
    window.frame(0.0);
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
    assert!(window.find("toggle-share").is_some());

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
    AppConfig::default().save(&file).unwrap();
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
