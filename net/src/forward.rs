//! On-demand local port forwarding with automatic reclaim.
//!
//! When the user clicks a loopback link printed on a remote machine, the GUI
//! calls [`ForwardManager::ensure`]. The manager binds a listener on
//! `127.0.0.1` (the remote port number if it is free, otherwise an
//! OS-assigned port) and, for every accepted connection, opens one byte
//! stream to the remote service through a [`Connector`]. With
//! [`SshConnector`] that stream is `ssh -W host:port` multiplexed over the
//! machine's OpenSSH ControlMaster, so Retty sees every individual TCP
//! connection and knows exactly when a mapping is in use.
//!
//! Reclaim policy: a mapping with no active connections whose last use
//! (creation, `ensure`, connection open or close) is older than the idle
//! lease is closed by [`ForwardManager::reap`], which a background thread
//! runs every [`DEFAULT_REAP_INTERVAL`]. Pinned mappings are never reaped.
//! Long-lived connections (WebSocket, SSE, keep-alive) keep a mapping alive
//! for as long as they stay open.
//!
//! Threads: one accept thread per mapping (blocking `accept`, woken by a
//! self-connection on close) and two pump threads per forwarded connection.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use crate::traffic::{TrafficCounters, TrafficSource};

/// Default idle lease: a mapping without connections survives this long.
pub const DEFAULT_IDLE_LEASE: Duration = Duration::from_secs(15 * 60);
/// How often the background reaper runs.
pub const DEFAULT_REAP_INTERVAL: Duration = Duration::from_secs(5);
/// After one direction of a connection reaches EOF, the other direction may
/// stay open this long before the connection is aborted. Protects against
/// peers that never close after a half-close.
pub const HALF_CLOSE_GRACE: Duration = Duration::from_secs(30);
/// Timeout for each address tried by [`TcpConnector`].
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for a transport to report why it produced no data.
const FAILURE_WAIT: Duration = Duration::from_millis(1500);
/// Upper bound on captured `ssh` stderr.
const STDERR_LIMIT: usize = 8 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Streams and connectors
// ---------------------------------------------------------------------------

/// Out-of-band control over a [`RemoteStream`].
pub trait StreamControl: Send + Sync {
    /// Tears the stream down: unblocks pending reads and writes and releases
    /// the transport (closes sockets, kills and reaps child processes).
    /// Must be idempotent.
    fn abort(&self);

    /// Waits up to `wait` for the transport to fail on its own and returns a
    /// human-readable reason if it did (e.g. `ssh` stderr). `None` means no
    /// failure was observed. Called when a connection produced no data.
    fn failure(&self, wait: Duration) -> Option<String> {
        let _ = wait;
        None
    }
}

/// One bidirectional byte stream to a remote service, already split into
/// halves so the two directions can be pumped by separate threads.
///
/// Dropping `writer` must signal EOF to the remote service (half-close).
pub struct RemoteStream {
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub control: Arc<dyn StreamControl>,
}

impl fmt::Debug for RemoteStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteStream").finish_non_exhaustive()
    }
}

impl RemoteStream {
    pub fn new(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        control: Arc<dyn StreamControl>,
    ) -> Self {
        Self {
            reader,
            writer,
            control,
        }
    }

    /// Wraps a connected TCP stream.
    pub fn from_tcp(stream: TcpStream) -> io::Result<Self> {
        let _ = stream.set_nodelay(true);
        let reader = stream.try_clone()?;
        let writer = TcpWriteHalf(stream.try_clone()?);
        Ok(Self::new(
            Box::new(reader),
            Box::new(writer),
            Arc::new(TcpControl(stream)),
        ))
    }

    /// Wraps a child process whose stdin and stdout carry the stream (as
    /// with `ssh -W`). stdin and stdout must be piped; a piped stderr is
    /// captured (last 8 KiB) and reported by [`StreamControl::failure`] when
    /// the child exits with a non-zero status. Aborting kills and reaps the
    /// child.
    pub fn from_child(mut child: Child) -> io::Result<Self> {
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "child process needs piped stdin and stdout",
            ));
        };
        let stderr = Arc::new(StderrBuffer::default());
        match child.stderr.take() {
            Some(mut pipe) => {
                let sink = stderr.clone();
                let spawned = thread::Builder::new()
                    .name("retty-fwd-stderr".into())
                    .spawn(move || {
                        let mut buf = [0u8; 1024];
                        loop {
                            match pipe.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => sink.push(&buf[..n]),
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                                Err(_) => break,
                            }
                        }
                        sink.finish();
                    });
                if spawned.is_err() {
                    stderr.finish();
                }
            }
            None => stderr.finish(),
        }
        Ok(Self::new(
            Box::new(stdout),
            Box::new(stdin),
            Arc::new(ChildControl {
                child: Mutex::new(child),
                stderr,
            }),
        ))
    }
}

/// Write half of a TCP stream that half-closes the socket when dropped.
struct TcpWriteHalf(TcpStream);

impl Write for TcpWriteHalf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl Drop for TcpWriteHalf {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }
}

struct TcpControl(TcpStream);

impl StreamControl for TcpControl {
    fn abort(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

#[derive(Default)]
struct StderrBuffer {
    state: Mutex<(Vec<u8>, bool)>,
    done: Condvar,
}

impl StderrBuffer {
    fn push(&self, bytes: &[u8]) {
        let mut state = lock(&self.state);
        state.0.extend_from_slice(bytes);
        if state.0.len() > STDERR_LIMIT {
            let excess = state.0.len() - STDERR_LIMIT;
            state.0.drain(..excess);
        }
    }

    fn finish(&self) {
        lock(&self.state).1 = true;
        self.done.notify_all();
    }

    /// Text captured so far, waiting up to `wait` for the pipe to close.
    fn text(&self, wait: Duration) -> String {
        let state = lock(&self.state);
        let (state, _) = self
            .done
            .wait_timeout_while(state, wait, |s| !s.1)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        String::from_utf8_lossy(&state.0).into_owned()
    }
}

struct ChildControl {
    child: Mutex<Child>,
    stderr: Arc<StderrBuffer>,
}

impl StreamControl for ChildControl {
    fn abort(&self) {
        let mut child = lock(&self.child);
        if let Ok(None) = child.try_wait() {
            let _ = child.kill();
        }
        let _ = child.wait();
    }

    fn failure(&self, wait: Duration) -> Option<String> {
        let deadline = Instant::now() + wait;
        loop {
            let status = lock(&self.child).try_wait();
            match status {
                Ok(Some(status)) => {
                    // Killed by a signal (usually by us): not a failure.
                    if status.success() || status.code().is_none() {
                        return None;
                    }
                    let text = self.stderr.text(Duration::from_millis(300));
                    return Some(describe_child_failure(&text, status));
                }
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                _ => return None,
            }
        }
    }
}

fn describe_child_failure(stderr: &str, status: ExitStatus) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" / ");
    let detail = if tail.is_empty() {
        format!("ssh exited with {status}")
    } else {
        tail
    };
    if stderr.contains("Connection refused") {
        format!("remote service refused the connection ({detail})")
    } else {
        detail
    }
}

/// Opens byte streams to services as seen from one machine.
pub trait Connector: Send + Sync + 'static {
    /// Opens one byte stream to `host:port` as seen from the remote machine.
    fn connect(&self, host: &str, port: u16) -> io::Result<RemoteStream>;

    /// `true` when the connector reaches this machine's own network
    /// namespace (like [`TcpConnector`]). Such mappings never reuse the
    /// target port locally, because the listener would forward to itself.
    fn is_local(&self) -> bool {
        false
    }
}

/// Connects directly over TCP from this machine. Used for the local machine
/// and in tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TcpConnector;

impl Connector for TcpConnector {
    fn connect(&self, host: &str, port: u16) -> io::Result<RemoteStream> {
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let mut last_error = None;
        for addr in (host, port).to_socket_addrs()? {
            match TcpStream::connect_timeout(&addr, TCP_CONNECT_TIMEOUT) {
                Ok(stream) => return RemoteStream::from_tcp(stream),
                Err(e) => last_error = Some(e),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("{host}: no addresses"))
        }))
    }

    fn is_local(&self) -> bool {
        true
    }
}

/// Opens streams with `ssh -W host:port`, sharing (or starting) the
/// machine's OpenSSH ControlMaster at `control_path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshConnector {
    /// `[user@]host` or a `Host` alias from `~/.ssh/config`.
    pub destination: String,
    pub port: Option<u16>,
    pub identity_file: Option<PathBuf>,
    pub control_path: PathBuf,
}

impl SshConnector {
    pub fn new(destination: impl Into<String>, control_path: impl Into<PathBuf>) -> Self {
        Self {
            destination: destination.into(),
            port: None,
            identity_file: None,
            control_path: control_path.into(),
        }
    }

    /// The `ssh` invocation for one stream, with stdin, stdout and stderr
    /// piped:
    ///
    /// `ssh -o ControlMaster=auto -o ControlPersist=10m -o ControlPath=<p>
    /// [-p port] [-i id] -o ExitOnForwardFailure=yes -W host:port destination`
    ///
    /// `%` in paths is escaped as `%%` (ssh expands `%` tokens) and a control
    /// path containing whitespace is double-quoted (ssh splits option values
    /// on whitespace). IPv6 hosts are bracketed.
    pub fn command(&self, host: &str, port: u16) -> Command {
        let mut command = Command::new("ssh");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW for background forwards
        }
        #[cfg(unix)]
        command
            .arg("-o")
            .arg("ControlMaster=auto")
            .arg("-o")
            .arg("ControlPersist=10m")
            .arg("-o")
            .arg(format!(
                "ControlPath={}",
                ssh_option_path(&self.control_path)
            ));
        if let Some(port) = self.port {
            command.arg("-p").arg(port.to_string());
        }
        if let Some(identity) = &self.identity_file {
            command
                .arg("-i")
                .arg(identity.to_string_lossy().replace('%', "%%"));
        }
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let target = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        command
            .arg("-o")
            .arg("ExitOnForwardFailure=yes")
            .arg(crate::compression_option())
            .arg("-W")
            .arg(target)
            .arg(&self.destination)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
}

#[cfg(unix)]
fn ssh_option_path(path: &Path) -> String {
    let escaped = path.to_string_lossy().replace('%', "%%");
    if escaped.chars().any(char::is_whitespace) {
        format!("\"{escaped}\"")
    } else {
        escaped
    }
}

impl Connector for SshConnector {
    fn connect(&self, host: &str, port: u16) -> io::Result<RemoteStream> {
        if self.destination.is_empty() || self.destination.starts_with('-') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid ssh destination {:?}", self.destination),
            ));
        }
        let child = self
            .command(host, port)
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("cannot start ssh: {e}")))?;
        RemoteStream::from_child(child)
    }
}

// ---------------------------------------------------------------------------
// Mappings
// ---------------------------------------------------------------------------

/// A snapshot of one forwarding mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub id: u64,
    pub machine_id: String,
    pub remote_host: String,
    pub remote_port: u16,
    /// Port on `127.0.0.1` on this machine.
    pub local_port: u16,
    pub active_connections: usize,
    pub total_connections: u64,
    pub failed_connections: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub last_used: Instant,
    pub pinned: bool,
    /// Why the most recent failed connection failed; cleared by the next
    /// connection that receives data.
    pub last_error: Option<String>,
}

impl Mapping {
    pub fn local_addr(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.local_port))
    }

    pub fn idle_for(&self) -> Duration {
        self.last_used.elapsed()
    }
}

struct Stats {
    active: usize,
    total: u64,
    last_used: Instant,
    pinned: bool,
    last_error: Option<String>,
    conns: HashMap<u64, ConnEntry>,
}

struct ConnEntry {
    client: TcpStream,
    control: Option<Arc<dyn StreamControl>>,
}

impl ConnEntry {
    fn abort(&self) {
        let _ = self.client.shutdown(Shutdown::Both);
        if let Some(control) = &self.control {
            control.abort();
        }
    }
}

struct MapState {
    id: u64,
    machine_id: String,
    remote_host: String,
    remote_port: u16,
    local_port: u16,
    connector: Mutex<Arc<dyn Connector>>,
    /// Only changed while `stats` is locked.
    closed: AtomicBool,
    next_conn: AtomicU64,
    traffic: Arc<TrafficCounters>,
    stats: Mutex<Stats>,
}

impl MapState {
    fn snapshot(&self) -> Mapping {
        let stats = lock(&self.stats);
        let snap = self.traffic.snapshot();
        Mapping {
            id: self.id,
            machine_id: self.machine_id.clone(),
            remote_host: self.remote_host.clone(),
            remote_port: self.remote_port,
            local_port: self.local_port,
            active_connections: stats.active,
            total_connections: stats.total,
            failed_connections: snap.failed_conns,
            tx_bytes: snap.tx_bytes,
            rx_bytes: snap.rx_bytes,
            last_used: stats.last_used,
            pinned: stats.pinned,
            last_error: stats.last_error.clone(),
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn record_error(&self, error: String) {
        lock(&self.stats).last_error = Some(error);
    }

    /// Marks the mapping closed if it is idle past `lease` and not pinned.
    fn close_if_idle(&self, now: Instant, lease: Duration) -> bool {
        let stats = lock(&self.stats);
        if stats.active == 0
            && !stats.pinned
            && now.saturating_duration_since(stats.last_used) >= lease
        {
            self.closed.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// Marks the mapping closed and aborts its connections.
    fn close(&self) {
        let conns = {
            let mut stats = lock(&self.stats);
            self.closed.store(true, Ordering::SeqCst);
            std::mem::take(&mut stats.conns)
        };
        for conn in conns.values() {
            conn.abort();
        }
        self.wake_acceptor();
    }

    fn wake_acceptor(&self) {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.local_port));
        let _ = TcpStream::connect_timeout(&addr, Duration::from_secs(1));
    }
}

fn accept_loop(listener: TcpListener, mapping: Arc<MapState>) {
    for incoming in listener.incoming() {
        if mapping.is_closed() {
            break;
        }
        match incoming {
            Ok(client) => handle_client(&mapping, client),
            // EMFILE and friends: back off instead of spinning.
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn handle_client(mapping: &Arc<MapState>, client: TcpStream) {
    let _ = client.set_nodelay(true);
    let Ok(registered) = client.try_clone() else {
        return;
    };
    let conn_id = mapping.next_conn.fetch_add(1, Ordering::Relaxed);
    {
        let mut stats = lock(&mapping.stats);
        if mapping.is_closed() {
            return;
        }
        stats.active += 1;
        stats.total += 1;
        stats.last_used = Instant::now();
        stats.conns.insert(
            conn_id,
            ConnEntry {
                client: registered,
                control: None,
            },
        );
    }
    let worker = mapping.clone();
    let spawned = thread::Builder::new()
        .name(format!("retty-fwd-{}-up", mapping.local_port))
        .spawn(move || run_connection(worker, conn_id, client));
    if spawned.is_err() {
        finish_connection(mapping, conn_id, None, false);
    }
}

/// Unregisters a connection and updates the mapping's statistics.
fn finish_connection(mapping: &MapState, conn_id: u64, error: Option<String>, got_data: bool) {
    let mut stats = lock(&mapping.stats);
    if let Some(entry) = stats.conns.remove(&conn_id) {
        let _ = entry.client.shutdown(Shutdown::Both);
    }
    stats.active = stats.active.saturating_sub(1);
    stats.last_used = Instant::now();
    if let Some(error) = error {
        stats.last_error = Some(error);
    } else if got_data {
        stats.last_error = None;
    }
}

fn run_connection(mapping: Arc<MapState>, conn_id: u64, client: TcpStream) {
    let connector = lock(&mapping.connector).clone();
    let remote = match connector.connect(&mapping.remote_host, mapping.remote_port) {
        Ok(remote) => remote,
        Err(e) => {
            mapping.traffic.record_io_failure(&e);
            let _ = client.shutdown(Shutdown::Both);
            let error = format!(
                "cannot reach {}:{}: {e}",
                mapping.remote_host, mapping.remote_port
            );
            finish_connection(&mapping, conn_id, Some(error), false);
            return;
        }
    };
    let RemoteStream {
        reader,
        writer,
        control,
    } = remote;
    {
        let mut stats = lock(&mapping.stats);
        match stats.conns.get_mut(&conn_id) {
            Some(entry) => entry.control = Some(control.clone()),
            None => {
                // The mapping was closed while we were connecting.
                drop(stats);
                control.abort();
                let _ = client.shutdown(Shutdown::Both);
                finish_connection(&mapping, conn_id, None, false);
                return;
            }
        }
    }

    let pair = Arc::new(Pair {
        mapping,
        conn_id,
        client,
        control,
        finished: Mutex::new(0),
        changed: Condvar::new(),
        cleaned: AtomicBool::new(false),
        remote_bytes: AtomicU64::new(0),
    });
    let down = pair.clone();
    let spawned = thread::Builder::new()
        .name(format!("retty-fwd-{}-down", pair.mapping.local_port))
        .spawn(move || down.pump_down(reader));
    if spawned.is_err() {
        pair.abort();
        // Counts as both halves so the cleanup below does not wait.
        *lock(&pair.finished) = 1;
    }
    pair.pump_up(writer);
}

/// Both directions of one forwarded connection.
struct Pair {
    mapping: Arc<MapState>,
    conn_id: u64,
    client: TcpStream,
    control: Arc<dyn StreamControl>,
    finished: Mutex<u8>,
    changed: Condvar,
    cleaned: AtomicBool,
    remote_bytes: AtomicU64,
}

impl Pair {
    fn abort(&self) {
        let _ = self.client.shutdown(Shutdown::Both);
        self.control.abort();
    }

    /// Client → remote.
    fn pump_up(&self, mut writer: Box<dyn Write + Send>) {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match (&self.client).read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if writer
                        .write_all(&buf[..n])
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        self.abort();
                        break;
                    }
                    self.mapping.traffic.record_tx(n as u64);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.abort();
                    break;
                }
            }
        }
        // Half-close towards the remote service.
        drop(writer);
        self.finish_half();
    }

    /// Remote → client.
    fn pump_down(&self, mut reader: Box<dyn Read + Send>) {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    if self.remote_bytes.load(Ordering::Relaxed) == 0 {
                        // Nothing ever came back: the remote side failed to
                        // open (or closed immediately). Don't keep the client
                        // waiting.
                        self.abort();
                    } else {
                        let _ = self.client.shutdown(Shutdown::Write);
                    }
                    break;
                }
                Ok(n) => {
                    self.remote_bytes.fetch_add(n as u64, Ordering::Relaxed);
                    if (&self.client).write_all(&buf[..n]).is_err() {
                        self.abort();
                        break;
                    }
                    self.mapping.traffic.record_rx(n as u64);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.abort();
                    break;
                }
            }
        }
        drop(reader);
        self.finish_half();
    }

    fn finish_half(&self) {
        let mut finished = lock(&self.finished);
        *finished += 1;
        self.changed.notify_all();
        if *finished < 2 {
            let (guard, result) = self
                .changed
                .wait_timeout_while(finished, HALF_CLOSE_GRACE, |n| *n < 2)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            drop(guard);
            if result.timed_out() {
                self.abort();
            }
        } else {
            drop(finished);
        }
        self.cleanup();
    }

    fn cleanup(&self) {
        if self.cleaned.swap(true, Ordering::SeqCst) {
            return;
        }
        let got_data = self.remote_bytes.load(Ordering::Relaxed) > 0;
        let error = if got_data || self.mapping.is_closed() {
            None
        } else {
            let reason = self.control.failure(FAILURE_WAIT);
            if reason.is_some() {
                self.mapping
                    .traffic
                    .record_failure(crate::traffic::TrafficErrorKind::ConnectionRefused);
            }
            reason
        };
        self.abort();
        finish_connection(&self.mapping, self.conn_id, error, got_data);
    }
}

// ---------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------

type Key = (String, String, u16);

#[derive(Default)]
struct State {
    mappings: HashMap<u64, Arc<MapState>>,
    by_key: HashMap<Key, u64>,
    shut_down: bool,
}

impl State {
    fn remove(&mut self, id: u64) -> Option<Arc<MapState>> {
        let mapping = self.mappings.remove(&id)?;
        self.by_key.remove(&(
            mapping.machine_id.clone(),
            mapping.remote_host.clone(),
            mapping.remote_port,
        ));
        Some(mapping)
    }
}

#[derive(Default)]
struct ReaperSignal {
    stop: Mutex<bool>,
    wake: Condvar,
}

impl ReaperSignal {
    fn stop(&self) {
        *lock(&self.stop) = true;
        self.wake.notify_all();
    }
}

struct Inner {
    lease: Mutex<Duration>,
    state: Mutex<State>,
    next_id: AtomicU64,
    reaper: Arc<ReaperSignal>,
}

impl Inner {
    fn shutdown(&self) {
        self.reaper.stop();
        let victims: Vec<Arc<MapState>> = {
            let mut state = lock(&self.state);
            state.shut_down = true;
            state.by_key.clear();
            state.mappings.drain().map(|(_, m)| m).collect()
        };
        for mapping in victims {
            mapping.close();
        }
    }

    fn reap(&self) -> Vec<Mapping> {
        let now = Instant::now();
        let lease = *lock(&self.lease);
        let victims: Vec<Arc<MapState>> = {
            let mut state = lock(&self.state);
            let ids: Vec<u64> = state
                .mappings
                .iter()
                .filter(|(_, m)| m.close_if_idle(now, lease))
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter().filter_map(|id| state.remove(id)).collect()
        };
        victims
            .into_iter()
            .map(|mapping| {
                mapping.close();
                mapping.snapshot()
            })
            .collect()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Owns all forwarding mappings. Cheap to clone (handles share state); all
/// methods take `&self` and are thread-safe. Dropping the last handle shuts
/// everything down.
#[derive(Clone)]
pub struct ForwardManager {
    inner: Arc<Inner>,
}

impl fmt::Debug for ForwardManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForwardManager")
            .field("idle_lease", &self.inner.lease)
            .field("mappings", &self.list())
            .finish()
    }
}

impl Default for ForwardManager {
    fn default() -> Self {
        Self::new(DEFAULT_IDLE_LEASE)
    }
}

impl ForwardManager {
    /// A manager with the given idle lease and a background reaper running
    /// every [`DEFAULT_REAP_INTERVAL`].
    pub fn new(idle_lease: Duration) -> Self {
        Self::with_reap_interval(idle_lease, Some(DEFAULT_REAP_INTERVAL))
    }

    /// Like [`ForwardManager::new`] with a custom reaper interval; `None`
    /// disables the background reaper (call [`ForwardManager::reap`]
    /// yourself).
    pub fn with_reap_interval(idle_lease: Duration, reap_interval: Option<Duration>) -> Self {
        let inner = Arc::new(Inner {
            lease: Mutex::new(idle_lease),
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            reaper: Arc::new(ReaperSignal::default()),
        });
        if let Some(interval) = reap_interval {
            let weak = Arc::downgrade(&inner);
            let signal = inner.reaper.clone();
            // If the thread cannot be spawned, mappings are still reaped by
            // explicit `reap` calls.
            let _ = thread::Builder::new()
                .name("retty-fwd-reaper".into())
                .spawn(move || reaper_loop(weak, signal, interval));
        }
        Self { inner }
    }

    pub fn idle_lease(&self) -> Duration {
        *lock(&self.inner.lease)
    }

    /// Applies a new lease on the next sweep without disrupting open connections.
    pub fn set_idle_lease(&self, lease: Duration) {
        *lock(&self.inner.lease) = lease;
    }

    /// Returns the mapping for (`machine_id`, `host`, `port`), creating it if
    /// needed. An existing mapping is reused, its last-use time refreshed and
    /// its connector replaced by `connector` (e.g. after an SSH reconnect).
    ///
    /// A new mapping listens on `127.0.0.1:port` when that port is free (and
    /// the connector is not [local](Connector::is_local)), otherwise on an
    /// OS-assigned port. No remote connection is made until a client
    /// connects; see [`ForwardManager::probe`] to check reachability.
    pub fn ensure(
        &self,
        machine_id: &str,
        connector: Arc<dyn Connector>,
        host: &str,
        port: u16,
    ) -> io::Result<Mapping> {
        self.ensure_custom(machine_id, connector, host, port, None, false)
    }

    /// Returns or creates a mapping for (`machine_id`, `host`, `port`) with an
    /// optional explicit local port and initial `pinned` state.
    ///
    /// When `preferred_local_port` is `Some(lp)`, binds `127.0.0.1:lp` strictly
    /// (failing with `AddrInUse` if occupied rather than silently choosing an
    /// ephemeral port) and rejects local self-forwarding loops.
    pub fn ensure_custom(
        &self,
        machine_id: &str,
        connector: Arc<dyn Connector>,
        host: &str,
        port: u16,
        preferred_local_port: Option<u16>,
        pinned: bool,
    ) -> io::Result<Mapping> {
        if port == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "remote port must not be 0",
            ));
        }
        let host = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if host.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "remote host must not be empty",
            ));
        }
        if let Some(lp) = preferred_local_port {
            if lp == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "local port must not be 0",
                ));
            }
            if connector.is_local()
                && lp == port
                && matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1")
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "local port cannot match remote loopback port on the local machine",
                ));
            }
        }
        let key = (machine_id.to_string(), host.clone(), port);
        let mut state = lock(&self.inner.state);
        if state.shut_down {
            return Err(io::Error::other("forward manager has been shut down"));
        }
        if let Some(mapping) = state.by_key.get(&key).and_then(|id| state.mappings.get(id)) {
            if preferred_local_port.is_none_or(|lp| lp == mapping.local_port) {
                *lock(&mapping.connector) = connector;
                {
                    let mut stats = lock(&mapping.stats);
                    stats.last_used = Instant::now();
                    if pinned {
                        stats.pinned = true;
                    }
                }
                return Ok(mapping.snapshot());
            }
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "target {host}:{port} is already forwarded on local port {}",
                    mapping.local_port
                ),
            ));
        }

        let listener = match preferred_local_port {
            Some(lp) => bind_exact_local(lp)?,
            None => bind_local(port, !connector.is_local())?,
        };
        let local_port = listener.local_addr()?.port();
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let mapping = Arc::new(MapState {
            id,
            machine_id: machine_id.to_string(),
            remote_host: host,
            remote_port: port,
            local_port,
            connector: Mutex::new(connector),
            closed: AtomicBool::new(false),
            next_conn: AtomicU64::new(1),
            traffic: TrafficCounters::new(TrafficSource::PortForward),
            stats: Mutex::new(Stats {
                active: 0,
                total: 0,
                last_used: Instant::now(),
                pinned,
                last_error: None,
                conns: HashMap::new(),
            }),
        });
        let acceptor = mapping.clone();
        thread::Builder::new()
            .name(format!("retty-fwd-{local_port}-accept"))
            .spawn(move || accept_loop(listener, acceptor))?;
        state.mappings.insert(id, mapping.clone());
        state.by_key.insert(key, id);
        Ok(mapping.snapshot())
    }

    /// Opens one test connection through the mapping's connector and waits up
    /// to `wait` for it to fail. Records the outcome in `last_error`.
    ///
    /// With [`SshConnector`], a refused remote port makes `ssh -W` exit
    /// quickly, while a working one keeps it running, so a successful probe
    /// always takes the full `wait`. Callers usually open the browser without
    /// waiting and probe in parallel to show a status.
    pub fn probe(&self, id: u64, wait: Duration) -> io::Result<()> {
        let mapping = lock(&self.inner.state)
            .mappings
            .get(&id)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such mapping"))?;
        let connector = lock(&mapping.connector).clone();
        let result = match connector.connect(&mapping.remote_host, mapping.remote_port) {
            Ok(stream) => {
                let failure = stream.control.failure(wait);
                stream.control.abort();
                match failure {
                    Some(reason) => Err(io::Error::new(io::ErrorKind::ConnectionRefused, reason)),
                    None => Ok(()),
                }
            }
            Err(e) => Err(io::Error::new(
                e.kind(),
                format!(
                    "cannot reach {}:{}: {e}",
                    mapping.remote_host, mapping.remote_port
                ),
            )),
        };
        match &result {
            Ok(()) => lock(&mapping.stats).last_error = None,
            Err(e) => mapping.record_error(e.to_string()),
        }
        result
    }

    /// Snapshots of all mappings, ordered by id.
    pub fn list(&self) -> Vec<Mapping> {
        let mappings: Vec<Arc<MapState>> =
            lock(&self.inner.state).mappings.values().cloned().collect();
        let mut list: Vec<Mapping> = mappings.iter().map(|m| m.snapshot()).collect();
        list.sort_by_key(|m| m.id);
        list
    }

    /// A snapshot of one mapping.
    pub fn get(&self, id: u64) -> Option<Mapping> {
        let mapping = lock(&self.inner.state).mappings.get(&id).cloned()?;
        Some(mapping.snapshot())
    }

    /// Closes a mapping: stops its listener and aborts its connections.
    /// Returns `false` if there was no such mapping.
    pub fn close(&self, id: u64) -> bool {
        let removed = lock(&self.inner.state).remove(id);
        match removed {
            Some(mapping) => {
                mapping.close();
                true
            }
            None => false,
        }
    }

    /// Closes every mapping of a machine (SSH disconnect, machine removal).
    /// Returns the closed mappings.
    pub fn close_machine(&self, machine_id: &str) -> Vec<Mapping> {
        let victims: Vec<Arc<MapState>> = {
            let mut state = lock(&self.inner.state);
            let ids: Vec<u64> = state
                .mappings
                .values()
                .filter(|m| m.machine_id == machine_id)
                .map(|m| m.id)
                .collect();
            ids.into_iter().filter_map(|id| state.remove(id)).collect()
        };
        victims
            .into_iter()
            .map(|mapping| {
                mapping.close();
                mapping.snapshot()
            })
            .collect()
    }

    /// Closes mappings that have no active connections, are not pinned and
    /// were last used longer than the idle lease ago. Returns what it closed.
    pub fn reap(&self) -> Vec<Mapping> {
        self.inner.reap()
    }

    /// Pinned mappings are never reaped. Unpinning counts as a use, so the
    /// mapping gets a full lease. Returns `false` if there is no such mapping.
    pub fn set_pinned(&self, id: u64, pinned: bool) -> bool {
        let Some(mapping) = lock(&self.inner.state).mappings.get(&id).cloned() else {
            return false;
        };
        let mut stats = lock(&mapping.stats);
        stats.pinned = pinned;
        stats.last_used = Instant::now();
        true
    }

    /// Closes everything and stops the reaper. Later `ensure` calls fail.
    /// Also happens when the last handle is dropped.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

fn reaper_loop(inner: Weak<Inner>, signal: Arc<ReaperSignal>, interval: Duration) {
    loop {
        {
            let stop = lock(&signal.stop);
            let (stop, _) = signal
                .wake
                .wait_timeout_while(stop, interval, |stop| !*stop)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *stop {
                return;
            }
        }
        match inner.upgrade() {
            Some(inner) => {
                inner.reap();
            }
            None => return,
        }
    }
}

/// Ask the OS for an exclusive bind. The std listener enables SO_REUSEADDR
/// on Unix, which may shadow a BSD wildcard listener; on Windows, binding a
/// specific loopback address can shadow an existing wildcard (0.0.0.0)
/// listener even with SO_EXCLUSIVEADDRUSE under the same user, so probe the
/// wildcard address with an unbound bind (never listen or connect) first.
/// Probing with connect would send unsolicited connections to unrelated
/// services on this machine.
fn bind_exact_local(port: u16) -> io::Result<TcpListener> {
    use socket2::{Domain, Socket, Type};
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    #[cfg(windows)]
    {
        let probe = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        let wild = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
        probe.set_exclusive_address(true)?;
        probe.bind(&wild.into())?;
    }
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    #[cfg(windows)]
    socket.set_exclusive_address(true)?;
    socket.bind(&addr.into())?;
    socket.listen(128)?;
    Ok(socket.into())
}

fn bind_local(preferred: u16, try_preferred: bool) -> io::Result<TcpListener> {
    if try_preferred {
        use socket2::{Domain, Socket, Type};
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, preferred));
        #[cfg(windows)]
        let wildcard_free = {
            let probe = Socket::new(Domain::IPV4, Type::STREAM, None)?;
            let wild = SocketAddr::from((Ipv4Addr::UNSPECIFIED, preferred));
            probe.set_exclusive_address(true).is_ok() && probe.bind(&wild.into()).is_ok()
        };
        #[cfg(not(windows))]
        let wildcard_free = true;
        if wildcard_free {
            let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
            #[cfg(windows)]
            let exclusive_ok = socket.set_exclusive_address(true).is_ok();
            #[cfg(not(windows))]
            let exclusive_ok = true;
            if exclusive_ok && socket.bind(&addr.into()).is_ok() && socket.listen(128).is_ok() {
                return Ok(socket.into());
            }
        }
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn conflict_does_not_probe_existing_service() {
        for host in [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED] {
            let existing = TcpListener::bind((host, 0)).unwrap();
            let port = existing.local_addr().unwrap().port();
            let mapped = bind_local(port, true).unwrap();
            assert_ne!(mapped.local_addr().unwrap().port(), port);
            existing.set_nonblocking(true).unwrap();
            assert_eq!(
                existing.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            drop(existing);
            let reclaimed = bind_local(port, true).unwrap();
            assert_eq!(reclaimed.local_addr().unwrap().port(), port);
        }
    }

    fn assert_ssh_args(command: &Command, control: &str, rest: &[&str]) {
        let mut expected = Vec::new();
        if cfg!(unix) {
            expected.extend([
                "-o",
                "ControlMaster=auto",
                "-o",
                "ControlPersist=10m",
                "-o",
                control,
            ]);
        }
        expected.extend_from_slice(rest);
        assert_eq!(args(command), expected);
    }

    #[test]
    fn ssh_command_minimal() {
        let ssh = SshConnector::new("devbox", "/tmp/retty-cm-devbox");
        let command = ssh.command("localhost", 8888);
        assert_eq!(command.get_program(), OsStr::new("ssh"));
        assert_ssh_args(
            &command,
            "ControlPath=/tmp/retty-cm-devbox",
            &[
                "-o",
                "ExitOnForwardFailure=yes",
                crate::compression_option(),
                "-W",
                "localhost:8888",
                "devbox",
            ],
        );
    }

    #[test]
    fn ssh_command_full() {
        let ssh = SshConnector {
            destination: "me@host.example".into(),
            port: Some(2222),
            identity_file: Some(PathBuf::from("/home/me/.ssh/id_ed25519")),
            control_path: PathBuf::from("/tmp/cm"),
        };
        assert_ssh_args(
            &ssh.command("::1", 3000),
            "ControlPath=/tmp/cm",
            &[
                "-p",
                "2222",
                "-i",
                "/home/me/.ssh/id_ed25519",
                "-o",
                "ExitOnForwardFailure=yes",
                crate::compression_option(),
                "-W",
                "[::1]:3000",
                "me@host.example",
            ],
        );
        assert!(
            args(&ssh.command("[::1]", 1)).ends_with(&["[::1]:1".into(), "me@host.example".into()])
        );
    }

    #[test]
    fn ssh_command_escapes_paths() {
        let ssh = SshConnector {
            identity_file: Some(PathBuf::from("/keys/100%key")),
            ..SshConnector::new("h", "/Users/me/Library/Application Support/Retty/cm-%h")
        };
        assert_ssh_args(
            &ssh.command("localhost", 1),
            "ControlPath=\"/Users/me/Library/Application Support/Retty/cm-%%h\"",
            &[
                "-i",
                "/keys/100%%key",
                "-o",
                "ExitOnForwardFailure=yes",
                crate::compression_option(),
                "-W",
                "localhost:1",
                "h",
            ],
        );
    }

    #[test]
    fn ssh_connector_rejects_option_like_destination() {
        let ssh = SshConnector::new("-oProxyCommand=evil", "/tmp/cm");
        let err = ssh.connect("localhost", 1).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let err = SshConnector::new("", "/tmp/cm")
            .connect("localhost", 1)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn child_failure_description() {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            let status = ExitStatus::from_raw(255 << 8);
            let text = "channel 0: open failed: connect failed: Connection refused\n\
                        stdio forwarding failed\n";
            let described = describe_child_failure(text, status);
            assert!(described.starts_with("remote service refused the connection ("));
            assert!(described.contains("stdio forwarding failed"));
            let described = describe_child_failure("", status);
            assert!(described.starts_with("ssh exited with"), "{described}");
            let described = describe_child_failure("a\nb\n\nc\nd\n", status);
            assert_eq!(described, "b / c / d");
        }
    }

    #[test]
    fn stderr_buffer_keeps_tail() {
        let buffer = StderrBuffer::default();
        buffer.push(&vec![b'a'; STDERR_LIMIT]);
        buffer.push(b"tail");
        buffer.finish();
        let text = buffer.text(Duration::ZERO);
        assert_eq!(text.len(), STDERR_LIMIT);
        assert!(text.ends_with("tail"));
    }

    #[test]
    fn ensure_rejects_port_zero() {
        let manager = ForwardManager::with_reap_interval(DEFAULT_IDLE_LEASE, None);
        let err = manager
            .ensure("m", Arc::new(TcpConnector), "localhost", 0)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn ensure_custom_respects_local_port_pinning_and_loop_guard() {
        let manager = ForwardManager::with_reap_interval(Duration::ZERO, None);
        // Reject local self-forwarding loop.
        let err = manager
            .ensure_custom(
                "local",
                Arc::new(TcpConnector),
                "127.0.0.1",
                5432,
                Some(5432),
                true,
            )
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Reject empty host and zero local port.
        assert_eq!(
            manager
                .ensure_custom("m", Arc::new(TcpConnector), " ", 5432, None, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            manager
                .ensure_custom(
                    "m",
                    Arc::new(TcpConnector),
                    "127.0.0.1",
                    5432,
                    Some(0),
                    true
                )
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        // Bind a busy port and verify ensure_custom fails instead of silently rebinding.
        let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let busy_port = busy.local_addr().unwrap().port();
        assert!(
            manager
                .ensure_custom(
                    "m",
                    Arc::new(TcpConnector),
                    "127.0.0.1",
                    5432,
                    Some(busy_port),
                    true
                )
                .is_err()
        );
        drop(busy);

        // Free port succeeds with exact local_port and pinned=true surviving reap().
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let chosen = probe.local_addr().unwrap().port();
        drop(probe);
        let mapped = manager
            .ensure_custom(
                "m",
                Arc::new(TcpConnector),
                "127.0.0.1",
                5432,
                Some(chosen),
                true,
            )
            .unwrap();
        assert_eq!(mapped.local_port, chosen);
        assert!(mapped.pinned);
        // Re-ensuring the same key must reuse without deadlocking and preserve pinned state.
        let reused = manager
            .ensure_custom("m", Arc::new(TcpConnector), "127.0.0.1", 5432, None, false)
            .unwrap();
        assert_eq!(reused.id, mapped.id);
        assert_eq!(reused.local_port, chosen);
        assert!(reused.pinned);
        assert!(
            manager.reap().is_empty(),
            "pinned forward must not be reaped"
        );
    }
}
