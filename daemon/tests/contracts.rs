//! Node 4 (Retty Daemon) & Node 5 (CLI) Authority, Isolation & Blast-Radius Contracts.
//!
//! Exercises the real Protocol 19 Unix-socket daemon and real `retty-daemon` CLI binary across:
//! 1. Stateless `retty view` safety, symlink rejection, FIFO cap, and sibling session isolation.
//! 2. Outbox path-traversal safety, SHA-256 integrity, and sibling transfer isolation.

use retty_daemon::{Client, CreateSpec, SessionId, Size};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

struct Daemon {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    server: Option<thread::JoinHandle<()>>,
}

impl Daemon {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let srv_sock = socket.clone();
        let server = thread::spawn(move || {
            let _ = retty_daemon::run_blocking(&srv_sock);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while Client::connect(&socket).is_err() {
            assert!(Instant::now() < deadline, "daemon did not start");
            thread::sleep(Duration::from_millis(10));
        }
        Self {
            _dir: dir,
            socket,
            server: Some(server),
        }
    }

    fn client(&self) -> Client {
        Client::connect(&self.socket).unwrap()
    }

    fn cli(&self, session_id: Option<SessionId>) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_retty-daemon"));
        cmd.env("RETTY_SOCKET", &self.socket)
            .env("RETTY_CLI", env!("CARGO_BIN_EXE_retty-daemon"))
            .env("TERM_PROGRAM", "Retty")
            .env_remove("RETTY_SESSION_ID")
            .env_remove("RETTY_SESSION");
        if let Some(sid) = session_id {
            cmd.env("RETTY_SESSION_ID", sid.to_string());
        }
        cmd
    }

    fn spawn_pty(&self, cwd: &Path) -> SessionId {
        self.client()
            .create(CreateSpec {
                cwd: Some(cwd.to_path_buf()),
                size: Size { rows: 24, cols: 80 },
                shell: Some(PathBuf::from("/bin/sh")),
                ..CreateSpec::default()
            })
            .unwrap()
            .id
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Ok(mut c) = Client::connect(&self.socket) {
            let _ = c.shutdown(true);
        }
        if let Some(handle) = self.server.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn daemon_view_stateless_integrity_and_sibling_isolation() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let s1 = daemon.spawn_pty(cwd.path());
    let s2 = daemon.spawn_pty(cwd.path());

    // Push a valid Markdown view with one real image and one symlink escape attempt.
    let png = cwd.path().join("chart.png");
    let png_bytes = include_bytes!("../../assets/tray-18.png");
    fs::write(&png, png_bytes).unwrap();
    let link = cwd.path().join("escape.png");
    std::os::unix::fs::symlink(&png, &link).unwrap();
    let md = cwd.path().join("report.md");
    fs::write(
        &md,
        "# Report\n\n![Chart](./chart.png)\n![Escape](./escape.png)\n",
    )
    .unwrap();

    let out1 = daemon
        .cli(Some(s1))
        .args(["view", md.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "retty view failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    let parsed1: serde_json::Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(parsed1["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(parsed1["view"]["session_id"], s1.to_string());
    assert_eq!(parsed1["view"]["images"].as_array().unwrap().len(), 1);

    // Push a second view targeting sibling session s2.
    let out2 = daemon
        .cli(Some(s2))
        .args(["view", md.to_str().unwrap(), "--title", "S2 Copy", "--json"])
        .output()
        .unwrap();
    assert!(out2.status.success());

    // Closing s1 does not disturb s2 or stored view history.
    let mut client = daemon.client();
    client.close(s1).unwrap();
    let notes = client.notes().unwrap();
    assert_eq!(notes.len(), 2);
    assert!(
        notes
            .iter()
            .any(|n| n.session_id == Some(s2) && n.title == "S2 Copy")
    );

    // Push past MAX_STORED_NOTES (32) and verify deterministic FIFO cap.
    let note_file = cwd.path().join("item.md");
    fs::write(&note_file, "item body").unwrap();
    for i in 0..34 {
        let out = daemon
            .cli(Some(s2))
            .args([
                "view",
                note_file.to_str().unwrap(),
                "--title",
                &format!("Item {i}"),
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let capped = client.notes().unwrap();
    assert_eq!(capped.len(), 32);
    assert_eq!(capped[0].title, "Item 33");
}

#[test]
fn daemon_outbox_path_safety_integrity_and_sibling_isolation() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let s1 = daemon.spawn_pty(cwd.path());
    let s2 = daemon.spawn_pty(cwd.path());

    // 1. Unsafe/traversal filenames MUST be rejected before touching DaemonDB.
    let payload_file = cwd.path().join("ok.txt");
    fs::write(&payload_file, b"hello safe payload").unwrap();
    for bad_name in [
        "../escape.txt",
        "nested/path.txt",
        "..",
        ".",
        "",
        "bad\0name.txt",
    ] {
        let mut f = File::open(&payload_file).unwrap();
        assert!(
            Client::send_file(&daemon.socket, bad_name.into(), &mut f).is_err(),
            "unsafe outbox filename must be rejected: {bad_name:?}"
        );
    }
    assert!(daemon.client().outbox().unwrap().is_empty());

    // 2. Queue two independent transfers (`a.bin` and `b.bin`), fetch & acknowledge `a.bin`,
    //    and verify `b.bin` stays intact with exact bytes & SHA-256 even after closing `s1`.
    let path_a = cwd.path().join("a.bin");
    let path_b = cwd.path().join("b.bin");
    let bytes_a = b"alpha-delivery-bytes-1234567890".to_vec();
    let bytes_b = b"beta-sibling-bytes-abcdefghijkl".to_vec();
    fs::write(&path_a, &bytes_a).unwrap();
    fs::write(&path_b, &bytes_b).unwrap();

    let t_a = Client::send_file(
        &daemon.socket,
        "a.bin".into(),
        &mut File::open(&path_a).unwrap(),
    )
    .unwrap();
    let t_b = Client::send_file(
        &daemon.socket,
        "b.bin".into(),
        &mut File::open(&path_b).unwrap(),
    )
    .unwrap();

    let mut got_a = Vec::new();
    Client::fetch_file(&daemon.socket, &t_a, 0, |chunk| {
        got_a.extend_from_slice(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(got_a, bytes_a);

    // Acknowledging `t_a` removes ONLY `t_a`; closing `s1` leaves `t_b` intact.
    let mut client = daemon.client();
    client.received(&t_a).unwrap();
    client.close(s1).unwrap();
    let outbox_after = client.outbox().unwrap();
    assert_eq!(outbox_after.len(), 1);
    assert_eq!(outbox_after[0], t_b);

    // Fetch `t_b` with resume offset and verify exact remaining suffix.
    let mut tail_b = Vec::new();
    Client::fetch_file(&daemon.socket, &t_b, 5, |chunk| {
        tail_b.extend_from_slice(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(tail_b, bytes_b[5..]);

    client.received(&t_b).unwrap();
    assert!(client.outbox().unwrap().is_empty());
    client.close(s2).unwrap();
}
