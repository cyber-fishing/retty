//! Built-in jump/relay server, outbound mirror-agent hosting, and daemon-to-daemon
//! Mesh routing inside `retty-daemon`.
//!
//! Configuration is persisted with `0600` permissions in `<daemon_dir>/relay.json`
//! beside `daemon.sock` so the Hub listener, outbound mirror connections, and mesh
//! security policy (`allow_exec`, `allow_send`) survive terminal closes and daemon restarts.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use retty_net::relay::{
    AgentConfig, DEFAULT_RELAY_PORT, NodeMeta, PeerInfo, RelayAgent, RelayServer, connect_daemon,
    list_peers, normalize_server_addr, valid_node_id, valid_server_addr,
};
use serde::{Deserialize, Serialize};

use crate::mesh::{
    MeshExecResult, MeshHandlerContext, MeshPeer, MeshPolicy, OutgoingMeshFile,
    handle_incoming_stream, remote_exec,
};
use crate::protocol::{RESPONSE_LIMIT, Response, write_message};
use crate::transfer::{MAX_FILE_SIZE, Transfer};

const MESH_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const MESH_DIAL_TIMEOUT: Duration = Duration::from_secs(10);
const MESH_SEND_IO_TIMEOUT: Duration = Duration::from_secs(60);

/// Live status of one outbound mirror agent hosted by this daemon.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayAgentStatus {
    pub server: String,
    pub node: String,
    pub connected: bool,
}

/// Live relay and mesh summary reported by `Request::RelayStatus`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayStatus {
    /// Bound listen address if this daemon is serving as a jump/relay server.
    pub server_listen: Option<String>,
    /// Outbound mirror agents hosted by this daemon.
    pub agents: Vec<RelayAgentStatus>,
    /// Local mesh capability policy (`allow_exec`, `allow_send`).
    #[serde(default)]
    pub policy: MeshPolicy,
    /// Online peers currently connected to this daemon's local hub server (if hosting one).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub online_peers: Vec<MeshPeer>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedServer {
    listen: String,
    token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedAgent {
    server: String,
    node: String,
    token: String,
    target: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct PersistedRelay {
    server: Option<PersistedServer>,
    agents: Vec<PersistedAgent>,
    policy: MeshPolicy,
}

struct RunningAgent {
    cfg: PersistedAgent,
    handle: RelayAgent,
}

struct Inner {
    persisted: PersistedRelay,
    server: Option<(PersistedServer, RelayServer)>,
    agents: Vec<RunningAgent>,
}

pub(crate) struct RelayHost {
    path: Option<PathBuf>,
    received_dir: PathBuf,
    policy: Arc<Mutex<MeshPolicy>>,
    inner: Mutex<Inner>,
}

fn local_dial_addr(addr: SocketAddr) -> String {
    if addr.ip().is_unspecified() {
        match addr {
            SocketAddr::V4(_) => format!("127.0.0.1:{}", addr.port()),
            SocketAddr::V6(_) => format!("[::1]:{}", addr.port()),
        }
    } else {
        addr.to_string()
    }
}

fn peer_to_mesh(peer: PeerInfo, hub: String, is_self: bool) -> MeshPeer {
    MeshPeer {
        node: peer.node,
        hub,
        os: peer.os,
        arch: peer.arch,
        allow_exec: peer.allow_exec,
        allow_send: peer.allow_send,
        daemon_mesh: peer.daemon_mesh,
        connected_secs: peer.connected_secs,
        is_self,
    }
}

impl RelayHost {
    /// Disabled no-op host (used by private PTY holder processes).
    pub(crate) fn disabled() -> Self {
        Self {
            path: None,
            received_dir: PathBuf::new(),
            policy: Arc::new(Mutex::new(MeshPolicy::default())),
            inner: Mutex::new(Inner {
                persisted: PersistedRelay::default(),
                server: None,
                agents: Vec::new(),
            }),
        }
    }

    /// Loads `<socket_dir>/relay.json` and starts any persisted relay server / agents.
    pub(crate) fn open(socket_path: &Path) -> Self {
        let path = socket_path.with_file_name("relay.json");
        let received_dir = socket_path.with_file_name("received");
        let persisted: PersistedRelay = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let policy = Arc::new(Mutex::new(persisted.policy));

        let server = persisted.server.as_ref().and_then(|cfg| {
            RelayServer::start(&cfg.listen, cfg.token.clone())
                .ok()
                .map(|running| (cfg.clone(), running))
        });

        let mut agents = Vec::new();
        for cfg in &persisted.agents {
            if let Ok(handle) = start_mesh_agent(cfg, &policy, &received_dir) {
                agents.push(RunningAgent {
                    cfg: cfg.clone(),
                    handle,
                });
            }
        }

        Self {
            path: Some(path),
            received_dir,
            policy,
            inner: Mutex::new(Inner {
                persisted,
                server,
                agents,
            }),
        }
    }

    pub(crate) fn configure_server(
        &self,
        enable: bool,
        listen: Option<String>,
        token: Option<String>,
    ) -> io::Result<RelayStatus> {
        let mut inner = self.inner.lock().unwrap();
        if !enable {
            if let Some((_, mut running)) = inner.server.take() {
                running.stop();
            }
            inner.persisted.server = None;
            self.save(&inner.persisted)?;
            return Ok(status_of(&inner));
        }

        let listen = listen
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("0.0.0.0:{DEFAULT_RELAY_PORT}"));
        let token = token
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "relay token must not be empty")
            })?;
        let desired = PersistedServer { listen, token };

        // Idempotent when already serving with identical configuration.
        if inner
            .server
            .as_ref()
            .is_some_and(|(cur, _)| cur == &desired)
        {
            return Ok(status_of(&inner));
        }

        if let Some((_, mut prev)) = inner.server.take() {
            prev.stop();
        }
        let running = RelayServer::start(&desired.listen, desired.token.clone())?;
        inner.persisted.server = Some(desired.clone());
        inner.server = Some((desired, running));
        self.save(&inner.persisted)?;
        Ok(status_of(&inner))
    }

    pub(crate) fn configure_agent(
        &self,
        server: String,
        node: String,
        token: String,
        target: Option<String>,
        remove: bool,
    ) -> io::Result<RelayStatus> {
        let server = normalize_server_addr(&server)
            .filter(|s| valid_server_addr(s))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid relay server address")
            })?;
        if !valid_node_id(&node) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid relay node id",
            ));
        }

        let mut inner = self.inner.lock().unwrap();
        if remove {
            inner.agents.retain_mut(|running| {
                if running.cfg.server == server && running.cfg.node == node {
                    running.handle.stop();
                    false
                } else {
                    true
                }
            });
            inner
                .persisted
                .agents
                .retain(|cfg| !(cfg.server == server && cfg.node == node));
            self.save(&inner.persisted)?;
            return Ok(status_of(&inner));
        }

        if token.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "relay token must not be empty",
            ));
        }
        let target = target
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "127.0.0.1:22".to_owned());
        let desired = PersistedAgent {
            server: server.clone(),
            node: node.clone(),
            token,
            target,
        };

        if inner.agents.iter().any(|r| r.cfg == desired) {
            return Ok(status_of(&inner));
        }

        // Replace any existing agent for the same (server, node).
        inner.agents.retain_mut(|running| {
            if running.cfg.server == server && running.cfg.node == node {
                running.handle.stop();
                false
            } else {
                true
            }
        });
        inner
            .persisted
            .agents
            .retain(|cfg| !(cfg.server == server && cfg.node == node));

        let handle = start_mesh_agent(&desired, &self.policy, &self.received_dir)?;
        inner.persisted.agents.push(desired.clone());
        inner.agents.push(RunningAgent {
            cfg: desired,
            handle,
        });
        self.save(&inner.persisted)?;
        Ok(status_of(&inner))
    }

    pub(crate) fn configure_policy(
        &self,
        allow_exec: Option<bool>,
        allow_send: Option<bool>,
    ) -> io::Result<RelayStatus> {
        let mut inner = self.inner.lock().unwrap();
        let mut next = inner.persisted.policy;
        if let Some(v) = allow_exec {
            next.allow_exec = v;
        }
        if let Some(v) = allow_send {
            next.allow_send = v;
        }
        inner.persisted.policy = next;
        *self.policy.lock().unwrap() = next;
        let meta = NodeMeta::current(next.allow_exec, next.allow_send, true);
        for agent in &inner.agents {
            agent.handle.update_meta(meta.clone());
        }
        self.save(&inner.persisted)?;
        Ok(status_of(&inner))
    }

    pub(crate) fn status(&self) -> RelayStatus {
        status_of(&self.inner.lock().unwrap())
    }

    /// Discovers online peers across this daemon's local Hub server and every connected outbound Hub.
    pub(crate) fn mesh_peers(&self) -> io::Result<Vec<MeshPeer>> {
        let (local_peers, remote_hubs, self_identities) = {
            let inner = self.inner.lock().unwrap();
            let local_peers = inner
                .server
                .as_ref()
                .map(|(_, s)| {
                    let hub = format!("local:{}", s.local_addr().port());
                    s.online_peers()
                        .into_iter()
                        .map(|p| peer_to_mesh(p, hub.clone(), false))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut seen_hubs = HashSet::new();
            let mut remote_hubs = Vec::new();
            let mut self_identities = HashSet::new();
            for agent in &inner.agents {
                self_identities.insert((agent.cfg.server.clone(), agent.cfg.node.clone()));
                if seen_hubs.insert((agent.cfg.server.clone(), agent.cfg.token.clone())) {
                    remote_hubs.push((agent.cfg.server.clone(), agent.cfg.token.clone()));
                }
            }
            (local_peers, remote_hubs, self_identities)
        };

        let mut all = local_peers;
        let mut last_err = None;
        let mut any_ok = !all.is_empty() || remote_hubs.is_empty();
        for (server, token) in remote_hubs {
            match list_peers(&server, &token, MESH_DISCOVERY_TIMEOUT) {
                Ok(peers) => {
                    any_ok = true;
                    for peer in peers {
                        let is_self =
                            self_identities.contains(&(server.clone(), peer.node.clone()));
                        all.push(peer_to_mesh(peer, server.clone(), is_self));
                    }
                }
                Err(err) => last_err = Some(err),
            }
        }
        if !any_ok && let Some(err) = last_err {
            return Err(err);
        }
        all.sort_by(|a, b| a.node.cmp(&b.node).then_with(|| a.hub.cmp(&b.hub)));
        Ok(all)
    }

    /// Resolves which Hub `(dial_addr, token)` can reach `target_node`.
    fn resolve_target_hub(&self, target_node: &str) -> io::Result<(String, String)> {
        if !valid_node_id(target_node) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid peer node id '{target_node}'"),
            ));
        }
        let (local_match, local_fallback, remote_hubs) = {
            let inner = self.inner.lock().unwrap();
            let local_info = inner.server.as_ref().map(|(cfg, srv)| {
                let dial = local_dial_addr(srv.local_addr());
                let has_node = srv.online_peers().iter().any(|p| p.node == target_node);
                (dial, cfg.token.clone(), has_node)
            });
            let local_match = local_info
                .as_ref()
                .filter(|(_, _, has)| *has)
                .map(|(dial, tok, _)| (dial.clone(), tok.clone()));
            let local_fallback = local_info.map(|(dial, tok, _)| (dial, tok));

            let mut seen = HashSet::new();
            let mut remote_hubs = Vec::new();
            for agent in &inner.agents {
                if seen.insert((agent.cfg.server.clone(), agent.cfg.token.clone())) {
                    remote_hubs.push((agent.cfg.server.clone(), agent.cfg.token.clone()));
                }
            }
            (local_match, local_fallback, remote_hubs)
        };

        if let Some(route) = local_match {
            return Ok(route);
        }
        if remote_hubs.is_empty() {
            return match local_fallback {
                Some(_) => Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    format!("peer '{target_node}' is offline on this hub"),
                )),
                None => Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "this daemon is not connected to any relay hub (run `retty relay join ...` or `retty relay host ...`)",
                )),
            };
        }
        if remote_hubs.len() == 1 {
            return Ok(remote_hubs.into_iter().next().unwrap());
        }
        let mut last_err = None;
        for (server, token) in &remote_hubs {
            match list_peers(server, token, MESH_DISCOVERY_TIMEOUT) {
                Ok(peers) if peers.iter().any(|p| p.node == target_node) => {
                    return Ok((server.clone(), token.clone()));
                }
                Ok(_) => {}
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotConnected,
                format!("peer '{target_node}' is offline across all connected hubs"),
            )
        }))
    }

    pub(crate) fn mesh_exec(
        &self,
        node: String,
        command: String,
        args: Vec<String>,
        cwd: Option<PathBuf>,
        timeout_secs: Option<u64>,
    ) -> io::Result<MeshExecResult> {
        let (hub, token) = self.resolve_target_hub(&node)?;
        let stream = connect_daemon(&hub, &node, &token, MESH_DIAL_TIMEOUT)?;
        remote_exec(stream, &node, &token, command, args, cwd, timeout_secs)
    }

    /// Streams a file directly from a local CLI Unix socket to a remote daemon via Hub,
    /// without buffering the whole file on disk or in RAM.
    pub(crate) fn serve_mesh_send(
        &self,
        mut unix: UnixStream,
        node: String,
        name: String,
        bytes: u64,
    ) -> io::Result<()> {
        unix.set_nonblocking(false)?;
        unix.set_read_timeout(Some(MESH_SEND_IO_TIMEOUT))?;
        unix.set_write_timeout(Some(MESH_SEND_IO_TIMEOUT))?;

        let result = (|| -> io::Result<Response> {
            Transfer::check_name(&name)?;
            if bytes > MAX_FILE_SIZE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "file exceeds the 4 GiB limit",
                ));
            }
            let (hub, token) = self.resolve_target_hub(&node)?;
            let tcp = connect_daemon(&hub, &node, &token, MESH_DIAL_TIMEOUT)?;
            let outgoing = OutgoingMeshFile::begin(tcp, &node, &token, name, bytes)?;
            write_message(&mut unix, &Response::Ack, RESPONSE_LIMIT)?;
            let sent = outgoing.stream_from(&mut unix)?;
            Ok(Response::MeshSent(sent))
        })();

        write_message(
            &mut unix,
            &result.unwrap_or_else(|err| Response::error(&err)),
            RESPONSE_LIMIT,
        )
    }

    pub(crate) fn shutdown(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some((_, mut server)) = inner.server.take() {
            server.stop();
        }
        for mut agent in inner.agents.drain(..) {
            agent.handle.stop();
        }
    }

    fn save(&self, persisted: &PersistedRelay) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if persisted.server.is_none()
            && persisted.agents.is_empty()
            && persisted.policy == MeshPolicy::default()
        {
            let _ = fs::remove_file(path);
            return Ok(());
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(persisted).map_err(io::Error::other)?;
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

fn start_mesh_agent(
    cfg: &PersistedAgent,
    policy: &Arc<Mutex<MeshPolicy>>,
    received_dir: &Path,
) -> io::Result<RelayAgent> {
    let cur_policy = *policy.lock().unwrap();
    let ctx = MeshHandlerContext {
        node: cfg.node.clone(),
        token: cfg.token.clone(),
        policy: Arc::clone(policy),
        received_dir: received_dir.to_path_buf(),
    };
    RelayAgent::start(AgentConfig {
        server: cfg.server.clone(),
        node: cfg.node.clone(),
        token: cfg.token.clone(),
        target: cfg.target.clone(),
        meta: NodeMeta::current(cur_policy.allow_exec, cur_policy.allow_send, true),
        on_daemon_stream: Some(Arc::new(move |stream| {
            handle_incoming_stream(stream, ctx.clone());
        })),
    })
}

fn status_of(inner: &Inner) -> RelayStatus {
    let online_peers = inner
        .server
        .as_ref()
        .map(|(_, s)| {
            let hub = format!("local:{}", s.local_addr().port());
            s.online_peers()
                .into_iter()
                .map(|p| peer_to_mesh(p, hub.clone(), false))
                .collect()
        })
        .unwrap_or_default();
    RelayStatus {
        server_listen: inner
            .server
            .as_ref()
            .map(|(_, s)| s.local_addr().to_string()),
        agents: inner
            .agents
            .iter()
            .map(|a| RelayAgentStatus {
                server: a.cfg.server.clone(),
                node: a.cfg.node.clone(),
                connected: a.handle.is_connected(),
            })
            .collect(),
        policy: inner.persisted.policy,
        online_peers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn daemon_relay_host_persists_server_and_agent_and_restarts_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let sock_a = dir.path().join("jump.sock");
        let sock_b = dir.path().join("node.sock");
        let token = retty_net::relay::generate_token();

        // Start Jump Server inside daemon A on an ephemeral port.
        let jump = RelayHost::open(&sock_a);
        let jump_status = jump
            .configure_server(true, Some("127.0.0.1:0".into()), Some(token.clone()))
            .unwrap();
        let listen_addr = jump_status.server_listen.clone().unwrap();
        assert!(dir.path().join("relay.json").exists());

        // Start Outbound Agent inside daemon B pointing to daemon A.
        let dir_b = tempfile::tempdir().unwrap();
        let sock_b = dir_b.path().join(sock_b.file_name().unwrap());
        let node = RelayHost::open(&sock_b);
        node.configure_agent(
            listen_addr.clone(),
            "lab-gpu".into(),
            token.clone(),
            Some("127.0.0.1:1".into()),
            false,
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while !node.status().agents.iter().any(|a| a.connected) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(node.status().agents[0].connected);
        assert_eq!(jump.status().online_peers.len(), 1);
        assert_eq!(jump.status().online_peers[0].node, "lab-gpu");
        assert!(!jump.status().online_peers[0].allow_exec);
        assert!(jump.status().online_peers[0].allow_send);

        // Policy update persists and live-propagates to the Hub.
        node.configure_policy(Some(true), None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !jump
            .status()
            .online_peers
            .iter()
            .any(|p| p.node == "lab-gpu" && p.allow_exec)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(jump.status().online_peers[0].allow_exec);

        // End-to-end probe succeeds directly against the daemon-hosted relay.
        retty_net::relay::probe_node(&listen_addr, "lab-gpu", &token, Duration::from_secs(2))
            .unwrap();

        // Simulate daemon restart on node B: reopening RelayHost auto-restores agent + policy.
        node.shutdown();
        let restarted = RelayHost::open(&sock_b);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !restarted.status().agents.iter().any(|a| a.connected) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(restarted.status().agents[0].connected);
        assert!(restarted.status().policy.allow_exec);

        restarted.shutdown();
        jump.shutdown();
    }
}
