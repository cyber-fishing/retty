//! Authenticated daemon-to-daemon Mesh operations (`exec` and direct file delivery)
//! transported over `retty-net` `ROLE_DAEMON` streams without touching `sshd` or SSH keys.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use retty_net::relay::{ct_eq, hmac_sha256, random_nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::protocol::ErrorCode;
use crate::transfer::{MAX_FILE_SIZE, Transfer, TransferId};

const MESH_MAGIC: &[u8; 4] = b"RTM1";
const NONCE_LEN: usize = 32;
const MAC_LEN: usize = 32;
const SHA256_LEN: usize = 32;
const MESH_HEADER_LIMIT: usize = 256 * 1024;
const MESH_RESPONSE_LIMIT: usize = 12 * 1024 * 1024;
const MESH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const MESH_IO_TIMEOUT: Duration = Duration::from_secs(60);

pub const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 60;
pub const MAX_EXEC_TIMEOUT_SECS: u64 = 3600;
const MAX_EXEC_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Per-node mesh security policy persisted in `relay.json`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MeshPolicy {
    /// Whether authenticated peers on the same hub may execute commands on this daemon.
    /// Defaults to `false` (explicit opt-in via `retty-daemon relay policy --allow-exec`).
    pub allow_exec: bool,
    /// Whether authenticated peers on the same hub may send files to this daemon.
    /// Defaults to `true`.
    pub allow_send: bool,
}

impl Default for MeshPolicy {
    fn default() -> Self {
        Self {
            allow_exec: false,
            allow_send: true,
        }
    }
}

/// One online peer discovered via a connected relay hub or this daemon's local hub server.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeshPeer {
    pub node: String,
    pub hub: String,
    pub os: String,
    pub arch: String,
    pub allow_exec: bool,
    pub allow_send: bool,
    pub daemon_mesh: bool,
    pub connected_secs: u64,
    #[serde(default)]
    pub is_self: bool,
}

/// Outcome of executing a command on a remote daemon (`retty exec`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeshExecResult {
    pub node: String,
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
}

/// Outcome of delivering a file directly to a remote daemon (`retty send --to`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MeshSendResult {
    pub node: String,
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    pub remote_path: PathBuf,
}

/// Context captured by an outbound relay agent to serve incoming `ROLE_DAEMON` streams.
#[derive(Clone)]
pub(crate) struct MeshHandlerContext {
    pub node: String,
    pub token: String,
    pub policy: Arc<Mutex<MeshPolicy>>,
    pub received_dir: PathBuf,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "op", rename_all = "snake_case")]
enum MeshRequest {
    Exec {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
    },
    SendFile {
        name: String,
        bytes: u64,
    },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum MeshResponse {
    Ready,
    Exec(MeshExecResult),
    Sent(MeshSendResult),
    Error { code: ErrorCode, message: String },
}

impl MeshResponse {
    fn from_error(err: &io::Error) -> Self {
        Self::Error {
            code: err.kind().into(),
            message: err.to_string(),
        }
    }
}

fn request_mac(
    token: &str,
    target_node: &str,
    nonce: &[u8; NONCE_LEN],
    body: &[u8],
) -> [u8; MAC_LEN] {
    hmac_sha256(
        token.as_bytes(),
        &[MESH_MAGIC, b"|", target_node.as_bytes(), b"|", nonce, body],
    )
}

fn write_response(stream: &mut TcpStream, resp: &MeshResponse) -> io::Result<()> {
    let body = serde_json::to_vec(resp).map_err(io::Error::other)?;
    if body.is_empty() || body.len() > MESH_RESPONSE_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "mesh response exceeds size limit",
        ));
    }
    stream.write_all(&(body.len() as u32).to_be_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

fn read_response(stream: &mut TcpStream) -> io::Result<MeshResponse> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if !(1..=MESH_RESPONSE_LIMIT).contains(&len) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid mesh response frame length",
        ));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid mesh reply: {e}"),
        )
    })
}

fn send_signed_request(
    stream: &mut TcpStream,
    target_node: &str,
    token: &str,
    req: &MeshRequest,
) -> io::Result<()> {
    stream.set_read_timeout(Some(MESH_HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(MESH_HANDSHAKE_TIMEOUT))?;

    let mut banner = [0u8; 4 + NONCE_LEN];
    stream.read_exact(&mut banner)?;
    if &banner[..4] != MESH_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected daemon mesh banner",
        ));
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&banner[4..]);

    let body = serde_json::to_vec(req).map_err(io::Error::other)?;
    if body.is_empty() || body.len() > MESH_HEADER_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mesh request exceeds size limit",
        ));
    }
    let mac = request_mac(token, target_node, &nonce, &body);
    stream.write_all(&(body.len() as u32).to_be_bytes())?;
    stream.write_all(&mac)?;
    stream.write_all(&body)?;
    stream.flush()
}

/// Handles one incoming `ROLE_DAEMON` stream on the target daemon.
pub(crate) fn handle_incoming_stream(mut stream: TcpStream, ctx: MeshHandlerContext) {
    let _ = stream.set_read_timeout(Some(MESH_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(MESH_HANDSHAKE_TIMEOUT));

    let nonce = random_nonce();
    let mut banner = [0u8; 4 + NONCE_LEN];
    banner[..4].copy_from_slice(MESH_MAGIC);
    banner[4..].copy_from_slice(&nonce);
    if stream.write_all(&banner).is_err() || stream.flush().is_err() {
        return;
    }

    let mut len_buf = [0u8; 4];
    if stream.read_exact(&mut len_buf).is_err() {
        return;
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if !(1..=MESH_HEADER_LIMIT).contains(&len) {
        let err = io::Error::new(io::ErrorKind::InvalidData, "invalid mesh request length");
        let _ = write_response(&mut stream, &MeshResponse::from_error(&err));
        return;
    }
    let mut provided_mac = [0u8; MAC_LEN];
    if stream.read_exact(&mut provided_mac).is_err() {
        return;
    }
    let mut body = vec![0u8; len];
    if stream.read_exact(&mut body).is_err() {
        return;
    }

    let expected_mac = request_mac(&ctx.token, &ctx.node, &nonce, &body);
    if !ct_eq(&expected_mac, &provided_mac) {
        let err = io::Error::new(
            io::ErrorKind::PermissionDenied,
            "daemon mesh authentication failed",
        );
        let _ = write_response(&mut stream, &MeshResponse::from_error(&err));
        return;
    }

    let req: MeshRequest = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(e) => {
            let err = io::Error::new(
                io::ErrorKind::InvalidData,
                format!("malformed mesh request: {e}"),
            );
            let _ = write_response(&mut stream, &MeshResponse::from_error(&err));
            return;
        }
    };

    let policy = *ctx.policy.lock().unwrap();
    match req {
        MeshRequest::Exec {
            command,
            args,
            cwd,
            timeout_secs,
        } => {
            if !policy.allow_exec {
                let err = io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "remote exec is disabled on node '{}'; enable with: retty-daemon relay policy --allow-exec",
                        ctx.node
                    ),
                );
                let _ = write_response(&mut stream, &MeshResponse::from_error(&err));
                return;
            }
            let _ = stream.set_read_timeout(None);
            let _ = stream.set_write_timeout(Some(MESH_IO_TIMEOUT));
            let resp = match run_local_exec(&ctx.node, command, args, cwd, timeout_secs) {
                Ok(res) => MeshResponse::Exec(res),
                Err(err) => MeshResponse::from_error(&err),
            };
            let _ = write_response(&mut stream, &resp);
        }
        MeshRequest::SendFile { name, bytes } => {
            if !policy.allow_send {
                let err = io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "remote file delivery is disabled on node '{}'; enable with: retty-daemon relay policy --allow-send",
                        ctx.node
                    ),
                );
                let _ = write_response(&mut stream, &MeshResponse::from_error(&err));
                return;
            }
            let resp = match receive_file(&mut stream, &ctx.node, &ctx.received_dir, name, bytes) {
                Ok(res) => MeshResponse::Sent(res),
                Err(err) => MeshResponse::from_error(&err),
            };
            let _ = write_response(&mut stream, &resp);
        }
    }
}

/// Calls `exec` on a remote daemon over an already-paired `ROLE_DAEMON` stream.
pub(crate) fn remote_exec(
    mut stream: TcpStream,
    target_node: &str,
    token: &str,
    command: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    timeout_secs: Option<u64>,
) -> io::Result<MeshExecResult> {
    let clamped = clamp_timeout_secs(timeout_secs);
    send_signed_request(
        &mut stream,
        target_node,
        token,
        &MeshRequest::Exec {
            command,
            args,
            cwd,
            timeout_secs: Some(clamped),
        },
    )?;
    // Give the remote process its full timeout plus a small transport grace window.
    let read_wait = Duration::from_secs(clamped.saturating_add(15));
    stream.set_read_timeout(Some(read_wait))?;
    match read_response(&mut stream)? {
        MeshResponse::Exec(result) => Ok(result),
        MeshResponse::Error { code, message } => Err(io::Error::new(code.into(), message)),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected mesh exec response: {other:?}"),
        )),
    }
}

/// Active outgoing mesh file-transfer session: target already approved the header
/// (`MeshResponse::Ready`) and is waiting for `bytes` of raw data followed by a 32-byte SHA-256.
pub(crate) struct OutgoingMeshFile {
    stream: TcpStream,
    bytes: u64,
}

impl OutgoingMeshFile {
    /// Opens and authorizes a file delivery with the target daemon before any file bytes move.
    pub(crate) fn begin(
        mut stream: TcpStream,
        target_node: &str,
        token: &str,
        name: String,
        bytes: u64,
    ) -> io::Result<Self> {
        Transfer::check_name(&name)?;
        if bytes > MAX_FILE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "file exceeds the 4 GiB limit",
            ));
        }
        send_signed_request(
            &mut stream,
            target_node,
            token,
            &MeshRequest::SendFile { name, bytes },
        )?;
        match read_response(&mut stream)? {
            MeshResponse::Ready => {
                stream.set_read_timeout(Some(MESH_IO_TIMEOUT))?;
                stream.set_write_timeout(Some(MESH_IO_TIMEOUT))?;
                Ok(Self { stream, bytes })
            }
            MeshResponse::Error { code, message } => Err(io::Error::new(code.into(), message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected mesh send handshake reply: {other:?}"),
            )),
        }
    }

    /// Streams exact `bytes` from `reader` directly to the remote daemon in one pass,
    /// appends the computed SHA-256 digest, and returns the target's verified delivery receipt.
    pub(crate) fn stream_from(mut self, mut reader: impl Read) -> io::Result<MeshSendResult> {
        let mut hasher = Sha256::new();
        let mut remaining = self.bytes;
        let mut buf = vec![0u8; 128 * 1024];
        while remaining > 0 {
            let chunk = remaining.min(buf.len() as u64) as usize;
            reader.read_exact(&mut buf[..chunk])?;
            self.stream.write_all(&buf[..chunk])?;
            hasher.update(&buf[..chunk]);
            remaining -= chunk as u64;
        }
        let digest: [u8; SHA256_LEN] = hasher.finalize().into();
        self.stream.write_all(&digest)?;
        self.stream.flush()?;

        match read_response(&mut self.stream)? {
            MeshResponse::Sent(result) => Ok(result),
            MeshResponse::Error { code, message } => Err(io::Error::new(code.into(), message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected mesh send completion reply: {other:?}"),
            )),
        }
    }
}

pub(crate) fn clamp_timeout_secs(timeout_secs: Option<u64>) -> u64 {
    timeout_secs
        .unwrap_or(DEFAULT_EXEC_TIMEOUT_SECS)
        .clamp(1, MAX_EXEC_TIMEOUT_SECS)
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> thread::JoinHandle<(Vec<u8>, bool)> {
    thread::spawn(move || {
        let mut collected = Vec::new();
        let mut truncated = false;
        let mut buf = [0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let room = MAX_EXEC_OUTPUT_BYTES.saturating_sub(collected.len());
                    if room > 0 {
                        let take = n.min(room);
                        collected.extend_from_slice(&buf[..take]);
                        if take < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        (collected, truncated)
    })
}

fn format_signal(sig: i32) -> String {
    nix::sys::signal::Signal::try_from(sig)
        .map(|s| s.as_str().to_owned())
        .unwrap_or_else(|_| format!("SIG{sig}"))
}

pub(crate) fn run_local_exec(
    node: &str,
    command: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    timeout_secs: Option<u64>,
) -> io::Result<MeshExecResult> {
    if command.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "exec command must not be empty",
        ));
    }
    if let Some(dir) = &cwd
        && !dir.is_dir()
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("working directory does not exist: {}", dir.display()),
        ));
    }

    let timeout = Duration::from_secs(clamp_timeout_secs(timeout_secs));
    let mut cmd = Command::new(&command);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    crate::locale::apply_to_std_command(&mut cmd, &[]);

    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("failed to spawn '{}': {e}", command)))?;
    let pgid = nix::unistd::Pid::from_raw(child.id() as i32);
    let stdout_reader = child.stdout.take().map(spawn_bounded_reader);
    let stderr_reader = child.stderr.take().map(spawn_bounded_reader);

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
                    let _ = child.kill();
                    break child.wait()?;
                }
                thread::sleep(Duration::from_millis(15));
            }
        }
    };

    let (stdout_bytes, out_trunc) = stdout_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let (stderr_bytes, err_trunc) = stderr_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok(MeshExecResult {
        node: node.to_owned(),
        exit_code: status.code(),
        signal: status.signal().map(format_signal),
        stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        timed_out,
        truncated: out_trunc || err_trunc,
    })
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    match fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
    {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != nix::unistd::Uid::effective().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "mesh received directory is not a private directory",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn receive_file(
    stream: &mut TcpStream,
    node: &str,
    received_dir: &Path,
    name: String,
    bytes: u64,
) -> io::Result<MeshSendResult> {
    Transfer::check_name(&name)?;
    if bytes > MAX_FILE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file exceeds the 4 GiB limit",
        ));
    }
    ensure_private_dir(received_dir)?;
    if let Ok(stats) = nix::sys::statvfs::statvfs(received_dir) {
        let available = stats.blocks_available() as u128 * stats.fragment_size() as u128;
        if available < u128::from(bytes) + 16 * 1024 * 1024 {
            return Err(io::Error::other(
                "insufficient disk space for incoming file",
            ));
        }
    }

    let id = TransferId::new_v4();
    let staging = received_dir.join(format!(".incoming-{id}"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(&staging)?;

    let outcome = (|| -> io::Result<MeshSendResult> {
        write_response(stream, &MeshResponse::Ready)?;
        stream.set_read_timeout(Some(MESH_IO_TIMEOUT))?;
        stream.set_write_timeout(Some(MESH_IO_TIMEOUT))?;

        let mut hasher = Sha256::new();
        let mut remaining = bytes;
        let mut buf = vec![0u8; 128 * 1024];
        while remaining > 0 {
            let chunk = remaining.min(buf.len() as u64) as usize;
            stream.read_exact(&mut buf[..chunk])?;
            file.write_all(&buf[..chunk])?;
            hasher.update(&buf[..chunk]);
            remaining -= chunk as u64;
        }
        let actual: [u8; SHA256_LEN] = hasher.finalize().into();
        let mut expected = [0u8; SHA256_LEN];
        stream.read_exact(&mut expected)?;
        if !ct_eq(&actual, &expected) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incoming mesh file SHA-256 mismatch",
            ));
        }
        file.sync_all()?;
        drop(file);

        let dest_dir = received_dir.join(id.to_string());
        fs::DirBuilder::new().mode(0o700).create(&dest_dir)?;
        let remote_path = dest_dir.join(&name);
        if let Err(e) = fs::rename(&staging, &remote_path) {
            let _ = fs::remove_dir(&dest_dir);
            return Err(e);
        }
        if let Ok(dir_handle) = File::open(&dest_dir) {
            let _ = dir_handle.sync_all();
        }
        let remote_path = fs::canonicalize(&remote_path).unwrap_or(remote_path);
        let mut sha256 = String::with_capacity(64);
        for b in actual {
            use std::fmt::Write as _;
            let _ = write!(&mut sha256, "{b:02x}");
        }
        Ok(MeshSendResult {
            node: node.to_owned(),
            name,
            bytes,
            sha256,
            remote_path,
        })
    })();

    if outcome.is_err() {
        let _ = fs::remove_file(&staging);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        (client, server)
    }

    #[test]
    fn mesh_exec_enforces_policy_timeout_and_hmac_auth() {
        let dir = tempfile::tempdir().unwrap();
        let token = retty_net::relay::generate_token();
        let policy = Arc::new(Mutex::new(MeshPolicy::default()));

        // 1. Default policy denies remote exec with actionable PermissionDenied.
        let (client, server) = tcp_pair();
        let ctx = MeshHandlerContext {
            node: "gpu-01".into(),
            token: token.clone(),
            policy: Arc::clone(&policy),
            received_dir: dir.path().join("received"),
        };
        let t = thread::spawn(move || handle_incoming_stream(server, ctx));
        let err = remote_exec(
            client,
            "gpu-01",
            &token,
            "echo".into(),
            vec!["hi".into()],
            None,
            Some(5),
        )
        .unwrap_err();
        t.join().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("relay policy --allow-exec"));

        // 2. Enable allow_exec: wrong token is still rejected.
        policy.lock().unwrap().allow_exec = true;
        let (client, server) = tcp_pair();
        let ctx = MeshHandlerContext {
            node: "gpu-01".into(),
            token: token.clone(),
            policy: Arc::clone(&policy),
            received_dir: dir.path().join("received"),
        };
        let t = thread::spawn(move || handle_incoming_stream(server, ctx));
        let err = remote_exec(
            client,
            "gpu-01",
            "wrong-token",
            "echo".into(),
            vec!["hi".into()],
            None,
            Some(5),
        )
        .unwrap_err();
        t.join().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        // 3. Valid token executes command cleanly and captures stdout/stderr/exit code.
        let (client, server) = tcp_pair();
        let ctx = MeshHandlerContext {
            node: "gpu-01".into(),
            token: token.clone(),
            policy: Arc::clone(&policy),
            received_dir: dir.path().join("received"),
        };
        let t = thread::spawn(move || handle_incoming_stream(server, ctx));
        let res = remote_exec(
            client,
            "gpu-01",
            &token,
            "sh".into(),
            vec!["-c".into(), "echo out; echo err >&2; exit 7".into()],
            Some(dir.path().to_path_buf()),
            Some(5),
        )
        .unwrap();
        t.join().unwrap();
        assert_eq!(res.node, "gpu-01");
        assert_eq!(res.exit_code, Some(7));
        assert_eq!(res.stdout, "out\n");
        assert_eq!(res.stderr, "err\n");
        assert!(!res.timed_out);
        assert!(!res.truncated);

        // 4. Timeout kills the runaway process group cleanly.
        let (client, server) = tcp_pair();
        let ctx = MeshHandlerContext {
            node: "gpu-01".into(),
            token: token.clone(),
            policy,
            received_dir: dir.path().join("received"),
        };
        let t = thread::spawn(move || handle_incoming_stream(server, ctx));
        let res = remote_exec(
            client,
            "gpu-01",
            &token,
            "sh".into(),
            vec!["-c".into(), "sleep 30".into()],
            None,
            Some(1),
        )
        .unwrap();
        t.join().unwrap();
        assert!(res.timed_out);
    }

    #[test]
    fn mesh_send_file_streams_verifies_sha256_and_enforces_policy() {
        let dir = tempfile::tempdir().unwrap();
        let token = retty_net::relay::generate_token();
        let policy = Arc::new(Mutex::new(MeshPolicy::default()));
        let payload = b"hello mesh binary \x00\xff\xfe payload!".to_vec();

        // 1. Default policy allows send and verifies SHA-256 end-to-end.
        let (client, server) = tcp_pair();
        let ctx = MeshHandlerContext {
            node: "gpu-02".into(),
            token: token.clone(),
            policy: Arc::clone(&policy),
            received_dir: dir.path().join("received"),
        };
        let t = thread::spawn(move || handle_incoming_stream(server, ctx));
        let outgoing = OutgoingMeshFile::begin(
            client,
            "gpu-02",
            &token,
            "artifact.bin".into(),
            payload.len() as u64,
        )
        .unwrap();
        let receipt = outgoing.stream_from(&payload[..]).unwrap();
        t.join().unwrap();

        assert_eq!(receipt.node, "gpu-02");
        assert_eq!(receipt.name, "artifact.bin");
        assert_eq!(receipt.bytes, payload.len() as u64);
        assert_eq!(fs::read(&receipt.remote_path).unwrap(), payload);

        // 2. Disabling allow_send rejects before streaming any bytes.
        policy.lock().unwrap().allow_send = false;
        let (client, server) = tcp_pair();
        let ctx = MeshHandlerContext {
            node: "gpu-02".into(),
            token: token.clone(),
            policy,
            received_dir: dir.path().join("received"),
        };
        let t = thread::spawn(move || handle_incoming_stream(server, ctx));
        let err = OutgoingMeshFile::begin(client, "gpu-02", &token, "blocked.txt".into(), 10)
            .err()
            .unwrap();
        t.join().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("relay policy --allow-send"));
    }
}
