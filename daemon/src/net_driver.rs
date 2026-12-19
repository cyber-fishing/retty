//! Unprivileged per-session transparent network driver client for `retty-daemon`.
//!
//! Coordinates Retty's pluggable network sharing modes (`auto`, `env`, `tun`) without
//! requiring privileges in `retty-daemon`:
//! - When `RETTY_NET_MODE=auto` and the optional Linux `retty-net-helper` Unix socket
//!   is reachable and reports `ebpf_ready: true`, starts an in-process `FakeDnsServer`
//!   and `TransparentBridge` (from `retty-net`) targeting `RETTY_NET_UPSTREAM`, attaches
//!   the spawned PTY child PID to its scoped cgroup v2 leaf, and strips `HTTP_PROXY` /
//!   `ALL_PROXY` env vars so every child process gets seamless transparent networking.
//! - Otherwise (helper not installed, non-Linux, `RETTY_NET_MODE=env`, or Phase-2
//!   `RETTY_NET_MODE=tun` unavailable), falls back cleanly to standard proxy env vars
//!   with zero session startup failures.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use retty_net::{FakeDnsPool, FakeDnsServer, OrigDstResolver, TransparentBridge};
use serde::{Deserialize, Serialize};

use crate::protocol::SessionId;

pub const DEFAULT_HELPER_SOCKET: &str = "/run/retty-net-helper/helper.sock";
const RPC_TIMEOUT: Duration = Duration::from_millis(400);

const PROXY_ENV_KEYS: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum HelperRequest {
    Ping,
    AttachSession {
        session_id: String,
        pid: u32,
        bridge_port: u16,
        dns_port: u16,
    },
    DetachSession {
        session_id: String,
    },
    LookupOrigDst {
        client_port: u16,
    },
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum HelperResponse {
    Pong {
        #[allow(dead_code)]
        version: String,
        ebpf_ready: bool,
        #[allow(dead_code)]
        cgroup_root: String,
    },
    Attached {
        #[allow(dead_code)]
        cgroup_id: u64,
    },
    Detached,
    OrigDst {
        ip: String,
        port: u16,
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

/// Probes whether the optional Linux `retty-net-helper` is installed and eBPF-ready.
pub fn probe_helper_at(socket: &Path) -> NetworkHelperProbe {
    let socket_path = socket.display().to_string();
    if !cfg!(target_os = "linux") {
        return NetworkHelperProbe {
            socket_path,
            helper_ready: false,
            reason: Some("eBPF transparent driver is only supported on Linux".into()),
        };
    }
    match rpc_call(socket, &HelperRequest::Ping) {
        Ok(HelperResponse::Pong { ebpf_ready, .. }) => NetworkHelperProbe {
            socket_path,
            helper_ready: ebpf_ready,
            reason: (!ebpf_ready).then(|| "retty-net-helper running without active eBPF".into()),
        },
        Ok(HelperResponse::Error { message }) => NetworkHelperProbe {
            socket_path,
            helper_ready: false,
            reason: Some(message),
        },
        Ok(_) => NetworkHelperProbe {
            socket_path,
            helper_ready: false,
            reason: Some("unexpected response from retty-net-helper".into()),
        },
        Err(_) => NetworkHelperProbe {
            socket_path,
            helper_ready: false,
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

impl OrigDstResolver for HelperOrigDstResolver {
    fn resolve(&self, client_port: u16) -> io::Result<SocketAddr> {
        match rpc_call(&self.socket, &HelperRequest::LookupOrigDst { client_port })? {
            HelperResponse::OrigDst { ip, port } => {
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

struct PendingEbpf {
    session_id: String,
    socket: PathBuf,
    bridge: TransparentBridge,
    dns: FakeDnsServer,
}

/// Prepared network configuration computed before spawning a PTY child.
pub struct PreparedSessionNetwork {
    pub driver: &'static str,
    pub reason: Option<String>,
    pub strip_proxy_env: bool,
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
        let has_proxy_env = env.iter().any(|(k, _)| is_proxy_env_key(k));
        let Some(upstream_str) = upstream_raw else {
            return Self {
                driver: if has_proxy_env { "env" } else { "disabled" },
                reason: None,
                strip_proxy_env: false,
                pending: None,
            };
        };
        let mode = get("RETTY_NET_MODE").unwrap_or("auto");
        match mode {
            "env" => Self {
                driver: "env",
                reason: None,
                strip_proxy_env: false,
                pending: None,
            },
            "tun" => Self {
                driver: "env",
                reason: Some(
                    "rootless TUN driver reserved for Phase 2 (using env fallback)".into(),
                ),
                strip_proxy_env: false,
                pending: None,
            },
            _ => {
                // `auto`: attempt Linux cgroup v2 eBPF via optional helper, else degrade to `env`.
                let Ok(upstream_addr) = upstream_str.parse::<SocketAddr>() else {
                    return Self {
                        driver: "env",
                        reason: Some(format!("invalid RETTY_NET_UPSTREAM '{upstream_str}'")),
                        strip_proxy_env: false,
                        pending: None,
                    };
                };
                if !upstream_addr.ip().is_loopback() {
                    return Self {
                        driver: "env",
                        reason: Some("RETTY_NET_UPSTREAM must be loopback".into()),
                        strip_proxy_env: false,
                        pending: None,
                    };
                }
                let probe = probe_helper_at(socket);
                if !probe.helper_ready {
                    return Self {
                        driver: "env",
                        reason: probe.reason,
                        strip_proxy_env: false,
                        pending: None,
                    };
                }
                let pool = Arc::new(Mutex::new(FakeDnsPool::default()));
                let dns = match FakeDnsServer::start(Arc::clone(&pool)) {
                    Ok(server) => server,
                    Err(err) => {
                        return Self {
                            driver: "env",
                            reason: Some(format!("fake DNS start failed: {err}")),
                            strip_proxy_env: false,
                            pending: None,
                        };
                    }
                };
                let resolver = Arc::new(HelperOrigDstResolver {
                    socket: socket.to_path_buf(),
                });
                let bridge = match TransparentBridge::start(upstream_addr, pool, resolver) {
                    Ok(bridge) => bridge,
                    Err(err) => {
                        return Self {
                            driver: "env",
                            reason: Some(format!("transparent bridge start failed: {err}")),
                            strip_proxy_env: false,
                            pending: None,
                        };
                    }
                };
                Self {
                    driver: "ebpf",
                    reason: None,
                    strip_proxy_env: true,
                    pending: Some(PendingEbpf {
                        session_id: session_id.to_string(),
                        socket: socket.to_path_buf(),
                        bridge,
                        dns,
                    }),
                }
            }
        }
    }

    /// Attaches the newly spawned PTY child `pid` to its scoped cgroup v2 leaf on the helper.
    pub fn activate_for_pid(self, pid: u32) -> Option<ActiveSessionNetwork> {
        let pending = self.pending?;
        let resp = rpc_call(
            &pending.socket,
            &HelperRequest::AttachSession {
                session_id: pending.session_id.clone(),
                pid,
                bridge_port: pending.bridge.port(),
                dns_port: pending.dns.port(),
            },
        );
        match resp {
            Ok(HelperResponse::Attached { .. }) => Some(ActiveSessionNetwork {
                session_id: pending.session_id,
                socket: pending.socket,
                _bridge: pending.bridge,
                _dns: pending.dns,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retty_net::MixedProxy;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    #[test]
    fn prepare_degrades_gracefully_without_helper_and_honors_explicit_modes() {
        let missing_sock = PathBuf::from("/tmp/retty-nonexistent-helper-test.sock");
        let id = SessionId::new_v4();

        // 1. No share env -> disabled.
        let disabled = PreparedSessionNetwork::prepare_with_socket(id, &[], &missing_sock);
        assert_eq!(disabled.driver, "disabled");
        assert!(!disabled.strip_proxy_env);

        // 2. Explicit env mode -> env without probing helper.
        let env_only = PreparedSessionNetwork::prepare_with_socket(
            id,
            &[
                ("RETTY_NET_MODE".into(), "env".into()),
                ("RETTY_NET_UPSTREAM".into(), "127.0.0.1:21000".into()),
                ("HTTP_PROXY".into(), "http://127.0.0.1:21000".into()),
            ],
            &missing_sock,
        );
        assert_eq!(env_only.driver, "env");
        assert_eq!(env_only.reason, None);
        assert!(!env_only.strip_proxy_env);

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
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn full_daemon_helper_bridge_dns_and_mixed_proxy_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("mock-helper.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        let echo_handle = thread::spawn(move || {
            if let Ok((mut s, _)) = echo.accept() {
                let mut buf = [0u8; 64];
                if let Ok(n) = s.read(&mut buf) {
                    let _ = s.write_all(&buf[..n]);
                }
            }
        });

        let proxy = MixedProxy::start_direct().unwrap();
        let attached_ports: Arc<Mutex<Option<(u16, u16)>>> = Arc::default();
        let detached: Arc<AtomicBool> = Arc::default();
        let fake_ip_slot: Arc<Mutex<Option<String>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));

        let srv_ports = Arc::clone(&attached_ports);
        let srv_detached = Arc::clone(&detached);
        let srv_fake_ip = Arc::clone(&fake_ip_slot);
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
                                "version": "1.1.1",
                                "ebpf_ready": true,
                                "cgroup_root": "/sys/fs/cgroup/retty.slice"
                            }),
                            "attach_session" => {
                                let bp = v["bridge_port"].as_u64().unwrap() as u16;
                                let dp = v["dns_port"].as_u64().unwrap() as u16;
                                *srv_ports.lock().unwrap() = Some((bp, dp));
                                serde_json::json!({"status": "attached", "cgroup_id": 42})
                            }
                            "lookup_orig_dst" => {
                                let ip = srv_fake_ip.lock().unwrap().clone().unwrap();
                                serde_json::json!({"status": "orig_dst", "ip": ip, "port": echo_port})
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
                (
                    "HTTP_PROXY".into(),
                    format!("http://127.0.0.1:{}", proxy.port()),
                ),
            ],
            &sock_path,
        );
        assert_eq!(prepared.driver, "ebpf");
        assert!(prepared.strip_proxy_env);

        let active = prepared
            .activate_for_pid(std::process::id())
            .expect("attach session");
        let (bridge_port, dns_port) = attached_ports.lock().unwrap().expect("attached ports");

        // Query FakeDnsServer for "localhost" -> receive 198.18.x.y Fake-IP.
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
        *fake_ip_slot.lock().unwrap() = Some(fake_ip);

        // Connect to TransparentBridge -> looks up Fake-IP via mock helper -> dials MixedProxy -> echo!
        let mut tcp = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], bridge_port))).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        tcp.write_all(b"ebpf-daemon-bridge").unwrap();
        let mut got = [0u8; 32];
        let m = tcp.read(&mut got).unwrap();
        assert_eq!(&got[..m], b"ebpf-daemon-bridge");
        drop(tcp);

        // Dropping ActiveSessionNetwork cleanly detaches session cgroup on helper!
        drop(active);
        assert!(detached.load(Ordering::Relaxed));

        stop.store(true, Ordering::Relaxed);
        let _ = helper_handle.join();
        let _ = echo_handle.join();
    }
}
