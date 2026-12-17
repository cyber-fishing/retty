//! End-to-end multi-daemon Mesh tests across 3 real `retty-daemon` processes:
//!   Hub (public relay host) <-> Node A (intranet) <-> Node B (intranet)
//! Verifies peer discovery, SSH-free cross-daemon `exec`, `allow_exec` policy
//! enforcement + live updates, direct SHA-256 verified `send --to`, and CLI exit codes.

use retty_daemon::{Client, MeshExecResult, MeshPeer, MeshSendResult};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread::sleep;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

fn daemon_bin() -> Command {
    let binary = std::env::var_os("RETTY_TEST_DAEMON_BIN")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_retty-daemon").into());
    if let Some(runner) = std::env::var_os("RETTY_TEST_RUNNER") {
        let mut cmd = Command::new(runner);
        cmd.arg(binary);
        cmd
    } else {
        Command::new(binary)
    }
}

struct TestDaemon {
    child: Child,
    socket: PathBuf,
    dir: tempfile::TempDir,
}

impl TestDaemon {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let child = daemon_bin().arg("--socket").arg(&socket).spawn().unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while Client::connect(&socket).is_err() {
            assert!(Instant::now() < deadline, "daemon did not start");
            sleep(Duration::from_millis(20));
        }
        Self { child, socket, dir }
    }

    fn client(&self) -> Client {
        Client::connect(&self.socket).unwrap()
    }

    fn cli(&self) -> Command {
        let mut cmd = daemon_bin();
        cmd.env("RETTY_SOCKET", &self.socket);
        cmd
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Ok(mut client) = Client::connect(&self.socket) {
            let _ = client.shutdown(true);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        sleep(Duration::from_millis(25));
    }
}

#[test]
fn three_daemon_mesh_discovery_exec_policy_and_file_delivery_without_ssh() {
    let token = retty_net::relay::generate_token();

    // Start 3 independent daemon processes: public Hub + two NAT nodes (A and B).
    let hub = TestDaemon::start();
    let node_a = TestDaemon::start();
    let node_b = TestDaemon::start();

    // 1. Enable built-in relay hub on `hub` via CLI (`relay host`).
    let host_out = hub
        .cli()
        .env("RETTY_RELAY_TOKEN", &token)
        .args(["relay", "host", "--listen", "127.0.0.1:0"])
        .output()
        .unwrap();
    assert!(
        host_out.status.success(),
        "relay host failed: {}",
        String::from_utf8_lossy(&host_out.stderr)
    );
    let hub_addr = hub
        .client()
        .relay_status()
        .unwrap()
        .server_listen
        .expect("hub should expose bound listen addr");

    // 2. Join `node-a` (default policy: allow_exec=false, allow_send=true)
    //    and `node-b` (--allow-exec) pointing at `hub` with dummy unreachable SSH target.
    let join_a = node_a
        .cli()
        .env("RETTY_RELAY_TOKEN", &token)
        .args([
            "relay",
            "join",
            "--server",
            &hub_addr,
            "--node",
            "node-a",
            "--target",
            "127.0.0.1:1",
        ])
        .output()
        .unwrap();
    assert!(
        join_a.status.success(),
        "join node-a failed: {}",
        String::from_utf8_lossy(&join_a.stderr)
    );

    let join_b = node_b
        .cli()
        .env("RETTY_RELAY_TOKEN", &token)
        .args([
            "relay",
            "join",
            "--server",
            &hub_addr,
            "--node",
            "node-b",
            "--target",
            "127.0.0.1:1",
            "--allow-exec",
        ])
        .output()
        .unwrap();
    assert!(
        join_b.status.success(),
        "join node-b failed: {}",
        String::from_utf8_lossy(&join_b.stderr)
    );

    // Wait until both nodes are connected to Hub.
    wait_until("node-a and node-b registered on hub", || {
        hub.client()
            .relay_status()
            .map(|s| s.online_peers.len() == 2)
            .unwrap_or(false)
    });

    // 3. Peer discovery from `node-a` via CLI (`peers --json`).
    let peers_out = node_a.cli().args(["peers", "--json"]).output().unwrap();
    assert!(
        peers_out.status.success(),
        "peers cli failed: {}",
        String::from_utf8_lossy(&peers_out.stderr)
    );
    let peers: Vec<MeshPeer> = serde_json::from_slice(&peers_out.stdout).unwrap();
    assert_eq!(peers.len(), 2);
    let peer_a = peers.iter().find(|p| p.node == "node-a").unwrap();
    let peer_b = peers.iter().find(|p| p.node == "node-b").unwrap();
    assert!(peer_a.is_self && !peer_a.allow_exec && peer_a.allow_send && peer_a.daemon_mesh);
    assert!(!peer_b.is_self && peer_b.allow_exec && peer_b.allow_send && peer_b.daemon_mesh);

    // 4. SSH-free cross-daemon `exec` from `node-a` -> `node-b` via CLI.
    let exec_ok = node_a
        .cli()
        .args([
            "exec",
            "node-b",
            "--",
            "sh",
            "-c",
            "echo MESH_OK_$((20+22))",
        ])
        .output()
        .unwrap();
    assert_eq!(exec_ok.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&exec_ok.stdout), "MESH_OK_42\n");

    // Nonzero exit code and stderr propagate faithfully.
    let exec_fail = node_a
        .cli()
        .args(["exec", "node-b", "sh", "-c", "echo boom >&2; exit 23"])
        .output()
        .unwrap();
    assert_eq!(exec_fail.status.code(), Some(23));
    assert_eq!(String::from_utf8_lossy(&exec_fail.stderr), "boom\n");

    // JSON mode preserves UTF-8 output and structured metadata.
    let exec_json = node_a
        .cli()
        .args(["exec", "node-b", "--json", "--", "echo", "跨节点中文测试"])
        .output()
        .unwrap();
    assert_eq!(exec_json.status.code(), Some(0));
    let parsed: MeshExecResult = serde_json::from_slice(&exec_json.stdout).unwrap();
    assert_eq!(parsed.node, "node-b");
    assert_eq!(parsed.exit_code, Some(0));
    assert_eq!(parsed.stdout, "跨节点中文测试\n");

    // 5. Security policy enforcement: `node-b` -> `node-a` is denied until opted in.
    let denied = node_b
        .client()
        .mesh_exec(
            "node-a".into(),
            "echo".into(),
            vec!["nope".into()],
            None,
            Some(5),
        )
        .unwrap_err();
    assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
    assert!(denied.to_string().contains("relay policy --allow-exec"));

    // Live-enable `allow_exec` on `node-a` via CLI (`relay policy --allow-exec`).
    let pol_out = node_a
        .cli()
        .args(["relay", "policy", "--allow-exec"])
        .output()
        .unwrap();
    assert!(
        pol_out.status.success(),
        "relay policy failed: {}",
        String::from_utf8_lossy(&pol_out.stderr)
    );
    wait_until("node-a allow_exec propagated to hub", || {
        hub.client()
            .relay_status()
            .map(|s| {
                s.online_peers
                    .iter()
                    .any(|p| p.node == "node-a" && p.allow_exec)
            })
            .unwrap_or(false)
    });

    // Now `node-b` can execute on `node-a` immediately.
    let allowed = node_b
        .client()
        .mesh_exec(
            "node-a".into(),
            "echo".into(),
            vec!["NOW_ALLOWED".into()],
            None,
            Some(5),
        )
        .unwrap();
    assert_eq!(allowed.exit_code, Some(0));
    assert_eq!(allowed.stdout, "NOW_ALLOWED\n");

    // 6. Direct daemon-to-daemon file delivery (`send --to node-b --json`) + immediate exec.
    let script_path = node_a.dir.path().join("hello_mesh.sh");
    fs::write(&script_path, "#!/bin/sh\necho DELIVERED_SCRIPT_OK\n").unwrap();
    let send_out = node_a
        .cli()
        .args(["send", "--to", "node-b", "--json", "--"])
        .arg(&script_path)
        .output()
        .unwrap();
    assert!(
        send_out.status.success(),
        "mesh send failed: {}",
        String::from_utf8_lossy(&send_out.stderr)
    );
    let deliveries: Vec<MeshSendResult> = serde_json::from_slice(&send_out.stdout).unwrap();
    assert_eq!(deliveries.len(), 1);
    let receipt = &deliveries[0];
    assert_eq!(receipt.node, "node-b");
    assert_eq!(receipt.name, "hello_mesh.sh");
    let expected_root =
        fs::canonicalize(node_b.dir.path()).unwrap_or_else(|_| node_b.dir.path().to_path_buf());
    assert!(receipt.remote_path.starts_with(&expected_root));
    assert_eq!(receipt.sha256.len(), 64);

    // Agent on `node-a` immediately executes the file it just sent to `node-b`.
    let run_delivered = node_a
        .client()
        .mesh_exec(
            "node-b".into(),
            "sh".into(),
            vec![receipt.remote_path.to_string_lossy().into_owned()],
            None,
            Some(5),
        )
        .unwrap();
    assert_eq!(run_delivered.exit_code, Some(0));
    assert_eq!(run_delivered.stdout, "DELIVERED_SCRIPT_OK\n");

    // 7. Hub daemon itself can also invoke any attached intranet node directly.
    let from_hub = hub
        .client()
        .mesh_exec(
            "node-b".into(),
            "echo".into(),
            vec!["FROM_HUB".into()],
            None,
            Some(5),
        )
        .unwrap();
    assert_eq!(from_hub.exit_code, Some(0));
    assert_eq!(from_hub.stdout, "FROM_HUB\n");
}
