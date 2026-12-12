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
        let child = Command::new(env!("CARGO_BIN_EXE_retty-daemon"))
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
    let second = Command::new(env!("CARGO_BIN_EXE_retty-daemon"))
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_retty-daemon"))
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
    wait_snapshot(&mut client, id, "$ ");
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
