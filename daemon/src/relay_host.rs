//! Built-in jump/relay server and outbound mirror-agent hosting inside `retty-daemon`.
//!
//! Configuration is persisted with `0600` permissions in `<daemon_dir>/relay.json`
//! beside `daemon.sock` so both the Jump Server listener and any intranet outbound
//! mirror connections survive terminal closes and daemon restarts/upgrades.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use retty_net::relay::{
    AgentConfig, DEFAULT_RELAY_PORT, RelayAgent, RelayServer, normalize_server_addr, valid_node_id,
    valid_server_addr,
};
use serde::{Deserialize, Serialize};

/// Live status of one outbound mirror agent hosted by this daemon.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayAgentStatus {
    pub server: String,
    pub node: String,
    pub connected: bool,
}

/// Live relay summary reported by `Request::RelayStatus`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayStatus {
    /// Bound listen address if this daemon is serving as a jump/relay server.
    pub server_listen: Option<String>,
    /// Outbound mirror agents hosted by this daemon.
    pub agents: Vec<RelayAgentStatus>,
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
    inner: Mutex<Inner>,
}

impl RelayHost {
    /// Disabled no-op host (used by private PTY holder processes).
    pub(crate) fn disabled() -> Self {
        Self {
            path: None,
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
        let persisted: PersistedRelay = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();

        let server = persisted.server.as_ref().and_then(|cfg| {
            RelayServer::start(&cfg.listen, cfg.token.clone())
                .ok()
                .map(|running| (cfg.clone(), running))
        });

        let mut agents = Vec::new();
        for cfg in &persisted.agents {
            if let Ok(handle) = RelayAgent::start(AgentConfig {
                server: cfg.server.clone(),
                node: cfg.node.clone(),
                token: cfg.token.clone(),
                target: cfg.target.clone(),
            }) {
                agents.push(RunningAgent {
                    cfg: cfg.clone(),
                    handle,
                });
            }
        }

        Self {
            path: Some(path),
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
            target: target.clone(),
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

        let handle = RelayAgent::start(AgentConfig {
            server,
            node,
            token: desired.token.clone(),
            target,
        })?;
        inner.persisted.agents.push(desired.clone());
        inner.agents.push(RunningAgent {
            cfg: desired,
            handle,
        });
        self.save(&inner.persisted)?;
        Ok(status_of(&inner))
    }

    pub(crate) fn status(&self) -> RelayStatus {
        status_of(&self.inner.lock().unwrap())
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
        if persisted.server.is_none() && persisted.agents.is_empty() {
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

fn status_of(inner: &Inner) -> RelayStatus {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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

        // End-to-end probe succeeds directly against the daemon-hosted relay.
        retty_net::relay::probe_node(&listen_addr, "lab-gpu", &token, Duration::from_secs(2))
            .unwrap();

        // Simulate daemon restart on node B: reopening RelayHost auto-restores the agent.
        node.shutdown();
        let restarted = RelayHost::open(&sock_b);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !restarted.status().agents.iter().any(|a| a.connected) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(restarted.status().agents[0].connected);

        restarted.shutdown();
        jump.shutdown();
    }
}
