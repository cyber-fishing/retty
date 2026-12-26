//! Linux Unix domain socket RPC server for `retty-net-helper`.
//!
//! Security boundaries:
//! - Authenticates every connecting client via kernel `SO_PEERCRED` (`uid`, `pid`).
//! - Verifies `/proc/<target_pid>/status` real UID matches the caller's `SO_PEERCRED.uid`
//!   (unless caller is root `uid == 0`) so no user can attach another user's process.
//! - Scopes every cgroup directory strictly under `<cgroup_root>/session-<uid>-<session_id>`.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::bpf_maps::{BpfBackend, CgroupCfg, RETTY_CG_FLAG_BLOCK_IPV6};
use crate::protocol::{
    HelperRequest, HelperResponse, MAX_RPC_LINE_BYTES, build_id, valid_session_id,
};

#[derive(Clone, Copy, Debug)]
struct PeerCred {
    uid: u32,
}

fn peer_cred(stream: &UnixStream) -> io::Result<PeerCred> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PeerCred { uid: cred.uid })
}

/// Reads the real UID of `pid` from `/proc/<pid>/status`.
fn process_real_uid(pid: u32) -> io::Result<u32> {
    let content = fs::read_to_string(format!("/proc/{pid}/status"))?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Uid:")
            && let Some(first) = rest.split_whitespace().next()
            && let Ok(uid) = first.parse::<u32>()
        {
            return Ok(uid);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("cannot determine Uid for pid {pid}"),
    ))
}

struct SessionEntry {
    cgroup_dir: PathBuf,
    cgroup_id: u64,
}

/// Shared state for `retty-net-helper serve`.
pub struct HelperServer {
    socket_path: PathBuf,
    cgroup_root: PathBuf,
    write_cgroup_procs: bool,
    backend: Arc<dyn BpfBackend>,
    sessions: Mutex<HashMap<(u32, String), SessionEntry>>,
}

impl HelperServer {
    pub fn new(
        socket_path: PathBuf,
        cgroup_root: PathBuf,
        write_cgroup_procs: bool,
        backend: Arc<dyn BpfBackend>,
    ) -> Self {
        Self {
            socket_path,
            cgroup_root,
            write_cgroup_procs,
            backend,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Binds `socket_path` and serves requests until `stop` becomes `true`.
    pub fn run(self: Arc<Self>, stop: Arc<AtomicBool>) -> io::Result<()> {
        if let Some(parent) = self.socket_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(&self.socket_path);
        fs::create_dir_all(&self.cgroup_root)?;

        let listener = UnixListener::bind(&self.socket_path)?;
        // Allow local unprivileged users to reach the socket; every RPC is authenticated
        // individually via kernel `SO_PEERCRED` + `/proc/<pid>` ownership checks.
        let _ = fs::set_permissions(&self.socket_path, fs::Permissions::from_mode(0o666));
        listener.set_nonblocking(true)?;

        let mut pfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        while !stop.load(Ordering::Relaxed) {
            let ready = unsafe { libc::poll(&mut pfd, 1, 200) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if ready == 0 {
                continue;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let srv = Arc::clone(&self);
                    let _ = thread::Builder::new()
                        .name("retty-net-helper-rpc".into())
                        .spawn(move || {
                            let _ = srv.handle_client(stream);
                        });
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(_) => break,
            }
        }

        // Clean up all session cgroups & socket file cleanly on exit.
        self.cleanup_all();
        let _ = fs::remove_file(&self.socket_path);
        Ok(())
    }

    fn handle_client(&self, mut stream: UnixStream) -> io::Result<()> {
        let _ = stream.set_nonblocking(false);
        let timeout = Some(std::time::Duration::from_secs(2));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        let cred = peer_cred(&stream)?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        let n = reader
            .by_ref()
            .take(MAX_RPC_LINE_BYTES as u64)
            .read_line(&mut line)?;
        if n == 0 {
            return Ok(());
        }
        let response = match serde_json::from_str::<HelperRequest>(line.trim()) {
            Ok(req) => self.dispatch(cred, req),
            Err(err) => HelperResponse::Error {
                message: format!("invalid request: {err}"),
            },
        };
        let encoded = serde_json::to_string(&response)
            .unwrap_or_else(|_| r#"{"status":"error","message":"encode failed"}"#.to_owned());
        stream.write_all(encoded.as_bytes())?;
        stream.write_all(b"\n")?;
        stream.flush()
    }

    fn dispatch(&self, cred: PeerCred, req: HelperRequest) -> HelperResponse {
        match req {
            HelperRequest::Ping => HelperResponse::Pong {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                build: build_id().to_owned(),
                ebpf_ready: self.backend.is_ready(),
                ipv6_ready: self.backend.is_ipv6_ready(),
                cgroup_root: self.cgroup_root.display().to_string(),
            },
            HelperRequest::AttachSession {
                session_id,
                pid,
                bridge_port,
                dns_port,
                bridge6_port,
                dns6_port,
                block_ipv6,
            } => self.attach_session(
                cred,
                session_id,
                pid,
                bridge_port,
                dns_port,
                bridge6_port,
                dns6_port,
                block_ipv6,
            ),
            HelperRequest::DetachSession { session_id } => self.detach_session(cred, session_id),
            HelperRequest::LookupOrigDst {
                client_port,
                family,
            } => match self.backend.take_orig_dst(family, client_port) {
                Ok(Some((addr, cgroup_id))) => {
                    let foreign_owner = cred.uid != 0
                        && self.sessions.lock().is_ok_and(|sessions| {
                            sessions.iter().any(|((owner_uid, _), entry)| {
                                entry.cgroup_id == cgroup_id && *owner_uid != cred.uid
                            })
                        });
                    if foreign_owner {
                        HelperResponse::Error {
                            message: "orig_dst belongs to another uid".into(),
                        }
                    } else {
                        HelperResponse::OrigDst {
                            ip: addr.ip().to_string(),
                            port: addr.port(),
                            cgroup_id,
                        }
                    }
                }
                Ok(None) => HelperResponse::Error {
                    message: format!("no original destination for port {client_port}"),
                },
                Err(err) => HelperResponse::Error {
                    message: err.to_string(),
                },
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_session(
        &self,
        cred: PeerCred,
        session_id: String,
        pid: u32,
        bridge_port: u16,
        dns_port: u16,
        bridge6_port: u16,
        dns6_port: u16,
        block_ipv6: bool,
    ) -> HelperResponse {
        if !valid_session_id(&session_id) || pid == 0 || bridge_port == 0 {
            return HelperResponse::Error {
                message: "invalid session_id, pid, or bridge_port".into(),
            };
        }
        if cred.uid != 0 {
            match process_real_uid(pid) {
                Ok(target_uid) if target_uid == cred.uid => {}
                Ok(_) => {
                    return HelperResponse::Error {
                        message: format!("pid {pid} is not owned by caller uid {}", cred.uid),
                    };
                }
                Err(err) => {
                    return HelperResponse::Error {
                        message: err.to_string(),
                    };
                }
            }
        }

        let dir = self
            .cgroup_root
            .join(format!("session-{}-{session_id}", cred.uid));
        if let Err(err) = fs::create_dir_all(&dir) {
            return HelperResponse::Error {
                message: format!("create cgroup {}: {err}", dir.display()),
            };
        }
        let cgroup_id = match fs::metadata(&dir) {
            Ok(meta) => meta.ino(),
            Err(err) => {
                return HelperResponse::Error {
                    message: format!("stat cgroup {}: {err}", dir.display()),
                };
            }
        };

        let ipv6_active = self.backend.is_ipv6_ready() && bridge6_port != 0;
        let flags = if block_ipv6 && !ipv6_active {
            RETTY_CG_FLAG_BLOCK_IPV6
        } else {
            0
        };
        let cfg = CgroupCfg {
            bridge_port,
            dns_port,
            bridge6_port: if ipv6_active { bridge6_port } else { 0 },
            dns6_port: if ipv6_active { dns6_port } else { 0 },
            flags,
            _pad: 0,
        };
        if let Err(err) = self.backend.upsert_cgroup(cgroup_id, cfg) {
            let _ = fs::remove_dir(&dir);
            return HelperResponse::Error {
                message: format!("update cgroup_cfg map: {err}"),
            };
        }

        if self.write_cgroup_procs
            && let Err(err) = fs::write(dir.join("cgroup.procs"), format!("{pid}\n"))
        {
            let _ = self.backend.delete_cgroup(cgroup_id);
            let _ = fs::remove_dir(&dir);
            return HelperResponse::Error {
                message: format!("attach pid {pid} to {}: {err}", dir.display()),
            };
        }

        self.sessions.lock().unwrap().insert(
            (cred.uid, session_id),
            SessionEntry {
                cgroup_dir: dir,
                cgroup_id,
            },
        );
        HelperResponse::Attached {
            cgroup_id,
            ipv6_active,
        }
    }

    fn detach_session(&self, cred: PeerCred, session_id: String) -> HelperResponse {
        if !valid_session_id(&session_id) {
            return HelperResponse::Error {
                message: "invalid session_id".into(),
            };
        }
        if let Some(entry) = self
            .sessions
            .lock()
            .unwrap()
            .remove(&(cred.uid, session_id))
        {
            let _ = self.backend.delete_cgroup(entry.cgroup_id);
            let _ = fs::remove_dir(&entry.cgroup_dir);
        }
        HelperResponse::Detached
    }

    fn cleanup_all(&self) {
        let entries: Vec<SessionEntry> = self
            .sessions
            .lock()
            .unwrap()
            .drain()
            .map(|(_, v)| v)
            .collect();
        for entry in entries {
            let _ = self.backend.delete_cgroup(entry.cgroup_id);
            let _ = fs::remove_dir(&entry.cgroup_dir);
        }
    }
}

/// Sends one blocking JSON-line RPC to `socket_path` (used by `status` and tests).
pub fn rpc_call(socket_path: &Path, req: &HelperRequest) -> io::Result<HelperResponse> {
    let mut stream = UnixStream::connect(socket_path)?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(2)))?;
    let mut payload = serde_json::to_string(req).map_err(io::Error::other)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;
    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line)?;
    serde_json::from_str(line.trim()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bpf_maps::MockBpfBackend;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

    #[test]
    fn unix_socket_rpc_enforces_peercred_dual_stack_and_manages_session_cgroups() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("helper.sock");
        let cg_root = dir.path().join("retty.slice");
        let backend = Arc::new(MockBpfBackend::default());
        backend.insert_orig_dst(
            54321,
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(198, 18, 0, 7), 443)),
            101,
        );
        backend.insert_orig_dst(
            54321,
            SocketAddr::V6(SocketAddrV6::new(
                "2001:2:0:7e77::7".parse::<Ipv6Addr>().unwrap(),
                443,
                0,
                0,
            )),
            202,
        );

        let stop = Arc::new(AtomicBool::new(false));
        let server = Arc::new(HelperServer::new(
            sock.clone(),
            cg_root.clone(),
            false,
            Arc::clone(&backend) as _,
        ));
        let run_srv = Arc::clone(&server);
        let run_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let _ = run_srv.run(run_stop);
        });

        for _ in 0..100 {
            if sock.exists() {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }

        // 1. Ping reports build fingerprint, ebpf_ready, and ipv6_ready.
        let pong = rpc_call(&sock, &HelperRequest::Ping).unwrap();
        assert_eq!(
            pong,
            HelperResponse::Pong {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                build: build_id().to_owned(),
                ebpf_ready: true,
                ipv6_ready: true,
                cgroup_root: cg_root.display().to_string(),
            }
        );

        // 2. Attach our own process succeeds and populates dual-stack cgroup_cfg.
        let my_pid = std::process::id();
        let att = rpc_call(
            &sock,
            &HelperRequest::AttachSession {
                session_id: "test-sess-1".into(),
                pid: my_pid,
                bridge_port: 41000,
                dns_port: 41001,
                bridge6_port: 41002,
                dns6_port: 41003,
                block_ipv6: true,
            },
        )
        .unwrap();
        let (cg_id, ipv6_active) = match att {
            HelperResponse::Attached {
                cgroup_id,
                ipv6_active,
            } => (cgroup_id, ipv6_active),
            other => panic!("expected Attached, got {other:?}"),
        };
        assert!(ipv6_active);
        assert_eq!(
            backend.cgroups.lock().unwrap().get(&cg_id),
            Some(&CgroupCfg {
                bridge_port: 41000,
                dns_port: 41001,
                bridge6_port: 41002,
                dns6_port: 41003,
                flags: 0,
                _pad: 0,
            })
        );

        // 3. Attaching a foreign-owned or nonexistent PID is rejected cleanly.
        let my_uid = unsafe { libc::geteuid() };
        if my_uid != 0 && process_real_uid(1).is_ok_and(|uid| uid != my_uid) {
            let err = rpc_call(
                &sock,
                &HelperRequest::AttachSession {
                    session_id: "hijack".into(),
                    pid: 1,
                    bridge_port: 41000,
                    dns_port: 41001,
                    bridge6_port: 0,
                    dns6_port: 0,
                    block_ipv6: false,
                },
            )
            .unwrap();
            assert!(matches!(err, HelperResponse::Error { .. }));
        }
        let missing = rpc_call(
            &sock,
            &HelperRequest::AttachSession {
                session_id: "missing-pid".into(),
                pid: u32::MAX,
                bridge_port: 41000,
                dns_port: 41001,
                bridge6_port: 0,
                dns6_port: 0,
                block_ipv6: false,
            },
        )
        .unwrap();
        assert!(matches!(missing, HelperResponse::Error { .. }));

        // 4. LookupOrigDst distinguishes IPv4 and IPv6 on identical ephemeral port.
        let dst4 = rpc_call(
            &sock,
            &HelperRequest::LookupOrigDst {
                client_port: 54321,
                family: Some(4),
            },
        )
        .unwrap();
        assert_eq!(
            dst4,
            HelperResponse::OrigDst {
                ip: "198.18.0.7".into(),
                port: 443,
                cgroup_id: 101,
            }
        );
        let dst6 = rpc_call(
            &sock,
            &HelperRequest::LookupOrigDst {
                client_port: 54321,
                family: Some(6),
            },
        )
        .unwrap();
        assert_eq!(
            dst6,
            HelperResponse::OrigDst {
                ip: "2001:2:0:7e77::7".into(),
                port: 443,
                cgroup_id: 202,
            }
        );
        let second = rpc_call(
            &sock,
            &HelperRequest::LookupOrigDst {
                client_port: 54321,
                family: None,
            },
        )
        .unwrap();
        assert!(matches!(second, HelperResponse::Error { .. }));

        // 5. Detach cleans up cgroup_cfg entry and session directory.
        let det = rpc_call(
            &sock,
            &HelperRequest::DetachSession {
                session_id: "test-sess-1".into(),
            },
        )
        .unwrap();
        assert_eq!(det, HelperResponse::Detached);
        assert!(!backend.cgroups.lock().unwrap().contains_key(&cg_id));

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }
}
