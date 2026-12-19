//! Unprivileged per-session transparent network driver client for `retty-daemon`.
//!
//! Coordinates Retty's pluggable network sharing modes (`auto`, `env`, `tun`) without
//! requiring privileges in `retty-daemon`:
//! - When `RETTY_NET_MODE=auto` and the optional Linux `retty-net-helper` Unix socket
//!   is reachable, reports `ebpf_ready: true`, and matches `expected_helper_build_id()`,
//!   starts an in-process dual-stack `FakeDnsServer` and `TransparentBridge` targeting
//!   `RETTY_NET_UPSTREAM`, attaches the spawned PTY child PID to its scoped cgroup v2
//!   leaf, and strips the 8 standard proxy env vars so every child process gets seamless
//!   transparent networking.
//! - Otherwise (helper not installed, build mismatch, non-Linux, `RETTY_NET_MODE=env`,
//!   or Phase-2 `RETTY_NET_MODE=tun` unavailable), falls back cleanly to standard proxy
//!   env vars with zero session startup failures and records the exact degraded reason
//!   in [`SessionNetworkInfo`].

use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use retty_net::fake_dns::DEFAULT_FAKE_DNS_CAPACITY;
use retty_net::{FakeDnsPool, FakeDnsServer, OrigDstResolver, TransparentBridge};
use serde::{Deserialize, Serialize};

use crate::protocol::{
    ActualNetDriver, RequestedNetMode, SessionId, SessionNetCapability, SessionNetHealth,
    SessionNetworkInfo,
};

pub const DEFAULT_HELPER_SOCKET: &str = "/run/retty-net-helper/helper.sock";
const RPC_TIMEOUT: Duration = Duration::from_millis(400);

const AF_INET_LINUX: u8 = 2;
const AF_INET6_LINUX: u8 = 10;

pub const PROXY_ENV_KEYS: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// Exact helper build identity expected by this daemon build (`<semver>+helper.2+<sha256>`).
pub fn expected_helper_build_id() -> &'static str {
    concat!(
        env!("CARGO_PKG_VERSION"),
        "+helper.2+",
        env!("RETTY_HELPER_BUILD_FINGERPRINT")
    )
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum HelperRequest {
    Ping,
    AttachSession {
        session_id: String,
        pid: u32,
        bridge_port: u16,
        dns_port: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        bridge6_port: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        dns6_port: Option<u16>,
        block_ipv6: bool,
    },
    DetachSession {
        session_id: String,
    },
    LookupOrigDst {
        client_port: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        family: Option<u8>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum HelperResponse {
    Pong {
        version: String,
        #[serde(default)]
        build: Option<String>,
        ebpf_ready: bool,
        #[serde(default)]
        ipv6_ready: bool,
        #[allow(dead_code)]
        cgroup_root: String,
    },
    Attached {
        cgroup_id: u64,
        #[serde(default)]
        ipv6_active: bool,
    },
    Detached,
    OrigDst {
        ip: String,
        port: u16,
        #[serde(default)]
        #[allow(dead_code)]
        cgroup_id: Option<u64>,
    },
    Error {
        message: String,
    },
}

/// Machine-readable summary exposed via `retty context --json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NetworkHelperProbe {
    pub socket_path: String,
    pub helper_ready: bool,
    pub ipv6_ready: bool,
    pub running_version: Option<String>,
    pub running_build: Option<String>,
    pub expected_build: String,
    pub build_matches: bool,
    pub reason: Option<String>,
}

pub fn helper_socket_path() -> PathBuf {
    std::env::var_os("RETTY_NET_HELPER_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_HELPER_SOCKET))
}

fn rpc_call(socket: &Path, req: &HelperRequest) -> io::Result<HelperResponse> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(RPC_TIMEOUT))?;
    stream.set_write_timeout(Some(RPC_TIMEOUT))?;
    let mut payload = serde_json::to_string(req).map_err(io::Error::other)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    serde_json::from_str(line.trim()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Probes whether the optional Linux `retty-net-helper` is installed, eBPF-ready,
/// and running the exact build expected by this daemon.
pub fn probe_helper_at(socket: &Path) -> NetworkHelperProbe {
    probe_helper_at_with_expected(socket, expected_helper_build_id())
}

pub fn probe_helper_at_with_expected(socket: &Path, expected_build: &str) -> NetworkHelperProbe {
    let socket_path = socket.display().to_string();
    let expected = expected_build.to_owned();
    if !cfg!(target_os = "linux") {
        return NetworkHelperProbe {
            socket_path,
            helper_ready: false,
            ipv6_ready: false,
            running_version: None,
            running_build: None,
            expected_build: expected,
            build_matches: false,
            reason: Some("eBPF transparent driver is only supported on Linux".into()),
        };
    }
    match rpc_call(socket, &HelperRequest::Ping) {
        Ok(HelperResponse::Pong {
            version,
            build,
            ebpf_ready,
            ipv6_ready,
            ..
        }) => {
            let build_matches = build.as_deref() == Some(expected_build);
            let helper_ready = ebpf_ready && build_matches;
            let reason = if !ebpf_ready {
                Some("retty-net-helper running without active eBPF".into())
            } else if !build_matches {
                let running = build.as_deref().unwrap_or(version.as_str());
                Some(format!(
                    "retty-net-helper build mismatch (running {running}; update helper for eBPF)"
                ))
            } else {
                None
            };
            NetworkHelperProbe {
                socket_path,
                helper_ready,
                ipv6_ready: helper_ready && ipv6_ready,
                running_version: Some(version),
                running_build: build,
                expected_build: expected,
                build_matches,
                reason,
            }
        }
        Ok(HelperResponse::Error { message }) => NetworkHelperProbe {
            socket_path,
            helper_ready: false,
            ipv6_ready: false,
            running_version: None,
            running_build: None,
            expected_build: expected,
            build_matches: false,
            reason: Some(message),
        },
        Ok(_) => NetworkHelperProbe {
            socket_path,
            helper_ready: false,
            ipv6_ready: false,
            running_version: None,
            running_build: None,
            expected_build: expected,
            build_matches: false,
            reason: Some("unexpected response from retty-net-helper".into()),
        },
        Err(_) => NetworkHelperProbe {
            socket_path,
            helper_ready: false,
            ipv6_ready: false,
            running_version: None,
            running_build: None,
            expected_build: expected,
            build_matches: false,
            reason: Some("retty-net-helper not installed (fallback to env proxy)".into()),
        },
    }
}

pub fn probe_helper() -> NetworkHelperProbe {
    probe_helper_at(&helper_socket_path())
}

struct HelperOrigDstResolver {
    socket: PathBuf,
}

impl HelperOrigDstResolver {
    fn lookup(&self, client_port: u16, family: Option<u8>) -> io::Result<SocketAddr> {
        match rpc_call(
            &self.socket,
            &HelperRequest::LookupOrigDst {
                client_port,
                family,
            },
        )? {
            HelperResponse::OrigDst { ip, port, .. } => {
                let parsed: IpAddr = ip
                    .parse()
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid orig ip"))?;
                Ok(SocketAddr::new(parsed, port))
            }
            HelperResponse::Error { message } => {
                Err(io::Error::new(io::ErrorKind::NotFound, message))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected lookup_orig_dst response",
            )),
        }
    }
}

impl OrigDstResolver for HelperOrigDstResolver {
    fn resolve(&self, client_port: u16) -> io::Result<SocketAddr> {
        self.lookup(client_port, Some(AF_INET_LINUX))
    }

    fn resolve_peer(&self, peer: SocketAddr) -> io::Result<SocketAddr> {
        let family = if peer.is_ipv6() {
            AF_INET6_LINUX
        } else {
            AF_INET_LINUX
        };
        self.lookup(peer.port(), Some(family))
    }
}

struct PendingEbpf {
    session_id: String,
    socket: PathBuf,
    bridge: TransparentBridge,
    dns: FakeDnsServer,
    pool: Arc<Mutex<FakeDnsPool>>,
    ipv6_ready: bool,
    ipv6_degrade_reason: Option<String>,
}

/// Prepared network configuration computed before spawning a PTY child.
pub struct PreparedSessionNetwork {
    pub driver: &'static str,
    pub reason: Option<String>,
    pub strip_proxy_env: bool,
    pub network: SessionNetworkInfo,
    pending: Option<PendingEbpf>,
}

/// Live per-session transparent bridge + cgroup attachment; cleans up on Drop.
pub struct ActiveSessionNetwork {
    session_id: String,
    socket: PathBuf,
    _bridge: TransparentBridge,
    _dns: FakeDnsServer,
}

impl Drop for ActiveSessionNetwork {
    fn drop(&mut self) {
        let _ = rpc_call(
            &self.socket,
            &HelperRequest::DetachSession {
                session_id: self.session_id.clone(),
            },
        );
    }
}

pub fn is_proxy_env_key(key: &str) -> bool {
    PROXY_ENV_KEYS.contains(&key)
}

fn parse_proxy_port_from_env(env: &[(String, String)]) -> Option<u16> {
    for key in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        if let Some((_, val)) = env.iter().rev().find(|(k, _)| k == key) {
            let trimmed = val.trim().trim_end_matches('/');
            let hostport = trimmed.rsplit_once("://").map_or(trimmed, |(_, rest)| rest);
            if let Some((_, port_str)) = hostport.rsplit_once(':')
                && let Ok(port) = port_str.parse::<u16>()
                && port > 0
            {
                return Some(port);
            }
        }
    }
    None
}

impl PreparedSessionNetwork {
    pub fn prepare(session_id: SessionId, env: &[(String, String)]) -> Self {
        Self::prepare_with_socket(session_id, env, &helper_socket_path())
    }

    pub fn prepare_with_socket(
        session_id: SessionId,
        env: &[(String, String)],
        socket: &Path,
    ) -> Self {
        let get = |name: &str| {
            env.iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let upstream_raw = get("RETTY_NET_UPSTREAM");
        let upstream_generation = get("RETTY_NET_GENERATION")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let has_proxy_env = env.iter().any(|(k, _)| is_proxy_env_key(k));

        let Some(upstream_str) = upstream_raw else {
            if has_proxy_env {
                let port = parse_proxy_port_from_env(env);
                return Self {
                    driver: "env",
                    reason: None,
                    strip_proxy_env: false,
                    network: SessionNetworkInfo {
                        requested: RequestedNetMode::EnvOnly,
                        actual_driver: ActualNetDriver::Env,
                        health: SessionNetHealth::Working,
                        capability: SessionNetCapability::DualStack,
                        reason: None,
                        upstream_port: port,
                        upstream_generation,
                        cgroup_id: None,
                    },
                    pending: None,
                };
            }
            return Self {
                driver: "disabled",
                reason: None,
                strip_proxy_env: false,
                network: SessionNetworkInfo {
                    requested: RequestedNetMode::Off,
                    actual_driver: ActualNetDriver::None,
                    health: SessionNetHealth::NotShared,
                    capability: SessionNetCapability::None,
                    reason: None,
                    upstream_port: None,
                    upstream_generation: 0,
                    cgroup_id: None,
                },
                pending: None,
            };
        };

        let upstream_addr = upstream_str.parse::<SocketAddr>().ok();
        let upstream_port = upstream_addr
            .map(|a| a.port())
            .or_else(|| parse_proxy_port_from_env(env));
        let mode = get("RETTY_NET_MODE").unwrap_or("auto");

        match mode {
            "env" => Self {
                driver: "env",
                reason: None,
                strip_proxy_env: false,
                network: SessionNetworkInfo {
                    requested: RequestedNetMode::EnvOnly,
                    actual_driver: ActualNetDriver::Env,
                    health: SessionNetHealth::Working,
                    capability: SessionNetCapability::DualStack,
                    reason: None,
                    upstream_port,
                    upstream_generation,
                    cgroup_id: None,
                },
                pending: None,
            },
            "tun" => {
                let reason =
                    "rootless TUN driver reserved for Phase 2 (using env fallback)".to_owned();
                Self {
                    driver: "env",
                    reason: Some(reason.clone()),
                    strip_proxy_env: false,
                    network: SessionNetworkInfo {
                        requested: RequestedNetMode::Tun,
                        actual_driver: ActualNetDriver::Env,
                        health: SessionNetHealth::Degraded,
                        capability: SessionNetCapability::DualStack,
                        reason: Some(reason),
                        upstream_port,
                        upstream_generation,
                        cgroup_id: None,
                    },
                    pending: None,
                }
            }
            _ => {
                // `auto`: attempt Linux cgroup v2 eBPF via optional helper, else degrade to `env`.
                let Some(upstream_addr) = upstream_addr else {
                    let reason = format!("invalid RETTY_NET_UPSTREAM '{upstream_str}'");
                    return Self::degraded_env(
                        RequestedNetMode::Auto,
                        reason,
                        upstream_port,
                        upstream_generation,
                    );
                };
                if !upstream_addr.ip().is_loopback() {
                    return Self::degraded_env(
                        RequestedNetMode::Auto,
                        "RETTY_NET_UPSTREAM must be loopback".into(),
                        upstream_port,
                        upstream_generation,
                    );
                }
                let probe = probe_helper_at(socket);
                if !probe.helper_ready {
                    return Self::degraded_env(
                        RequestedNetMode::Auto,
                        probe
                            .reason
                            .unwrap_or_else(|| "retty-net-helper unavailable".into()),
                        upstream_port,
                        upstream_generation,
                    );
                }
                let pool = Arc::new(Mutex::new(FakeDnsPool::with_capacity_and_ipv6(
                    DEFAULT_FAKE_DNS_CAPACITY,
                    probe.ipv6_ready,
                )));
                let dns = if probe.ipv6_ready {
                    FakeDnsServer::start_dual_stack(Arc::clone(&pool))
                } else {
                    FakeDnsServer::start(Arc::clone(&pool))
                };
                let dns = match dns {
                    Ok(server) => server,
                    Err(err) => {
                        return Self::degraded_env(
                            RequestedNetMode::Auto,
                            format!("fake DNS start failed: {err}"),
                            upstream_port,
                            upstream_generation,
                        );
                    }
                };
                let resolver = Arc::new(HelperOrigDstResolver {
                    socket: socket.to_path_buf(),
                });
                let bridge = if probe.ipv6_ready {
                    TransparentBridge::start_dual_stack(upstream_addr, Arc::clone(&pool), resolver)
                } else {
                    TransparentBridge::start(upstream_addr, Arc::clone(&pool), resolver)
                };
                let bridge = match bridge {
                    Ok(bridge) => bridge,
                    Err(err) => {
                        return Self::degraded_env(
                            RequestedNetMode::Auto,
                            format!("transparent bridge start failed: {err}"),
                            upstream_port,
                            upstream_generation,
                        );
                    }
                };
                let ipv6_listeners_ready =
                    probe.ipv6_ready && dns.port6().is_some() && bridge.port6().is_some();
                if !ipv6_listeners_ready {
                    pool.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .set_ipv6_enabled(false);
                }
                let ipv6_degrade_reason = if !probe.ipv6_ready {
                    Some("IPv6 eBPF hooks unavailable on host; IPv4-only eBPF active".into())
                } else if !ipv6_listeners_ready {
                    Some("IPv6 loopback [::1] unavailable; IPv4-only eBPF active".into())
                } else {
                    None
                };
                let capability = if ipv6_listeners_ready {
                    SessionNetCapability::DualStack
                } else {
                    SessionNetCapability::Ipv4Only
                };
                Self {
                    driver: "ebpf",
                    reason: ipv6_degrade_reason.clone(),
                    strip_proxy_env: true,
                    network: SessionNetworkInfo {
                        requested: RequestedNetMode::Auto,
                        actual_driver: ActualNetDriver::Ebpf,
                        health: SessionNetHealth::Working,
                        capability,
                        reason: ipv6_degrade_reason.clone(),
                        upstream_port,
                        upstream_generation,
                        cgroup_id: None,
                    },
                    pending: Some(PendingEbpf {
                        session_id: session_id.to_string(),
                        socket: socket.to_path_buf(),
                        bridge,
                        dns,
                        pool,
                        ipv6_ready: ipv6_listeners_ready,
                        ipv6_degrade_reason,
                    }),
                }
            }
        }
    }

    fn degraded_env(
        requested: RequestedNetMode,
        reason: String,
        upstream_port: Option<u16>,
        upstream_generation: u64,
    ) -> Self {
        Self {
            driver: "env",
            reason: Some(reason.clone()),
            strip_proxy_env: false,
            network: SessionNetworkInfo {
                requested,
                actual_driver: ActualNetDriver::Env,
                health: SessionNetHealth::Degraded,
                capability: SessionNetCapability::DualStack,
                reason: Some(reason),
                upstream_port,
                upstream_generation,
                cgroup_id: None,
            },
            pending: None,
        }
    }

    /// Attaches the newly spawned PTY child `pid` to its scoped cgroup v2 leaf on the helper.
    ///
    /// Returns the live handle (if eBPF attached) alongside the authoritative
    /// [`SessionNetworkInfo`] stored on `SessionInfo`. An attach failure NEVER reports
    /// `ActualNetDriver::Ebpf + SessionNetHealth::Working`.
    pub fn activate_for_pid(
        mut self,
        pid: u32,
    ) -> (Option<ActiveSessionNetwork>, SessionNetworkInfo) {
        let Some(pending) = self.pending.take() else {
            return (None, self.network);
        };
        let bridge6_port = pending.ipv6_ready.then(|| pending.bridge.port6()).flatten();
        let dns6_port = pending.ipv6_ready.then(|| pending.dns.port6()).flatten();
        let resp = rpc_call(
            &pending.socket,
            &HelperRequest::AttachSession {
                session_id: pending.session_id.clone(),
                pid,
                bridge_port: pending.bridge.port(),
                dns_port: pending.dns.port(),
                bridge6_port,
                dns6_port,
                // Always fail closed on external IPv6 when IPv6 hooks/bridge aren't active
                // so traffic never silently bypasses via the remote host's IPv6 route (#33).
                block_ipv6: true,
            },
        );
        match resp {
            Ok(HelperResponse::Attached {
                cgroup_id,
                ipv6_active,
            }) => {
                let dual_stack = ipv6_active && pending.ipv6_ready;
                if !dual_stack {
                    pending
                        .pool
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .set_ipv6_enabled(false);
                }
                self.network.actual_driver = ActualNetDriver::Ebpf;
                self.network.health = SessionNetHealth::Working;
                self.network.cgroup_id = Some(cgroup_id);
                if dual_stack {
                    self.network.capability = SessionNetCapability::DualStack;
                    self.network.reason = None;
                } else {
                    self.network.capability = SessionNetCapability::Ipv4Only;
                    self.network.reason = pending.ipv6_degrade_reason.or_else(|| {
                        Some("IPv6 transparent hooks inactive; IPv4-only eBPF active".into())
                    });
                }
                (
                    Some(ActiveSessionNetwork {
                        session_id: pending.session_id,
                        socket: pending.socket,
                        _bridge: pending.bridge,
                        _dns: pending.dns,
                    }),
                    self.network,
                )
            }
            Ok(HelperResponse::Error { message }) => {
                self.network.actual_driver = ActualNetDriver::None;
                self.network.health = SessionNetHealth::Degraded;
                self.network.capability = SessionNetCapability::None;
                self.network.cgroup_id = None;
                self.network.reason = Some(format!("eBPF cgroup attach failed: {message}"));
                (None, self.network)
            }
            Ok(_) => {
                self.network.actual_driver = ActualNetDriver::None;
                self.network.health = SessionNetHealth::Degraded;
                self.network.capability = SessionNetCapability::None;
                self.network.cgroup_id = None;
                self.network.reason =
                    Some("eBPF cgroup attach failed: unexpected helper reply".into());
                (None, self.network)
            }
            Err(err) => {
                self.network.actual_driver = ActualNetDriver::None;
                self.network.health = SessionNetHealth::Degraded;
                self.network.capability = SessionNetCapability::None;
                self.network.cgroup_id = None;
                self.network.reason = Some(format!("eBPF cgroup attach failed: {err}"));
                (None, self.network)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use retty_net::MixedProxy;
    #[cfg(target_os = "linux")]
    use std::io::Read;
    #[cfg(target_os = "linux")]
    use std::net::{Ipv6Addr, TcpListener, TcpStream, UdpSocket};
    #[cfg(target_os = "linux")]
    use std::os::unix::net::UnixListener;
    #[cfg(target_os = "linux")]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(target_os = "linux")]
    use std::thread;

    #[test]
    fn prepare_degrades_gracefully_without_helper_and_honors_explicit_modes() {
        let missing_sock = PathBuf::from("/tmp/retty-nonexistent-helper-test.sock");
        let id = SessionId::new_v4();

        // 1. No share env -> disabled / NotShared.
        let disabled = PreparedSessionNetwork::prepare_with_socket(id, &[], &missing_sock);
        assert_eq!(disabled.driver, "disabled");
        assert!(!disabled.strip_proxy_env);
        assert_eq!(disabled.network.requested, RequestedNetMode::Off);
        assert_eq!(disabled.network.actual_driver, ActualNetDriver::None);
        assert_eq!(disabled.network.health, SessionNetHealth::NotShared);

        // 2. Explicit env mode -> env Working without probing helper.
        let env_only = PreparedSessionNetwork::prepare_with_socket(
            id,
            &[
                ("RETTY_NET_MODE".into(), "env".into()),
                ("RETTY_NET_UPSTREAM".into(), "127.0.0.1:21000".into()),
                ("RETTY_NET_GENERATION".into(), "4".into()),
                ("HTTP_PROXY".into(), "http://127.0.0.1:21000".into()),
            ],
            &missing_sock,
        );
        assert_eq!(env_only.driver, "env");
        assert_eq!(env_only.reason, None);
        assert!(!env_only.strip_proxy_env);
        assert_eq!(env_only.network.requested, RequestedNetMode::EnvOnly);
        assert_eq!(env_only.network.actual_driver, ActualNetDriver::Env);
        assert_eq!(env_only.network.health, SessionNetHealth::Working);
        assert_eq!(env_only.network.upstream_port, Some(21000));
        assert_eq!(env_only.network.upstream_generation, 4);

        // 3. Auto mode without helper -> graceful degrade to env with reason.
        let degraded = PreparedSessionNetwork::prepare_with_socket(
            id,
            &[
                ("RETTY_NET_MODE".into(), "auto".into()),
                ("RETTY_NET_UPSTREAM".into(), "127.0.0.1:21000".into()),
                ("HTTP_PROXY".into(), "http://127.0.0.1:21000".into()),
            ],
            &missing_sock,
        );
        assert_eq!(degraded.driver, "env");
        assert!(degraded.reason.is_some());
        assert!(!degraded.strip_proxy_env);
        assert_eq!(degraded.network.requested, RequestedNetMode::Auto);
        assert_eq!(degraded.network.actual_driver, ActualNetDriver::Env);
        assert_eq!(degraded.network.health, SessionNetHealth::Degraded);

        // 4. Reserved TUN mode -> graceful degrade to env in Phase 1.
        let tun_degraded = PreparedSessionNetwork::prepare_with_socket(
            id,
            &[
                ("RETTY_NET_MODE".into(), "tun".into()),
                ("RETTY_NET_UPSTREAM".into(), "127.0.0.1:21000".into()),
            ],
            &missing_sock,
        );
        assert_eq!(tun_degraded.driver, "env");
        assert!(tun_degraded.reason.unwrap().contains("Phase 2"));
        assert_eq!(tun_degraded.network.requested, RequestedNetMode::Tun);
        assert_eq!(tun_degraded.network.health, SessionNetHealth::Degraded);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn build_mismatch_degrades_to_env_and_attach_failure_never_reports_ebpf_working() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("mismatch-helper.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let fail_attach = Arc::new(AtomicBool::new(false));
        let srv_stop = Arc::clone(&stop);
        let srv_fail = Arc::clone(&fail_attach);
        let match_build = Arc::new(AtomicBool::new(false));
        let srv_match = Arc::clone(&match_build);

        let handle = thread::spawn(move || {
            while !srv_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut line = String::new();
                        let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                        let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                        let reply = match v["op"].as_str().unwrap() {
                            "ping" => {
                                let build = if srv_match.load(Ordering::Relaxed) {
                                    expected_helper_build_id()
                                } else {
                                    "1.2.0+helper.2+0000000000000000"
                                };
                                serde_json::json!({
                                    "status": "pong",
                                    "version": env!("CARGO_PKG_VERSION"),
                                    "build": build,
                                    "ebpf_ready": true,
                                    "ipv6_ready": true,
                                    "cgroup_root": "/sys/fs/cgroup/retty.slice"
                                })
                            }
                            "attach_session" => {
                                if srv_fail.load(Ordering::Relaxed) {
                                    serde_json::json!({"status": "error", "message": "cgroup write EPERM"})
                                } else {
                                    serde_json::json!({"status": "attached", "cgroup_id": 7, "ipv6_active": true})
                                }
                            }
                            _ => serde_json::json!({"status": "detached"}),
                        };
                        let _ = stream.write_all(format!("{reply}\n").as_bytes());
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let env = vec![
            ("RETTY_NET_MODE".into(), "auto".into()),
            ("RETTY_NET_UPSTREAM".into(), "127.0.0.1:21000".into()),
            ("HTTP_PROXY".into(), "http://127.0.0.1:21000".into()),
        ];

        // 1. Same semver, mismatched build fingerprint -> must degrade to Env!
        let mismatch =
            PreparedSessionNetwork::prepare_with_socket(SessionId::new_v4(), &env, &sock_path);
        assert_eq!(mismatch.driver, "env");
        assert_eq!(mismatch.network.actual_driver, ActualNetDriver::Env);
        assert_eq!(mismatch.network.health, SessionNetHealth::Degraded);
        assert!(
            mismatch
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("mismatch")
        );

        // 2. Matching build, but AttachSession fails -> MUST NOT report Ebpf + Working!
        match_build.store(true, Ordering::Relaxed);
        fail_attach.store(true, Ordering::Relaxed);
        let prep =
            PreparedSessionNetwork::prepare_with_socket(SessionId::new_v4(), &env, &sock_path);
        assert_eq!(prep.driver, "ebpf");
        let (active, info) = prep.activate_for_pid(std::process::id());
        assert!(active.is_none());
        assert_eq!(info.actual_driver, ActualNetDriver::None);
        assert_eq!(info.health, SessionNetHealth::Degraded);
        assert_eq!(info.cgroup_id, None);
        assert!(info.reason.as_deref().unwrap_or("").contains("EPERM"));

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn full_daemon_helper_bridge_dns_and_mixed_proxy_round_trip_dual_stack() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("mock-helper.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        let echo_handle = thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut s, _)) = echo.accept() {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = s.read(&mut buf) {
                        let _ = s.write_all(&buf[..n]);
                    }
                }
            }
        });

        #[derive(Clone, Copy)]
        struct AttachedPorts {
            bridge: u16,
            dns: u16,
            bridge6: Option<u16>,
            dns6: Option<u16>,
            block_ipv6: bool,
        }
        let proxy = MixedProxy::start_direct().unwrap();
        let attached_ports: Arc<Mutex<Option<AttachedPorts>>> = Arc::default();
        let detached: Arc<AtomicBool> = Arc::default();
        let fake_v4_slot: Arc<Mutex<Option<String>>> = Arc::default();
        let fake_v6_slot: Arc<Mutex<Option<String>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));

        let srv_ports = Arc::clone(&attached_ports);
        let srv_detached = Arc::clone(&detached);
        let srv_v4 = Arc::clone(&fake_v4_slot);
        let srv_v6 = Arc::clone(&fake_v6_slot);
        let srv_stop = Arc::clone(&stop);
        let helper_handle = thread::spawn(move || {
            while !srv_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let mut line = String::new();
                        let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                        let v: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                        let reply = match v["op"].as_str().unwrap() {
                            "ping" => serde_json::json!({
                                "status": "pong",
                                "version": env!("CARGO_PKG_VERSION"),
                                "build": expected_helper_build_id(),
                                "ebpf_ready": true,
                                "ipv6_ready": true,
                                "cgroup_root": "/sys/fs/cgroup/retty.slice"
                            }),
                            "attach_session" => {
                                let bp = v["bridge_port"].as_u64().unwrap() as u16;
                                let dp = v["dns_port"].as_u64().unwrap() as u16;
                                let bp6 = v
                                    .get("bridge6_port")
                                    .and_then(|x| x.as_u64())
                                    .map(|x| x as u16);
                                let dp6 = v
                                    .get("dns6_port")
                                    .and_then(|x| x.as_u64())
                                    .map(|x| x as u16);
                                let blk = v
                                    .get("block_ipv6")
                                    .and_then(|x| x.as_bool())
                                    .unwrap_or(false);
                                *srv_ports.lock().unwrap() = Some(AttachedPorts {
                                    bridge: bp,
                                    dns: dp,
                                    bridge6: bp6,
                                    dns6: dp6,
                                    block_ipv6: blk,
                                });
                                serde_json::json!({
                                    "status": "attached",
                                    "cgroup_id": 42,
                                    "ipv6_active": bp6.is_some() && dp6.is_some()
                                })
                            }
                            "lookup_orig_dst" => {
                                let fam = v.get("family").and_then(|x| x.as_u64()).unwrap_or(2);
                                let ip = if fam == 10 {
                                    srv_v6.lock().unwrap().clone().unwrap()
                                } else {
                                    srv_v4.lock().unwrap().clone().unwrap()
                                };
                                serde_json::json!({"status": "orig_dst", "ip": ip, "port": echo_port, "cgroup_id": 42})
                            }
                            "detach_session" => {
                                srv_detached.store(true, Ordering::Relaxed);
                                serde_json::json!({"status": "detached"})
                            }
                            _ => serde_json::json!({"status": "error", "message": "unknown"}),
                        };
                        let _ = stream.write_all(format!("{reply}\n").as_bytes());
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let id = SessionId::new_v4();
        let prepared = PreparedSessionNetwork::prepare_with_socket(
            id,
            &[
                ("RETTY_NET_MODE".into(), "auto".into()),
                (
                    "RETTY_NET_UPSTREAM".into(),
                    format!("127.0.0.1:{}", proxy.port()),
                ),
                ("RETTY_NET_GENERATION".into(), "7".into()),
                (
                    "HTTP_PROXY".into(),
                    format!("http://127.0.0.1:{}", proxy.port()),
                ),
            ],
            &sock_path,
        );
        assert_eq!(prepared.driver, "ebpf");
        assert!(prepared.strip_proxy_env);

        let (active, net_info) = prepared.activate_for_pid(std::process::id());
        let active = active.expect("attach session");
        assert_eq!(net_info.actual_driver, ActualNetDriver::Ebpf);
        assert_eq!(net_info.health, SessionNetHealth::Working);
        assert_eq!(net_info.cgroup_id, Some(42));
        assert_eq!(net_info.upstream_port, Some(proxy.port()));
        assert_eq!(net_info.upstream_generation, 7);

        let AttachedPorts {
            bridge: bridge_port,
            dns: dns_port,
            bridge6: bridge6_port,
            dns6: dns6_port,
            block_ipv6,
        } = attached_ports.lock().unwrap().expect("attached ports");
        assert!(block_ipv6);

        // 1. Query FakeDnsServer (A) for "localhost" -> 198.18.x.y Fake-IP -> bridge v4 -> MixedProxy -> echo.
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut query = vec![0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
        query.push(9);
        query.extend_from_slice(b"localhost");
        query.extend_from_slice(&[0, 0, 1, 0, 1]);
        udp.send_to(&query, SocketAddr::from(([127, 0, 0, 1], dns_port)))
            .unwrap();
        let mut resp = [0u8; 256];
        let (n, _) = udp.recv_from(&mut resp).unwrap();
        let fake_ip = format!(
            "{}.{}.{}.{}",
            resp[n - 4],
            resp[n - 3],
            resp[n - 2],
            resp[n - 1]
        );
        assert!(fake_ip.starts_with("198.18.") || fake_ip.starts_with("198.19."));
        *fake_v4_slot.lock().unwrap() = Some(fake_ip);

        let mut tcp = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], bridge_port))).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        tcp.write_all(b"ebpf-daemon-bridge").unwrap();
        let mut got = [0u8; 32];
        let m = tcp.read(&mut got).unwrap();
        assert_eq!(&got[..m], b"ebpf-daemon-bridge");
        drop(tcp);

        // 2. If host supports IPv6 loopback, verify AAAA -> Fake-IPv6 -> bridge v6 -> MixedProxy -> echo!
        if let (Some(bp6), Some(dp6)) = (bridge6_port, dns6_port) {
            assert_eq!(net_info.capability, SessionNetCapability::DualStack);
            let udp6 = UdpSocket::bind("[::1]:0").unwrap();
            udp6.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut q6 = vec![0x56, 0x78, 0x01, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
            q6.push(9);
            q6.extend_from_slice(b"localhost");
            q6.extend_from_slice(&[0, 0, 28, 0, 1]); // root label + QTYPE=AAAA + QCLASS=IN
            udp6.send_to(&q6, SocketAddr::from((Ipv6Addr::LOCALHOST, dp6)))
                .unwrap();
            let (n6, _) = udp6.recv_from(&mut resp).unwrap();
            let ip6 = Ipv6Addr::from(<[u8; 16]>::try_from(&resp[n6 - 16..n6]).unwrap());
            assert!(retty_net::is_fake_ipv6(ip6));
            *fake_v6_slot.lock().unwrap() = Some(ip6.to_string());

            let mut tcp6 =
                TcpStream::connect(SocketAddr::from((Ipv6Addr::LOCALHOST, bp6))).unwrap();
            tcp6.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            tcp6.write_all(b"ebpf-v6-bridge").unwrap();
            let m6 = tcp6.read(&mut got).unwrap();
            assert_eq!(&got[..m6], b"ebpf-v6-bridge");
            drop(tcp6);
        }

        drop(active);
        assert!(detached.load(Ordering::Relaxed));

        stop.store(true, Ordering::Relaxed);
        let _ = helper_handle.join();
        let _ = echo_handle.join();
    }
}
