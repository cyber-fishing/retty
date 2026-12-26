//! End-to-end acceptance scenario against the built daemon binary (see README).
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use retty_daemon::{
    AttachOptions, Attachment, Client, CreateSpec, Frame, PROTOCOL_VERSION, SessionId, Size, Status,
};
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc;
use std::thread::sleep;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Exercise the shipped binary, optionally through a cross-architecture runner.
fn daemon_command() -> Command {
    let binary = std::env::var_os("RETTY_TEST_DAEMON_BIN")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_retty-daemon").into());
    let mut command = if let Some(runner) = std::env::var_os("RETTY_TEST_RUNNER") {
        let mut command = Command::new(runner);
        command.arg(binary);
        command
    } else {
        Command::new(binary)
    };
    // Keep tests hermetic when `cargo test` itself runs inside a Retty terminal.
    for key in [
        "RETTY_SOCKET",
        "RETTY_SESSION_ID",
        "RETTY_PREFS",
        "RETTY_SKILL",
        "RETTY_CLI",
        "RETTY_CAPABILITIES",
        "RETTY_AGENT_INTEGRATION",
        "TERM_PROGRAM",
        "TERM_PROGRAM_VERSION",
    ] {
        command.env_remove(key);
    }
    command
}

struct Daemon {
    child: Child,
    socket: PathBuf,
    _dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Self {
        Self::start_in(tempfile::tempdir().unwrap())
    }

    /// Starts a daemon on `dir/run/daemon.sock`, e.g. again after a previous one stopped.
    fn start_in(dir: tempfile::TempDir) -> Self {
        let socket = dir.path().join("run/daemon.sock");
        let child = daemon_command()
            .arg("--socket")
            .arg(&socket)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while Client::connect(&socket).is_err() {
            assert!(Instant::now() < deadline, "daemon did not start");
            sleep(Duration::from_millis(20));
        }
        Daemon {
            child,
            socket,
            _dir: dir,
        }
    }

    fn client(&self) -> Client {
        Client::connect(&self.socket).unwrap()
    }

    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "daemon did not exit");
            sleep(Duration::from_millis(20));
        }
    }

    /// Waits for the process to exit and hands back its directory for a restart.
    fn into_dir(mut self) -> tempfile::TempDir {
        self.wait_exit();
        let dir = tempfile::tempdir().unwrap();
        std::mem::replace(&mut self._dir, dir)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct PrivateHolder {
    child: Child,
    socket: PathBuf,
}

impl PrivateHolder {
    fn start(public: &Path, slot: usize) -> Self {
        let suffix = char::from(b"hijklmnopqrstuvwxyz"[slot]);
        let socket = public.with_added_extension(suffix.to_string());
        let child = daemon_command()
            .arg("--pty-holder")
            .arg(public)
            .arg(slot.to_string())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while Client::connect(&socket).is_err() {
            assert!(Instant::now() < deadline, "private holder did not start");
            sleep(Duration::from_millis(20));
        }
        Self { child, socket }
    }

    fn client(&self) -> Client {
        Client::connect(&self.socket).unwrap()
    }

    fn wait_exit(&mut self) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "private holder failed: {status}");
                return;
            }
            assert!(
                Instant::now() < deadline,
                "idle private holder did not exit"
            );
            sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for PrivateHolder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spec(cwd: &Path) -> CreateSpec {
    CreateSpec {
        cwd: Some(cwd.to_owned()),
        size: Size { rows: 24, cols: 80 },
        shell: Some("/bin/sh".into()),
        args: Vec::new(),
        env: vec![
            ("PS1".into(), "$ ".into()),
            ("ENV".into(), "/dev/null".into()),
        ],
    }
}

fn text(frame: &Frame) -> String {
    frame.screen().unwrap().contents()
}

/// Moves blocking `recv` calls to a thread so the test can apply timeouts.
fn frames(mut attachment: Attachment) -> mpsc::Receiver<io::Result<Frame>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        loop {
            let frame = attachment.recv();
            let end = frame.is_err();
            if tx.send(frame).is_err() || end {
                break;
            }
        }
    });
    rx
}

fn next(rx: &mpsc::Receiver<io::Result<Frame>>) -> io::Result<Frame> {
    rx.recv_timeout(TIMEOUT)
        .expect("timed out waiting for a frame")
}

fn wait_frame(
    rx: &mpsc::Receiver<io::Result<Frame>>,
    what: &str,
    done: impl Fn(&Frame) -> bool,
) -> Frame {
    let deadline = Instant::now() + TIMEOUT;
    let mut last = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Ok(frame)) if done(&frame) => return frame,
            Ok(Ok(frame)) => last = text(&frame),
            Ok(Err(error)) => panic!("stream ended while waiting for {what}: {error}\n{last}"),
            Err(_) => panic!("timed out waiting for {what}; last screen:\n{last}"),
        }
    }
}

fn has_shell_prompt(frame: &Frame) -> bool {
    frame
        .screen()
        .is_ok_and(|s| s.contents().contains('$') && s.cursor_position().1 >= 2)
}

fn wait_snapshot(client: &mut Client, id: SessionId, needle: &str) -> Frame {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let frame = client.snapshot(id, 0).unwrap();
        if text(&frame).contains(needle) {
            return frame;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {needle}; screen:\n{}",
            text(&frame)
        );
        sleep(Duration::from_millis(50));
    }
}

fn alive(pid: u32) -> bool {
    kill(Pid::from_raw(pid as i32), None).is_ok()
}

#[test]
fn reconnect_resize_exit_and_close() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(daemon.socket.parent().unwrap()), 0o700);
    assert_eq!(mode(&daemon.socket), 0o600);

    // A second daemon on the same socket refuses to start and leaves the first one alone.
    let second = daemon_command()
        .arg("--socket")
        .arg(&daemon.socket)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("another daemon"));

    // Client A starts a shell, leaves state and delayed output behind, then disconnects entirely.
    let (id, pid) = {
        let mut a = daemon.client();
        let info = a.create(spec(cwd.path())).unwrap();
        assert_eq!(info.status, Status::Running);
        let attachment = Client::attach(&daemon.socket, info.id).unwrap();
        assert_eq!(attachment.id(), info.id);
        a.input(info.id, b"X=41\r(sleep 1; echo DELAYED_$((20+1)))&\r")
            .unwrap();
        drop(attachment);
        (info.id, info.pid)
    };
    sleep(Duration::from_millis(1500));

    // Client B finds the same shell, including the output produced while nobody was attached.
    let mut b = daemon.client();
    let list = b.list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(
        (list[0].id, list[0].pid, &list[0].status),
        (id, pid, &Status::Running)
    );
    wait_snapshot(&mut b, id, "DELAYED_21");
    let rx = frames(Client::attach(&daemon.socket, id).unwrap());
    let first = next(&rx).unwrap();
    assert!(
        text(&first).contains("DELAYED_21"),
        "first frame:\n{}",
        text(&first)
    );
    b.input(id, b"echo R_$((X+1))\r").unwrap();
    wait_frame(&rx, "R_42", |f| text(f).contains("R_42"));

    // Resizing reaches both the PTY and the parsed screen.
    let size = Size {
        rows: 33,
        cols: 101,
    };
    b.resize(id, size).unwrap();
    b.input(id, b"stty size\r").unwrap();
    let frame = wait_frame(&rx, "stty size", |f| text(f).contains("33 101"));
    assert_eq!(frame.session.size, size);
    assert_eq!(
        b.resize(id, Size { rows: 1, cols: 5 }).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );

    // Exiting one shell ends its stream with a final frame and leaves other sessions working.
    let other = b.create(spec(cwd.path())).unwrap();
    b.input(id, b"exit 7\r").unwrap();
    let last = wait_frame(&rx, "exit status", |f| f.session.status != Status::Running);
    assert_eq!(
        last.session.status,
        Status::Exited {
            code: 7,
            signal: None
        }
    );
    assert_eq!(next(&rx).unwrap_err().kind(), ErrorKind::UnexpectedEof);
    assert!(!alive(pid), "exited shell should be reaped");
    let info = b.list().unwrap().into_iter().find(|s| s.id == id).unwrap();
    assert_eq!(
        info.status,
        Status::Exited {
            code: 7,
            signal: None
        }
    );
    assert!(text(&b.snapshot(id, 0).unwrap()).contains("exit 7"));
    assert_eq!(
        b.input(id, b"true\r").unwrap_err().kind(),
        ErrorKind::BrokenPipe
    );
    b.input(other.id, b"echo S2_$((1+1))\r").unwrap();
    wait_snapshot(&mut b, other.id, "S2_2");

    // Close ends the remaining shell and its subscribers; unknown ids report a lost session.
    let other_rx = frames(Client::attach(&daemon.socket, other.id).unwrap());
    next(&other_rx).unwrap();
    b.close(id).unwrap();
    b.close(other.id).unwrap();
    assert!(b.list().unwrap().is_empty());
    loop {
        match next(&other_rx) {
            Ok(_) => continue,
            Err(error) => break assert_eq!(error.kind(), ErrorKind::UnexpectedEof),
        }
    }
    let deadline = Instant::now() + TIMEOUT;
    while alive(other.pid) {
        assert!(Instant::now() < deadline, "closed shell still running");
        sleep(Duration::from_millis(50));
    }
    assert_eq!(
        Client::attach(&daemon.socket, id).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(b.snapshot(id, 0).unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(b.close(id).unwrap_err().kind(), ErrorKind::NotFound);
}

#[test]
fn sighup_is_ignored_and_sigterm_cleans_up() {
    let mut daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let info = daemon.client().create(spec(cwd.path())).unwrap();
    let pid = Pid::from_raw(daemon.child.id() as i32);

    kill(pid, Signal::SIGHUP).unwrap();
    sleep(Duration::from_millis(200));
    assert_eq!(daemon.client().list().unwrap().len(), 1);

    kill(pid, Signal::SIGTERM).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = daemon.child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "daemon ignored SIGTERM");
        sleep(Duration::from_millis(20));
    };
    assert!(status.success());
    assert!(!daemon.socket.exists());
    while alive(info.pid) {
        assert!(Instant::now() < deadline, "session outlived the daemon");
        sleep(Duration::from_millis(50));
    }
}

#[test]
fn stale_socket_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("daemon.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    let mut child = daemon_command()
        .arg("--socket")
        .arg(&socket)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let result = loop {
        match Client::connect(&socket).and_then(|mut c| c.list()) {
            Ok(list) => break Ok(list),
            Err(_) if Instant::now() < deadline => sleep(Duration::from_millis(20)),
            Err(error) => break Err(error),
        }
    };
    let mode = std::fs::metadata(&socket).map(|m| m.permissions().mode() & 0o777);
    let _ = child.kill();
    let _ = child.wait();
    assert!(result.unwrap().is_empty());
    assert_eq!(mode.unwrap(), 0o600);
}

#[test]
fn slow_attachment_does_not_block_the_session() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let id = client.create(spec(cwd.path())).unwrap().id;
    // Subscribe but do not read while the shell floods the PTY.
    let stalled = Client::attach(&daemon.socket, id).unwrap();
    client
        .input(id, b"yes | head -n 200000; echo FLOOD_$((2+3))\r")
        .unwrap();
    let started = Instant::now();
    wait_snapshot(&mut client, id, "FLOOD_5");
    assert!(started.elapsed() < TIMEOUT);
    // Frames were coalesced instead of queued, so the reader catches up to the final screen quickly.
    let rx = frames(stalled);
    wait_frame(&rx, "latest frame", |f| text(f).contains("FLOOD_5"));
    client.close(id).unwrap();
}

fn wait_dead(pid: u32, what: &str) {
    let deadline = Instant::now() + TIMEOUT;
    while alive(pid) {
        assert!(Instant::now() < deadline, "{what}");
        sleep(Duration::from_millis(50));
    }
}

#[test]
fn hello_and_shutdown() {
    let mut daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let hello = client.hello().unwrap();
    assert_eq!(hello.protocol, PROTOCOL_VERSION);
    assert_eq!(hello.build, retty_daemon::build_id());
    assert_eq!(hello.pid, daemon.child.id());
    assert_eq!(hello.sessions, 0);

    // A running shell blocks a polite shutdown; an exited one does not.
    let info = client.create(spec(cwd.path())).unwrap();
    assert_eq!(client.hello().unwrap().sessions, 1);
    let busy = client.shutdown(false).unwrap_err();
    assert_eq!(busy.kind(), ErrorKind::ResourceBusy, "{busy}");
    assert!(daemon.child.try_wait().unwrap().is_none());
    client.input(info.id, b"exit 0\r").unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while client.list().unwrap()[0].status == Status::Running {
        assert!(Instant::now() < deadline, "shell did not exit");
        sleep(Duration::from_millis(20));
    }
    client.shutdown(false).unwrap();
    assert!(daemon.wait_exit().success());
    assert!(!daemon.socket.exists());

    // Forced shutdown ends running shells.
    let mut daemon = Daemon::start_in(daemon.into_dir());
    let mut client = daemon.client();
    let info = client.create(spec(cwd.path())).unwrap();
    let rx = frames(Client::attach(&daemon.socket, info.id).unwrap());
    next(&rx).unwrap();
    client.shutdown(true).unwrap();
    assert!(daemon.wait_exit().success());
    assert!(!daemon.socket.exists());
    wait_dead(info.pid, "forced shutdown left the shell running");
    loop {
        match next(&rx) {
            Ok(_) => continue,
            Err(error) => break assert_eq!(error.kind(), ErrorKind::UnexpectedEof),
        }
    }

    // Sessions do not survive a daemon restart: the list is empty and old ids are lost.
    let daemon = Daemon::start_in(daemon.into_dir());
    let mut client = daemon.client();
    assert!(client.list().unwrap().is_empty());
    assert_eq!(
        Client::attach(&daemon.socket, info.id).unwrap_err().kind(),
        ErrorKind::NotFound
    );
}

/// Frames that arrive within `window`, after discarding whatever is already queued.
fn count_frames(rx: &mpsc::Receiver<io::Result<Frame>>, window: Duration) -> usize {
    while rx.try_recv().is_ok() {}
    let end = Instant::now() + window;
    let mut count = 0;
    while let Ok(frame) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        frame.unwrap();
        count += 1;
    }
    count
}

#[test]
fn attach_interval_throttles_frames() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let id = client.create(spec(cwd.path())).unwrap().id;
    client.input(id, b"yes\r").unwrap();
    let slow = AttachOptions {
        min_interval: Duration::from_millis(500),
    };
    let attachment = Client::attach_with(&daemon.socket, id, slow).unwrap();
    let control = attachment.shutdown_handle().unwrap();
    let rx = frames(attachment);
    next(&rx).unwrap();
    let throttled = count_frames(&rx, Duration::from_secs(2));
    assert!(
        (2..=5).contains(&throttled),
        "{throttled} frames in 2 s at 500 ms"
    );

    // The interval can change without re-attaching; values below 16 ms are clamped.
    control.set_interval(Duration::ZERO).unwrap();
    let fast = count_frames(&rx, Duration::from_secs(1));
    assert!(fast >= 10, "only {fast} frames in 1 s at 16 ms");
    control.set_interval(Duration::from_millis(500)).unwrap();
    sleep(Duration::from_millis(100));
    let slow_again = count_frames(&rx, Duration::from_secs(2));
    assert!(slow_again <= 5, "{slow_again} frames in 2 s after slowing");

    client.close(id).unwrap();
}

#[test]
fn cwd_clipboard_and_bell_reach_frames() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let info = client.create(spec(cwd.path())).unwrap();
    let id = info.id;
    let canonical = |p: &Path| p.canonicalize().unwrap();
    let expected = canonical(cwd.path());

    // Without OSC 7 the directory comes from the shell process, refreshed on `list`.
    let process = retty_daemon::process_cwd(info.pid).expect("process cwd");
    assert_eq!(canonical(&process), expected);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let frame = client.snapshot(id, 0).unwrap();
        if has_shell_prompt(&frame) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for shell prompt; screen:\n{}",
            text(&frame)
        );
        sleep(Duration::from_millis(50));
    }
    let listed = client.list().unwrap().remove(0).cwd.expect("listed cwd");
    assert_eq!(canonical(&listed), expected);
    client.input(id, b"cd /\r").unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while client.list().unwrap()[0].cwd.as_deref() != Some(Path::new("/")) {
        assert!(Instant::now() < deadline, "cd / not reflected in list");
        sleep(Duration::from_millis(50));
    }

    let rx = frames(Client::attach(&daemon.socket, id).unwrap());
    let first = next(&rx).unwrap();
    assert_eq!(first.cwd, None);
    assert_eq!(first.session.cwd.as_deref(), Some(Path::new("/")));
    assert_eq!((first.clipboard.clone(), first.bell), (None, 0));

    client
        .input(id, b"printf '\\033]7;file://host/tmp/a%%20b\\007'\r")
        .unwrap();
    let frame = wait_frame(&rx, "OSC 7", |f| f.cwd.is_some());
    assert_eq!(frame.cwd.as_deref(), Some(Path::new("/tmp/a b")));
    assert_eq!(frame.session.cwd, frame.cwd);
    assert_eq!(
        client.list().unwrap()[0].cwd.as_deref(),
        Some(Path::new("/tmp/a b"))
    );

    client
        .input(id, b"printf '\\033]52;c;aGVsbG8gd29ybGQ=\\007'\r")
        .unwrap();
    let frame = wait_frame(&rx, "OSC 52", |f| f.clipboard.is_some());
    assert_eq!(frame.clipboard, Some((1, "hello world".into())));

    client
        .input(id, b"printf '\\a\\a\\a'; echo BELL_$((1+2))\r")
        .unwrap();
    let frame = wait_frame(&rx, "bells", |f| text(f).contains("BELL_3"));
    assert_eq!(frame.bell, 3);
    assert_eq!(frame.clipboard, Some((1, "hello world".into())));
    client.close(id).unwrap();
}

#[test]
fn history_preserves_order_across_overlapping_last_page_and_clears() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let mut launch = spec(daemon._dir.path());
    launch.size = Size { rows: 7, cols: 30 };
    launch.args = vec![
        "-c".into(),
        "i=0; while [ $i -lt 33 ]; do echo row-$i; i=$((i+1)); done; printf '中文ok'; sleep 20"
            .into(),
    ];
    let id = client.create(launch).unwrap().id;
    let frame = wait_snapshot(&mut client, id, "中文ok");
    assert_eq!(frame.history_rows, 27);
    let lines = client.history(id, None).unwrap();
    assert_eq!(lines.len(), 34);
    for (i, line) in lines.iter().enumerate().take(33) {
        assert_eq!(line, &format!("row-{i}"));
    }
    assert_eq!(
        client.history(id, Some(((29, 2), (31, 2)))).unwrap(),
        ["w-29", "row-30", "row"]
    );
    assert_eq!(
        client.history(id, Some(((33, 2), (33, 4)))).unwrap(),
        ["文o"]
    );
    assert_eq!(
        client
            .history(id, Some(((100, 0), (200, 0))))
            .unwrap()
            .len(),
        0
    );
    client.clear_history(id).unwrap();
    assert_eq!(client.snapshot(id, 0).unwrap().history_rows, 0);
    assert_eq!(client.history(id, None).unwrap().len(), 7);
    client.close(id).unwrap();
}

#[test]
fn agent_cli_queues_offline_then_resumes_binary_delivery_after_restart() {
    use sha2::{Digest, Sha256};
    let daemon = Daemon::start();
    let mut events = Client::subscribe_files(&daemon.socket).unwrap();
    assert!(events.recv().unwrap().is_empty());
    let files = tempfile::tempdir().unwrap();
    let source = files.path().join("云端 报告.tar");
    let body: Vec<_> = (0..530_017u32).map(|n| (n % 256) as u8).collect();
    std::fs::write(&source, &body).unwrap();
    let output = daemon_command()
        .env("RETTY_SOCKET", &daemon.socket)
        .args(["send", "--json"])
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let items: Vec<retty_daemon::Transfer> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(events.recv().unwrap(), items);
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.name, "云端 报告.tar");
    assert_eq!(item.sha256, format!("{:x}", Sha256::digest(&body)));
    std::fs::write(&source, b"changed").unwrap();
    let mut bad = item.clone();
    bad.sha256 = "0".repeat(64);
    assert!(daemon.client().received(&bad).is_err());
    assert!(Client::fetch_file(&daemon.socket, item, item.bytes + 1, |_| Ok(())).is_err());
    let mut got = Vec::new();
    let interrupted = Client::fetch_file(&daemon.socket, item, 0, |chunk| {
        got.extend_from_slice(chunk);
        Err(io::ErrorKind::Interrupted.into())
    });
    assert!(interrupted.is_err() && !got.is_empty() && got.len() < body.len());
    daemon.client().shutdown(false).unwrap();
    let daemon = Daemon::start_in(daemon.into_dir());
    assert_eq!(daemon.client().outbox().unwrap(), items);
    Client::fetch_file(&daemon.socket, item, got.len() as u64, |chunk| {
        got.extend_from_slice(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(got.len(), body.len());
    assert!(got == body);
    daemon.client().received(item).unwrap();
    assert!(daemon.client().outbox().unwrap().is_empty());
    assert_eq!(std::fs::read(&source).unwrap(), b"changed");
}

#[test]
fn file_cli_handles_multiple_sources_cancellation_and_invalid_inputs() {
    let daemon = Daemon::start();
    let cli = || {
        let mut command = daemon_command();
        command.arg("--socket").arg(&daemon.socket);
        command
    };
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("-name");
    let b = dir.path().join("b.bin");
    let link = dir.path().join("link");
    std::fs::write(&a, []).unwrap();
    std::fs::write(&b, [0, 1, 255]).unwrap();
    std::os::unix::fs::symlink(&b, &link).unwrap();
    for bad in [
        &link,
        &dir.path().to_path_buf(),
        &dir.path().join("missing"),
    ] {
        let result = cli()
            .args(["send", "--json"])
            .arg(&b)
            .arg(bad)
            .output()
            .unwrap();
        assert!(!result.status.success());
        let queued: Vec<retty_daemon::Transfer> = serde_json::from_slice(&result.stdout).unwrap();
        assert!(queued.is_empty());
        assert!(!result.stderr.is_empty());
    }
    assert!(
        daemon.client().outbox().unwrap().is_empty(),
        "batch preflight"
    );
    assert!(
        cli()
            .current_dir(dir.path())
            .args(["send", "--", "-name", "b.bin"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let output = cli().args(["outbox", "--json"]).output().unwrap();
    let items: Vec<retty_daemon::Transfer> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(items.len(), 2);
    let empty = items.iter().find(|i| i.name == "-name").unwrap();
    assert_eq!(empty.bytes, 0);
    assert!(
        cli()
            .arg("cancel")
            .arg(empty.id.to_string())
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(daemon.client().outbox().unwrap().len(), 1);
    assert!(a.exists() && b.exists());
}

#[test]
fn vim_alternate_screen_resize_paste_and_shell_restore() {
    if !Command::new("vim")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("Vim is unavailable, skipping the optional full-screen integration check");
        return;
    }
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let cwd = daemon._dir.path();
    let mut launch = spec(cwd);
    launch
        .env
        .push(("HOME".into(), cwd.to_string_lossy().into_owned()));
    let id = client.create(launch).unwrap().id;
    let rx = frames(Client::attach(&daemon.socket, id).unwrap());
    wait_frame(&rx, "shell prompt", has_shell_prompt);
    client.input(id, b"echo SHELL_$((6+3))\r").unwrap();
    wait_frame(&rx, "original shell", |f| text(f).contains("SHELL_9"));
    client
        .input(
            id,
            b"vim -Nu NONE -n -i NONE -X --noplugin -c 'set encoding=utf-8 showmode laststatus=2 statusline=%f' result.txt\r",
        )
        .unwrap();
    let vim = wait_frame(&rx, "full-screen Vim", |f| {
        f.alternate_screen && text(f).contains('~')
    });
    let screen = vim.screen().unwrap();
    assert!(screen.alternate_screen());
    assert_eq!(screen.application_cursor(), vim.application_cursor);
    assert_eq!(screen.bracketed_paste(), vim.bracketed_paste);
    assert!(!screen.contents().contains("SHELL_9"));
    let size = Size { rows: 31, cols: 95 };
    client.resize(id, size).unwrap();
    wait_frame(&rx, "Vim resize", |f| {
        f.session.size == size && f.alternate_screen
    });
    client.input(id, b"i").unwrap();
    let insert = wait_frame(&rx, "insert mode", |f| text(f).contains("INSERT"));
    if insert.bracketed_paste {
        client
            .input(id, "\x1b[200~hello\n中文 123\x1b[201~".as_bytes())
            .unwrap();
    } else {
        client.input(id, "hello\r中文 123".as_bytes()).unwrap();
    }
    wait_frame(&rx, "multilingual input", |f| text(f).contains("中文 123"));
    client.input(id, b"\x1b:wq\r").unwrap();
    wait_frame(&rx, "restore main screen", |f| {
        !f.alternate_screen && text(f).contains("SHELL_9")
    });
    assert_eq!(
        std::fs::read_to_string(cwd.join("result.txt")).unwrap(),
        "hello\n中文 123\n"
    );
    client.input(id, b"echo RETURN_$((7+1))\r").unwrap();
    wait_frame(&rx, "input after Vim", |f| text(f).contains("RETURN_8"));
    client.close(id).unwrap();
}

#[test]
fn clipboard_cache_and_agent_inbox_have_separate_lifetimes() {
    use std::process::Stdio;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("原始.txt");
    std::fs::write(&file, b"rich clipboard\0test").unwrap();
    let run = |args: &[&str]| {
        daemon_command()
            .env("HOME", tmp.path())
            .args(args)
            .stdin(Stdio::from(std::fs::File::open(&file).unwrap()))
            .output()
            .unwrap()
    };
    let bad = run(&["cache", "put", "--name", "../escape"]);
    assert!(!bad.status.success());
    assert!(!tmp.path().join("escape").exists());
    let mut paths = Vec::<PathBuf>::new();
    for _ in 0..2 {
        let out = run(&["cache", "put", "--json", "--name", "clipboard.png"]);
        assert!(out.status.success(), "{:?}", out.stderr);
        let path: PathBuf = serde_json::from_slice(&out.stdout).unwrap();
        assert!(path.starts_with(tmp.path().join(".retty/cache")));
        assert_eq!(std::fs::read(&path).unwrap(), b"rich clipboard\0test");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        paths.push(path);
    }
    assert_ne!(paths[0], paths[1]);
    let empty = run(&["inbox", "--json"]);
    assert!(empty.status.success());
    assert_eq!(String::from_utf8_lossy(&empty.stdout).trim(), "[]");
    let received = run(&["cache", "put", "--json", "--inbox", "--name", "桌面 1.txt"]);
    assert!(received.status.success());
    let target: PathBuf = serde_json::from_slice(&received.stdout).unwrap();
    let rows: Vec<serde_json::Value> =
        serde_json::from_slice(&run(&["inbox", "--json"]).stdout).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], target.to_str().unwrap());
    assert!(target.starts_with(tmp.path().join(".retty/inbox")));
    assert_eq!(std::fs::read(target).unwrap(), b"rich clipboard\0test");
    assert!(!run(&["inbox", "--invalid"]).status.success());
}

#[cfg(target_os = "linux")]
#[test]
fn idle_shells_close_without_confirmation_but_exec_still_requires_it() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let mut ids = Vec::new();
    for _ in 0..8 {
        let id = client.create(spec(cwd.path())).unwrap().id;
        client.input(id, b"echo ready_$((20+22))\r").unwrap();
        ids.push(id);
    }
    for &id in &ids {
        wait_snapshot(&mut client, id, "ready_42");
        assert!(!client.busy(id).unwrap(), "idle shell {id}");
    }
    let id = ids[0];
    client.input(id, b"exec sleep 30\r").unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while !client.busy(id).unwrap() {
        assert!(Instant::now() < deadline, "exec replaced the shell");
        sleep(Duration::from_millis(20));
    }
    for id in ids {
        client.close(id).unwrap();
    }
}

#[test]
fn holder_survives_crash_and_upgrade_without_replaying_commands() {
    let mut daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let original = client.create(spec(cwd.path())).unwrap();
    let id = original.id;
    client
        .input(id, b"export RETTY_TEST=42; echo ready_$RETTY_TEST\r")
        .unwrap();
    wait_snapshot(&mut client, id, "ready_42");
    assert!(!client.busy(id).unwrap());
    daemon.child.kill().unwrap();
    let daemon = Daemon::start_in(daemon.into_dir());
    let mut client = daemon.client();
    assert_eq!(client.list().unwrap()[0].pid, original.pid);
    wait_snapshot(&mut client, id, "ready_42");
    client.retire().unwrap();
    let mut daemon = Daemon::start_in(daemon.into_dir());
    let mut client = daemon.client();
    assert_eq!(client.list().unwrap()[0].pid, original.pid);
    client
        .input(id, b"echo recovered_$RETTY_TEST; sleep 10\r")
        .unwrap();
    wait_snapshot(&mut client, id, "recovered_42");
    let deadline = Instant::now() + TIMEOUT;
    while !client.busy(id).unwrap() {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(20));
    }
    client.shutdown(true).unwrap();
    daemon.wait_exit();
    wait_dead(original.pid, "explicit shutdown did not end holder session");
}

#[test]
fn previous_holder_reclaims_after_last_close_without_touching_current() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_owned();
    let public = cwd.join("run/daemon.sock");
    // A populated sibling beside an empty current holder models a previous
    // build. The public core must route new Creates only to the current one.
    let mut current_holder = PrivateHolder::start(&public, 0);
    let mut old_holder = PrivateHolder::start(&public, 1);
    let mut old_client = old_holder.client();
    let original = old_client.create(spec(&cwd)).unwrap();
    old_client
        .input(original.id, b"export RETTY_TEST=42; echo old_$RETTY_TEST\r")
        .unwrap();
    wait_snapshot(&mut old_client, original.id, "old_42");
    drop(old_client);

    let mut daemon = Daemon::start_in(dir);
    let mut client = daemon.client();
    let recovered = client.list().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(
        (recovered[0].id, recovered[0].pid),
        (original.id, original.pid)
    );
    let current = client.create(spec(&cwd)).unwrap();
    assert_ne!(current.id, original.id);
    client
        .resize(original.id, Size { rows: 28, cols: 90 })
        .unwrap();
    client
        .input(original.id, b"echo restored_$RETTY_TEST\r")
        .unwrap();
    wait_snapshot(&mut client, original.id, "restored_42");
    assert!(
        client
            .history(original.id, None)
            .unwrap()
            .iter()
            .any(|line| line.contains("old_42"))
    );

    // Rediscovery preserves both generations and their exact shell identities.
    daemon.child.kill().unwrap();
    let mut daemon = Daemon::start_in(daemon.into_dir());
    let mut client = daemon.client();
    for _ in 0..2 {
        client.retire().unwrap();
        let next = Daemon::start_in(daemon.into_dir());
        daemon = next;
        client = daemon.client();
        let listed = client.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(
            listed
                .iter()
                .any(|s| s.id == original.id && s.pid == original.pid)
        );
        assert!(
            listed
                .iter()
                .any(|s| s.id == current.id && s.pid == current.pid)
        );
    }

    let current_rx = frames(Client::observe(&daemon.socket, current.id).unwrap());
    next(&current_rx).unwrap();
    let old_rx = frames(Client::observe(&daemon.socket, original.id).unwrap());
    next(&old_rx).unwrap();

    // Creates racing the last old Close must all go to the current holder.
    let creators: Vec<_> = (0..3)
        .map(|_| {
            let socket = daemon.socket.clone();
            let launch = spec(&cwd);
            std::thread::spawn(move || {
                Client::connect(&socket).and_then(|mut client| client.create(launch))
            })
        })
        .collect();
    client.close(original.id).unwrap();
    let created: Vec<_> = creators
        .into_iter()
        .map(|task| task.join().unwrap().unwrap())
        .collect();
    wait_dead(original.pid, "closed previous shell is still running");
    old_holder.wait_exit();
    assert!(!old_holder.socket.exists());
    assert!(daemon.child.try_wait().unwrap().is_none());
    loop {
        match next(&old_rx) {
            Ok(_) => continue,
            Err(error) => break assert_eq!(error.kind(), ErrorKind::UnexpectedEof),
        }
    }

    // The already-connected current observer and its shell survive old EOF.
    client
        .input(current.id, b"echo current_survived\r")
        .unwrap();
    wait_frame(
        &current_rx,
        "current shell after old reclamation",
        |frame| text(frame).contains("current_survived"),
    );
    assert_eq!(
        client.snapshot(original.id, 0).unwrap_err().kind(),
        ErrorKind::NotFound
    );

    let listed = client.list().unwrap();
    let ids: std::collections::HashSet<_> = listed.iter().map(|s| s.id).collect();
    assert_eq!(listed.len(), 4);
    assert_eq!(
        ids.len(),
        4,
        "aggregate list dropped or duplicated a session"
    );
    assert!(!ids.contains(&original.id));
    assert!(ids.contains(&current.id));
    assert!(created.iter().all(|s| ids.contains(&s.id)));
    let current_ids: std::collections::HashSet<_> =
        Client::connect(&public.with_added_extension("h"))
            .unwrap()
            .list()
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
    assert!(created.iter().all(|s| current_ids.contains(&s.id)));

    // Refusing a non-forced close leaves the sole current generation alive.
    assert_eq!(
        client.shutdown(false).unwrap_err().kind(),
        ErrorKind::ResourceBusy
    );
    client
        .input(current.id, b"echo after_refused_shutdown\r")
        .unwrap();
    wait_frame(
        &current_rx,
        "current shell after refused shutdown",
        |frame| text(frame).contains("after_refused_shutdown"),
    );
    client.shutdown(true).unwrap();
    assert!(daemon.wait_exit().success());
    current_holder.wait_exit();
    wait_dead(current.pid, "forced shutdown left current shell running");
}

#[test]
fn crashed_previous_holder_does_not_stop_current_connections() {
    let dir = tempfile::tempdir().unwrap();
    let public = dir.path().join("run/daemon.sock");
    let mut current_holder = PrivateHolder::start(&public, 0);
    let mut old_holder = PrivateHolder::start(&public, 1);
    let original = old_holder.client().create(spec(dir.path())).unwrap();
    let mut daemon = Daemon::start_in(dir);
    let mut client = daemon.client();
    let current = client.create(spec(daemon._dir.path())).unwrap();
    let rx = frames(Client::observe(&daemon.socket, current.id).unwrap());
    next(&rx).unwrap();

    kill(Pid::from_raw(old_holder.child.id() as i32), Signal::SIGKILL).unwrap();
    let status = old_holder.child.wait().unwrap();
    assert!(!status.success());
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let listed = Client::connect(&daemon.socket).and_then(|mut client| client.list());
        if listed.is_ok_and(|list| list.len() == 1 && list[0].id == current.id) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "crashed old holder was not forgotten"
        );
        sleep(Duration::from_millis(20));
    }
    assert!(daemon.child.try_wait().unwrap().is_none());
    client
        .input(current.id, b"echo survived_old_crash\r")
        .unwrap();
    wait_frame(&rx, "current connection after old holder crash", |frame| {
        text(frame).contains("survived_old_crash")
    });
    assert_ne!(original.pid, current.pid);
    client.shutdown(true).unwrap();
    assert!(daemon.wait_exit().success());
    current_holder.wait_exit();
}

#[test]
fn retire_refuses_an_active_transfer_without_breaking_terminal_connections() {
    let mut daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let session = client.create(spec(cwd.path())).unwrap();
    let rx = frames(Client::observe(&daemon.socket, session.id).unwrap());
    next(&rx).unwrap();

    let source = cwd.path().join("active.bin");
    let body: Vec<_> = (0..512 * 1024).map(|n| (n % 251) as u8).collect();
    std::fs::write(&source, &body).unwrap();
    let item = Client::send_file(
        &daemon.socket,
        "active.bin".into(),
        &mut std::fs::File::open(&source).unwrap(),
    )
    .unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let socket = daemon.socket.clone();
    let expected = item.clone();
    let download = std::thread::spawn(move || {
        let mut received = Vec::new();
        Client::fetch_file(&socket, &expected, 0, |chunk| {
            if received.is_empty() {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            }
            received.extend_from_slice(chunk);
            Ok(())
        })?;
        io::Result::Ok(received)
    });
    started_rx.recv_timeout(TIMEOUT).unwrap();
    assert_eq!(client.retire().unwrap_err().kind(), ErrorKind::ResourceBusy);
    assert!(daemon.child.try_wait().unwrap().is_none());
    client
        .input(session.id, b"echo transfer_survived\r")
        .unwrap();
    wait_frame(&rx, "terminal during active transfer", |frame| {
        text(frame).contains("transfer_survived")
    });
    release_tx.send(()).unwrap();
    assert_eq!(download.join().unwrap().unwrap(), body);
    assert_eq!(client.list().unwrap()[0].id, session.id);
    client.shutdown(true).unwrap();
    assert!(daemon.wait_exit().success());
}

#[test]
fn slow_observer_catches_up_without_resizing_or_losing_history() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let info = client.create(spec(cwd.path())).unwrap();
    let mut viewer = Client::observe(&daemon.socket, info.id).unwrap();
    let mut live = Client::observe(&daemon.socket, info.id).unwrap();
    let mut commands = daemon.client().pipeline(None).unwrap();
    for n in 0..18 {
        commands
            .input(info.id, format!("echo result{n}_$((4*9))\r").as_bytes())
            .unwrap();
        sleep(Duration::from_millis(22));
    }
    commands.finish().unwrap();
    wait_snapshot(&mut client, info.id, "result17_36");
    for view in [&mut viewer, &mut live] {
        assert!((0..3).any(|_| {
            let frame = view.recv().unwrap();
            assert_eq!(frame.session.size, info.size);
            frame.screen().unwrap().contents().contains("result17_36")
        }));
    }
    let output = client.history(info.id, None).unwrap().join("\n");
    for n in 0..18 {
        assert!(output.contains(&format!("result{n}_36")));
    }
    client.shutdown(true).unwrap();
}

#[test]
fn osc8_destinations_survive_the_holder_and_snapshot_transport() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let id = client.create(spec(cwd.path())).unwrap().id;
    let prefix = "https://example.org/authorize?state=";
    let url = format!("{prefix}{}", "a".repeat(438 - prefix.len()));
    assert_eq!(url.len(), 438);
    let labels = ["One", "Two", "Three", "文字按钮"];
    let mut login = "\x1b[?1049h\x1b[H\x1b[2J".to_owned();
    for label in labels {
        login.push_str(&format!("\x1b]8;id=1;{url}\x07{label}\x1b]8;;\x07\r\n"));
    }
    std::fs::write(cwd.path().join("display"), login).unwrap();
    client.input(id, b"cat display\r").unwrap();
    let frame = wait_snapshot(&mut client, id, "文字按钮");
    assert_eq!(frame.links.len(), 4);
    assert!(!frame.vt.contains(&url));
    assert!(!format!("{:?}", frame.links).contains(&url));
    let mut screen = frame.screen().unwrap();
    let mut links = retty_daemon::hyperlinks::Links::default();
    links.restore_on(&mut screen, &frame.links);
    for row in 0..4 {
        assert_eq!(links.at(&screen, row, 0), Some(url.as_str()));
    }
    assert_eq!(links.at(&screen, 0, 3), None);
    client.close(id).unwrap();
}

#[test]
fn ordinary_grid_reflows_without_losing_text_or_the_cursor() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let mut spec = spec(cwd.path());
    spec.size = Size { rows: 6, cols: 32 };
    spec.args = vec![
        "-c".into(),
        "stty raw -echo; printf '0123456789ABCDEFGHIJ'; read line; printf '!'; sleep 15".into(),
    ];
    let id = client.create(spec).unwrap().id;
    wait_snapshot(&mut client, id, "ABCDEFGHIJ");
    for _ in 0..3 {
        client.resize(id, Size { rows: 6, cols: 10 }).unwrap();
        assert_eq!(
            client.history_text(id, None, true).unwrap()[0],
            "0123456789ABCDEFGHIJ"
        );
        assert_eq!(
            &client.history(id, None).unwrap()[..2],
            ["0123456789", "ABCDEFGHIJ"]
        );
        client.resize(id, Size { rows: 6, cols: 32 }).unwrap();
        assert_eq!(client.history(id, None).unwrap()[0], "0123456789ABCDEFGHIJ");
    }
    client.input(id, b"\n").unwrap();
    wait_snapshot(&mut client, id, "ABCDEFGHIJ!");
    client.close(id).unwrap();
}

#[test]
fn terminal_queries_are_answered_once_with_two_observers() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let mut spec = spec(cwd.path());
    spec.args = vec![
        "-c".into(),
        r#"stty raw -echo; printf ready; read line
printf '\033[3;7H\033[6n\033[5n\033[?6n'
reply=$(dd bs=1 count=17 2>/dev/null)
if [ "$reply" = "$(printf '\033[3;7R\033[0n\033[?3;7R')" ]; then printf accepted; fi
test "$(dd bs=1 count=1 2>/dev/null)" = x && printf unique
sleep 15"#
            .into(),
    ];
    let id = client.create(spec).unwrap().id;
    wait_snapshot(&mut client, id, "ready");
    let _first = Client::observe(&daemon.socket, id).unwrap();
    let _second = Client::observe(&daemon.socket, id).unwrap();
    client.input(id, b"\n").unwrap();
    wait_snapshot(&mut client, id, "accepted");
    client.input(id, b"x").unwrap();
    wait_snapshot(&mut client, id, "unique");
    client.close(id).unwrap();
}

#[test]
fn graphic_pixels_survive_frames_and_reconnect_then_clear() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let mut cmd = spec(cwd.path());
    cmd.args = vec![
        "-c".into(),
        r#"stty raw -echo
printf '\033[3;7H\033_Ga=T,f=24,s=1,v=1,i=8,C=1,q=2;/wAA\033\134\033[Hdrawn'
read line
printf '\033[Hnext'
read line
printf '\033[2J\033[Hcleared'
sleep 15"#
            .into(),
    ];
    let id = client.create(cmd).unwrap().id;
    let snapshot = wait_snapshot(&mut client, id, "drawn");
    assert_eq!(snapshot.pictures.len(), 1);
    let picture = &snapshot.pictures[0];
    assert_eq!((picture.row, picture.col), (2, 6));
    assert_eq!(picture.bitmap.as_ref().unwrap().rgba, [255, 0, 0, 255]);
    let rx = frames(Client::attach(&daemon.socket, id).unwrap());
    let first = wait_frame(&rx, "first image", |f| !f.pictures.is_empty());
    client.input(id, b"\n").unwrap();
    let second = wait_frame(&rx, "changed text", |f| text(f).contains("next"));
    assert!(std::sync::Arc::ptr_eq(
        first.pictures[0].bitmap.as_ref().unwrap(),
        second.pictures[0].bitmap.as_ref().unwrap(),
    ));
    let mut other = Client::observe(&daemon.socket, id).unwrap();
    let restored = other.recv().unwrap();
    assert_eq!(
        restored.pictures[0].bitmap.as_ref().unwrap().rgba,
        [255, 0, 0, 255]
    );
    client.input(id, b"\n").unwrap();
    assert!(
        wait_snapshot(&mut client, id, "cleared")
            .pictures
            .is_empty()
    );
    client.close(id).unwrap();
}

fn mode_spec(cwd: &Path, size: Size, script: &str) -> CreateSpec {
    CreateSpec {
        cwd: Some(cwd.to_owned()),
        size,
        shell: Some("/bin/sh".into()),
        args: vec!["-c".into(), script.into()],
        env: Vec::new(),
    }
}

#[test]
fn negotiated_modes_and_replies_survive_snapshot_restore() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let script = r#"
stty raw -echo
check() {
    expected=$(printf '%b' "$1")
    actual=$(dd bs=1 count="${#expected}" 2>/dev/null)
    if [ "$actual" != "$expected" ]; then
        printf 'REPLY_MISMATCH: '
        printf %s "$actual" | od -An -tx1
        exit 1
    fi
}
printf '\033[>7u\033[>4;2m\033[?2004h\033[?1004h\033[?1007lMODES_ON'
read line
printf '\033[?2004$p\033[?1004$p\033[?1007$p\033[?u\033[?4m'
check '\033[?2004;1$y\033[?1004;1$y\033[?1007;2$y\033[?1u\033[>4;2m'
printf 'REPLIES_ON'
read line
printf '\033[?2004l\033[?1004l\033[?1007h\033[<u\033[>4;0m'
printf '\033[?2004$p\033[?1004$p\033[?1007$p\033[?2027h\033[?2027$p\033[?u\033[?4m'
check '\033[?2004;2$y\033[?1004;2$y\033[?1007;1$y\033[?2027;1$y\033[?0u\033[>4;0m'
printf 'MODES_OFF'
sleep 20
"#;
    let id = client
        .create(mode_spec(
            daemon._dir.path(),
            Size { rows: 8, cols: 100 },
            script,
        ))
        .unwrap()
        .id;

    let enabled = wait_snapshot(&mut client, id, "MODES_ON");
    assert!(enabled.bracketed_paste);
    let screen = enabled.screen().unwrap();
    assert_eq!(screen.keyboard_flags(), 1, "unsupported flags are masked");
    assert_eq!(screen.modify_other_keys(), 2);
    assert!(screen.bracketed_paste());
    assert!(screen.report_focus());
    assert!(!screen.alternate_scroll());

    client.input(id, b"\n").unwrap();
    wait_snapshot(&mut client, id, "REPLIES_ON");
    client.input(id, b"\n").unwrap();
    let restored = wait_snapshot(&mut client, id, "MODES_OFF");
    assert!(!restored.bracketed_paste);
    let screen = restored.screen().unwrap();
    assert_eq!(screen.keyboard_flags(), 0);
    assert_eq!(screen.modify_other_keys(), 0);
    assert!(!screen.bracketed_paste());
    assert!(!screen.report_focus());
    assert!(screen.alternate_scroll());
    client.close(id).unwrap();
}

#[test]
fn color_queries_follow_foreground_and_background_palette_updates() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let script = r#"
stty raw -echo
check() {
    expected=$(printf '%b' "$1")
    actual=$(dd bs=1 count="${#expected}" 2>/dev/null)
    if [ "$actual" != "$expected" ]; then
        printf 'REPLY_MISMATCH: '
        printf %s "$actual" | od -An -tx1
        exit 1
    fi
}
printf '\033]10;?\033\\\033]11;?\007'
check '\033]10;rgb:0101/0202/0303\033\\\033]11;rgb:0404/0505/0606\033\\'
printf 'COLORS_BEFORE'
read line
printf '\033]10;?\007\033]11;?\033\\'
check '\033]10;rgb:fefe/dcdc/baba\033\\\033]11;rgb:1212/3434/5656\033\\'
printf 'COLORS_AFTER'
sleep 20
"#;
    let mut colors = retty_daemon::queries::DARK;
    colors[0] = 0x010203;
    colors[1] = 0x040506;
    let id = client
        .create_with_colors(
            mode_spec(daemon._dir.path(), Size { rows: 8, cols: 100 }, script),
            Some(colors),
        )
        .unwrap()
        .id;
    wait_snapshot(&mut client, id, "COLORS_BEFORE");

    colors[0] = 0xfedcba;
    colors[1] = 0x123456;
    client.set_palette(id, colors).unwrap();
    client.input(id, b"\n").unwrap();
    wait_snapshot(&mut client, id, "COLORS_AFTER");
    client.close(id).unwrap();
}

#[test]
fn ordinary_scrollback_reflow_joins_soft_wraps_but_not_hard_lines() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let soft = "abcdefghijklmnopqrstuvwxyz";
    let script = r#"stty raw -echo; printf 'hard-a\r\nabcdefghijklmnopqrstuvwxyz\r\nhard-b\r\nhard-c\r\ntail'; sleep 20"#;
    let id = client
        .create(mode_spec(
            daemon._dir.path(),
            Size { rows: 3, cols: 12 },
            script,
        ))
        .unwrap()
        .id;
    let initial = wait_snapshot(&mut client, id, "tail");
    assert!(
        initial.history_rows > 0,
        "the soft-wrapped line must scroll"
    );

    let physical = |width: usize| {
        let mut rows = vec!["hard-a".to_owned()];
        rows.extend(
            soft.as_bytes()
                .chunks(width)
                .map(|chunk| std::str::from_utf8(chunk).unwrap().to_owned()),
        );
        rows.extend(["hard-b", "hard-c", "tail"].map(str::to_owned));
        rows
    };
    for cols in [12, 10, 30, 10, 30] {
        client.resize(id, Size { rows: 3, cols }).unwrap();
        assert_eq!(
            client.history_text(id, None, true).unwrap(),
            ["hard-a", soft, "hard-b", "hard-c", "tail"],
            "logical history at {cols} columns"
        );
        let rows = physical(usize::from(cols));
        assert_eq!(
            client.history(id, None).unwrap(),
            rows,
            "physical history at {cols} columns"
        );
        let frame = client.snapshot(id, 0).unwrap();
        assert_eq!(frame.history_rows, rows.len() - 3);
        assert!(!frame.alternate_screen);
    }
    client.close(id).unwrap();
}

#[test]
fn color_scheme_queries_and_changes_reach_only_the_real_pty() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let mut spec = spec(cwd.path());
    spec.args = vec![
        "-c".into(),
        r#"stty raw -echo
printf '\033[?2031h\033[?2031$p\033[?996n'
reply=$(dd bs=1 count=20 2>/dev/null)
if [ "$reply" = "$(printf '\033[?2031;1$y\033[?997;1n')" ]; then printf ready; fi
reply=$(dd bs=1 count=9 2>/dev/null)
if [ "$reply" = "$(printf '\033[?997;2n')" ]; then printf light; fi
reply=$(dd bs=1 count=9 2>/dev/null)
if [ "$reply" = "$(printf '\033[?997;1n')" ]; then printf dark; fi
printf '\033[?996n'
reply=$(dd bs=1 count=9 2>/dev/null)
if [ "$reply" = "$(printf '\033[?997;1n')" ]; then printf done; fi
test "$(dd bs=1 count=1 2>/dev/null)" = x && printf unique
sleep 15"#
            .into(),
    ];
    let id = client.create(spec).unwrap().id;
    wait_snapshot(&mut client, id, "ready");
    let _first = Client::observe(&daemon.socket, id).unwrap();
    let _second = Client::observe(&daemon.socket, id).unwrap();

    let mut light = retty_daemon::queries::DARK;
    light[1] = 0xfcfcff;
    let mut palette = daemon.client().pipeline(None).unwrap();
    palette.set_palette(id, light).unwrap();
    wait_snapshot(&mut client, id, "light");

    // Reapplying a palette or changing colors within one brightness must not
    // enqueue a notification ahead of the real dark transition.
    palette.set_palette(id, light).unwrap();
    light[1] = 0xf0f0f0;
    palette.set_palette(id, light).unwrap();
    let mut dark = retty_daemon::queries::DARK;
    dark[1] = 0x101010;
    palette.set_palette(id, dark).unwrap();
    palette.finish().unwrap();
    wait_snapshot(&mut client, id, "dark");
    wait_snapshot(&mut client, id, "done");
    client.input(id, b"x").unwrap();
    wait_snapshot(&mut client, id, "unique");
    client.close(id).unwrap();
}

#[test]
fn scrollback_snapshot_waits_for_synchronized_update_completion() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let mut client = daemon.client();
    let mut spec = spec(cwd.path());
    spec.size = Size { rows: 6, cols: 30 };
    spec.args = vec![
        "-c".into(),
        r#"stty -echo
i=1; while [ "$i" -le 10 ]; do printf 'HIST_%02d\n' "$i"; i=$((i+1)); done
printf 'LIVE_OK\nBOTTOM_ROW'
IFS= read -r _
printf '\033[?2026h\033[1A\033[2K\rHALF_DRAWN'
IFS= read -r _
printf '\033[2K\rFINAL_SYNC\033[?2026l'
sleep 15"#
            .into(),
    ];
    let id = client.create(spec).unwrap().id;
    wait_snapshot(&mut client, id, "BOTTOM_ROW");

    // The public daemon opens its holder connection lazily on the first PTY
    // request. Warm up that entire path before the 250 ms DEC 2026 window.
    let mut snap_client = daemon.client();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::sync_channel(0);
    let (frame_tx, frame_rx) = mpsc::channel();
    let snap = std::thread::spawn(move || {
        assert!(text(&snap_client.snapshot(id, 1).unwrap()).contains("LIVE_OK"));
        ready_tx.send(()).unwrap();
        go_rx.recv().unwrap();
        frame_tx.send(snap_client.snapshot(id, 1).unwrap()).unwrap();
    });
    ready_rx.recv_timeout(TIMEOUT).unwrap();

    // History reads the parser's text, whereas a live snapshot must still
    // show the frozen screen. A shell-side file marker cannot prove either.
    let start = Instant::now();
    client.input(id, b"g\n").unwrap();
    while !client
        .history(id, None)
        .unwrap()
        .iter()
        .any(|line| line.contains("HALF_DRAWN"))
    {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "PTY never parsed the partial redraw"
        );
        std::thread::yield_now();
    }
    let frozen = text(&client.snapshot(id, 0).unwrap());
    assert!(
        frozen.contains("LIVE_OK") && !frozen.contains("HALF_DRAWN"),
        "expected frozen live frame at {:?}, got:\n{frozen}",
        start.elapsed()
    );

    go_tx.send(()).unwrap();
    assert!(
        matches!(
            frame_rx.recv_timeout(Duration::from_millis(10)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ),
        "scrollback snapshot returned before the redraw completed at {:?}",
        start.elapsed()
    );
    client.input(id, b"c\n").unwrap();
    let frame = frame_rx.recv_timeout(TIMEOUT).unwrap();
    snap.join().unwrap();
    assert_eq!(frame.offset, 1);
    let visible = text(&frame);
    assert!(
        visible.contains("FINAL_SYNC"),
        "expected completed sync redraw in scrollback snapshot, got:\n{visible}"
    );
    assert!(
        !visible.contains("HALF_DRAWN"),
        "scrollback snapshot exposed torn mid-sync frame:\n{visible}"
    );
    client.close(id).unwrap();
}

#[test]
fn pty_exposes_retty_env_contract_skill_file_and_context_cli() {
    let daemon = Daemon::start();
    let mut client = daemon.client();
    let spec = CreateSpec {
        shell: Some(PathBuf::from("/bin/sh")),
        ..CreateSpec::default()
    };
    let info = client.create(spec).unwrap();
    let id = info.id;

    let cmd = "printf 'ENV=%s|%s|%s\\n' \"$TERM_PROGRAM\" \"$RETTY_SESSION_ID\" \"$RETTY_CAPABILITIES\"\r";
    client.input(id, cmd.as_bytes()).unwrap();
    let expected_env = format!("ENV=Retty|{id}|{}", retty_daemon::skill::CAPABILITIES);
    wait_snapshot(&mut client, id, &expected_env);

    // RETTY_SKILL points to an authoritative SKILL.md inside the daemon directory.
    let skill_path = daemon.socket.parent().unwrap().join("SKILL.md");
    assert!(
        skill_path.is_file(),
        "expected synced {}",
        skill_path.display()
    );
    assert_eq!(
        std::fs::read_to_string(&skill_path).unwrap(),
        retty_daemon::skill::SKILL_MD
    );

    // `retty skill` outputs exact SKILL_MD and `retty context --json` reports live capabilities.
    let skill_out = daemon_cmd(&daemon).arg("skill").output().unwrap();
    assert!(skill_out.status.success());
    assert_eq!(
        String::from_utf8(skill_out.stdout).unwrap(),
        retty_daemon::skill::SKILL_MD
    );

    let ctx_out = daemon_cmd(&daemon)
        .env("TERM_PROGRAM", "Retty")
        .env("RETTY_SOCKET", &daemon.socket)
        .env("RETTY_SESSION_ID", id.to_string())
        .env("RETTY_SKILL", &skill_path)
        .args(["context", "--json"])
        .output()
        .unwrap();
    assert!(
        ctx_out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&ctx_out.stderr)
    );
    let ctx: serde_json::Value = serde_json::from_slice(&ctx_out.stdout).unwrap();
    assert_eq!(ctx["in_retty"], true);
    assert_eq!(ctx["daemon_connected"], true);
    assert_eq!(ctx["daemon_protocol"], retty_daemon::PROTOCOL_VERSION);
    assert_eq!(ctx["session_id"], id.to_string());
    let formats = ctx["scratchpad_formats"].as_array().unwrap();
    assert!(formats.iter().any(|v| v == "latex-math"));
    assert!(formats.iter().any(|v| v == "embedded-images"));
    assert!(formats.iter().any(|v| v == "mermaid"));

    client.close(id).unwrap();
}

#[test]
fn notes_push_stream_bundle_local_images_and_reject_symlinks() {
    let daemon = Daemon::start();
    let mut sub = Client::subscribe_notes(&daemon.socket).unwrap();
    assert!(sub.recv().unwrap().is_empty());

    let dir = tempfile::tempdir().unwrap();
    // Valid 1x1 PNG bytes.
    let png_bytes = include_bytes!("../../assets/tray-18.png");
    let png_path = dir.path().join("loss.png");
    std::fs::write(&png_path, png_bytes).unwrap();
    let link_path = dir.path().join("sneaky.png");
    std::os::unix::fs::symlink(&png_path, &link_path).unwrap();

    let md = "# Experiment Summary\n\n$\\mathcal{L} = 0.42$\n\n![Loss Curve](./loss.png)\n![Symlink](./sneaky.png)\n";
    let md_path = dir.path().join("summary.md");
    std::fs::write(&md_path, md).unwrap();

    let session_id = retty_daemon::SessionId::new_v4();
    let out = daemon_cmd(&daemon)
        .env("RETTY_SOCKET", &daemon.socket)
        .env("RETTY_SESSION_ID", session_id.to_string())
        .args(["note", "--file", md_path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "retty note failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let warnings = reply["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "expected symlink warning: {warnings:?}");

    let pushed = sub.recv().unwrap();
    assert_eq!(pushed.len(), 1);
    let note = &pushed[0];
    assert_eq!(note.title, "Experiment Summary");
    assert_eq!(note.session_id, Some(session_id));
    assert_eq!(note.images.len(), 1);
    assert_eq!(note.images[0].src, "./loss.png");
    assert_eq!(note.images[0].name, "loss.png");

    let fetched = Client::fetch_note_image(
        &daemon.socket,
        note.id,
        &note.images[0].sha256,
        note.images[0].bytes,
    )
    .unwrap();
    assert_eq!(fetched.as_slice(), png_bytes);

    let mut client = daemon.client();
    client.delete_note(note.id).unwrap();
    assert!(sub.recv().unwrap().is_empty());

    // Post another via stdin and clear_notes.
    let mut child = daemon_cmd(&daemon)
        .env("RETTY_SOCKET", &daemon.socket)
        .args(["note", "--title", "Quick Note"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write as _;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"Hello **Scratchpad**!")
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(sub.recv().unwrap().len(), 1);

    client.clear_notes().unwrap();
    assert!(sub.recv().unwrap().is_empty());
}

#[test]
fn capture_cli_handles_setup_noop_direct_argv_transcript_images_dedup_and_dry_run() {
    use std::io::Write as _;
    use std::process::Stdio;

    let daemon = Daemon::start();
    let mut client = daemon.client();

    // `retty skill --setup` outputs the one-time Agent Skill + Hook blueprint.
    let setup_out = daemon_cmd(&daemon)
        .args(["skill", "--setup"])
        .output()
        .unwrap();
    assert!(setup_out.status.success());
    assert_eq!(
        String::from_utf8(setup_out.stdout).unwrap(),
        retty_daemon::skill::SETUP_MD
    );

    // Outside Retty (RETTY_SOCKET unset): instant fail-open `{}` no-op.
    let mut noop_child = daemon_command()
        .env_remove("RETTY_SOCKET")
        .env_remove("RETTY_SESSION_ID")
        .arg("capture")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    noop_child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"last_assistant_message":"Should not post outside Retty"}"#)
        .unwrap();
    let noop_out = noop_child.wait_with_output().unwrap();
    assert!(noop_out.status.success());
    assert_eq!(String::from_utf8_lossy(&noop_out.stdout).trim(), "{}");
    assert!(client.notes().unwrap().is_empty());

    let no_session = daemon_cmd(&daemon)
        .env_remove("RETTY_SESSION_ID")
        .args(["capture", r#"{"last_assistant_message":"No PTY"}"#])
        .output()
        .unwrap();
    assert!(no_session.status.success());
    assert!(client.notes().unwrap().is_empty());

    // Inside Retty: direct stdin JSON (Claude Code Stop / generic) posts and deduplicates.
    let session_id = retty_daemon::SessionId::new_v4();
    let direct_payload =
        br###"{"hook_event_name":"Stop","last_assistant_message":"## Build Passed\n\nAll checks green."}"###;
    for _ in 0..2 {
        let mut child = daemon_cmd(&daemon)
            .env("RETTY_SESSION_ID", session_id.to_string())
            .arg("capture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(direct_payload)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    }
    let notes = client.notes().unwrap();
    assert_eq!(notes.len(), 1, "identical capture must deduplicate");
    assert_eq!(notes[0].title, "Build Passed");
    assert_eq!(notes[0].session_id, Some(session_id));
    assert_eq!(notes[0].body, "## Build Passed\n\nAll checks green.");

    // Trailing argv JSON (Codex `notify` style) with closed stdin.
    let codex_arg =
        r#"{"type":"agent-turn-complete","last-assistant-message":"Refactored parser cleanly."}"#;
    let codex_out = daemon_cmd(&daemon)
        .env("RETTY_SESSION_ID", session_id.to_string())
        .args(["capture", codex_arg])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(codex_out.status.success());
    assert_eq!(String::from_utf8_lossy(&codex_out.stdout).trim(), "{}");
    let notes = client.notes().unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0].title, "Refactored parser cleanly.");

    // Transcript extraction preferring `transcript_full.jsonl` + local image bundling + `--dry-run`.
    let dir = tempfile::tempdir().unwrap();
    let png_bytes = include_bytes!("../../assets/tray-18.png");
    std::fs::write(dir.path().join("chart.png"), png_bytes).unwrap();
    let compact = dir.path().join("transcript.jsonl");
    let full = dir.path().join("transcript_full.jsonl");
    std::fs::write(
        &compact,
        "{\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"Plot\"}\n\
         {\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"Truncated...\",\"truncated_fields\":[\"content\"]}\n",
    )
    .unwrap();
    std::fs::write(
        &full,
        "{\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"Plot\"}\n\
         {\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"# Metrics\\n\\n![Chart](./chart.png)\"}\n",
    )
    .unwrap();
    let agy_payload = serde_json::json!({
        "terminationReason": "NO_TOOL_CALL",
        "transcriptPath": compact.display().to_string(),
        "cwd": dir.path().display().to_string(),
    })
    .to_string();

    // First verify `--dry-run` inspects without posting.
    let mut dry_child = daemon_cmd(&daemon)
        .env("RETTY_SESSION_ID", session_id.to_string())
        .args(["capture", "--dry-run"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    dry_child
        .stdin
        .take()
        .unwrap()
        .write_all(agy_payload.as_bytes())
        .unwrap();
    let dry_out = dry_child.wait_with_output().unwrap();
    assert!(dry_out.status.success());
    let dry_json: serde_json::Value = serde_json::from_slice(&dry_out.stdout).unwrap();
    assert_eq!(dry_json["captured"], true);
    assert_eq!(dry_json["source"], "transcript");
    assert_eq!(dry_json["title"], "Metrics");
    assert_eq!(dry_json["images"][0], "./chart.png");
    assert_eq!(client.notes().unwrap().len(), 2, "dry-run must not post");

    // Now run live capture against the transcript.
    let mut live_child = daemon_cmd(&daemon)
        .env("RETTY_SESSION_ID", session_id.to_string())
        .arg("capture")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    live_child
        .stdin
        .take()
        .unwrap()
        .write_all(agy_payload.as_bytes())
        .unwrap();
    let live_out = live_child.wait_with_output().unwrap();
    assert!(live_out.status.success());
    assert_eq!(String::from_utf8_lossy(&live_out.stdout).trim(), "{}");

    let notes = client.notes().unwrap();
    assert_eq!(notes.len(), 3);
    assert_eq!(notes[0].title, "Metrics");
    assert_eq!(notes[0].prompt.as_deref(), Some("Plot"));
    assert_eq!(notes[0].images.len(), 1);
    assert_eq!(notes[0].images[0].src, "./chart.png");
    let fetched = Client::fetch_note_image(
        &daemon.socket,
        notes[0].id,
        &notes[0].images[0].sha256,
        notes[0].images[0].bytes,
    )
    .unwrap();
    assert_eq!(fetched.as_slice(), png_bytes);
}

#[test]
fn bootstrap_prefs_verify_and_agent_register_flow_works_end_to_end() {
    use std::io::Write as _;
    use std::process::Stdio;

    let daemon = Daemon::start();
    let mut client = daemon.client();
    let mut agent_sub = Client::subscribe_agents(&daemon.socket).unwrap();
    assert!(agent_sub.recv().unwrap().is_empty());

    // Spawn a real session and verify RETTY_PREFS is exported alongside RETTY_SESSION_ID.
    let info = client
        .create(CreateSpec {
            shell: Some(PathBuf::from("/bin/sh")),
            ..CreateSpec::default()
        })
        .unwrap();
    let sid = info.id;
    let expected_prefs = daemon.socket.parent().unwrap().join("PREFS.md");
    client
        .input(sid, b"printf 'PREFS_ENV=%s\\n' \"$RETTY_PREFS\"\r")
        .unwrap();
    wait_snapshot(
        &mut client,
        sid,
        &format!("PREFS_ENV={}", expected_prefs.display()),
    );

    // Sync live Reply Preferences and verify plain + hook output shapes + outside-Retty no-op.
    let saved_prefs = client.set_prefs("1. 结论先行\n2. 说人话、不谄媚").unwrap();
    assert_eq!(saved_prefs, "1. 结论先行\n2. 说人话、不谄媚");
    assert_eq!(
        std::fs::read_to_string(&expected_prefs).unwrap(),
        saved_prefs
    );

    let prefs_plain = daemon_cmd(&daemon).arg("prefs").output().unwrap();
    assert!(prefs_plain.status.success());
    assert_eq!(
        String::from_utf8_lossy(&prefs_plain.stdout).trim(),
        saved_prefs
    );

    let mut agy_hook = daemon_cmd(&daemon)
        .args(["prefs", "--hook", "--format", "inject-steps"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    agy_hook
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hookEventName":"SessionStart","conversationId":"conv-1"}"#)
        .unwrap();
    let agy_out = agy_hook.wait_with_output().unwrap();
    assert!(agy_out.status.success());
    let agy_json: serde_json::Value = serde_json::from_slice(&agy_out.stdout).unwrap();
    assert!(
        agy_json["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap()
            .contains("结论先行")
    );

    let outside_prefs = daemon_command()
        .env_remove("RETTY_SOCKET")
        .env_remove("RETTY_PREFS")
        .args(["prefs", "--hook"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(outside_prefs.status.success());
    assert_eq!(String::from_utf8_lossy(&outside_prefs.stdout).trim(), "{}");

    // Prepare a realistic JSONL transcript and run full `retty verify --json`.
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("transcript.jsonl");
    std::fs::write(
        &transcript,
        "{\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"content\":\"Bootstrap\"}\n\
         {\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"content\":\"## Ready\\n\\nVerified.\"}\n",
    )
    .unwrap();
    let bin_path = env!("CARGO_BIN_EXE_retty-daemon");
    let skill_path = daemon.socket.parent().unwrap().join("SKILL.md");
    let hook_cmd =
        r#"[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" capture || printf '{}\n'"#;
    let prefs_hook_cmd = r#"[ -n "$RETTY_SOCKET" ] && [ -x "$RETTY_CLI" ] && "$RETTY_CLI" prefs --hook || printf '{}\n'"#;

    let verify_out = daemon_cmd(&daemon)
        .env("TERM_PROGRAM", "Retty")
        .env("RETTY_CLI", bin_path)
        .env("RETTY_SESSION_ID", sid.to_string())
        .env("RETTY_SKILL", &skill_path)
        .env("RETTY_PREFS", &expected_prefs)
        .args([
            "verify",
            "--json",
            "--hook-cmd",
            hook_cmd,
            "--prefs-hook-cmd",
            prefs_hook_cmd,
            "--transcript",
            transcript.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        verify_out.status.success(),
        "verify failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&verify_out.stdout),
        String::from_utf8_lossy(&verify_out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&verify_out.stdout).unwrap();
    assert_eq!(report["ok"], true, "report: {report}");
    assert_eq!(report["failed"], 0);
    assert_eq!(report["warned"], 0);
    assert!(report["passed"].as_u64().unwrap() >= 8);
    // Verify cleaned up its own synthetic probe notes.
    assert!(client.notes().unwrap().is_empty());

    // Pipe the verify report straight into `retty register` and confirm live watch delivery.
    let mut reg_child = daemon_cmd(&daemon)
        .env("RETTY_SESSION_ID", sid.to_string())
        .args([
            "register",
            "--name",
            "Antigravity",
            "--hook-mode",
            "turn-end-hook",
            "--prefs-mode",
            "hook-inject",
            "--skill-path",
            "~/.gemini/config/skills/retty/SKILL.md",
            "--hook-path",
            "~/.gemini/antigravity-cli/hooks.json",
            "--capabilities",
            "skill,capture,prefs,verify",
            "--verify-json",
            "-",
            "--json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    reg_child
        .stdin
        .take()
        .unwrap()
        .write_all(&verify_out.stdout)
        .unwrap();
    let reg_out = reg_child.wait_with_output().unwrap();
    assert!(
        reg_out.status.success(),
        "register failed: {}",
        String::from_utf8_lossy(&reg_out.stderr)
    );
    let pushed = agent_sub.recv().unwrap();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].id, "antigravity");
    assert_eq!(pushed[0].name, "Antigravity");
    assert_eq!(pushed[0].session_id, Some(sid));
    assert_eq!(pushed[0].hook_mode, "turn-end-hook");
    assert_eq!(pushed[0].prefs_mode, "hook-inject");
    assert_eq!(pushed[0].fail_count(), 0);
    assert!(pushed[0].pass_count() >= 8);

    // Repeated session-start events must not replace the verified modes or diagnostics.
    let ensured = daemon_cmd(&daemon)
        .env("RETTY_SESSION_ID", sid.to_string())
        .args(["register", "--ensure", "--name", "Antigravity", "--json"])
        .output()
        .unwrap();
    assert!(ensured.status.success());
    assert_eq!(
        serde_json::from_slice::<retty_daemon::AgentProfile>(&ensured.stdout).unwrap(),
        pushed[0]
    );
    let ctx = daemon_cmd(&daemon)
        .env("RETTY_SESSION_ID", sid.to_string())
        .args(["context", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&ctx.stdout).unwrap()["session_agents"],
        serde_json::json!(["antigravity"])
    );
    assert_eq!(report["session_id"], sid.to_string());
    let bad_report = daemon.socket.parent().unwrap().join("bad-report.json");
    for invalid in [
        serde_json::json!({"ok":false,"checks":[]}),
        serde_json::json!({"session_id":"11111111-1111-4111-8111-111111111111","checks":report["checks"]}),
    ] {
        std::fs::write(&bad_report, invalid.to_string()).unwrap();
        let output = daemon_cmd(&daemon)
            .env("RETTY_SESSION_ID", sid.to_string())
            .args(["register", "--name", "Other", "--verify-json"])
            .arg(&bad_report)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert_eq!(client.agents().unwrap(), pushed);
    }

    // `retty agents --delete` removes the profile and pushes update.
    let del_out = daemon_cmd(&daemon)
        .args(["agents", "--delete", "antigravity"])
        .output()
        .unwrap();
    assert!(del_out.status.success());
    assert!(agent_sub.recv().unwrap().is_empty());

    client.close(sid).unwrap();
}

fn daemon_cmd(daemon: &Daemon) -> Command {
    let mut cmd = daemon_command();
    cmd.env("RETTY_SOCKET", &daemon.socket);
    cmd
}

#[test]
fn registration_is_bound_to_live_sessions_and_siblings_survive_revocation() {
    let d = Daemon::start();
    let mut client = d.client();
    let a = client.create(CreateSpec::default()).unwrap().id;
    let b = client.create(CreateSpec::default()).unwrap().id;
    let register = |sid: &str| {
        daemon_cmd(&d)
            .env("RETTY_SESSION_ID", sid)
            .args(["register", "--name", "Same Agent", "--json"])
            .output()
            .unwrap()
    };
    for sid in ["", "invalid", "11111111-1111-4111-8111-111111111111"] {
        assert!(
            !register(sid).status.success(),
            "unexpected registration for {sid}"
        );
    }
    assert!(client.agents().unwrap().is_empty());
    for sid in [a, b, a] {
        let output = register(&sid.to_string());
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let both = client.agents().unwrap();
    assert_eq!(both.len(), 2);
    assert!(both.iter().all(|p| p.id == "same-agent"));
    assert!(
        daemon_cmd(&d)
            .env("RETTY_SESSION_ID", a.to_string())
            .args(["agents", "--delete", "same-agent"])
            .status()
            .unwrap()
            .success()
    );
    let remaining = client.agents().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].session_id, Some(b));
    client.close(a).unwrap();
    assert!(!register(&a.to_string()).status.success());
    client.close(b).unwrap();
    assert!(client.agents().unwrap().is_empty());
}

#[test]
fn conversation_registration_fences_delayed_writes_and_exits() {
    let d = Daemon::start();
    let mut c = d.client();
    let a = c.create(spec(d._dir.path())).unwrap().id;
    let b = c.create(spec(d._dir.path())).unwrap().id;
    let register = |pty: SessionId, agent: &str, thread: Option<&str>| {
        let mut cmd = daemon_cmd(&d);
        cmd.env("RETTY_SESSION_ID", pty.to_string())
            .args(["register", "--name", agent, "--ensure", "--json"]);
        if let Some(id) = thread {
            cmd.args(["--agent-session-id", id]);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let record: retty_daemon::AgentProfile = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(record.session_id, Some(pty));
        assert_eq!(record.agent_session_id.as_deref(), thread);
        assert_eq!(record.binding_id.is_some(), thread.is_some());
        record
    };
    let capture = |p: &retty_daemon::AgentProfile, text: &str| {
        let payload = serde_json::json!({"last_assistant_message":text}).to_string();
        let out = daemon_cmd(&d)
            .env("RETTY_SESSION_ID", p.session_id.unwrap().to_string())
            .args([
                "capture",
                "--binding-id",
                &p.binding_id.unwrap().to_string(),
                &payload,
            ])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    };
    let original = register(a, "Codex", Some("Case/A"));
    assert_eq!(register(a, "Codex", Some("Case/A")), original);
    capture(&original, "same answer");
    let second = register(a, "Codex", Some("case/a"));
    assert_ne!(original.conversation_key(), second.conversation_key());
    capture(&second, "same answer");
    capture(&second, "same answer");
    capture(&original, "late answer");
    let notes = c.notes().unwrap();
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0].conversation_key, second.conversation_key());
    assert_eq!(notes[1].conversation_key, original.conversation_key());
    assert!(
        Client::post_bound_note(
            &d.socket,
            "old".into(),
            Some(a),
            original.binding_id,
            None,
            "late",
            &mut []
        )
        .is_err()
    );
    assert!(
        Client::post_bound_note(
            &d.socket,
            "wrong PTY".into(),
            Some(b),
            second.binding_id,
            None,
            "late",
            &mut []
        )
        .is_err()
    );
    let moved = register(b, "Codex", Some("case/a"));
    assert_eq!(moved.conversation_key(), second.conversation_key());
    assert_ne!(moved.binding_id, second.binding_id);
    assert_eq!(c.agents().unwrap(), std::slice::from_ref(&moved));
    let other = register(a, "Claude", Some("case/a"));
    assert_ne!(other.conversation_key(), moved.conversation_key());
    assert_eq!(c.agents().unwrap().len(), 2);
    let back = register(a, "Codex", Some("case/a"));
    assert_ne!(back.binding_id, second.binding_id);
    capture(&moved, "late after takeover");
    c.unregister_binding("codex", a, second.binding_id).unwrap();
    c.unregister_agent("codex", a).unwrap();
    assert_eq!(c.agents().unwrap(), std::slice::from_ref(&back));
    let remove = daemon_cmd(&d)
        .env("RETTY_SESSION_ID", a.to_string())
        .args([
            "agents",
            "--delete",
            "codex",
            "--binding-id",
            &back.binding_id.unwrap().to_string(),
        ])
        .output()
        .unwrap();
    assert!(remove.status.success());
    assert!(c.agents().unwrap().is_empty());
    capture(&back, "after unregister");
    assert_eq!(c.notes().unwrap().len(), 2);
    for invalid in [
        "",
        "  ",
        " leading",
        "id\nnewline",
        &a.to_string(),
        &"x".repeat(513),
    ] {
        let result = daemon_cmd(&d)
            .env("RETTY_SESSION_ID", a.to_string())
            .args(["register", "--name", "Codex", "--agent-session-id", invalid])
            .output()
            .unwrap();
        assert!(!result.status.success());
    }
    register(a, "Codex", None);
    register(b, "Codex", None);
    assert_eq!(c.agents().unwrap().len(), 2);
    c.close(a).unwrap();
    c.close(b).unwrap();
}

#[test]
fn protocol_18_binary_input_and_incremental_observe_through_holder() {
    let d = Daemon::start();
    let mut client = d.client();
    let hello = client.hello().unwrap();
    assert_eq!(hello.protocol, PROTOCOL_VERSION);

    let id = client.create(spec(d._dir.path())).unwrap().id;
    let mut obs = Client::observe_delta(&d.socket, id).unwrap();
    let first = obs.recv().unwrap();
    assert!(!first.incremental);
    let rx = frames(obs);

    let mut pipe = Client::connect(&d.socket)
        .unwrap()
        .pipeline_with_options(true, None, |_| {})
        .unwrap();
    pipe.input(id, b"printf '\\033]52;c;aGVsbG8gd29ybGQ=\\007'\r")
        .unwrap();
    let clip_frame = wait_frame(&rx, "OSC 52 clipboard", |f| f.clipboard.is_some());
    assert_eq!(clip_frame.clipboard, Some((1, "hello world".into())));

    // Subsequent single-row update arrives as an incremental diff with repeated clipboard elided.
    pipe.input(id, b"printf 'DELTA_P18_%s\\n' OK\r").unwrap();
    let mut saw_incremental_elided = false;
    let deadline = Instant::now() + TIMEOUT;
    let mut mirror = retty_vt::Parser::new(
        first.session.size.rows.try_into().unwrap(),
        first.session.size.cols.try_into().unwrap(),
        0,
    );
    mirror.process(first.vt.as_bytes());
    while Instant::now() < deadline {
        if let Ok(Ok(f)) = rx.recv_timeout(Duration::from_millis(200)) {
            if f.incremental {
                mirror.process(f.vt.as_bytes());
                if f.clipboard.is_none() && mirror.screen().contents().contains("DELTA_P18_OK") {
                    saw_incremental_elided = true;
                    break;
                }
            } else {
                mirror.reset_for_frame(
                    f.session.size.rows.try_into().unwrap(),
                    f.session.size.cols.try_into().unwrap(),
                );
                if f.alternate_screen {
                    mirror.process(b"\x1b[?1049h");
                }
                mirror.process(f.vt.as_bytes());
            }
        }
    }
    assert!(
        saw_incremental_elided,
        "expected incremental frame with elided OSC 52 clipboard; screen:\n{}",
        mirror.screen().contents()
    );
    pipe.close(id).unwrap();
    pipe.finish().unwrap();
}

#[test]
fn protocol_18_public_daemon_downgrades_observe_delta_and_binary_input_for_protocol_17_holder() {
    use std::io::{Read, Write};
    use std::os::unix::fs::DirBuilderExt;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let run_dir = dir.path().join("run");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run_dir)
        .unwrap();
    let public = run_dir.join("daemon.sock");
    let legacy_socket = public.with_added_extension("i");
    let legacy_id = SessionId::new_v4();
    let cwd = dir.path().to_path_buf();
    let session_json = serde_json::json!({
        "id": legacy_id,
        "pid": std::process::id(),
        "shell": "/bin/sh",
        "args": [],
        "initial_cwd": cwd,
        "size": { "rows": 24, "cols": 80 },
        "status": "running",
        "revision": 1
    });

    let listener = UnixListener::bind(&legacy_socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let saw_delta_field = Arc::new(AtomicBool::new(false));
    let saw_binary_input = Arc::new(AtomicBool::new(false));
    let saw_credit = Arc::new(AtomicBool::new(false));
    let received_input = Arc::new(Mutex::new(Vec::<u8>::new()));

    let server_stop = Arc::clone(&stop);
    let server_delta = Arc::clone(&saw_delta_field);
    let server_binary = Arc::clone(&saw_binary_input);
    let server_credit = Arc::clone(&saw_credit);
    let server_input = Arc::clone(&received_input);
    let server_socket = legacy_socket.clone();
    let server_thread = std::thread::spawn(move || {
        let mut handlers = Vec::new();
        while !server_stop.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                sleep(Duration::from_millis(10));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(200)))
                .unwrap();
            let stop = Arc::clone(&server_stop);
            let saw_delta = Arc::clone(&server_delta);
            let saw_binary = Arc::clone(&server_binary);
            let saw_credit = Arc::clone(&server_credit);
            let received_input = Arc::clone(&server_input);
            let session_json = session_json.clone();
            let server_socket = server_socket.clone();
            handlers.push(std::thread::spawn(move || {
                let write_json = |s: &mut std::os::unix::net::UnixStream,
                                  val: &serde_json::Value| {
                    let body = serde_json::to_vec(val).unwrap();
                    let mut frame = Vec::with_capacity(5 + body.len());
                    frame.push(1);
                    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
                    frame.extend_from_slice(&body);
                    s.write_all(&frame)
                };
                while !stop.load(Ordering::Acquire) {
                    let mut header = [0u8; 5];
                    match stream.read_exact(&mut header) {
                        Ok(()) => {}
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                    let len =
                        u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
                    let mut body = vec![0u8; len.min(1024 * 1024)];
                    if stream.read_exact(&mut body).is_err() {
                        break;
                    }
                    if header[0] != 1 {
                        saw_binary.store(true, Ordering::Release);
                        let _ = write_json(
                            &mut stream,
                            &serde_json::json!({
                                "error": {
                                    "code": "invalid_data",
                                    "message": "unsupported IPC version"
                                }
                            }),
                        );
                        continue;
                    }
                    let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    match req.get("op").and_then(|v| v.as_str()) {
                        Some("hello") => {
                            let _ = write_json(
                                &mut stream,
                                &serde_json::json!({
                                    "hello": {
                                        "protocol": 17,
                                        "build": "1.7.2+protocol.17+legacy",
                                        "pid": std::process::id(),
                                        "sessions": 1
                                    }
                                }),
                            );
                        }
                        Some("list") => {
                            let _ = write_json(
                                &mut stream,
                                &serde_json::json!({ "sessions": [session_json] }),
                            );
                        }
                        Some("observe") => {
                            if req.get("delta").is_some() {
                                saw_delta.store(true, Ordering::Release);
                                let _ = write_json(
                                    &mut stream,
                                    &serde_json::json!({
                                        "error": {
                                            "code": "invalid_data",
                                            "message": "unknown field `delta`, expected `id`"
                                        }
                                    }),
                                );
                                continue;
                            }
                            let _ = write_json(
                                &mut stream,
                                &serde_json::json!({
                                    "frame": {
                                        "session": session_json,
                                        "offset": 0,
                                        "history_rows": 0,
                                        "alternate_screen": false,
                                        "title": "",
                                        "application_cursor": false,
                                        "bracketed_paste": false,
                                        "vt": "legacy_ok"
                                    }
                                }),
                            );
                        }
                        Some("credit") => {
                            saw_credit.store(true, Ordering::Release);
                        }
                        Some("input") => {
                            if let Some(arr) = req.get("bytes").and_then(|v| v.as_array()) {
                                let mut buf = received_input.lock().unwrap();
                                for b in arr {
                                    buf.push(b.as_u64().unwrap() as u8);
                                }
                            }
                            let _ = write_json(&mut stream, &serde_json::json!("ack"));
                        }
                        Some("shutdown") => {
                            let _ = write_json(&mut stream, &serde_json::json!("ack"));
                            stop.store(true, Ordering::Release);
                            let _ = std::fs::remove_file(&server_socket);
                            break;
                        }
                        _ => {
                            let _ = write_json(&mut stream, &serde_json::json!("ack"));
                        }
                    }
                }
            }));
        }
        for h in handlers {
            let _ = h.join();
        }
    });

    let mut daemon = Daemon::start_in(dir);
    let mut client = daemon.client();
    assert_eq!(client.hello().unwrap().protocol, PROTOCOL_VERSION);
    assert!(client.list().unwrap().iter().any(|s| s.id == legacy_id));

    let mut att = Client::observe_delta(&public, legacy_id).unwrap();
    let frame = att.recv().unwrap();
    assert_eq!(frame.session.id, legacy_id);
    assert!(!frame.incremental);
    assert_eq!(frame.vt, "legacy_ok");

    let deadline = Instant::now() + TIMEOUT;
    while !saw_credit.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "credit never reached p17 holder");
        sleep(Duration::from_millis(10));
    }

    let mut pipe = daemon
        .client()
        .pipeline_with_options(true, None, |_| {})
        .unwrap();
    pipe.input(legacy_id, b"hello_p17\r").unwrap();
    pipe.finish().unwrap();
    assert_eq!(*received_input.lock().unwrap(), b"hello_p17\r");
    assert!(!saw_delta_field.load(Ordering::Acquire));
    assert!(!saw_binary_input.load(Ordering::Acquire));

    let modern = client.create(spec(daemon._dir.path())).unwrap();
    assert_ne!(modern.id, legacy_id);
    let mut modern_obs = Client::observe_delta(&public, modern.id).unwrap();
    let modern_first = modern_obs.recv().unwrap();
    assert!(!modern_first.incremental);
    let modern_rx = frames(modern_obs);
    let mut modern_pipe = daemon
        .client()
        .pipeline_with_options(true, None, |_| {})
        .unwrap();
    modern_pipe
        .input(modern.id, b"echo MODERN_P18_OK\r")
        .unwrap();
    let mut modern_mirror = retty_vt::Parser::new(
        modern_first.session.size.rows.try_into().unwrap(),
        modern_first.session.size.cols.try_into().unwrap(),
        0,
    );
    modern_mirror.process(modern_first.vt.as_bytes());
    let mut saw_modern_inc = false;
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(Ok(f)) = modern_rx.recv_timeout(Duration::from_millis(200)) {
            if f.incremental {
                modern_mirror.process(f.vt.as_bytes());
                if modern_mirror.screen().contents().contains("MODERN_P18_OK") {
                    saw_modern_inc = true;
                    break;
                }
            } else {
                modern_mirror.reset_for_frame(
                    f.session.size.rows.try_into().unwrap(),
                    f.session.size.cols.try_into().unwrap(),
                );
                if f.alternate_screen {
                    modern_mirror.process(b"\x1b[?1049h");
                }
                modern_mirror.process(f.vt.as_bytes());
            }
        }
    }
    assert!(
        saw_modern_inc,
        "expected incremental frame on modern p18 holder; screen:\n{}",
        modern_mirror.screen().contents()
    );
    modern_pipe.finish().unwrap();
    drop(modern_rx);
    drop(att);

    client.shutdown(true).unwrap();
    daemon.wait_exit();
    stop.store(true, Ordering::Release);
    server_thread.join().unwrap();
}
