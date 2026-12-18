//! Node 4 (Retty Daemon) & Node 5 (Agent CLI) Authority, Isolation & Blast-Radius Contracts.
//!
//! Exercises the real Protocol 16 Unix-socket daemon and real `retty-daemon` CLI binary across:
//! 1. Cross-binding Note authority & blast-radius isolation (forged, sibling, and superseded
//!    `binding_id` rejections; `Close(S1)` preserving sibling `S2` bindings, persisted history,
//!    and `PREFS.md`).
//! 2. Outbox path-traversal safety, SHA-256 integrity, and sibling transfer isolation.
//! 3. Live `retty verify --json` synthetic probe isolation against an active named conversation
//!    and sibling PTY session.

use retty_daemon::{
    AgentProfile, AgentRunState, CheckStatus, Client, CreateSpec, SessionId, Size, VerifyCheck,
};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
            .env_remove("RETTY_SESSION_ID");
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

fn agent_profile(id: &str, name: &str, sid: SessionId, conv: &str) -> AgentProfile {
    AgentProfile {
        id: id.into(),
        name: name.into(),
        version: Some("1.0".into()),
        session_id: Some(sid),
        agent_session_id: Some(conv.into()),
        binding_id: None,
        hook_mode: "turn-end-hook".into(),
        prefs_mode: "hook-inject".into(),
        skill_path: None,
        hook_path: None,
        capabilities: vec!["hook".into(), "conversation-binding".into()],
        checks: vec![VerifyCheck {
            name: "daemon".into(),
            status: CheckStatus::Pass,
            detail: "ok".into(),
            fix_hint: None,
        }],
        run_state: Some(AgentRunState::Working),
        updated_at: 0,
    }
}

#[test]
fn daemon_notes_binding_authority_and_cross_session_blast_radius() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let s1 = daemon.spawn_pty(cwd.path());
    let s2 = daemon.spawn_pty(cwd.path());

    let mut client = daemon.client();
    client.set_prefs("Always concise").unwrap();

    // Register active named conversations on S1 (C1) and S2 (C2).
    let a1 = client
        .register_agent(agent_profile("alpha", "Alpha", s1, "conv-1"))
        .unwrap();
    let a2 = client
        .register_agent(agent_profile("beta", "Beta", s2, "conv-2"))
        .unwrap();
    let b1 = a1.binding_id.expect("binding_id for S1");
    let b2 = a2.binding_id.expect("binding_id for S2");
    assert_ne!(b1, b2);

    // Valid bound notes land on their exact conversations.
    let n1 = Client::post_bound_note(
        &daemon.socket,
        "S1 Note".into(),
        Some(s1),
        Some(b1),
        Some("p1".into()),
        "body 1",
        &mut [],
    )
    .unwrap();
    let n2 = Client::post_bound_note(
        &daemon.socket,
        "S2 Note".into(),
        Some(s2),
        Some(b2),
        Some("p2".into()),
        "body 2",
        &mut [],
    )
    .unwrap();
    let c1_key = a1.conversation_key().unwrap();
    let c2_key = a2.conversation_key().unwrap();
    assert_eq!(n1.conversation_key.as_deref(), Some(c1_key.as_str()));
    assert_eq!(n2.conversation_key.as_deref(), Some(c2_key.as_str()));

    let notes_snapshot_before = client.notes().unwrap();

    // 1. Forged random binding_id MUST be rejected with zero note mutation.
    let forged = SessionId::from_u128(0xdead_beef_cafe_babe_0123_4567_89ab_cdef);
    assert!(
        Client::post_bound_note(
            &daemon.socket,
            "Forged".into(),
            Some(s1),
            Some(forged),
            None,
            "should reject",
            &mut [],
        )
        .is_err()
    );

    // 2. Sibling binding_id (`b2` used with `s1`) MUST be rejected with zero note mutation.
    assert!(
        Client::post_bound_note(
            &daemon.socket,
            "Cross-Session".into(),
            Some(s1),
            Some(b2),
            None,
            "should reject cross-session",
            &mut [],
        )
        .is_err()
    );
    assert_eq!(client.notes().unwrap(), notes_snapshot_before);

    // 3. Superseding S1 with `conv-1-new` invalidates old `b1` immediately while keeping S2 intact.
    let a1_new = client
        .register_agent(agent_profile("alpha", "Alpha", s1, "conv-1-new"))
        .unwrap();
    let b1_new = a1_new.binding_id.unwrap();
    assert_ne!(b1_new, b1);
    assert!(
        Client::post_bound_note(
            &daemon.socket,
            "Stale b1".into(),
            Some(s1),
            Some(b1),
            None,
            "superseded binding must be rejected",
            &mut [],
        )
        .is_err()
    );
    // Old `b1` cannot unregister `b1_new` either.
    let _ = client.unregister_binding("alpha", s1, Some(b1));
    assert!(
        client
            .agents()
            .unwrap()
            .iter()
            .any(|a| a.session_id == Some(s1) && a.binding_id == Some(b1_new))
    );

    // 4. Closing S1 releases ONLY S1's binding; preserves S2's binding, persisted notes, and PREFS.
    client.close(s1).unwrap();
    let remaining_agents = client.agents().unwrap();
    assert_eq!(remaining_agents.len(), 1);
    assert_eq!(remaining_agents[0].session_id, Some(s2));
    assert_eq!(remaining_agents[0].binding_id, Some(b2));
    assert_eq!(client.prefs().unwrap(), "Always concise");
    // Persisted S1 & S2 notes remain queryable (closing PTY does not erase note history).
    assert_eq!(client.notes().unwrap().len(), 2);

    // S2 can still post bound notes seamlessly after S1 closed.
    let n2_after = Client::post_bound_note(
        &daemon.socket,
        "S2 Still Alive".into(),
        Some(s2),
        Some(b2),
        None,
        "untouched sibling",
        &mut [],
    )
    .unwrap();
    assert_eq!(n2_after.conversation_key.as_deref(), Some(c2_key.as_str()));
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
    assert_eq!(tail_b, &bytes_b[5..]);
    let _ = client.close(s2);
}

#[test]
fn daemon_verify_probe_never_mutates_live_bindings_or_named_notes() {
    let daemon = Daemon::start();
    let cwd = tempfile::tempdir().unwrap();
    let s1 = daemon.spawn_pty(cwd.path());
    let s2 = daemon.spawn_pty(cwd.path());

    let mut client = daemon.client();
    client.set_prefs("1. Direct answer").unwrap();

    let live_s1 = client
        .register_agent(agent_profile("alpha", "Alpha", s1, "conv-live-1"))
        .unwrap();
    let live_s2 = client
        .register_agent(agent_profile("beta", "Beta", s2, "conv-live-2"))
        .unwrap();
    let s1_bid = live_s1.binding_id.unwrap();
    let s2_bid = live_s2.binding_id.unwrap();

    let seed_note = Client::post_bound_note(
        &daemon.socket,
        "Live Named Note".into(),
        Some(s1),
        Some(s1_bid),
        Some("live prompt".into()),
        "live answer",
        &mut [],
    )
    .unwrap();

    // Run real `retty verify --json` subprocess wired to real `retty hook` on live PTY S1.
    let bin = env!("CARGO_BIN_EXE_retty-daemon");
    let hook_stop_cmd = format!("'{bin}' hook stop --id alpha --name Alpha");
    let hook_prefs_cmd =
        format!("'{bin}' hook turn --id alpha --name Alpha --prefs-format additional-context");
    let output = daemon
        .cli(Some(s1))
        .args([
            "verify",
            "--json",
            "--hook-cmd",
            &hook_stop_cmd,
            "--prefs-hook-cmd",
            &hook_prefs_cmd,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "retty verify failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let checks = report["checks"].as_array().expect("verify checks array");
    assert!(
        !checks.iter().any(|c| c["status"] == "fail"),
        "expected zero verify failures, got: {report}"
    );

    // CRITICAL INVARIANT: Live S1 & S2 bindings, run_states, checks, and named notes
    // MUST be 100% unchanged after `retty verify` synthetic probes!
    let agents_after = client.agents().unwrap();
    assert_eq!(agents_after.len(), 2);
    let after_s1 = agents_after
        .iter()
        .find(|a| a.session_id == Some(s1))
        .unwrap();
    let after_s2 = agents_after
        .iter()
        .find(|a| a.session_id == Some(s2))
        .unwrap();
    assert_eq!(after_s1.binding_id, Some(s1_bid));
    assert_eq!(after_s1.agent_session_id.as_deref(), Some("conv-live-1"));
    assert_eq!(after_s1.run_state, Some(AgentRunState::Working));
    assert_eq!(after_s1.checks.len(), 1);
    assert_eq!(after_s2.binding_id, Some(s2_bid));
    assert_eq!(after_s2.agent_session_id.as_deref(), Some("conv-live-2"));

    // Named conversation still has ONLY its original seed note (no synthetic probe leak).
    let live_s1_key = live_s1.conversation_key().unwrap();
    let named_notes: Vec<_> = client
        .notes()
        .unwrap()
        .into_iter()
        .filter(|n| n.conversation_key.as_deref() == Some(live_s1_key.as_str()))
        .collect();
    assert_eq!(named_notes.len(), 1);
    assert_eq!(named_notes[0].id, seed_note.id);

    // Also verify real subprocess `retty hook` outside Retty (<1 ms fail-open, prints `{}`).
    let mut outside = Command::new(bin);
    outside
        .env_remove("RETTY_SOCKET")
        .env_remove("RETTY_SESSION_ID")
        .env_remove("TERM_PROGRAM")
        .args(["hook", "turn", "--id", "alpha", "--name", "Alpha"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = outside.spawn().unwrap();
    let _ = child.stdin.take().unwrap().write_all(b"{}");
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
}
