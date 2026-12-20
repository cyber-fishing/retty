use super::*;

struct TestServer(std::path::PathBuf);

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Ok(mut c) = retty_daemon::Client::connect(&self.0.join("daemon.sock")) {
            let _ = c.shutdown(true);
        }
    }
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_inbox_only_never_starts_a_shell() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let machine = config::Machine::ssh("构建服务器", "retty-test");
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let host = machine.id.clone();
    let mut page = config::WorkPage::new("构建", &machine);
    page.cwd = base.clone();
    page.init.push("echo initialized > unexpected-init".into());
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    rt.frame(0.0);
    let original = rt.state.focused_id();
    assert!(!rt.state.inbox.watching(&host));
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.3);
    press_button(&mut rt, "drawer-tab-inbox");
    rt.frame(0.5);
    rt.frame(0.5);
    press_button(&mut rt, "inbox-servers");
    rt.frame(0.5);
    press_button(&mut rt, &format!("sync-inbox-{host}"));
    assert!(
        wait(&mut rt, |s| s.inbox.watching(&host)),
        "{:?}",
        rt.state.notice
    );
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    assert!(client.list().unwrap().is_empty());
    assert_eq!(rt.state.focused_id(), original);
    // Simulate a reboot with the app disconnected and no daemon. An
    // independent agent can still queue its files before the next login.
    press_button(&mut rt, &format!("stop-inbox-{host}"));
    assert!(wait(&mut rt, |s| !s.inbox.watching(&host)));
    let old_pid = client.hello().unwrap().pid;
    client.shutdown(false).unwrap();
    assert!(wait(&mut rt, |_| !base.join("daemon.sock").exists()));
    let cmd = format!(
        "cd {} && printf 'build A' > 'build A.txt' && ./daemon send --json -- 'build A.txt'",
        retty_net::share::shell_quote(base.to_str().unwrap())
    );
    let output = std::process::Command::new("ssh")
        .arg("-F")
        .arg(std::env::var_os("RETTY_TEST_SSH_CONFIG").unwrap())
        .args(["-oBatchMode=yes", "retty-test", &cmd])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let sent: Vec<retty_daemon::Transfer> = serde_json::from_slice(&output.stdout).unwrap();
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    assert_ne!(client.hello().unwrap().pid, old_pid);
    assert_eq!(client.outbox().unwrap(), sent);
    // A later non-interactive agent can inspect queued work even if the
    // server has rebooted before the desktop reconnects.
    client.shutdown(false).unwrap();
    assert!(wait(&mut rt, |_| !base.join("daemon.sock").exists()));
    let output = std::process::Command::new(base.join("daemon"))
        .env_remove("RETTY_SOCKET")
        .args(["outbox", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pending: Vec<retty_daemon::Transfer> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(pending, sent);
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    assert!(rt.state.inbox.entries.is_empty());
    rt.frame(0.4);
    press_button(&mut rt, &format!("sync-inbox-{host}"));
    assert!(wait(&mut rt, |s| s.inbox.unread() == 1));
    let got = &rt.state.inbox.entries[0].record;
    assert_eq!(got.file, sent[0]);
    assert_eq!(
        std::fs::read(got.path(&rt.state.inbox.root)).unwrap(),
        b"build A"
    );
    assert!(wait(&mut rt, |_| client.outbox().unwrap().is_empty()));
    assert!(client.list().unwrap().is_empty());
    assert!(!base.join("unexpected-init").exists());
    assert!(rt.find("inbox-panel").is_some());
    press_button(&mut rt, &format!("stop-inbox-{host}"));
    assert!(wait(&mut rt, |s| !s.inbox.watching(&host)));
    assert_eq!(rt.state.focused_id(), original);
    client.shutdown(false).unwrap();
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_inbox_receives_agent_files_and_recovers_offline() {
    let dir = tempfile::tempdir().unwrap();
    use crate::inbox::Phase;
    let mut cfg = local_config();
    let machine = config::Machine::ssh("训练服务器", "retty-test");
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let host = machine.id.clone();
    let mut page = config::WorkPage::new("训练", &machine);
    page.cwd = base.clone();
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let open = || runtime(AppState::open(dir.path().into(), || Ok(None)));
    let mut rt = open();
    rt.frame(0.0);
    assert!(wait(&mut rt, |s| s.focused_session().unwrap().alive()));
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    let name = "训练结果 01.bin";
    let source = base.join(name);
    let bytes: Vec<_> = (0..2_097_177u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&source, &bytes).unwrap();
    // Execute the same short command an agent uses in its remote shell.
    rt.state
        .focused_session()
        .unwrap()
        .send(format!("retty send '{name}' && echo SENT_$((4+5))\r"));
    assert!(
        wait(&mut rt, |s| s.inbox.unread() == 1
            && has_result_line(&screen(s), "SENT_9")),
        "shell: {} notice: {:?}",
        screen(&rt.state),
        rt.state.notice
    );
    let entry = &rt.state.inbox.entries[0];
    assert_eq!(entry.phase, Phase::Received);
    assert_eq!(entry.record.machine, "训练服务器");
    let path = entry.record.path(&rt.state.inbox.root);
    assert!(std::fs::read(&path).unwrap() == bytes);
    assert!(wait(&mut rt, |_| client.outbox().unwrap().is_empty()));

    // The daemon should accept a command after the desktop disappears.
    rt.state.focused_session().unwrap().send(format!(
        "sleep 0.3; printf offline > '{name}'; \"$RETTY_CLI\" send --json '{name}'\r"
    ));
    rt.state.disconnect_host(&host);
    assert!(wait(&mut rt, |_| client.outbox().unwrap().len() == 1));
    assert_eq!(rt.state.inbox.entries.len(), 1);
    rt.state.config.auto_receive = false;
    rt.state.save();
    drop(rt);
    let mut rt = open();
    rt.frame(0.0);
    assert!(wait(&mut rt, |s| s
        .inbox
        .entries
        .iter()
        .any(|e| e.phase == Phase::Waiting)));
    assert_eq!(rt.state.inbox.unread(), 1);
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.2);
    press_button(&mut rt, "drawer-tab-inbox");
    rt.frame(0.2);
    rt.frame(0.2);
    assert!(rt.find("inbox-panel").is_some());
    let id = rt.state.inbox.entries[0].record.file.id;
    assert!(rt.find(&format!("receive-{id}")).is_some());
    press_button(&mut rt, &format!("receive-{id}"));
    assert!(wait(&mut rt, |s| s.inbox.unread() == 2));
    let second = rt.state.inbox.entries[0].record.path(&rt.state.inbox.root);
    assert_ne!(second, path);
    assert_eq!(std::fs::read(&second).unwrap(), b"offline");
    assert!(std::fs::read(&path).unwrap() == bytes);
    assert!(wait(&mut rt, |_| client.outbox().unwrap().is_empty()));
    let copy = dir.path().join("export.bin");
    rt.state.inbox.export(id, second.clone(), copy.clone());
    assert!(wait(&mut rt, |_| std::fs::read(&copy)
        .is_ok_and(|b| b == b"offline")));
    rt.set_viewport((520.0, 360.0), 1.0);
    rt.frame(0.5);
    rt.frame(0.5);
    press_button(&mut rt, &format!("more-file-{id}"));
    rt.frame(0.7);
    rt.frame(1.0);
    let (_, export_y) = rt.find(&format!("export-file-{id}")).unwrap();
    assert!(
        (0.0..360.).contains(&export_y),
        "off-screen export button at {export_y}"
    );
    rt.key(Key::Escape.into());
    rt.frame(1.2);
    assert!(rt.state.inbox.actions.is_none());
    assert!(rt.find("inbox-panel").is_some());
    rt.set_viewport((1280.0, 800.0), 1.0);
    rt.frame(0.4);
    rt.frame(0.4);
    press_button(&mut rt, &format!("more-file-{id}"));
    rt.frame(1.3);
    rt.frame(1.6);
    let button = format!("remove-file-{id}");
    press_button(&mut rt, &button);
    rt.frame(0.3);
    assert!(second.exists());
    assert!(rt.find("remove-prompt").is_some());
    assert!(rt.state.inbox.actions.is_none());
    rt.key(Key::Escape.into());
    rt.frame(0.5);
    assert!(rt.state.inbox.confirm_remove.is_none());
    assert!(second.exists());
    press_button(&mut rt, &format!("more-file-{id}"));
    rt.frame(0.6);
    rt.frame(0.9);
    press_button(&mut rt, &button);
    rt.frame(1.0);
    rt.frame(1.3);
    press_button(&mut rt, "confirm-remove");
    rt.frame(0.4);
    assert!(wait(&mut rt, |s| !s.inbox.removing(id) && !second.exists()));
    assert!(path.exists() && source.exists() && copy.exists());
    press_button(&mut rt, "inbox-read");
    rt.frame(0.3);
    assert_eq!(rt.state.inbox.unread(), 0);
    let marker = rt
        .state
        .inbox
        .root
        .join(rt.state.inbox.entries[0].record.file.id.to_string())
        .join("read");
    assert!(wait(&mut rt, |_| marker.exists()));
    let mut again = inbox::Inbox::new(rt.state.inbox.root.clone(), Default::default());
    assert!(wait(&mut rt, |_| {
        again.poll(false, &mut None);
        !again.loading() && again.entries.len() == 1 && again.unread() == 0
    }));
    rt.state.close_panel();
    rt.state.close_focused();
    assert!(wait(&mut rt, |_| client.list().unwrap().is_empty()));
    client.shutdown(false).unwrap();
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_gui_restores_split_and_does_not_repeat_init() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let machine = config::Machine::ssh("构建", "retty-test");
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let host = machine.id.clone();
    let mut page = config::WorkPage::new("测试", &machine);
    page.cwd = base.clone();
    page.env.insert("TEST_REMOTE".into(), "hello".into());
    page.init.push("export INIT_COUNT=$((INIT_COUNT+1))".into());
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let open = || runtime(AppState::open(dir.path().into(), || Ok(None)));
    let mut rt = open();
    rt.frame(0.0);
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().alive()),
        "{:?}",
        rt.state.focused_session().unwrap().status()
    );
    let primary = rt.state.focused_session().unwrap().daemon_id().unwrap();
    assert!(wait(&mut rt, |s| {
        let Some(key @ crate::latency::Endpoint::Tunnel(_)) = s.status_endpoint() else {
            return false;
        };
        matches!(s.probes.get(&key), Some(crate::latency::Reading::Timed(_)))
    }));
    assert!(rt.find("status-bar").is_none());
    assert!(rt.find(&format!("machine-dot-{host}")).is_some());
    assert!(rt.find("tools-latency").is_none());
    assert!(rt.find("toggle-tools").is_some());
    let control = rt.state.hosts.control(&host).unwrap();
    let child_directory = base.join("nested project");
    std::fs::create_dir_all(&child_directory).unwrap();
    rt.state
        .focused_session()
        .unwrap()
        .send("cd 'nested project' && echo MOVED_$((3+6))\r");
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "MOVED_9")));
    rt.state.open_right();
    assert!(wait(&mut rt, |s| s.focused_session().unwrap().alive()));
    let secondary = rt.state.focused_session().unwrap().daemon_id().unwrap();
    assert_ne!(primary, secondary);
    assert_eq!(rt.state.focused_session().unwrap().cwd, child_directory);
    assert_eq!(rt.state.hosts.control(&host), Some(control.clone()));
    rt.frame(1.0);
    rt.frame(2.0);
    drag_divider(&mut rt, 110.0);
    let ratio = rt.state.active_group().unwrap().sizes.clone();
    assert_ne!(ratio, split::Sizes::default());
    rt.state.focused_session().unwrap().send("export KEEP=41\r");
    rt.state.disconnect_host(&host);
    assert!(wait(&mut rt, |_| !control.exists()));
    rt.state.resume_page();
    assert!(wait(&mut rt, |s| s.sessions.iter().all(|t| t.alive())));
    drop(rt);
    let mut rt = open();
    rt.frame(0.0);
    assert!(wait(&mut rt, |s| s.sessions.iter().all(|t| t.alive())));
    assert_eq!(rt.state.sessions.len(), 2);
    assert_eq!(rt.state.active_group().unwrap().sizes, ratio);
    assert_eq!(
        rt.state.focused_session().unwrap().daemon_id(),
        Some(secondary)
    );
    assert_eq!(
        rt.state
            .session(rt.state.visible_ids()[0])
            .unwrap()
            .daemon_id(),
        Some(primary)
    );
    type_text(
        &mut rt,
        "echo REMOTE_${TEST_REMOTE}_${INIT_COUNT}_$((KEEP+1))",
    );
    rt.key(KeyEvent::from(Key::Enter));
    assert!(
        wait(&mut rt, |s| has_result_line(
            &screen(s),
            "REMOTE_hello_1_42"
        )),
        "{}",
        screen(&rt.state)
    );
    rt.state
        .focused_session()
        .unwrap()
        .send("seq 1 220; echo OUTPUT_$((7+5))\r");
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "OUTPUT_12")));
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: rune::Mods::CMD,
    });
    rt.frame(1.0);
    rt.state.search.as_mut().unwrap().edit = rune::TextEdit::new("REMOTE_hello_1_42");
    rt.state.search_step(true);
    assert!(wait(&mut rt, |s| s
        .focused_session()
        .unwrap()
        .scroll_offset()
        > 0
        && has_result_line(&screen(s), "REMOTE_hello_1_42")));
    rt.state.close_search();
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "OUTPUT_12")));
    // A request alone does not light the badge. Wait for the SSH master to
    // acknowledge both the reverse SOCKS listener and its cancellation.
    let badge = format!("network-{host}");
    assert!(rt.find(&badge).is_none());
    rt.state.toggle_share(&host);
    assert!(wait(&mut rt, |s| s.shared_port(&host).is_some()));
    rt.frame(2.0);
    assert!(rt.find(&badge).is_some());
    assert!(rt.find(&format!("{badge}-share")).is_some());
    assert!(rt.find(&format!("status-{badge}")).is_none());
    assert!(rt.find(&format!("{badge}-forwards")).is_none());
    assert_eq!(
        rt.state.shared_port(&host),
        Some(retty_net::share::default_share_port(&host))
    );
    press_button(&mut rt, &badge);
    rt.frame(2.2);
    rt.frame(2.7);
    assert!(rt.find("tools").is_some());
    press_button(&mut rt, "toggle-share");
    assert!(wait(&mut rt, |s| s.shared_port(&host).is_none()));
    rt.frame(3.0);
    assert!(rt.find(&badge).is_none());
    assert!(rt.find(&format!("status-{badge}")).is_none());
    rt.key(Key::Escape.into());
    rt.frame(3.2);
    assert!(!rt.state.tools_open);
    // A real ssh -W channel must reach the service through the same master
    // even though the remote port is already in use on this loopback host.
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let service = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.read_exact(&mut [0; 5]).unwrap();
        stream.write_all(b"service").unwrap();
    });
    let url = format!("http://127.0.0.1:{port}/notebook?token=hello#sec");
    rt.state.activate_terminal(rt.state.visible_ids()[0]);
    rt.state
        .focused_session()
        .unwrap()
        .send(format!("echo '{url}'\r"));
    assert!(wait(&mut rt, |s| row_of(s, &url).is_some()));
    let row = row_of(&rt.state, &url).unwrap();
    let (x, y) = cell_point(&rt, row, 8);
    rt.pointer_down(x, y);
    rt.frame(4.0);
    assert!(rt.state.forwards.list().is_empty());
    rt.pointer_up(x, y);
    rt.frame(4.1);
    let requests = rt.take_url_requests();
    assert_eq!(requests.len(), 1);
    assert!(rt.find(&format!("{badge}-forwards")).is_some());
    let mapped = rt.state.forwards.list()[0].local_port;
    assert_ne!(mapped, port);
    assert_eq!(
        requests[0],
        format!("http://127.0.0.1:{mapped}/notebook?token=hello#sec")
    );
    let mut stream = TcpStream::connect(("127.0.0.1", mapped)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut buf = [0; 7];
    stream.write_all(b"probe").unwrap();
    stream.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"service");
    service.join().unwrap();

    // Both channels remain identifiable when the sidebar is hidden.
    rt.state.toggle_share(&host);
    assert!(wait(&mut rt, |s| s.shared_port(&host).is_some()));
    rt.update(|s, _| s.sidebar_open = false);
    rt.frame(5.0);
    assert!(rt.find(&badge).is_none());
    assert!(rt.find(&format!("status-{badge}-share")).is_some());
    press_button(&mut rt, &format!("status-{badge}-forwards"));
    rt.frame(5.5);
    assert_eq!(rt.state.tools_machine.as_deref(), Some(host.as_str()));
    rt.state.toggle_tools();
    rt.state.toggle_share(&host);
    assert!(wait(&mut rt, |s| s.shared_port(&host).is_none()));

    // Cancel a tab between remote creation and the next GUI poll.
    let socket = base.join("daemon.sock");
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    rt.state.add_terminal();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while client.list().unwrap().len() != 3 {
        assert!(std::time::Instant::now() < deadline);
        thread::sleep(Duration::from_millis(15));
    }
    rt.state.close_focused();
    assert!(wait(&mut rt, |_| client.list().unwrap().len() == 2));
    // Daemon death can leave an apparently healthy SSH process and socket.
    // One retry must rebuild without a second manual login attempt.
    let old_pid = client.hello().unwrap().pid;
    client.shutdown(true).unwrap();
    assert!(wait(&mut rt, |s| !socket.exists()
        && s.sessions.iter().all(|t| !t.alive())));
    let id = rt.state.focused_id().unwrap();
    rt.state.restart_terminal(id);
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().alive()),
        "{:?}",
        rt.state.focused_session().unwrap().status()
    );
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    assert_ne!(client.hello().unwrap().pid, old_pid);
    for id in rt.state.active_view().tabs {
        rt.state.close_terminal(id);
    }
    assert!(wait(&mut rt, |_| client.list().unwrap().is_empty()));
    client.shutdown(false).unwrap();
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_interrupted_transfer_resumes_without_suspending_terminal_input() {
    use crate::inbox::Phase;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let machine = config::Machine::ssh("实验室", "retty-transfer");
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let host = machine.id.clone();
    // Start a previous compatible build to verify that installing the current
    // binary never displaces its live PTY. The script supplies a same-protocol
    // previous build by default; RETTY_TEST_DAEMON_V4 can select an older wire
    // protocol instead.
    let socket = base.join("daemon.sock");
    let previous = std::env::var_os("RETTY_TEST_DAEMON_PREVIOUS")
        .or_else(|| std::env::var_os("RETTY_TEST_DAEMON_V4"))
        .map(|binary| {
            let child = std::process::Command::new(binary)
                .arg("--socket")
                .arg(&socket)
                .spawn()
                .unwrap();
            let start = std::time::Instant::now();
            let mut old = loop {
                if let Ok(c) = retty_daemon::Client::connect(&socket) {
                    break c;
                }
                assert!(start.elapsed() < Duration::from_secs(5));
                thread::sleep(Duration::from_millis(10));
            };
            let hello = old.hello().unwrap();
            assert!(hello.compatible());
            assert_ne!(hello.build, retty_daemon::build_id());
            let session = old
                .create(retty_daemon::CreateSpec {
                    cwd: Some(base.clone()),
                    shell: Some("/bin/sh".into()),
                    size: retty_daemon::Size { rows: 24, cols: 80 },
                    args: Vec::new(),
                    env: Vec::new(),
                })
                .unwrap();
            (child, session.id, hello.protocol, session.pid)
        });
    let mut page = config::WorkPage::new("下载", &machine);
    page.cwd = base.clone();
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let open = || runtime(AppState::open(dir.path().into(), || Ok(None)));
    let mut rt = open();
    rt.frame(0.0);
    assert!(wait(&mut rt, |s| s.focused_session().unwrap().alive()));
    let shell = rt.state.focused_session().unwrap().daemon_id().unwrap();
    let name = "checkpoint.bin";
    let source = base.join(name);
    {
        let mut file = File::create(&source).unwrap();
        // Keep a full transfer in flight even with SSH compression. All-zero
        // blocks would exercise the compressor rather than link scheduling.
        let mut random = File::open("/dev/urandom").unwrap();
        let mut block = vec![0; 1024 * 1024];
        for _ in 0..64 {
            random.read_exact(&mut block).unwrap();
            file.write_all(&block).unwrap();
        }
    }
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    if let Some((old, id, protocol, pid)) = &previous {
        let current = client.hello().unwrap();
        if (7..=retty_daemon::PROTOCOL_VERSION).contains(protocol) {
            assert_ne!(current.pid, old.id(), "upgrade only the public core");
            assert_eq!(current.build, retty_daemon::build_id());
            // Verify the parser itself upgraded, even while the previous shell lives.
            let mut current_holder = [
                socket.with_added_extension("h"),
                socket.with_added_extension("i"),
            ]
            .into_iter()
            .find_map(|path| {
                let mut holder = retty_daemon::Client::connect(&path).ok()?;
                (holder.hello().ok()?.build == current.build).then_some(holder)
            })
            .expect("current PTY holder");
            assert!(current_holder.list().unwrap().iter().any(|s| s.id == shell));
            assert_eq!(
                client.shutdown(false).unwrap_err().kind(),
                std::io::ErrorKind::ResourceBusy
            );
            assert_eq!(client.hello().unwrap().sessions, 2);
        } else {
            assert_eq!(current.pid, old.id(), "defer legacy upgrades");
        }
        assert!(
            client
                .list()
                .unwrap()
                .iter()
                .any(|s| s.id == *id && s.pid == *pid && s.status == retty_daemon::Status::Running)
        );
        client.close(*id).unwrap();
    }
    let item =
        retty_daemon::Client::send_file(&socket, name.into(), &mut File::open(&source).unwrap())
            .unwrap();
    let partial = rt
        .state
        .inbox
        .root
        .join(item.id.to_string())
        .join("partial");
    let control = rt.state.hosts.control(&host).unwrap();
    assert!(wait(&mut rt, |_| partial
        .metadata()
        .is_ok_and(|m| m.len() > 0)));
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.3);
    press_button(&mut rt, "drawer-tab-inbox");
    rt.frame(0.5);
    rt.frame(0.5);
    assert!(wait(
        &mut rt,
        |s| matches!(s.inbox.entries[0].phase, Phase::Receiving(n) if n > 0)
    ));
    let pause = format!("pause-{}", item.id);
    rt.frame(0.5);
    press_button(&mut rt, &pause);
    rt.frame(0.5);
    assert!(matches!(rt.state.inbox.entries[0].phase, Phase::Paused(_)));
    assert_eq!(client.outbox().unwrap(), std::slice::from_ref(&item));
    let offset = partial.metadata().unwrap().len();
    press_button(&mut rt, &format!("receive-{}", item.id));
    assert!(wait(&mut rt, |_| partial
        .metadata()
        .is_ok_and(|m| m.len() > offset)));
    press_button(&mut rt, "close-panel");
    rt.frame(0.5);
    // The optional slow-link fixture holds the file in flight long enough
    // to sample several sequential interactive requests on the same master.
    let count = if std::env::var("RETTY_TEST_SLOW_LINK").as_deref() == Ok("1") {
        30
    } else {
        1
    };
    let pacing_before = rt
        .state
        .focused_session()
        .unwrap()
        .daemon()
        .and_then(|session| session.pacing_snapshot());
    let mut samples = vec![];
    for i in 0..count {
        let started = std::time::Instant::now();
        rt.state
            .focused_session()
            .unwrap()
            .send(format!("echo LIVE_$(({i}+46))\r"));
        let expected = format!("LIVE_{}", i + 46);
        assert!(wait(&mut rt, |s| has_result_line(&screen(s), &expected)));
        samples.push(started.elapsed());
    }
    samples.sort();
    let latency = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
    let p99 = samples[(samples.len() * 99).div_ceil(100) - 1];
    let max = samples.last().unwrap();
    let pacing_after = rt
        .state
        .focused_session()
        .unwrap()
        .daemon()
        .and_then(|session| session.pacing_snapshot());
    rt.state.disconnect_host(&host);
    assert!(wait(&mut rt, |_| !control.exists()));
    let part = partial.metadata().unwrap();
    assert!(part.len() > 0 && part.len() < item.bytes);
    assert_eq!(client.outbox().unwrap(), std::slice::from_ref(&item));
    assert_eq!(rt.state.inbox.entries[0].phase, Phase::Offline);
    eprintln!(
        "64 MiB download: shell round trip n={count}, p50={latency:?}, p95={p95:?}, p99={p99:?}, max={max:?}, disconnected after {} bytes",
        part.len()
    );
    if let (Some(before), Some(after)) = (pacing_before, pacing_after) {
        // With the default loopback proxy each request crosses two 30 ms delays.
        // Enqueue time alone would be near zero and cannot measure the link.
        if count > 1
            && [
                "RETTY_TEST_DELAY_MS",
                "RETTY_TEST_UPLOAD_DELAY_MS",
                "RETTY_TEST_DOWNLOAD_DELAY_MS",
                "RETTY_TEST_JITTER_MS",
            ]
            .iter()
            .all(|k| std::env::var_os(k).is_none())
        {
            assert!(
                after
                    .input_ack
                    .p50
                    .is_some_and(|d| d >= Duration::from_millis(55))
            );
        }
        let ms = |value: Option<Duration>| {
            value.map_or_else(
                || "n/a".into(),
                |d| format!("{:.1}ms", d.as_secs_f64() * 1000.0),
            )
        };
        eprintln!(
            "pacing: first={}, input_ack p50/p95/p99={}/{}/{}, input_to_frame={}/{}/{}, frame_interval={}/{}/{}, interval={:?}",
            ms(after.first_frame),
            ms(after.input_ack.p50),
            ms(after.input_ack.p95),
            ms(after.input_ack.p99),
            ms(after.input_to_frame.p50),
            ms(after.input_to_frame.p95),
            ms(after.input_to_frame.p99),
            ms(after.frame_interval.p50),
            ms(after.frame_interval.p95),
            ms(after.frame_interval.p99),
            after.interval,
        );
        eprintln!(
            "pacing load: frames={}, payload={} B, coalesced={} (peak {}), downstream_wait={:?} (peak {:?}), handling={:?}",
            after.frames - before.frames,
            after.payload_bytes - before.payload_bytes,
            after.coalesced_frames - before.coalesced_frames,
            after.peak_coalesced,
            after.downstream_wait.saturating_sub(before.downstream_wait),
            after.peak_downstream_wait,
            after.handling.saturating_sub(before.handling),
        );
    }
    drop(rt);

    let mut rt = open();
    rt.frame(0.0);
    // Hashing 64 MiB with an unoptimized build may exceed the normal
    // five-second UI timeout. Fail on a stalled download or a real error.
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let mut last_change = std::time::Instant::now();
    let mut previous_bytes = 0;
    while rt.state.inbox.unread() == 0 {
        // A closed drawer needs no per-frame progress. Let this headless
        // harness sleep between samples, as the native event loop would.
        let interval = rt
            .next_wake()
            .unwrap_or(Duration::from_millis(250))
            .clamp(Duration::from_millis(100), Duration::from_millis(250));
        thread::sleep(interval);
        rt.frame(interval.as_secs_f64());
        let phase = &rt.state.inbox.entries[0].phase;
        if let Phase::Receiving(n) = phase
            && *n > previous_bytes
        {
            previous_bytes = *n;
            last_change = std::time::Instant::now();
        }
        assert!(
            !matches!(phase, Phase::Failed(_))
                && last_change.elapsed() < Duration::from_secs(20)
                && std::time::Instant::now() < deadline,
            "transfer status: {phase:?} / {:?}",
            rt.state.notice
        );
    }
    let received = &rt.state.inbox.entries[0].record;
    assert_eq!(received.file, item);
    assert_eq!(rt.state.focused_session().unwrap().daemon_id(), Some(shell));
    let local = received.path(&rt.state.inbox.root);
    assert_eq!(
        local.metadata().unwrap().ino(),
        part.ino(),
        "continue the same partial file"
    );
    assert!(!partial.exists());
    let mut data = File::open(&local).unwrap();
    let mut block = vec![0; 1024 * 1024];
    let mut original = File::open(&source).unwrap();
    let mut check = vec![0; block.len()];
    for _ in 0..64 {
        data.read_exact(&mut block).unwrap();
        original.read_exact(&mut check).unwrap();
        assert!(block == check);
    }
    assert_eq!(data.read(&mut block).unwrap(), 0);
    assert!(wait(&mut rt, |_| client.outbox().unwrap().is_empty()));
    assert_eq!(source.metadata().unwrap().len(), item.bytes);
    rt.state.close_focused();
    if previous
        .as_ref()
        .is_some_and(|(_, _, protocol, _)| *protocol < 7)
    {
        // Legacy daemons cannot inspect foreground jobs. The user must
        // explicitly confirm before we can close even an idle shell.
        assert!(wait(&mut rt, |s| s.closing.is_some()));
        assert!(client.list().unwrap().iter().any(|s| s.id == shell));
        rt.frame(0.6);
        rt.frame(1.);
        press_button(&mut rt, "confirm-remove");
    }
    assert!(wait(&mut rt, |_| client.list().unwrap().is_empty()));
    if let Some((mut old, _, protocol, _)) = previous {
        // With the last shell gone, a deferred upgrade can now proceed.
        let machine = rt.state.config.machine(&host).unwrap().clone();
        let old_pid = client.hello().unwrap().pid;
        drop(rt);
        let upgraded = crate::deploy::Connection::connect(&machine, |_| {}).unwrap();
        let mut current = upgraded.link.client().unwrap();
        let hello = current.hello().unwrap();
        if (7..=retty_daemon::PROTOCOL_VERSION).contains(&protocol) {
            assert_eq!(hello.pid, old_pid);
        } else {
            assert_ne!(hello.pid, old_pid);
        }
        assert_eq!(hello.build, retty_daemon::build_id());
        assert_eq!(hello.protocol, retty_daemon::PROTOCOL_VERSION);
        current.shutdown(false).unwrap();
        assert!(old.wait().unwrap().success());
    } else {
        client.shutdown(false).unwrap();
    }
}

/// The direct branch must wait for an authenticated master, not merely the
/// launch of an SSH process. A refused reverse listener must not kill the PTY.
#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_plain_forward_refusal_retry_and_cancel_preserve_the_shell() {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
    };
    let ssh_config = std::env::var("RETTY_TEST_SSH_CONFIG").unwrap();
    let mut machine = config::Machine::ssh("interactive", "retty-test");
    machine.remote_daemon = false;
    machine.share_network = true;
    let id = machine.id.clone();
    let port = machine.network_share().unwrap().remote_port;
    let control = machine.control_path();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::process::Command::new("ssh")
                .args(["-F", "/dev/null", "-S"])
                .arg(&self.0)
                .args(["-O", "exit", "localhost"])
                .output();
        }
    }
    let _cleanup = Cleanup(control);
    let busy = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let mut target = machine.target();
    let terminal::TerminalTarget::Ssh { extra_args, .. } = &mut target else {
        panic!()
    };
    assert!(extra_args.is_empty());
    extra_args.extend(["-F".to_owned(), ssh_config, "-oBatchMode=yes".into()]);
    let mut config = local_config();
    let page = config::WorkPage::new("plain", &machine);
    config.active_page_id = page.id.clone();
    config.upsert_machine(machine);
    config.pages.push(page.clone());
    let mut state = AppState::with_config(config);
    let session = terminal::TerminalSession::spawn(
        1,
        page.id.clone(),
        page.cwd,
        target,
        &[],
        &["printf 'RETTY_SSH_READY\\n'".into()],
        state.wake.clone(),
    )
    .unwrap();
    state.sessions.push(session);
    let view = state.pages.entry(page.id).or_default();
    view.tabs.push(1);
    view.active = Some(1);
    let mut rt = runtime(state);
    rt.frame(0.);
    assert!(rt.state.shared_port(&id).is_none());
    assert!(
        wait(&mut rt, |s| !s.config.machine(&id).unwrap().share_network),
        "{:?} {:?}",
        rt.state.notice,
        screen(&rt.state)
    );
    assert!(rt.state.shared_port(&id).is_none());
    assert!(rt.find(&format!("network-{id}")).is_none());
    assert!(rt.state.focused_session().unwrap().alive());
    assert!(rt.state.notice.is_some());
    // The master can accept forwarding requests before sshd has handed the PTY to
    // the login command. Wait for authenticated output before sending shell input.
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "RETTY_SSH_READY")),
        "no login marker: {:?}",
        screen(&rt.state)
    );
    rt.state
        .focused_session()
        .unwrap()
        .send("RETTY_VERIFY=$((4*3)); printf '\\nBEFORE_%s\\n' \"$RETTY_VERIFY\"\r");
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "BEFORE_12")),
        "no result before retry: {:?}",
        screen(&rt.state)
    );
    drop(busy);
    rt.state.toggle_share(&id);
    assert!(
        rt.state.notice.is_none(),
        "the previous refusal is resolved by retry"
    );
    assert!(
        wait(&mut rt, |s| s.shared_port(&id) == Some(port)),
        "{:?}",
        rt.state.notice
    );
    rt.frame(2.);
    assert!(rt.find(&format!("network-{id}")).is_some());
    // Negotiate SOCKS5 locally, without contacting any destination.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(&[5, 1, 0]).unwrap();
    let mut response = [0; 2];
    stream.read_exact(&mut response).unwrap();
    assert_eq!(response, [5, 0]);
    drop(stream);
    rt.state.toggle_share(&id);
    assert!(wait(&mut rt, |s| s.shared_port(&id).is_none()));
    assert!(wait(&mut rt, |_| TcpStream::connect(("127.0.0.1", port))
        .is_err()));
    rt.state
        .focused_session()
        .unwrap()
        .send("printf '\\nSTILL_%s\\n' \"$RETTY_VERIFY\"\r");
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "STILL_12")),
        "shell after cancel: {:?}, {:?}",
        rt.state.focused_session().unwrap().status(),
        screen(&rt.state)
    );
    rt.state.close_focused();
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_desktop_sends_pastes_and_never_retargets_a_file() {
    use crate::inbox::Delivery;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let machine = config::Machine::ssh("Build", "retty-test");
    let host = machine.id.clone();
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base);
    cfg.upsert_machine(machine);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    rt.frame(0.0);
    let local_id = rt.state.focused_id().unwrap();
    press_button(&mut rt, "connect-machine");
    rt.frame(0.45);
    rt.frame(0.85);
    press_button(&mut rt, "switch-item-0");
    assert!(wait(&mut rt, |s| s
        .focused_session()
        .is_some_and(|t| t.hosted_remote && t.alive())));
    let id = rt.state.focused_id().unwrap();
    rt.frame(2.);
    assert!(rt.find(&format!("machine-{host}")).is_some());
    assert!(rt.state.config.active_page().is_root());
    assert!(
        rt.find(&format!("page-{}", rt.state.active_page_id()))
            .is_none()
    );

    let png = include_bytes!("../../assets/tray-18.png");
    let image = rune::ClipboardImage::from_png(png.to_vec()).unwrap();
    rt.paste_content(rune::ClipboardContent::new("wrong").with_image(image));
    assert!(
        wait(&mut rt, |s| screen(s).contains("clipboard.png")),
        "{:?} {:?}",
        rt.state.notice,
        screen(&rt.state)
    );
    assert!(!screen(&rt.state).contains("wrong"));
    let screen_text = screen(&rt.state);
    let path = screen_text
        .split_whitespace()
        .find(|s| s.ends_with("clipboard.png"))
        .unwrap();
    assert_eq!(std::fs::read(path).unwrap(), png);
    rt.key(KeyEvent {
        key: Key::Text("c".into()),
        mods: rune::Mods::CTRL,
    });

    let source = dir.path().join("模型 1 'quoted'.txt");
    std::fs::write(&source, b"verified bytes").unwrap();
    rt.paste_content(rune::ClipboardContent::new("").with_files([source.clone()]));
    rt.frame(2.3); // Dispatch the queued Rune clipboard event before switching.
    assert!(rt.state.is_uploading(id));
    rt.state.connect_machine("local");
    assert_eq!(rt.state.focused_id(), Some(local_id));
    assert!(wait(&mut rt, |s| !s.paste_core.is_uploading_any()));
    assert!(!screen(&rt.state).contains(".retty/cache"));
    assert!(!rt.state.session(id).unwrap().contents().contains("quoted"));

    rt.state.open_inbox();
    rt.frame(3.);
    rt.frame(3.5);
    press_button(&mut rt, "inbox-servers");
    rt.frame(4.);
    rt.frame(4.5);
    let send = format!("send-to-{host}");
    press_button(&mut rt, &send);
    rt.frame(4.7);
    rt.resolve_file_dialog_files(None).unwrap();
    rt.frame(5.);
    assert!(rt.state.inbox.sent.is_empty());
    press_button(&mut rt, &send);
    rt.frame(5.3);
    rt.resolve_file_dialog_files(Some(vec![source.clone()]))
        .unwrap();
    assert!(
        wait(&mut rt, |s| s
            .inbox
            .sent
            .iter()
            .any(|r| matches!(r.status, Delivery::Sent(_)))),
        "{:?}",
        rt.state.notice
    );
    let receipt = &rt.state.inbox.sent[0];
    let Delivery::Sent(remote) = &receipt.status else {
        panic!()
    };
    assert_eq!(std::fs::read(remote).unwrap(), b"verified bytes");
    assert_eq!(rt.state.focused_id(), Some(local_id));
    let file = dir.path().join("inbox/sent.json");
    assert!(wait(&mut rt, |_| file.is_file()));
    assert!(
        !std::fs::read_to_string(file)
            .unwrap()
            .contains(source.to_str().unwrap())
    );
    press_button(&mut rt, "inbox-servers");
    rt.frame(6.);
    rt.frame(6.5);
    press_button(&mut rt, &send);
    rt.frame(6.7);
    assert!(rt.file_dialog_multiple());
    rt.state.disconnect_host(&host);
    rt.resolve_file_dialog_files(Some(vec![source])).unwrap();
    rt.frame(7.);
    assert_eq!(rt.state.inbox.sent.len(), 1);
    assert!(rt.state.notice.as_ref().is_some_and(|t| t.warning));
    drop(rt);
    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    assert!(wait(&mut rt, |s| !s.inbox.loading()));
    assert_eq!(rt.state.inbox.sent.len(), 1);
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_lost_core_rejoins_original_shell_and_never_replays_init() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let machine = config::Machine::ssh("recovery", "retty-test");
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let mut page = config::WorkPage::new("test", &machine);
    page.cwd = base.clone();
    page.init
        .push("echo started >> start-count; export RUN_ID=73".into());
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    rt.frame(0.);
    assert!(wait(&mut rt, |_| base.join("start-count").exists()));
    let socket = base.join("daemon.sock");
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    let original = client.list().unwrap()[0].clone();
    client.retire().unwrap();
    assert!(wait(&mut rt, |s| !s.focused_session().unwrap().alive()));
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().alive()),
        "{:?}",
        rt.state.focused_session().unwrap().status()
    );
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    assert_eq!(client.list().unwrap()[0].pid, original.pid);
    let tab = rt.state.focused_session().unwrap();
    assert_eq!(tab.daemon_id(), Some(original.id));
    tab.send("echo restored_$RUN_ID\r");
    assert!(wait(&mut rt, |s| has_result_line(
        &screen(s),
        "restored_73"
    )));
    client.shutdown(true).unwrap();
    assert!(wait(&mut rt, |s| matches!(
        s.focused_session().unwrap().status(),
        terminal::SessionStatus::Missing
    )));
    assert_eq!(
        std::fs::read_to_string(base.join("start-count")).unwrap(),
        "started\n"
    );
    let mut client = retty_daemon::Client::connect(&socket).unwrap();
    assert!(client.list().unwrap().is_empty());
    client.shutdown(false).unwrap();
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_network_changes_reattach_each_shell_once_without_replaying_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let machine = config::Machine::ssh("network-recovery", "retty-test");
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let host = machine.id.clone();
    let mut page = config::WorkPage::new("network-recovery", &machine);
    page.cwd = base.clone();
    page.init.push(
        "echo started >> init-count; export INIT_COUNT=$((INIT_COUNT+1)); export KEEP=41".into(),
    );
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    rt.frame(0.);
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().alive()),
        "{:?}",
        rt.state.focused_session().unwrap().status()
    );
    rt.state.open_right();
    assert!(wait(&mut rt, |s| s.sessions.iter().all(|t| t.alive())));
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    let infos = client.list().unwrap();
    let original: Vec<_> = rt
        .state
        .active_view()
        .tabs
        .into_iter()
        .map(|id| {
            let session = rt.state.session(id).unwrap();
            let daemon_id = session.daemon_id().unwrap();
            let pid = infos.iter().find(|info| info.id == daemon_id).unwrap().pid;
            (id, daemon_id, pid)
        })
        .collect();
    assert_eq!(original.len(), 2);
    rt.state
        .focused_session()
        .unwrap()
        .send("seq 1 100; echo BEFORE_$((7+5))\r");
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "BEFORE_12")));
    let focused = rt.state.focused_id().unwrap();
    rt.state.session_mut(focused).unwrap().scroll_by(12);
    let saved_scroll = rt.state.focused_session().unwrap().scroll_offset();
    assert!(saved_scroll > 0);
    let split = rt.state.active_group().unwrap().clone();

    for cycle in 0..2 {
        let control = rt.state.hosts.control(&host).unwrap();
        let output = std::process::Command::new("ssh")
            .args(["-F", "/dev/null", "-S"])
            .arg(control)
            .args(["-O", "exit", "localhost"])
            .output()
            .unwrap();
        assert!(output.status.success());
        rt.state.network_changed();
        assert!(wait(&mut rt, |s| s.sessions.iter().any(|t| !t.alive())));
        // Neither keystrokes nor commands are queued while an attachment is
        // lost or being replaced. Nothing may replay them after reconnect.
        for (id, _, _) in &original {
            rt.state
                .session(*id)
                .unwrap()
                .send(format!("echo MUST_NOT_REPLAY_{cycle}\r"));
        }
        assert!(
            wait(&mut rt, |s| s.sessions.iter().all(|t| t.alive())),
            "cycle {cycle}: {:?}",
            rt.state.focused_session().unwrap().status()
        );
        for (id, session, pid) in &original {
            let current = rt.state.session(*id).unwrap();
            assert_eq!(current.daemon_id(), Some(*session));
            let current_pid = client
                .list()
                .unwrap()
                .into_iter()
                .find(|info| info.id == *session)
                .unwrap()
                .pid;
            assert_eq!(current_pid, *pid);
            assert!(!current.contents().contains("MUST_NOT_REPLAY"));
        }
        assert_eq!(rt.state.active_group(), Some(&split));
    }
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().scroll_offset()
            == saved_scroll),
        "scroll was not restored: {}",
        screen(&rt.state)
    );
    // BEFORE_12 is at the live prompt, below the restored viewport. Returning
    // to the bottom must reveal it without sending another newline to the PTY.
    rt.state.session_mut(focused).unwrap().scroll_to(0);
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "BEFORE_12")));
    assert!(!screen(&rt.state).contains("MUST_NOT_REPLAY"));
    type_text(&mut rt, "echo RESTORED_${INIT_COUNT}_$((KEEP+1))");
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| has_result_line(
        &screen(s),
        "RESTORED_1_42"
    )));
    assert_eq!(
        std::fs::read_to_string(base.join("init-count"))
            .unwrap()
            .lines()
            .count(),
        2,
        "one initialization for each original PTY"
    );

    rt.state.disconnect_host(&host);
    rt.state.network_changed();
    rt.frame(20.);
    rt.frame(20.2);
    assert!(
        rt.state
            .sessions
            .iter()
            .all(|s| matches!(s.status(), terminal::SessionStatus::Dormant))
    );
    rt.state.resume_page();
    assert!(wait(&mut rt, |s| s.sessions.iter().all(|t| t.alive())));
    for id in rt.state.active_view().tabs {
        rt.state.close_terminal(id);
    }
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    assert!(wait(&mut rt, |_| client.list().unwrap().is_empty()));
    client.shutdown(false).unwrap();
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_terminal_negotiation_preserves_newlines_and_palette() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    cfg.appearance.theme = crate::appearance::Theme::Light;
    let machine = config::Machine::ssh("测试终端", "retty-test");
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let mut page = config::WorkPage::new("终端", &machine);
    page.cwd = base.clone();
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();
    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    rt.frame(0.0);
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().alive()),
        "{:?}",
        rt.state.focused_session().unwrap().status()
    );
    std::fs::write(
        base.join("probe.sh"),
        r#"
set -e
trap 'printf "\033[?2004l\033[<u"; stty sane' EXIT
stty raw -echo
printf '\033[?2004h\033[>7u\033[?u\033]11;?\007'
check() {
    expected=$(printf "$1")
    actual=$(dd bs=1 count="${#expected}" 2>/dev/null)
    if [ "$actual" != "$expected" ]; then
        printf "%s" "$actual" | od -An -tx1
        exit 1
    fi
}
check '\033[?1u'
check '\033]11;rgb:fcfc/fcfc/ffff\033\\'
printf '\r\nTUI_READY\r\n'
check '\033[13;2u'
check '\r'
check '\033[200~one\ntwo\033[201~'
# Measure the UTF-8 payload in bytes for dd even under a multibyte locale.
export LC_ALL=C
check '\033[200~第一段\n第二段\033[201~'
check 'z'
printf '\r\nTUI_ACCEPTED\r\n'
"#,
    )
    .unwrap();
    rt.state.focused_session().unwrap().send("sh probe.sh\r");
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "TUI_READY")),
        "{}",
        screen(&rt.state)
    );
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: rune::Mods::SHIFT,
    });
    rt.key(KeyEvent::from(Key::Enter));
    assert!(
        rt.state
            .focused_session()
            .unwrap()
            .screen()
            .bracketed_paste()
    );
    rt.paste("one\ntwo");
    rt.frame(0.1);
    let before = rt.state.focused_session().unwrap().input_version();
    rt.ime(rune::Ime::Preedit("听写初稿".repeat(64), None, Vec::new()));
    rt.frame(0.1);
    assert!(rt.presented("preedit-caret-0").is_some());
    assert_eq!(rt.state.focused_session().unwrap().input_version(), before);
    rt.ime(rune::Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(rune::Ime::Commit("第一段\r\n第二段".into()));
    rt.frame(0.1);
    // The next key must follow the bracketed commit without any extra Return.
    rt.key(KeyEvent::from(Key::Text("z".into())));
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "TUI_ACCEPTED")),
        "{}",
        screen(&rt.state)
    );
    super::sessions::verify_command_history(&mut rt);
    super::input::verify_inline_status_cursor(&mut rt);
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_multi_route_failover_and_seamless_live_switch() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    // Primary route points to a closed loopback port so parallel probing skips it immediately.
    let ssh_cfg =
        std::fs::read_to_string(std::env::var_os("RETTY_TEST_SSH_CONFIG").unwrap()).unwrap();
    let sshd_port: u16 = ssh_cfg
        .lines()
        .find_map(|line| line.trim().strip_prefix("Port ")?.trim().parse().ok())
        .unwrap();
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut machine = config::Machine::ssh("多路由节点", "127.0.0.1");
    machine.port = Some(closed_port);
    let mut ts_route = config::Route::new("Tailscale", "retty-test");
    ts_route.port = Some(sshd_port);
    let mut lan_route = config::Route::new("内网直连", "retty-test");
    lan_route.port = Some(sshd_port);
    let ts_id = ts_route.id.clone();
    let lan_id = lan_route.id.clone();
    machine.routes = vec![ts_route, lan_route];
    machine.route_policy = config::RoutePolicy::Priority;
    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let host = machine.id.clone();
    let mut page = config::WorkPage::new("工作区", &machine);
    page.cwd = base.clone();
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();

    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    rt.frame(0.0);
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().alive()),
        "failover connect failed: {:?}",
        rt.state.focused_session().unwrap().status()
    );
    assert_eq!(
        rt.state.hosts.route_id(&host).as_deref(),
        Some(ts_id.as_str())
    );
    assert_eq!(
        rt.state.hosts.route_label(&host).as_deref(),
        Some("Tailscale")
    );

    let daemon_id = rt.state.focused_session().unwrap().daemon_id().unwrap();
    rt.state
        .focused_session()
        .unwrap()
        .send("export ROUTE_KEEP=99 && echo READY_$ROUTE_KEEP\r");
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "READY_99")));

    // Enable network sharing before switching routes to verify reverse-SOCKS handoff.
    rt.state.toggle_share(&host);
    assert!(wait(&mut rt, |s| s.shared_port(&host).is_some()));
    let expected_share_port = rt.state.shared_port(&host);

    // Open tools drawer and trigger Make-Before-Break live route switch to "内网直连".
    rt.state.tools_machine = Some(host.clone());
    rt.state.tools_open = true;
    rt.frame(0.5);
    rt.frame(0.8);
    assert!(rt.find(&format!("route-active-{ts_id}")).is_some());
    assert!(rt.find(&format!("route-switch-{lan_id}")).is_some());
    press_button(&mut rt, &format!("route-switch-{lan_id}"));
    assert!(
        wait(&mut rt, |s| {
            s.hosts.route_id(&host).as_deref() == Some(lan_id.as_str())
                && s.hosts.switching_route(&host).is_none()
        }),
        "route switch did not complete: route={:?} notice={:?}",
        rt.state.hosts.route_id(&host),
        rt.state.notice
    );
    assert_eq!(
        rt.state.hosts.route_label(&host).as_deref(),
        Some("内网直连")
    );
    assert!(rt.state.focused_session().unwrap().alive());
    assert_eq!(
        rt.state.focused_session().unwrap().daemon_id(),
        Some(daemon_id)
    );
    assert_eq!(rt.state.shared_port(&host), expected_share_port);

    // The exact same remote shell survived the tunnel swap with all state intact.
    rt.state
        .focused_session()
        .unwrap()
        .send("echo AFTER_SWITCH_$ROUTE_KEEP\r");
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "AFTER_SWITCH_99")),
        "{}",
        screen(&rt.state)
    );

    // Status bar shows the active route label alongside the machine name.
    rt.frame(1.2);
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains("内网直连")))
    );

    rt.state.toggle_share(&host);
    assert!(wait(&mut rt, |s| s.shared_port(&host).is_none()));
    let id = rt.state.focused_id().unwrap();
    rt.state.close_terminal(id);
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    assert!(wait(&mut rt, |_| client.list().unwrap().is_empty()));
    client.shutdown(false).unwrap();
}

#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_blind_relay_failover_and_seamless_switch() {
    use retty_net::relay::{AgentConfig, RelayAgent, RelayServer, generate_token};

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    let ssh_cfg =
        std::fs::read_to_string(std::env::var_os("RETTY_TEST_SSH_CONFIG").unwrap()).unwrap();
    let sshd_port: u16 = ssh_cfg
        .lines()
        .find_map(|line| line.trim().strip_prefix("Port ")?.trim().parse().ok())
        .unwrap();
    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();

    // Start blind public relay + outbound agent bridging to the isolated OpenSSH server.
    let token = generate_token();
    let relay_server = RelayServer::start("127.0.0.1:0", token.clone()).unwrap();
    let relay_addr = relay_server.local_addr().to_string();
    let mut relay_agent = RelayAgent::start(AgentConfig::new(
        relay_addr.clone(),
        "office-gpu".into(),
        token.clone(),
        format!("127.0.0.1:{sshd_port}"),
    ))
    .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !relay_agent.is_connected() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(relay_agent.is_connected());

    // Machine: unreachable primary -> backup 1 (blind public relay) -> backup 2 (direct SSH).
    let mut machine = config::Machine::ssh("镜面节点", "127.0.0.1");
    machine.port = Some(closed_port);
    let mut relay_route =
        config::Route::relay("镜面中继", "retty-test", &relay_addr, "office-gpu", &token);
    relay_route.port = Some(sshd_port);
    let mut direct_route = config::Route::new("直连", "retty-test");
    direct_route.port = Some(sshd_port);
    let relay_id = relay_route.id.clone();
    let direct_id = direct_route.id.clone();
    machine.routes = vec![relay_route, direct_route];
    machine.route_policy = config::RoutePolicy::Priority;

    let base = crate::deploy::test_install_dir(&machine).unwrap();
    let _guard = TestServer(base.clone());
    let host = machine.id.clone();
    let mut page = config::WorkPage::new("工作区", &machine);
    page.cwd = base.clone();
    cfg.active_page_id = page.id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    cfg.save(&dir.path().join("config.json")).unwrap();

    let mut rt = runtime(AppState::open(dir.path().into(), || Ok(None)));
    rt.frame(0.0);
    assert!(
        wait(&mut rt, |s| s.focused_session().unwrap().alive()),
        "blind relay failover failed: {:?}",
        rt.state.focused_session().unwrap().status()
    );
    assert_eq!(
        rt.state.hosts.route_id(&host).as_deref(),
        Some(relay_id.as_str())
    );
    assert_eq!(
        rt.state.hosts.route_label(&host).as_deref(),
        Some("镜面中继")
    );

    let daemon_id = rt.state.focused_session().unwrap().daemon_id().unwrap();
    rt.state
        .focused_session()
        .unwrap()
        .send("export MIRROR_VAL=777 && echo RELAY_OK_$MIRROR_VAL\r");
    assert!(
        wait(&mut rt, |s| has_result_line(&screen(s), "RELAY_OK_777")),
        "screen after relay send: {:?} status={:?}",
        screen(&rt.state),
        rt.state.focused_session().unwrap().status()
    );

    // Make-Before-Break live switch: Blind Public Relay -> Direct SSH.
    rt.state.switch_route(&host, &direct_id);
    assert!(
        wait(&mut rt, |s| {
            s.hosts.route_id(&host).as_deref() == Some(direct_id.as_str())
                && s.hosts.switching_route(&host).is_none()
        }),
        "relay->direct switch failed: {:?}",
        rt.state.notice
    );
    assert_eq!(
        rt.state.focused_session().unwrap().daemon_id(),
        Some(daemon_id)
    );
    rt.state
        .focused_session()
        .unwrap()
        .send("echo DIRECT_STILL_$MIRROR_VAL\r");
    assert!(wait(&mut rt, |s| has_result_line(
        &screen(s),
        "DIRECT_STILL_777"
    )));

    // Make-Before-Break live switch back: Direct SSH -> Blind Public Relay.
    rt.state.switch_route(&host, &relay_id);
    assert!(
        wait(&mut rt, |s| {
            s.hosts.route_id(&host).as_deref() == Some(relay_id.as_str())
                && s.hosts.switching_route(&host).is_none()
        }),
        "direct->relay switch failed: {:?}",
        rt.state.notice
    );
    assert_eq!(
        rt.state.focused_session().unwrap().daemon_id(),
        Some(daemon_id)
    );
    rt.state
        .focused_session()
        .unwrap()
        .send("echo RELAY_AGAIN_$MIRROR_VAL\r");
    assert!(wait(&mut rt, |s| has_result_line(
        &screen(s),
        "RELAY_AGAIN_777"
    )));

    let id = rt.state.focused_id().unwrap();
    rt.state.close_terminal(id);
    let mut client = retty_daemon::Client::connect(&base.join("daemon.sock")).unwrap();
    assert!(wait(&mut rt, |_| client.list().unwrap().is_empty()));
    client.shutdown(false).unwrap();
    relay_agent.stop();
}

/// #35 isolated loopback SSH + mock helper integration test:
/// Verifies `probe -> stage over ControlMaster -> visible hosted terminal -> post-exit
/// staged status --json verification -> UI state refresh` without claiming real kernel BPF.
#[test]
#[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
fn loopback_ssh_net_helper_probe_stage_and_status_refresh() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let mock_dir = tmp.path().join("helpers");
    let marker = tmp.path().join("mock-installed.marker");
    std::fs::create_dir_all(&mock_dir).unwrap();

    let arch = match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        _ => "x86_64",
    };
    let expected_build = crate::deploy::expected_helper_build_id();
    let expected_version = crate::deploy::expected_helper_version_line();

    let mut machine = config::Machine::ssh("helper-box", "retty-test");
    machine.share_network = true;
    machine.network_share_mode = crate::core::network_mode::NetworkShareMode::Auto;
    let base = crate::deploy::test_install_dir(&machine).unwrap();

    let conn = crate::deploy::Connection::connect(&machine, |_| {}).unwrap();

    // 0. Stage the REAL compiled `retty-net-helper` ELF binary over loopback SSH so
    //    `--version` format and cross-crate build fingerprint are verified end-to-end.
    if let Some(real_bin) = std::env::var_os("RETTY_TEST_REAL_HELPER_BIN") {
        let real_dir = tmp.path().join("real-helpers");
        std::fs::create_dir_all(&real_dir).unwrap();
        let staged_payload = real_dir.join(format!("retty-net-helper-linux-{arch}"));
        std::fs::copy(&real_bin, &staged_payload).unwrap();
        // SAFETY: loopback SSH tests run sequentially (`--test-threads=1`).
        unsafe {
            std::env::set_var("RETTY_HELPER_DIR", &real_dir);
        }
        let (real_staged, _) = conn.stage_remote_helper().unwrap();
        assert_eq!(real_staged, base.join("net-helper"));
        // Repeat staging with identical binary hits the digest fast-path.
        let (real_staged_again, _) = conn.stage_remote_helper().unwrap();
        assert_eq!(real_staged_again, base.join("net-helper"));
        // Remove so the subsequent mock-helper probe starts from clean absent state.
        let _ = std::fs::remove_file(&real_staged);
    }

    let mock_bin = mock_dir.join(format!("retty-net-helper-linux-{arch}"));
    // Mock helper script: supports `--version` (real format), `install` (writes marker),
    // and `status --json`. Real kernel BPF is tested separately by `scripts/test-net-helper-privileged.sh`.
    let script = format!(
        r#"#!/bin/sh
set -eu
case "${{1:-}}" in
    --version)
        printf '%s\n' '{expected_version}'
        ;;
    install)
        printf 'installed\n' > '{}'
        ;;
    status)
        if test -f '{}'; then
            printf '{{"version":"{}","build":"{expected_build}","installed":true,"installed_mode":"0755","socket_path":"/run/retty-net-helper/helper.sock","helper_running":true,"ebpf_ready":true,"ipv6_ready":true,"running_version":"{}","running_build":"{expected_build}","cgroup_root":"/sys/fs/cgroup/retty.slice"}}\n'
        else
            printf '{{"version":"{}","build":"{expected_build}","installed":false,"installed_mode":null,"socket_path":"/run/retty-net-helper/helper.sock","helper_running":false,"ebpf_ready":false,"ipv6_ready":false,"running_version":null,"running_build":null,"cgroup_root":"/sys/fs/cgroup/retty.slice"}}\n'
        fi
        ;;
    *)
        exit 1
        ;;
esac
"#,
        marker.display(),
        marker.display(),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_VERSION"),
    );
    std::fs::write(&mock_bin, script).unwrap();
    std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    // SAFETY: loopback SSH tests run sequentially (`--test-threads=1`).
    unsafe {
        std::env::set_var("RETTY_HELPER_DIR", &mock_dir);
    }

    // 1. The loopback account shares the host's /usr/local and /run. The
    // initial probe can see a system helper even with an empty staging path.
    assert!(!base.join("net-helper").exists());
    assert!(!conn.probe_remote_helper(None).unwrap().staged_exists);
    let (staged, _is_root) = conn.stage_remote_helper().unwrap();
    assert_eq!(staged, base.join("net-helper"));
    assert!(staged.is_file());
    let mode = std::fs::metadata(&staged).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);

    // 2. Staged, but not installed or running.
    let p0 = conn.probe_remote_helper(None).unwrap();
    assert!(p0.staged_exists);
    assert!(!p0.installed);
    assert!(!p0.helper_running);
    assert!(!p0.ebpf_ready);

    // 3. Execute staged helper `install` via daemon CreateSpec (argv, not typed stdin)
    //    and confirm post-install `status --json` reports matching running build!
    let mut client = conn.link.client().unwrap();
    let sess = client
        .create(retty_daemon::CreateSpec {
            shell: Some(staged.clone()),
            args: vec!["install".into()],
            size: retty_daemon::Size { rows: 24, cols: 80 },
            ..Default::default()
        })
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let exit_status = loop {
        if let Some(info) = client.list().unwrap().into_iter().find(|s| s.id == sess.id)
            && info.status != retty_daemon::Status::Running
        {
            break info.status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "install command timed out"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let p1 = conn.probe_remote_helper(Some(&staged)).unwrap();
    assert!(p1.installed);
    assert!(
        p1.helper_running,
        "p1={p1:?} marker_exists={} exit_status={exit_status:?}",
        marker.exists()
    );
    assert!(p1.ebpf_ready);
    assert!(p1.ipv6_ready);
    assert_eq!(p1.running_build.as_deref(), Some(expected_build));

    let _ = client.close(sess.id);
    let _ = client.shutdown(true);
    unsafe {
        std::env::remove_var("RETTY_HELPER_DIR");
    }
}
