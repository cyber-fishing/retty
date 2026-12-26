//! Zero-trust blind TCP relay ("mirror reflection") for reaching NAT-bound SSH hosts
//! without port forwarding or hole punching.
//!
//! Architecture:
//! - Public VPS runs [`RelayServer`] (`retty relay serve --listen 0.0.0.0:7443`).
//! - Intranet/NAT server runs [`RelayAgent`] (`retty relay agent --server vps:7443 --node gpu`),
//!   maintaining an outbound control channel with keepalive pings to the relay.
//! - Desktop OpenSSH invokes [`connect_stdio`] (`retty relay connect --server vps:7443 --node gpu`)
//!   as its `ProxyCommand`. The relay pairs the desktop stream with a fresh outbound
//!   data stream dialed by the agent to `127.0.0.1:22`, then splices raw bytes blindly.
//!
//! Security model:
//! - The relay never holds SSH keys and never sees plaintext: OpenSSH performs full
//!   end-to-end host-key verification and encryption directly with the target `sshd`.
//! - Every relay handshake authenticates with HMAC-SHA256 over a fresh 256-bit server
//!   nonce, role byte, node ID, and stream ID so the shared token never crosses the wire
//!   in plaintext and replays/hijacks are rejected in constant time.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use socket2::{SockRef, TcpKeepalive};

pub const DEFAULT_RELAY_PORT: u16 = 7443;
const MAGIC: &[u8; 4] = b"RTR1";
const NONCE_LEN: usize = 32;
const STREAM_ID_LEN: usize = 16;
const MAC_LEN: usize = 32;
const MAX_NODE_LEN: usize = 64;
const MAX_META_FIELD_LEN: usize = 32;
const MAX_PEERS_LIST: usize = 4096;
const MAX_PENDING_PER_NODE: usize = 64;
const MAX_TOTAL_PENDING: usize = 512;

const ROLE_REGISTER: u8 = 0x01;
const ROLE_CONNECT: u8 = 0x02;
const ROLE_ACCEPT: u8 = 0x03;
const ROLE_PROBE: u8 = 0x04;
const ROLE_PEERS: u8 = 0x05;
const ROLE_DAEMON: u8 = 0x06;

const STATUS_OK: u8 = 0x00;
const STATUS_AUTH_FAILED: u8 = 0x01;
const STATUS_OFFLINE: u8 = 0x02;
const STATUS_BUSY: u8 = 0x03;
const STATUS_TIMEOUT: u8 = 0x04;
const STATUS_BAD_REQUEST: u8 = 0x05;
const STATUS_UNSUPPORTED: u8 = 0x06;

const CTRL_PING: u8 = 0x10;
const CTRL_PONG: u8 = 0x11;
const CTRL_PROBE_REQ: u8 = 0x12;
const CTRL_PROBE_ACK: u8 = 0x13;
const CTRL_META: u8 = 0x14;
const CTRL_DIAL: u8 = 0x20;
const CTRL_DIAL_DAEMON: u8 = 0x21;

const META_FLAG_ALLOW_EXEC: u8 = 1 << 0;
const META_FLAG_ALLOW_SEND: u8 = 1 << 1;
const META_FLAG_DAEMON_MESH: u8 = 1 << 2;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const RENDEZVOUS_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_ROUNDTRIP_TIMEOUT: Duration = Duration::from_secs(4);
const AGENT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
const CONTROL_IDLE_TIMEOUT: Duration = Duration::from_secs(65);

/// Validates a relay node ID (`1..=64` ASCII `[A-Za-z0-9._-]`, never starting with `-`).
pub fn valid_node_id(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= MAX_NODE_LEN
        && !node.starts_with('-')
        && node
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Validates a relay server address (`host` or `host:port` or `[ipv6]:port`) without
/// whitespace, leading `-`, or shell metacharacters.
pub fn valid_server_addr(server: &str) -> bool {
    let trimmed = server.trim();
    if trimmed.is_empty()
        || trimmed != server
        || trimmed.len() > 260
        || trimmed.starts_with('-')
        || !trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']')
        })
    {
        return false;
    }
    normalize_server_addr(trimmed).is_some()
}

/// Normalizes a relay server address by appending `:7443` when no port is given.
/// Returns `None` if malformed or port is 0.
pub fn normalize_server_addr(server: &str) -> Option<String> {
    let server = server.trim();
    if server.is_empty() || server.starts_with('-') {
        return None;
    }
    if let Some(rest) = server.strip_prefix('[') {
        let (ip, tail) = rest.split_once(']')?;
        if ip.is_empty() || !ip.contains(':') {
            return None;
        }
        if tail.is_empty() {
            return Some(format!("[{ip}]:{DEFAULT_RELAY_PORT}"));
        }
        let port: u16 = tail.strip_prefix(':')?.parse().ok()?;
        if port == 0 {
            return None;
        }
        return Some(format!("[{ip}]:{port}"));
    }
    if server.matches(':').count() == 1 {
        let (host, port_str) = server.split_once(':')?;
        if host.is_empty() {
            return None;
        }
        let port: u16 = port_str.parse().ok()?;
        if port == 0 {
            return None;
        }
        return Some(format!("{host}:{port}"));
    }
    if server.contains(':') {
        // Bare IPv6 without brackets.
        return Some(format!("[{server}]:{DEFAULT_RELAY_PORT}"));
    }
    Some(format!("{server}:{DEFAULT_RELAY_PORT}"))
}

/// Generates a fresh 256-bit cryptographically random hex token (64 lowercase hex chars).
pub fn generate_token() -> String {
    let bytes = random_32();
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Generates a fresh 256-bit cryptographically random nonce.
pub fn random_nonce() -> [u8; 32] {
    random_32()
}

fn random_32() -> [u8; 32] {
    // Three OS-CSPRNG UUID v4s mixed through SHA-256 produce uniform 256-bit nonces
    // across Linux (glibc/musl), macOS, and Windows with zero unsafe code.
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    let c = uuid::Uuid::new_v4();
    let mut hasher = Sha256::new();
    hasher.update(a.as_bytes());
    hasher.update(b.as_bytes());
    hasher.update(c.as_bytes());
    hasher.finalize().into()
}

fn random_16() -> [u8; STREAM_ID_LEN] {
    *uuid::Uuid::new_v4().as_bytes()
}

/// Standard RFC 2104 HMAC-SHA256.
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; MAC_LEN] {
    const BLOCK: usize = 64;
    let mut key_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        key_block[..MAC_LEN].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    for part in parts {
        inner.update(part);
    }
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn handshake_mac(
    token: &str,
    role: u8,
    node: &str,
    stream_id: &[u8; STREAM_ID_LEN],
    nonce: &[u8; NONCE_LEN],
) -> [u8; MAC_LEN] {
    hmac_sha256(
        token.as_bytes(),
        &[
            MAGIC,
            &[role],
            b"|",
            node.as_bytes(),
            b"|",
            stream_id,
            nonce,
        ],
    )
}

/// Constant-time comparison of 32-byte MAC digests.
pub fn ct_eq(a: &[u8; MAC_LEN], b: &[u8; MAC_LEN]) -> bool {
    let mut diff = 0u8;
    for i in 0..MAC_LEN {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn configure_tcp(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10));
    let _ = SockRef::from(stream).set_tcp_keepalive(&keepalive);
}

fn connect_tcp(addr: &str, timeout: Duration) -> io::Result<TcpStream> {
    let normalized = normalize_server_addr(addr)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid relay address"))?;
    let mut last_err = None;
    for sock in normalized.to_socket_addrs()? {
        match TcpStream::connect_timeout(&sock, timeout) {
            Ok(stream) => {
                configure_tcp(&stream);
                return Ok(stream);
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("could not resolve relay address")))
}

fn status_error(code: u8) -> io::Error {
    match code {
        STATUS_AUTH_FAILED => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "relay authentication failed (check token)",
        ),
        STATUS_OFFLINE => io::Error::new(
            io::ErrorKind::NotConnected,
            "target node is offline on relay",
        ),
        STATUS_BUSY => io::Error::new(io::ErrorKind::ResourceBusy, "relay node busy"),
        STATUS_TIMEOUT => io::Error::new(
            io::ErrorKind::TimedOut,
            "target node did not answer relay dial in time",
        ),
        STATUS_BAD_REQUEST => io::Error::new(io::ErrorKind::InvalidData, "invalid relay request"),
        STATUS_UNSUPPORTED => io::Error::new(
            io::ErrorKind::Unsupported,
            "target node does not support daemon mesh",
        ),
        other => io::Error::other(format!("relay rejected connection (status {other})")),
    }
}

fn client_handshake(
    stream: &mut TcpStream,
    role: u8,
    node: &str,
    token: &str,
    stream_id: &[u8; STREAM_ID_LEN],
    timeout: Duration,
) -> io::Result<()> {
    if !valid_node_id(node) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid relay node id",
        ));
    }
    if token.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "relay token is empty",
        ));
    }
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let mut banner = [0u8; 4 + NONCE_LEN + 2];
    stream.read_exact(&mut banner)?;
    if &banner[..4] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected relay protocol banner",
        ));
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&banner[4..4 + NONCE_LEN]);

    let mac = handshake_mac(token, role, node, stream_id, &nonce);
    let node_bytes = node.as_bytes();
    let mut req = Vec::with_capacity(2 + node_bytes.len() + STREAM_ID_LEN + MAC_LEN);
    req.push(role);
    req.push(node_bytes.len() as u8);
    req.extend_from_slice(node_bytes);
    req.extend_from_slice(stream_id);
    req.extend_from_slice(&mac);
    stream.write_all(&req)?;
    stream.flush()?;

    let mut reply = [0u8; 1];
    stream.read_exact(&mut reply)?;
    if reply[0] != STATUS_OK {
        return Err(status_error(reply[0]));
    }
    Ok(())
}

/// Full-duplex blind byte splice with clean half-close propagation.
fn splice_tcp(a: TcpStream, b: TcpStream) {
    let _ = a.set_read_timeout(None);
    let _ = a.set_write_timeout(None);
    let _ = b.set_read_timeout(None);
    let _ = b.set_write_timeout(None);

    let (Ok(mut a_read), Ok(mut b_write)) = (a.try_clone(), b.try_clone()) else {
        return;
    };
    let forward = thread::spawn(move || {
        let _ = io::copy(&mut a_read, &mut b_write);
        let _ = b_write.shutdown(Shutdown::Write);
    });
    let mut b_read = b;
    let mut a_write = a;
    let _ = io::copy(&mut b_read, &mut a_write);
    let _ = a_write.shutdown(Shutdown::Write);
    let _ = forward.join();
}

// ---- Node Metadata & Peer Discovery --------------------------------------------------------

/// Platform metadata and mesh capability flags announced by a registered relay agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeMeta {
    pub os: String,
    pub arch: String,
    pub allow_exec: bool,
    pub allow_send: bool,
    /// True when the agent hosts an in-process daemon mesh handler (`ROLE_DAEMON`).
    pub daemon_mesh: bool,
}

impl NodeMeta {
    pub fn current(allow_exec: bool, allow_send: bool, daemon_mesh: bool) -> Self {
        Self {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            allow_exec,
            allow_send,
            daemon_mesh,
        }
    }
}

/// Snapshot of one currently online node registered with a [`RelayServer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    pub node: String,
    pub os: String,
    pub arch: String,
    pub allow_exec: bool,
    pub allow_send: bool,
    pub daemon_mesh: bool,
    pub connected_secs: u64,
}

fn sanitize_meta_field(raw: &str) -> String {
    raw.bytes()
        .filter(|b| b.is_ascii_graphic())
        .take(MAX_META_FIELD_LEN)
        .map(char::from)
        .collect()
}

fn meta_flags(meta: &NodeMeta) -> u8 {
    let mut flags = 0u8;
    if meta.allow_exec {
        flags |= META_FLAG_ALLOW_EXEC;
    }
    if meta.allow_send {
        flags |= META_FLAG_ALLOW_SEND;
    }
    if meta.daemon_mesh {
        flags |= META_FLAG_DAEMON_MESH;
    }
    flags
}

fn encode_meta_frame(meta: &NodeMeta) -> Vec<u8> {
    let os = sanitize_meta_field(&meta.os);
    let arch = sanitize_meta_field(&meta.arch);
    let mut out = Vec::with_capacity(4 + os.len() + arch.len());
    out.push(CTRL_META);
    out.push(meta_flags(meta));
    out.push(os.len() as u8);
    out.extend_from_slice(os.as_bytes());
    out.push(arch.len() as u8);
    out.extend_from_slice(arch.as_bytes());
    out
}

fn read_bounded_str(stream: &mut TcpStream, max_len: usize) -> io::Result<String> {
    let mut len = [0u8; 1];
    stream.read_exact(&mut len)?;
    let n = usize::from(len[0]);
    if n > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "metadata field exceeds bound",
        ));
    }
    let mut buf = vec![0u8; n];
    if n > 0 {
        stream.read_exact(&mut buf)?;
    }
    let text = String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 metadata"))?;
    if text.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid characters in metadata",
        ));
    }
    Ok(text)
}

fn read_meta_payload(stream: &mut TcpStream) -> io::Result<NodeMeta> {
    let mut flags = [0u8; 1];
    stream.read_exact(&mut flags)?;
    let os = read_bounded_str(stream, MAX_META_FIELD_LEN)?;
    let arch = read_bounded_str(stream, MAX_META_FIELD_LEN)?;
    Ok(NodeMeta {
        os,
        arch,
        allow_exec: flags[0] & META_FLAG_ALLOW_EXEC != 0,
        allow_send: flags[0] & META_FLAG_ALLOW_SEND != 0,
        daemon_mesh: flags[0] & META_FLAG_DAEMON_MESH != 0,
    })
}

// ---- Relay Server --------------------------------------------------------------------------

enum ControlCmd {
    Dial([u8; STREAM_ID_LEN]),
    DialDaemon([u8; STREAM_ID_LEN]),
    Probe([u8; STREAM_ID_LEN]),
    Close,
}

struct RegisteredNode {
    generation: u64,
    connected_at: Instant,
    meta: NodeMeta,
    meta_received: bool,
    cmd_tx: mpsc::SyncSender<ControlCmd>,
}

#[derive(Default)]
struct RelayState {
    next_gen: u64,
    nodes: HashMap<String, RegisteredNode>,
    pending_dials: HashMap<[u8; STREAM_ID_LEN], (String, mpsc::SyncSender<TcpStream>)>,
    pending_probes: HashMap<[u8; STREAM_ID_LEN], mpsc::SyncSender<()>>,
}

fn snapshot_peers(state: &RelayState) -> Vec<PeerInfo> {
    let mut peers: Vec<PeerInfo> = state
        .nodes
        .iter()
        .map(|(node, reg)| PeerInfo {
            node: node.clone(),
            os: reg.meta.os.clone(),
            arch: reg.meta.arch.clone(),
            allow_exec: reg.meta.allow_exec,
            allow_send: reg.meta.allow_send,
            daemon_mesh: reg.meta.daemon_mesh,
            connected_secs: reg.connected_at.elapsed().as_secs(),
        })
        .collect();
    peers.sort_by(|a, b| a.node.cmp(&b.node));
    peers
}

/// In-process handle to a running blind relay server. Dropping or calling
/// [`RelayServer::stop`] stops accepting new connections.
pub struct RelayServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<RelayState>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RelayServer {
    /// Starts a blind relay server listening on `listen` (e.g. `0.0.0.0:7443`)
    /// authenticating peers with `token`.
    pub fn start(listen: &str, token: String) -> io::Result<Self> {
        if token.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "relay token must not be empty",
            ));
        }
        let listener = TcpListener::bind(listen)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let state = Arc::new(Mutex::new(RelayState::default()));
        let accept_state = Arc::clone(&state);
        let token = Arc::new(token);

        let handle = thread::Builder::new()
            .name("retty-relay-accept".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    match incoming {
                        Ok(stream) => {
                            configure_tcp(&stream);
                            let state = Arc::clone(&accept_state);
                            let token = Arc::clone(&token);
                            let stop = Arc::clone(&stop_flag);
                            let _ = thread::Builder::new()
                                .name("retty-relay-conn".into())
                                .spawn(move || handle_server_conn(stream, &state, &token, &stop));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;

        Ok(Self {
            addr,
            stop,
            state,
            handle: Some(handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns a snapshot of all nodes currently connected to this hub.
    pub fn online_peers(&self) -> Vec<PeerInfo> {
        snapshot_peers(&self.state.lock().unwrap())
    }

    /// Blocks until the server is stopped (used by `retty relay serve`).
    pub fn wait(mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    pub fn stop(&mut self) {
        if !self.stop.swap(true, Ordering::AcqRel) {
            crate::wake_tcp_listener(self.addr);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RelayServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn send_status(stream: &mut TcpStream, code: u8) {
    let _ = stream.write_all(&[code]);
    let _ = stream.flush();
}

fn handle_server_conn(
    mut stream: TcpStream,
    state: &Arc<Mutex<RelayState>>,
    token: &str,
    stop: &Arc<AtomicBool>,
) {
    if stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).is_err()
        || stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT)).is_err()
    {
        return;
    }
    let nonce = random_32();
    let mut banner = [0u8; 4 + NONCE_LEN + 2];
    banner[..4].copy_from_slice(MAGIC);
    banner[4..4 + NONCE_LEN].copy_from_slice(&nonce);
    if stream.write_all(&banner).is_err() || stream.flush().is_err() {
        return;
    }

    let mut hdr = [0u8; 2];
    if stream.read_exact(&mut hdr).is_err() {
        return;
    }
    let role = hdr[0];
    let node_len = usize::from(hdr[1]);
    if node_len == 0 || node_len > MAX_NODE_LEN {
        send_status(&mut stream, STATUS_BAD_REQUEST);
        return;
    }
    let mut payload = vec![0u8; node_len + STREAM_ID_LEN + MAC_LEN];
    if stream.read_exact(&mut payload).is_err() {
        return;
    }
    let Ok(node) = std::str::from_utf8(&payload[..node_len]) else {
        send_status(&mut stream, STATUS_BAD_REQUEST);
        return;
    };
    if !valid_node_id(node) {
        send_status(&mut stream, STATUS_BAD_REQUEST);
        return;
    }
    let mut stream_id = [0u8; STREAM_ID_LEN];
    stream_id.copy_from_slice(&payload[node_len..node_len + STREAM_ID_LEN]);
    let mut provided_mac = [0u8; MAC_LEN];
    provided_mac.copy_from_slice(&payload[node_len + STREAM_ID_LEN..]);

    let expected = handshake_mac(token, role, node, &stream_id, &nonce);
    if !ct_eq(&expected, &provided_mac) {
        send_status(&mut stream, STATUS_AUTH_FAILED);
        return;
    }

    match role {
        ROLE_REGISTER => serve_register(stream, node.to_owned(), state, stop),
        ROLE_CONNECT => serve_connect(stream, node, state, false),
        ROLE_DAEMON => serve_connect(stream, node, state, true),
        ROLE_ACCEPT => serve_accept(stream, node, stream_id, state),
        ROLE_PROBE => serve_probe(stream, node, state),
        ROLE_PEERS => serve_peers(stream, state),
        _ => send_status(&mut stream, STATUS_BAD_REQUEST),
    }
}

fn serve_register(
    mut stream: TcpStream,
    node: String,
    state: &Arc<Mutex<RelayState>>,
    stop: &Arc<AtomicBool>,
) {
    send_status(&mut stream, STATUS_OK);
    let (cmd_tx, cmd_rx) = mpsc::sync_channel::<ControlCmd>(128);
    let generation = {
        let mut guard = state.lock().unwrap();
        guard.next_gen = guard.next_gen.wrapping_add(1).max(1);
        let generation = guard.next_gen;
        if let Some(prev) = guard.nodes.insert(
            node.clone(),
            RegisteredNode {
                generation,
                connected_at: Instant::now(),
                meta: NodeMeta::default(),
                meta_received: false,
                cmd_tx: cmd_tx.clone(),
            },
        ) {
            let _ = prev.cmd_tx.try_send(ControlCmd::Close);
        }
        generation
    };

    let Ok(mut writer) = stream.try_clone() else {
        cleanup_node(state, &node, generation);
        return;
    };
    let writer_stop = Arc::clone(stop);
    let write_handle = thread::spawn(move || {
        let _ = writer.set_write_timeout(Some(Duration::from_secs(10)));
        while !writer_stop.load(Ordering::Acquire) {
            match cmd_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(ControlCmd::Dial(id)) => {
                    let mut frame = [0u8; 1 + STREAM_ID_LEN];
                    frame[0] = CTRL_DIAL;
                    frame[1..].copy_from_slice(&id);
                    if writer.write_all(&frame).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
                Ok(ControlCmd::DialDaemon(id)) => {
                    let mut frame = [0u8; 1 + STREAM_ID_LEN];
                    frame[0] = CTRL_DIAL_DAEMON;
                    frame[1..].copy_from_slice(&id);
                    if writer.write_all(&frame).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
                Ok(ControlCmd::Probe(id)) => {
                    let mut frame = [0u8; 1 + STREAM_ID_LEN];
                    frame[0] = CTRL_PROBE_REQ;
                    frame[1..].copy_from_slice(&id);
                    if writer.write_all(&frame).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
                Ok(ControlCmd::Close) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        let _ = writer.shutdown(Shutdown::Both);
    });

    let _ = stream.set_read_timeout(Some(CONTROL_IDLE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut op = [0u8; 1];
    while !stop.load(Ordering::Acquire) {
        match stream.read_exact(&mut op) {
            Ok(()) => match op[0] {
                CTRL_PING => {
                    if stream.write_all(&[CTRL_PONG]).is_err() || stream.flush().is_err() {
                        break;
                    }
                }
                CTRL_PROBE_ACK => {
                    let mut id = [0u8; STREAM_ID_LEN];
                    if stream.read_exact(&mut id).is_err() {
                        break;
                    }
                    if let Some(waiter) = state.lock().unwrap().pending_probes.remove(&id) {
                        let _ = waiter.try_send(());
                    }
                }
                CTRL_META => {
                    let Ok(meta) = read_meta_payload(&mut stream) else {
                        break;
                    };
                    let mut guard = state.lock().unwrap();
                    if let Some(reg) = guard.nodes.get_mut(&node)
                        && reg.generation == generation
                    {
                        reg.meta = meta;
                        reg.meta_received = true;
                    }
                }
                _ => break,
            },
            Err(_) => break,
        }
    }

    let _ = cmd_tx.try_send(ControlCmd::Close);
    let _ = stream.shutdown(Shutdown::Both);
    let _ = write_handle.join();
    cleanup_node(state, &node, generation);
}

fn cleanup_node(state: &Arc<Mutex<RelayState>>, node: &str, generation: u64) {
    let mut guard = state.lock().unwrap();
    if guard
        .nodes
        .get(node)
        .is_some_and(|reg| reg.generation == generation)
    {
        guard.nodes.remove(node);
    }
}

fn serve_peers(mut stream: TcpStream, state: &Arc<Mutex<RelayState>>) {
    let peers = snapshot_peers(&state.lock().unwrap());
    let count = peers.len().min(MAX_PEERS_LIST);
    let mut out = Vec::with_capacity(3 + count * 48);
    out.push(STATUS_OK);
    out.extend_from_slice(&(count as u16).to_be_bytes());
    for peer in peers.into_iter().take(count) {
        let meta = NodeMeta {
            os: peer.os,
            arch: peer.arch,
            allow_exec: peer.allow_exec,
            allow_send: peer.allow_send,
            daemon_mesh: peer.daemon_mesh,
        };
        let os = sanitize_meta_field(&meta.os);
        let arch = sanitize_meta_field(&meta.arch);
        let node_b = peer.node.as_bytes();
        let node_len = node_b.len().min(MAX_NODE_LEN);
        out.push(node_len as u8);
        out.extend_from_slice(&node_b[..node_len]);
        out.push(meta_flags(&meta));
        out.push(os.len() as u8);
        out.extend_from_slice(os.as_bytes());
        out.push(arch.len() as u8);
        out.extend_from_slice(arch.as_bytes());
        out.extend_from_slice(&peer.connected_secs.to_be_bytes());
    }
    let _ = stream.write_all(&out);
    let _ = stream.flush();
}

fn serve_connect(mut desktop: TcpStream, node: &str, state: &Arc<Mutex<RelayState>>, daemon: bool) {
    let stream_id = random_16();
    let (tx, rx) = mpsc::sync_channel::<TcpStream>(1);
    let cmd_tx = {
        let mut guard = state.lock().unwrap();
        let Some(reg) = guard.nodes.get(node) else {
            send_status(&mut desktop, STATUS_OFFLINE);
            return;
        };
        if daemon && reg.meta_received && !reg.meta.daemon_mesh {
            send_status(&mut desktop, STATUS_UNSUPPORTED);
            return;
        }
        let per_node = guard
            .pending_dials
            .values()
            .filter(|(n, _)| n == node)
            .count();
        if per_node >= MAX_PENDING_PER_NODE || guard.pending_dials.len() >= MAX_TOTAL_PENDING {
            send_status(&mut desktop, STATUS_BUSY);
            return;
        }
        let cmd_tx = reg.cmd_tx.clone();
        guard.pending_dials.insert(stream_id, (node.to_owned(), tx));
        cmd_tx
    };

    let cmd = if daemon {
        ControlCmd::DialDaemon(stream_id)
    } else {
        ControlCmd::Dial(stream_id)
    };
    if cmd_tx.try_send(cmd).is_err() {
        state.lock().unwrap().pending_dials.remove(&stream_id);
        send_status(&mut desktop, STATUS_OFFLINE);
        return;
    }

    let Ok(mut agent_stream) = rx.recv_timeout(RENDEZVOUS_TIMEOUT) else {
        state.lock().unwrap().pending_dials.remove(&stream_id);
        send_status(&mut desktop, STATUS_TIMEOUT);
        return;
    };

    if desktop.write_all(&[STATUS_OK]).is_err()
        || desktop.flush().is_err()
        || agent_stream.write_all(&[STATUS_OK]).is_err()
        || agent_stream.flush().is_err()
    {
        return;
    }

    splice_tcp(desktop, agent_stream);
}

fn serve_accept(
    mut agent_stream: TcpStream,
    node: &str,
    stream_id: [u8; STREAM_ID_LEN],
    state: &Arc<Mutex<RelayState>>,
) {
    let entry = {
        let mut guard = state.lock().unwrap();
        match guard.pending_dials.get(&stream_id) {
            Some((expected_node, _)) if expected_node == node => {
                guard.pending_dials.remove(&stream_id)
            }
            _ => None,
        }
    };
    let Some((_, tx)) = entry else {
        send_status(&mut agent_stream, STATUS_TIMEOUT);
        return;
    };
    if tx.send(agent_stream).is_err() {
        // Desktop side already timed out and dropped receiver.
    }
}

fn serve_probe(mut stream: TcpStream, node: &str, state: &Arc<Mutex<RelayState>>) {
    let probe_id = random_16();
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let cmd_tx = {
        let mut guard = state.lock().unwrap();
        let Some(reg) = guard.nodes.get(node) else {
            send_status(&mut stream, STATUS_OFFLINE);
            return;
        };
        if guard.pending_probes.len() >= MAX_TOTAL_PENDING {
            send_status(&mut stream, STATUS_BUSY);
            return;
        }
        let cmd_tx = reg.cmd_tx.clone();
        guard.pending_probes.insert(probe_id, tx);
        cmd_tx
    };

    if cmd_tx.try_send(ControlCmd::Probe(probe_id)).is_err() {
        state.lock().unwrap().pending_probes.remove(&probe_id);
        send_status(&mut stream, STATUS_OFFLINE);
        return;
    }

    match rx.recv_timeout(PROBE_ROUNDTRIP_TIMEOUT) {
        Ok(()) => send_status(&mut stream, STATUS_OK),
        Err(_) => {
            state.lock().unwrap().pending_probes.remove(&probe_id);
            send_status(&mut stream, STATUS_TIMEOUT);
        }
    }
}

// ---- Relay Agent (runs on the NAT/intranet target server) ----------------------------------

/// Callback invoked when another authenticated daemon dials this node via `ROLE_DAEMON`.
pub type DaemonStreamHandler = Arc<dyn Fn(TcpStream) + Send + Sync + 'static>;

/// Configuration for [`RelayAgent`].
#[derive(Clone)]
pub struct AgentConfig {
    pub server: String,
    pub node: String,
    pub token: String,
    /// Local TCP target to bridge incoming SSH relay streams to (default `127.0.0.1:22`).
    pub target: String,
    /// Platform metadata and mesh capabilities announced to the hub.
    pub meta: NodeMeta,
    /// Optional in-process handler for incoming daemon-to-daemon mesh streams.
    pub on_daemon_stream: Option<DaemonStreamHandler>,
}

impl std::fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConfig")
            .field("server", &self.server)
            .field("node", &self.node)
            .field("target", &self.target)
            .field("meta", &self.meta)
            .field("daemon_mesh", &self.on_daemon_stream.is_some())
            .finish()
    }
}

impl AgentConfig {
    pub fn new(server: String, node: String, token: String, target: String) -> Self {
        Self {
            server,
            node,
            token,
            target,
            meta: NodeMeta::current(false, false, false),
            on_daemon_stream: None,
        }
    }
}

/// Shared state and wakeup signal for [`RelayAgent`] backoff and metadata updates.
struct AgentSignal {
    meta_ver: u64,
    meta: NodeMeta,
}

/// Outbound relay agent that keeps a NAT/intranet host permanently reachable
/// through a [`RelayServer`], reconnecting automatically with backoff.
pub struct RelayAgent {
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    signal: Arc<(Mutex<AgentSignal>, Condvar)>,
    has_daemon_handler: bool,
    handle: Option<thread::JoinHandle<()>>,
}

impl RelayAgent {
    pub fn start(mut config: AgentConfig) -> io::Result<Self> {
        if !valid_server_addr(&config.server) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid relay server address",
            ));
        }
        if !valid_node_id(&config.node) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid relay node id",
            ));
        }
        if config.token.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "relay token must not be empty",
            ));
        }
        let has_daemon_handler = config.on_daemon_stream.is_some();
        config.meta.daemon_mesh = has_daemon_handler;
        if config.meta.os.is_empty() {
            config.meta.os = std::env::consts::OS.to_owned();
        }
        if config.meta.arch.is_empty() {
            config.meta.arch = std::env::consts::ARCH.to_owned();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let connected = Arc::new(AtomicBool::new(false));
        let signal = Arc::new((
            Mutex::new(AgentSignal {
                meta_ver: 1,
                meta: config.meta.clone(),
            }),
            Condvar::new(),
        ));
        let stop_flag = Arc::clone(&stop);
        let connected_flag = Arc::clone(&connected);
        let signal_ref = Arc::clone(&signal);

        let handle = thread::Builder::new()
            .name(format!("retty-relay-agent-{}", config.node))
            .spawn(move || agent_loop(config, stop_flag, connected_flag, signal_ref))?;

        Ok(Self {
            stop,
            connected,
            signal,
            has_daemon_handler,
            handle: Some(handle),
        })
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    /// Live-updates the metadata/policy flags announced to the hub without reconnecting.
    pub fn update_meta(&self, mut next: NodeMeta) {
        next.daemon_mesh = self.has_daemon_handler;
        if next.os.is_empty() {
            next.os = std::env::consts::OS.to_owned();
        }
        if next.arch.is_empty() {
            next.arch = std::env::consts::ARCH.to_owned();
        }
        let (lock, cvar) = &*self.signal;
        let mut guard = lock.lock().unwrap();
        guard.meta_ver = guard.meta_ver.wrapping_add(1);
        guard.meta = next;
        cvar.notify_all();
    }

    pub fn wait(mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let (lock, cvar) = &*self.signal;
        let _guard = lock.lock().unwrap();
        cvar.notify_all();
        drop(_guard);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for RelayAgent {
    fn drop(&mut self) {
        self.stop();
    }
}

fn agent_loop(
    config: AgentConfig,
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    signal: Arc<(Mutex<AgentSignal>, Condvar)>,
) {
    let mut backoff = Duration::from_secs(1);
    while !stop.load(Ordering::Acquire) {
        match run_agent_session(&config, &stop, &connected, &signal) {
            Ok(()) => backoff = Duration::from_secs(1),
            Err(err) => {
                connected.store(false, Ordering::Release);
                if stop.load(Ordering::Acquire) {
                    break;
                }
                if err.kind() == io::ErrorKind::PermissionDenied {
                    // Authentication error: back off longer so we don't spam the relay.
                    backoff = Duration::from_secs(15);
                }
                let deadline = Instant::now() + backoff;
                let (lock, cvar) = &*signal;
                let mut guard = lock.lock().unwrap();
                while !stop.load(Ordering::Acquire) {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if rem.is_zero() {
                        break;
                    }
                    guard = cvar.wait_timeout(guard, rem).unwrap().0;
                }
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
    connected.store(false, Ordering::Release);
}

fn run_agent_session(
    config: &AgentConfig,
    stop: &Arc<AtomicBool>,
    connected: &Arc<AtomicBool>,
    signal: &Arc<(Mutex<AgentSignal>, Condvar)>,
) -> io::Result<()> {
    let mut stream = connect_tcp(&config.server, HANDSHAKE_TIMEOUT)?;
    client_handshake(
        &mut stream,
        ROLE_REGISTER,
        &config.node,
        &config.token,
        &[0u8; STREAM_ID_LEN],
        HANDSHAKE_TIMEOUT,
    )?;

    // Announce initial node metadata and wait for one ping/pong round-trip so the
    // hub's peer table is guaranteed to hold our flags before `is_connected()` flips true.
    let (mut sent_meta_ver, initial_meta) = {
        let guard = signal.0.lock().unwrap();
        (guard.meta_ver, guard.meta.clone())
    };
    let mut init_buf = encode_meta_frame(&initial_meta);
    init_buf.push(CTRL_PING);
    stream.write_all(&init_buf)?;
    stream.flush()?;
    let mut init_pong = [0u8; 1];
    stream.read_exact(&mut init_pong)?;
    if init_pong[0] != CTRL_PONG {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected initial control reply from relay",
        ));
    }
    connected.store(true, Ordering::Release);

    let writer = Arc::new(Mutex::new(stream.try_clone()?));
    {
        let w = writer.lock().unwrap();
        let _ = w.set_write_timeout(Some(Duration::from_secs(10)));
    }
    let session_alive = Arc::new(AtomicBool::new(true));
    let ping_alive = Arc::clone(&session_alive);
    let ping_stop = Arc::clone(stop);
    let ping_writer = Arc::clone(&writer);
    let ping_signal = Arc::clone(signal);
    let ping_thread = thread::spawn(move || {
        let mut last_ping = Instant::now();
        let (lock, cvar) = &*ping_signal;
        while ping_alive.load(Ordering::Acquire) && !ping_stop.load(Ordering::Acquire) {
            let pending_meta = {
                let mut guard = lock.lock().unwrap();
                if guard.meta_ver == sent_meta_ver {
                    let wait = AGENT_HEARTBEAT_INTERVAL.saturating_sub(last_ping.elapsed());
                    if !wait.is_zero() {
                        guard = cvar.wait_timeout(guard, wait).unwrap().0;
                    }
                }
                if guard.meta_ver != sent_meta_ver {
                    sent_meta_ver = guard.meta_ver;
                    Some(guard.meta.clone())
                } else {
                    None
                }
            };
            if !ping_alive.load(Ordering::Acquire) || ping_stop.load(Ordering::Acquire) {
                break;
            }
            if let Some(meta) = pending_meta {
                let frame = encode_meta_frame(&meta);
                let mut w = ping_writer.lock().unwrap();
                if w.write_all(&frame).is_err() || w.flush().is_err() {
                    let _ = w.shutdown(Shutdown::Both);
                    break;
                }
            }
            if last_ping.elapsed() >= AGENT_HEARTBEAT_INTERVAL {
                let mut w = ping_writer.lock().unwrap();
                if w.write_all(&[CTRL_PING]).is_err() || w.flush().is_err() {
                    let _ = w.shutdown(Shutdown::Both);
                    break;
                }
                last_ping = Instant::now();
            }
        }
    });

    // Short read timeout lets us notice `stop` promptly without busy-waiting.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut last_rx = Instant::now();
    let mut op = [0u8; 1];
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        match stream.read_exact(&mut op) {
            Ok(()) => {
                last_rx = Instant::now();
                match op[0] {
                    CTRL_PONG => {}
                    CTRL_PROBE_REQ => {
                        let mut id = [0u8; STREAM_ID_LEN];
                        if let Err(err) = read_exact_with_stop(&mut stream, &mut id, stop) {
                            break Err(err);
                        }
                        let mut frame = [0u8; 1 + STREAM_ID_LEN];
                        frame[0] = CTRL_PROBE_ACK;
                        frame[1..].copy_from_slice(&id);
                        let mut w = writer.lock().unwrap();
                        if let Err(err) = w.write_all(&frame).and_then(|()| w.flush()) {
                            break Err(err);
                        }
                    }
                    CTRL_DIAL => {
                        let mut id = [0u8; STREAM_ID_LEN];
                        if let Err(err) = read_exact_with_stop(&mut stream, &mut id, stop) {
                            break Err(err);
                        }
                        let cfg = config.clone();
                        let _ = thread::Builder::new()
                            .name("retty-relay-bridge".into())
                            .spawn(move || bridge_target(cfg, id));
                    }
                    CTRL_DIAL_DAEMON => {
                        let mut id = [0u8; STREAM_ID_LEN];
                        if let Err(err) = read_exact_with_stop(&mut stream, &mut id, stop) {
                            break Err(err);
                        }
                        let cfg = config.clone();
                        let _ = thread::Builder::new()
                            .name("retty-relay-mesh".into())
                            .spawn(move || bridge_daemon(cfg, id));
                    }
                    _ => {
                        break Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "unknown control op",
                        ));
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if last_rx.elapsed() > CONTROL_IDLE_TIMEOUT {
                    break Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "relay control heartbeat timed out",
                    ));
                }
            }
            Err(err) => break Err(err),
        }
    };

    session_alive.store(false, Ordering::Release);
    signal.1.notify_all();
    connected.store(false, Ordering::Release);
    let _ = stream.shutdown(Shutdown::Both);
    let _ = ping_thread.join();
    result
}

fn read_exact_with_stop(
    stream: &mut TcpStream,
    buf: &mut [u8],
    stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    let mut offset = 0;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    while offset < buf.len() {
        if stop.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
        }
        match stream.read(&mut buf[offset..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof")),
            Ok(n) => offset += n,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn bridge_target(config: AgentConfig, stream_id: [u8; STREAM_ID_LEN]) {
    // Dial local target (e.g. 127.0.0.1:22) first so we only accept if sshd is reachable.
    let Ok(local) = connect_tcp(&config.target, HANDSHAKE_TIMEOUT) else {
        return;
    };
    let Ok(mut relay) = connect_tcp(&config.server, HANDSHAKE_TIMEOUT) else {
        return;
    };
    if client_handshake(
        &mut relay,
        ROLE_ACCEPT,
        &config.node,
        &config.token,
        &stream_id,
        HANDSHAKE_TIMEOUT,
    )
    .is_err()
    {
        return;
    }
    splice_tcp(relay, local);
}

fn bridge_daemon(config: AgentConfig, stream_id: [u8; STREAM_ID_LEN]) {
    let Some(handler) = config.on_daemon_stream else {
        return;
    };
    let Ok(mut relay) = connect_tcp(&config.server, HANDSHAKE_TIMEOUT) else {
        return;
    };
    if client_handshake(
        &mut relay,
        ROLE_ACCEPT,
        &config.node,
        &config.token,
        &stream_id,
        HANDSHAKE_TIMEOUT,
    )
    .is_err()
    {
        return;
    }
    let _ = relay.set_read_timeout(None);
    let _ = relay.set_write_timeout(None);
    handler(relay);
}

// ---- Desktop & Mesh Client Helpers (Probe, Peer Discovery, ProxyCommand, Daemon Stream) ----

/// Lists all nodes currently registered and online on `server`.
pub fn list_peers(server: &str, token: &str, timeout: Duration) -> io::Result<Vec<PeerInfo>> {
    let started = Instant::now();
    let mut stream = connect_tcp(server, timeout)?;
    let remaining = timeout
        .checked_sub(started.elapsed())
        .unwrap_or(Duration::from_millis(250));
    client_handshake(
        &mut stream,
        ROLE_PEERS,
        "_",
        token,
        &[0u8; STREAM_ID_LEN],
        remaining,
    )?;
    let mut count_buf = [0u8; 2];
    stream.read_exact(&mut count_buf)?;
    let count = usize::from(u16::from_be_bytes(count_buf));
    if count > MAX_PEERS_LIST {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "relay returned too many peers",
        ));
    }
    let mut peers = Vec::with_capacity(count);
    for _ in 0..count {
        let node = read_bounded_str(&mut stream, MAX_NODE_LEN)?;
        if !valid_node_id(&node) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "relay returned invalid peer node id",
            ));
        }
        let meta = read_meta_payload(&mut stream)?;
        let mut secs_buf = [0u8; 8];
        stream.read_exact(&mut secs_buf)?;
        peers.push(PeerInfo {
            node,
            os: meta.os,
            arch: meta.arch,
            allow_exec: meta.allow_exec,
            allow_send: meta.allow_send,
            daemon_mesh: meta.daemon_mesh,
            connected_secs: u64::from_be_bytes(secs_buf),
        });
    }
    Ok(peers)
}

/// Opens a direct bidirectional stream through `server` to `node`'s in-process
/// `retty-daemon` mesh handler (`ROLE_DAEMON`), bypassing `sshd` completely.
pub fn connect_daemon(
    server: &str,
    node: &str,
    token: &str,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let mut stream = connect_tcp(server, timeout)?;
    client_handshake(
        &mut stream,
        ROLE_DAEMON,
        node,
        token,
        &[0u8; STREAM_ID_LEN],
        timeout,
    )?;
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

/// Probes whether `node` is currently online at `server` and returns the real
/// end-to-end round-trip latency (Desktop → Relay → NAT Agent → Relay → Desktop)
/// without opening an SSH connection or triggering `sshd` logs.
pub fn probe_node(
    server: &str,
    node: &str,
    token: &str,
    timeout: Duration,
) -> io::Result<Duration> {
    let started = Instant::now();
    let mut stream = connect_tcp(server, timeout)?;
    let remaining = timeout
        .checked_sub(started.elapsed())
        .unwrap_or(Duration::from_millis(250));
    let probe_start = Instant::now();
    client_handshake(
        &mut stream,
        ROLE_PROBE,
        node,
        token,
        &[0u8; STREAM_ID_LEN],
        remaining,
    )?;
    Ok(probe_start.elapsed())
}

/// Opens a bridged blind TCP stream through `server` to `node`'s target (`127.0.0.1:22`).
pub fn connect_node(
    server: &str,
    node: &str,
    token: &str,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let mut stream = connect_tcp(server, timeout)?;
    client_handshake(
        &mut stream,
        ROLE_CONNECT,
        node,
        token,
        &[0u8; STREAM_ID_LEN],
        timeout,
    )?;
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

/// Bridges `stdin`/`stdout` directly to a relay-forwarded stream (`ssh ProxyCommand`).
/// Flushes every read chunk immediately because Rust's `stdout()` is line-buffered
/// and binary SSH packets do not contain newlines.
pub fn connect_stdio(server: &str, node: &str, token: &str) -> io::Result<()> {
    let stream = connect_node(server, node, token, HANDSHAKE_TIMEOUT)?;
    let mut sock_read = stream.try_clone()?;
    let mut sock_write = stream;

    let stdin_to_sock = thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 16 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if sock_write.write_all(&buf[..n]).is_err() || sock_write.flush().is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = sock_write.shutdown(Shutdown::Write);
    });

    let mut stdout = io::stdout().lock();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match sock_read.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if stdout.write_all(&buf[..n]).is_err() || stdout.flush().is_err() {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    // Do not block forever waiting on stdin if remote SSH closed first.
    drop(stdin_to_sock);
    Ok(())
}

/// Builds the single-line command to run once on an intranet/NAT target server so
/// its `retty-daemon` persistently hosts the outbound mirror connection in the background.
pub fn agent_command(server: &str, node: &str, token: &str) -> String {
    let server = normalize_server_addr(server).unwrap_or_else(|| server.trim().to_owned());
    format!(
        "RETTY_RELAY_TOKEN={} ~/.retty/remote/daemon relay join --server {} --node {}",
        crate::share::shell_quote(token),
        crate::share::shell_quote(&server),
        crate::share::shell_quote(node),
    )
}

/// Parses a `relay://host[:port]/node?token=SECRET` URI into `(server, node, token)`.
pub fn parse_relay_uri(raw: &str) -> Option<(String, String, String)> {
    let rest = raw.trim().strip_prefix("relay://")?;
    let (authority_path, query) = rest.split_once('?')?;
    let (server, node) = authority_path.split_once('/')?;
    if !valid_server_addr(server) || !valid_node_id(node) {
        return None;
    }
    let mut token = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == "token"
            && !v.is_empty()
        {
            token = Some(v.to_owned());
        }
    }
    Some((normalize_server_addr(server)?, node.to_owned(), token?))
}

pub const RELAY_HELP: &str = "\
Relay commands (zero-trust mirror reflection):
  relay token                                               generate a 256-bit relay token
  relay serve   [--listen 0.0.0.0:7443] [--token TOKEN]     run the public blind relay server
  relay agent   --server HOST[:PORT] --node ID [--target 127.0.0.1:22] [--token TOKEN]
                                                            register an intranet host with the relay
  relay connect --server HOST[:PORT] --node ID [--token TOKEN]
                                                            OpenSSH ProxyCommand stdin/stdout bridge
  (RETTY_RELAY_TOKEN env var is used when --token is omitted)";

/// Runs `relay <serve|agent|connect|token>` if the first argument is `relay`.
/// Returns `Ok(true)` when handled, `Ok(false)` when arguments belong to another command.
pub fn run_cli(args: impl IntoIterator<Item = std::ffi::OsString>) -> io::Result<bool> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(false);
    };
    if first != "relay" {
        return Ok(false);
    }
    let Some(sub) = args.next().and_then(|s| s.into_string().ok()) else {
        println!("{RELAY_HELP}");
        return Ok(true);
    };
    let rest: Vec<String> = args
        .map(|a| {
            a.into_string()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 argument"))
        })
        .collect::<io::Result<_>>()?;

    let take_flag = |flag: &str| -> io::Result<Option<String>> {
        let mut iter = rest.iter();
        while let Some(arg) = iter.next() {
            if arg == flag {
                let val = iter.next().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("missing value for {flag}"),
                    )
                })?;
                return Ok(Some(val.clone()));
            }
            if let Some(val) = arg.strip_prefix(&format!("{flag}=")) {
                return Ok(Some(val.to_owned()));
            }
        }
        Ok(None)
    };
    let resolve_token = || -> io::Result<String> {
        if let Some(t) = take_flag("--token")?
            && !t.is_empty()
        {
            return Ok(t);
        }
        std::env::var("RETTY_RELAY_TOKEN")
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "missing relay token: pass --token or set RETTY_RELAY_TOKEN",
                )
            })
    };

    match sub.as_str() {
        "--help" | "-h" | "help" => {
            println!("{RELAY_HELP}");
            Ok(true)
        }
        "token" => {
            println!("{}", generate_token());
            Ok(true)
        }
        "serve" => {
            let listen =
                take_flag("--listen")?.unwrap_or_else(|| format!("0.0.0.0:{DEFAULT_RELAY_PORT}"));
            let token = resolve_token()?;
            let server = RelayServer::start(&listen, token)?;
            eprintln!("retty relay listening on {}", server.local_addr());
            server.wait();
            Ok(true)
        }
        "agent" => {
            let server = take_flag("--server")?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "missing --server HOST[:PORT]")
            })?;
            let node = take_flag("--node")?
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing --node ID"))?;
            let target = take_flag("--target")?.unwrap_or_else(|| "127.0.0.1:22".to_owned());
            let token = resolve_token()?;
            let agent = RelayAgent::start(AgentConfig::new(
                server.clone(),
                node.clone(),
                token,
                target.clone(),
            ))?;
            eprintln!("retty relay agent registering node '{node}' -> {server} (target {target})");
            agent.wait();
            Ok(true)
        }
        "connect" => {
            let server = take_flag("--server")?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "missing --server HOST[:PORT]")
            })?;
            let node = take_flag("--node")?
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing --node ID"))?;
            let token = resolve_token()?;
            connect_stdio(&server, &node, &token)?;
            Ok(true)
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown relay subcommand '{other}'\n{RELAY_HELP}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_node_ids_and_server_addresses() {
        assert!(valid_node_id("office-gpu_01.lan"));
        assert!(!valid_node_id(""));
        assert!(!valid_node_id("-bad"));
        assert!(!valid_node_id("bad node"));
        assert!(!valid_node_id("bad;id"));

        assert_eq!(
            normalize_server_addr("vps.example.com").as_deref(),
            Some("vps.example.com:7443")
        );
        assert_eq!(
            normalize_server_addr("vps.example.com:8443").as_deref(),
            Some("vps.example.com:8443")
        );
        assert_eq!(
            normalize_server_addr("[2001:db8::1]:9000").as_deref(),
            Some("[2001:db8::1]:9000")
        );
        assert!(valid_server_addr("vps.example.com:7443"));
        assert!(!valid_server_addr("vps.example.com:0"));
        assert!(!valid_server_addr("-oProxyCommand=id"));
        assert!(!valid_server_addr("vps.example.com;id"));
    }

    #[test]
    fn relay_probes_bridges_and_rejects_wrong_token_or_offline_node() {
        let token = generate_token();
        assert_eq!(token.len(), 64);

        let server = RelayServer::start("127.0.0.1:0", token.clone()).unwrap();
        let relay_addr = server.local_addr().to_string();

        // 1. Offline node reports NotConnected immediately.
        let offline = probe_node(&relay_addr, "gpu-box", &token, Duration::from_secs(2));
        assert_eq!(offline.unwrap_err().kind(), io::ErrorKind::NotConnected);

        // 2. Wrong token is rejected with PermissionDenied.
        let bad_auth = probe_node(
            &relay_addr,
            "gpu-box",
            "wrong-token",
            Duration::from_secs(2),
        );
        assert_eq!(
            bad_auth.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        // 3. Spin up a dummy local echo service (standing in for target 127.0.0.1:22).
        let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_addr = target_listener.local_addr().unwrap().to_string();
        let target_thread = thread::spawn(move || {
            let (mut conn, _) = target_listener.accept().unwrap();
            let mut buf = [0u8; 16];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(b"ECHO:").unwrap();
            conn.write_all(&buf[..n]).unwrap();
            let _ = conn.shutdown(Shutdown::Write);
        });

        // 4. Start outbound RelayAgent pointing at the relay and echo service.
        let mut agent = RelayAgent::start(AgentConfig::new(
            relay_addr.clone(),
            "gpu-box".into(),
            token.clone(),
            target_addr,
        ))
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !agent.is_connected() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(agent.is_connected());

        // 5. End-to-end probe succeeds and returns real RTT.
        let rtt = probe_node(&relay_addr, "gpu-box", &token, Duration::from_secs(2)).unwrap();
        assert!(rtt < Duration::from_secs(2));

        // 6. Desktop connects blindly through relay and exchanges bytes with target.
        let mut client =
            connect_node(&relay_addr, "gpu-box", &token, Duration::from_secs(2)).unwrap();
        client.write_all(b"hello-ssh").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"ECHO:hello-ssh");

        target_thread.join().unwrap();
        agent.stop();
        // After agent stops, node quickly becomes offline again.
        let deadline = Instant::now() + Duration::from_secs(2);
        while probe_node(&relay_addr, "gpu-box", &token, Duration::from_secs(1)).is_ok()
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            probe_node(&relay_addr, "gpu-box", &token, Duration::from_secs(1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotConnected
        );
    }

    #[test]
    fn relay_lists_peers_updates_metadata_and_routes_daemon_streams() {
        let token = generate_token();
        let server = RelayServer::start("127.0.0.1:0", token.clone()).unwrap();
        let relay_addr = server.local_addr().to_string();

        assert!(server.online_peers().is_empty());
        assert!(
            list_peers(&relay_addr, &token, Duration::from_secs(2))
                .unwrap()
                .is_empty()
        );

        // Agent A: plain SSH-only agent (no daemon stream handler).
        let mut ssh_only = RelayAgent::start(AgentConfig::new(
            relay_addr.clone(),
            "ssh-only".into(),
            token.clone(),
            "127.0.0.1:1".into(),
        ))
        .unwrap();

        // Agent B: daemon mesh agent that echoes with a MESH: prefix without touching any TCP port.
        let mut mesh_cfg = AgentConfig::new(
            relay_addr.clone(),
            "worker-b".into(),
            token.clone(),
            "127.0.0.1:1".into(),
        );
        mesh_cfg.meta = NodeMeta::current(false, true, true);
        mesh_cfg.on_daemon_stream = Some(Arc::new(|mut stream: TcpStream| {
            let mut buf = [0u8; 32];
            if let Ok(n) = stream.read(&mut buf) {
                let _ = stream.write_all(b"MESH:");
                let _ = stream.write_all(&buf[..n]);
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            }
        }));
        let mut worker_b = RelayAgent::start(mesh_cfg).unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while (!ssh_only.is_connected() || !worker_b.is_connected()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(15));
        }
        assert!(ssh_only.is_connected() && worker_b.is_connected());

        // Hub sees both peers with exact announced capabilities.
        let peers = list_peers(&relay_addr, &token, Duration::from_secs(2)).unwrap();
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].node, "ssh-only");
        assert!(!peers[0].daemon_mesh);
        assert_eq!(peers[1].node, "worker-b");
        assert!(peers[1].daemon_mesh);
        assert!(!peers[1].allow_exec);
        assert!(peers[1].allow_send);
        assert_eq!(peers[1].os, std::env::consts::OS);
        assert_eq!(peers[1].arch, std::env::consts::ARCH);
        assert_eq!(server.online_peers().len(), 2);

        // Live metadata update propagates without disconnecting the agent.
        worker_b.update_meta(NodeMeta::current(true, true, true));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !server
            .online_peers()
            .iter()
            .any(|p| p.node == "worker-b" && p.allow_exec)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(20));
        }
        let updated = list_peers(&relay_addr, &token, Duration::from_secs(2)).unwrap();
        assert!(
            updated
                .iter()
                .any(|p| p.node == "worker-b" && p.allow_exec && p.daemon_mesh)
        );

        // Dialing daemon stream to an SSH-only node fails fast with Unsupported.
        let unsupported =
            connect_daemon(&relay_addr, "ssh-only", &token, Duration::from_secs(2)).unwrap_err();
        assert_eq!(unsupported.kind(), io::ErrorKind::Unsupported);

        // Dialing daemon stream to worker-b reaches its in-process handler directly.
        let mut mesh_conn =
            connect_daemon(&relay_addr, "worker-b", &token, Duration::from_secs(2)).unwrap();
        mesh_conn.write_all(b"ping-daemon").unwrap();
        mesh_conn.shutdown(Shutdown::Write).unwrap();
        let mut reply = Vec::new();
        mesh_conn.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"MESH:ping-daemon");

        worker_b.stop();
        ssh_only.stop();
    }

    #[test]
    fn relay_server_and_agent_stop_promptly_without_polling() {
        let mut server = RelayServer::start("127.0.0.1:0", "tok".into()).unwrap();
        let addr = server.local_addr().to_string();
        let started = Instant::now();
        server.stop();
        assert!(started.elapsed() < Duration::from_millis(100));

        let mut agent = RelayAgent::start(AgentConfig::new(
            addr,
            "node-stop".into(),
            "tok".into(),
            "127.0.0.1:22".into(),
        ))
        .unwrap();
        thread::sleep(Duration::from_millis(20));
        let agent_started = Instant::now();
        agent.stop();
        assert!(agent_started.elapsed() < Duration::from_millis(100));
    }
}
