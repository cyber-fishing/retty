use super::*;
use crate::config::AppConfig;

#[test]
fn late_share_failures_cannot_cancel_a_retry_or_dismiss_other_notices() {
    let mut cfg = AppConfig::default();
    let mut machine = Machine::ssh("Test", "example.invalid");
    machine.share_network = true;
    let host = machine.id.clone();
    cfg.upsert_machine(machine);
    let mut state = AppState::with_config(cfg);
    let source = Host::new(false);
    state.hosts.entries.insert(host.clone(), source.clone());
    let mut desired = source.share.lock().unwrap();
    let first = desired.next(true);
    desired.next(false);
    let retry = desired.next(true);
    drop(desired);
    let reject = |s: &mut AppState, requested| {
        s.hosts
            .tx
            .send(Update {
                host: host.clone(),
                source: source.clone(),
                id: 0,
                request: Weak::new(),
                event: Event::Share {
                    requested,
                    error: Some("refused".into()),
                },
            })
            .unwrap();
        s.poll_hosts();
    };
    reject(&mut state, first);
    assert!(state.config.machine(&host).unwrap().share_network);
    assert!(state.notice.is_none());
    reject(&mut state, retry);
    assert!(!state.config.machine(&host).unwrap().share_network);
    assert_eq!(state.notice.as_deref(), Some("refused"));
    state.retry_share("another");
    assert_eq!(state.notice.as_deref(), Some("refused"));
    state.warn("different failure");
    state.retry_share(&host);
    assert_eq!(state.notice.as_deref(), Some("different failure"));
}

#[test]
fn late_terminal_updates_cannot_overtake_a_new_request() {
    let machine = Machine::ssh("request-generation", "example.invalid");
    let host = machine.id.clone();
    let page = crate::config::WorkPage::new("request-generation", &machine);
    let page_id = page.id.clone();
    let mut config = AppConfig::default();
    config.upsert_machine(machine);
    config.pages.push(page);
    let mut state = AppState::with_config(config);
    state.sessions.push(TerminalSession::pending(
        7,
        page_id,
        "/tmp".into(),
        "ssh".into(),
        Some(SessionId::new_v4()),
    ));
    let source = Host::new(false);
    state.hosts.entries.insert(host.clone(), source.clone());
    let old = Arc::new(());
    let current = Arc::new(());
    state.hosts.pending.insert(7, current.clone());
    for (request, event) in [
        (Arc::downgrade(&old), Event::Progress("old request".into())),
        (
            Arc::downgrade(&current),
            Event::Progress("current request".into()),
        ),
        (Arc::downgrade(&old), Event::Failed("old failure".into())),
    ] {
        state
            .hosts
            .tx
            .send(Update {
                host: host.clone(),
                source: source.clone(),
                id: 7,
                request,
                event,
            })
            .unwrap();
    }
    state.poll_hosts();
    assert!(matches!(
        state.session(7).unwrap().status(),
        SessionStatus::Connecting(message) if message == "current request"
    ));
    assert!(state.hosts.pending.contains_key(&7));
}

#[test]
fn startup_discovery_reattaches_saved_and_adopts_unclaimed_without_stealing_focus() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("remote-daemon.sock");
    let path = socket.clone();
    let handle = std::thread::spawn(move || retty_daemon::run_blocking(&path));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let link = loop {
        if let Ok(link) = crate::remote::DaemonLink::connect(socket.clone()) {
            break link;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for test daemon"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let machine = Machine::ssh("prod", "prod.invalid");
    let host = machine.id.clone();

    let source = Host::new(false);
    let idle = discover_from_link(&link, &machine, &source, &SharedWaker::default()).unwrap();
    assert!(idle.is_none());

    let mut client = link.client().unwrap();
    let saved_info = client
        .create(CreateSpec {
            shell: Some("/bin/sh".into()),
            cwd: Some(dir.path().to_path_buf()),
            size: Size { rows: 24, cols: 80 },
            ..Default::default()
        })
        .unwrap();
    let unclaimed_info = client
        .create(CreateSpec {
            shell: Some("/bin/sh".into()),
            cwd: Some(dir.path().to_path_buf()),
            size: Size { rows: 24, cols: 80 },
            ..Default::default()
        })
        .unwrap();

    let mut config = AppConfig {
        persist_sessions: false,
        ..AppConfig::default()
    };
    config.machines[0].shell = Some("/bin/sh".into());
    config.pages[0].cwd = dir.path().to_path_buf();
    let secondary_page = WorkPage::new("logs", &machine);
    let secondary_page_id = secondary_page.id.clone();
    config.upsert_machine(machine.clone());
    config.pages.push(secondary_page);
    let mut state = AppState::with_config(config);
    state.add_terminal();
    let local_focus = state.focused_id().unwrap();
    let local_page = state.active_page_id();

    let saved_tab_id = state.next_id;
    state.next_id += 1;
    state.sessions.push(TerminalSession::pending(
        saved_tab_id,
        secondary_page_id.clone(),
        dir.path().to_path_buf(),
        "ssh".into(),
        Some(saved_info.id),
    ));
    state
        .pages
        .entry(secondary_page_id.clone())
        .or_default()
        .tabs
        .push(saved_tab_id);
    assert!(!state.machine_active(&host));

    let discovered = discover_from_link(&link, &machine, &source, &state.wake)
        .unwrap()
        .expect("expected live sessions to be discovered");
    assert_eq!(discovered.sessions.len(), 2);

    let token = Arc::new(());
    state.hosts.entries.insert(host.clone(), source.clone());
    state.hosts.discovery.insert(host.clone(), token.clone());
    state
        .hosts
        .tx
        .send(Update {
            host: host.clone(),
            source: source.clone(),
            id: 0,
            request: Arc::downgrade(&token),
            event: Event::Discovered(discovered),
        })
        .unwrap();
    assert!(state.poll_hosts());

    assert_eq!(state.active_page_id(), local_page);
    assert_eq!(state.focused_id(), Some(local_focus));
    assert!(state.machine_active(&host));

    let reattached = state.session(saved_tab_id).unwrap();
    assert!(reattached.alive());
    assert_eq!(reattached.daemon_id(), Some(saved_info.id));
    assert_eq!(reattached.page_id, secondary_page_id);

    let root_page = state
        .config
        .pages
        .iter()
        .find(|p| p.machine_id == host && p.is_root())
        .expect("root page created for adopted session");
    let adopted = state
        .sessions
        .iter()
        .find(|s| s.daemon_id() == Some(unclaimed_info.id))
        .expect("unclaimed session adopted");
    assert!(adopted.alive());
    assert_eq!(adopted.page_id, root_page.id);
    assert!(state.pages[&root_page.id].tabs.contains(&adopted.id));

    client.shutdown(true).unwrap();
    let _ = handle.join();
}
