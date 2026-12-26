//! Local multi-protocol mixed proxy for Retty's "Share local network" feature.
//!
//! A single loopback listener automatically detects every incoming TCP proxy protocol
//! from its first byte:
//! - `0x05`: SOCKS5 (`CONNECT`, IPv4 / IPv6 / domain `socks5h://` & `socks5://`)
//! - `0x04`: SOCKS4 & SOCKS4a (`CONNECT`, IPv4 / domain `socks4a://` & `socks4://`)
//! - ASCII HTTP method:
//!   - `CONNECT host:port HTTP/1.x` (HTTPS / TLS / WebSocket / arbitrary TCP tunnel)
//!   - Forward HTTP requests (`GET`/`POST`/`PUT`/`DELETE`/`HEAD`/`OPTIONS`/`PATCH`/`TRACE`
//!     with absolute-form `http://host[:port]/path` or `Host:` header)
//!
//! Outbound connections can go directly through the local OS network stack (including
//! VPN / TUN interfaces) or automatically chain through any active desktop HTTP, HTTPS,
//! SOCKS5, or SOCKS4/4a system/environment proxy while respecting `NO_PROXY` rules.

use std::io::{self, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use socket2::{SockRef, TcpKeepalive};

use crate::traffic::{
    TrafficCounters, TrafficErrorKind, TrafficSnapshot, TrafficSource, copy_counted,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const SYSTEM_PROXY_CACHE_TTL: Duration = Duration::from_secs(5);

/// Upstream proxy protocol supported when chaining outbound traffic from the desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpstreamProxy {
    Http {
        host: String,
        port: u16,
        auth: Option<(String, String)>,
    },
    Socks5 {
        host: String,
        port: u16,
        auth: Option<(String, String)>,
        remote_dns: bool,
    },
    Socks4 {
        host: String,
        port: u16,
        remote_dns: bool,
    },
}

impl UpstreamProxy {
    /// Parses a proxy URL (`http://`, `https://`, `socks5h://`, `socks5://`, `socks://`,
    /// `socks4a://`, `socks4://`, or bare `host:port` treated as `http://`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (scheme, rest) = match trimmed.split_once("://") {
            Some((s, r)) => (s.to_ascii_lowercase(), r),
            None => ("http".to_owned(), trimmed),
        };
        // Strip any trailing path/query (`http://127.0.0.1:7890/`).
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
        if authority.is_empty() {
            return None;
        }
        let (auth, hostport) = match authority.rsplit_once('@') {
            Some((creds, hp)) => {
                let (user, pass) = match creds.split_once(':') {
                    Some((u, p)) => (percent_decode(u), percent_decode(p)),
                    None => (percent_decode(creds), String::new()),
                };
                (Some((user, pass)), hp)
            }
            None => (None, authority),
        };
        let default_port = match scheme.as_str() {
            "http" => 8080,
            "https" => 443,
            "socks5" | "socks5h" | "socks" | "socks4" | "socks4a" => 1080,
            _ => return None,
        };
        let (host, port) = parse_host_port(hostport, Some(default_port))?;
        match scheme.as_str() {
            "http" => Some(Self::Http { host, port, auth }),
            "socks5h" | "socks" => Some(Self::Socks5 {
                host,
                port,
                auth,
                remote_dns: true,
            }),
            "socks5" => Some(Self::Socks5 {
                host,
                port,
                auth,
                remote_dns: false,
            }),
            "socks4a" => Some(Self::Socks4 {
                host,
                port,
                remote_dns: true,
            }),
            "socks4" => Some(Self::Socks4 {
                host,
                port,
                remote_dns: false,
            }),
            _ => None,
        }
    }

    fn host_port(&self) -> (&str, u16) {
        match self {
            Self::Http { host, port, .. }
            | Self::Socks5 { host, port, .. }
            | Self::Socks4 { host, port, .. } => (host, *port),
        }
    }
}

/// Outbound routing policy for [`MixedProxy`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpstreamConfig {
    /// Upstream proxy for plain HTTP requests (falls back to `tunnel` if `None`).
    pub http: Option<UpstreamProxy>,
    /// Upstream proxy for `CONNECT` / HTTPS / SOCKS TCP tunnels.
    pub tunnel: Option<UpstreamProxy>,
    /// Host/suffix/CIDR patterns that bypass upstream proxies and dial directly.
    pub no_proxy: Vec<String>,
}

impl UpstreamConfig {
    /// Direct connection mode (no upstream proxy chaining).
    pub fn direct() -> Self {
        Self::default()
    }

    /// Reads upstream proxies from environment variables and (on macOS) `scutil --proxy`.
    pub fn from_system() -> Self {
        let env_get = |k: &str| {
            std::env::var(k)
                .ok()
                .or_else(|| std::env::var(k.to_ascii_lowercase()).ok())
                .filter(|v| !v.trim().is_empty())
        };
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut cfg = Self::from_env_values(
            env_get("HTTP_PROXY").as_deref(),
            env_get("HTTPS_PROXY").as_deref(),
            env_get("ALL_PROXY").as_deref(),
            env_get("NO_PROXY").as_deref(),
        );
        #[cfg(target_os = "macos")]
        if cfg.http.is_none()
            && cfg.tunnel.is_none()
            && let Ok(output) = std::process::Command::new("scutil")
                .arg("--proxy")
                .stdin(std::process::Stdio::null())
                .output()
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            cfg = parse_macos_scutil_proxy(&text);
        }
        cfg
    }

    fn from_env_values(
        http_proxy: Option<&str>,
        https_proxy: Option<&str>,
        all_proxy: Option<&str>,
        no_proxy: Option<&str>,
    ) -> Self {
        let http = http_proxy
            .and_then(UpstreamProxy::parse)
            .or_else(|| all_proxy.and_then(UpstreamProxy::parse));
        let tunnel = https_proxy
            .and_then(UpstreamProxy::parse)
            .or_else(|| all_proxy.and_then(UpstreamProxy::parse))
            .or_else(|| http.clone());
        let no_proxy = no_proxy
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            http,
            tunnel,
            no_proxy,
        }
    }

    fn select_for_tunnel(&self, host: &str, self_addr: SocketAddr) -> Option<&UpstreamProxy> {
        let proxy = self.tunnel.as_ref().or(self.http.as_ref())?;
        if self.should_bypass(host, proxy, self_addr) {
            return None;
        }
        Some(proxy)
    }

    fn select_for_http(&self, host: &str, self_addr: SocketAddr) -> Option<&UpstreamProxy> {
        let proxy = self.http.as_ref().or(self.tunnel.as_ref())?;
        if self.should_bypass(host, proxy, self_addr) {
            return None;
        }
        Some(proxy)
    }

    fn should_bypass(&self, host: &str, proxy: &UpstreamProxy, self_addr: SocketAddr) -> bool {
        // Never recurse back into our own loopback listener.
        let (phost, pport) = proxy.host_port();
        if pport == self_addr.port() && is_loopback_host(phost) {
            return true;
        }
        if is_loopback_host(host) {
            return true;
        }
        matches_no_proxy(host, &self.no_proxy)
    }
}

enum UpstreamSource {
    Fixed(UpstreamConfig),
    System(Mutex<(Instant, UpstreamConfig)>),
}

impl UpstreamSource {
    fn current(&self) -> UpstreamConfig {
        match self {
            Self::Fixed(cfg) => cfg.clone(),
            Self::System(cache) => {
                let mut guard = cache.lock().unwrap();
                if guard.0.elapsed() >= SYSTEM_PROXY_CACHE_TTL {
                    guard.1 = UpstreamConfig::from_system();
                    guard.0 = Instant::now();
                }
                guard.1.clone()
            }
        }
    }
}

/// Running local multi-protocol proxy server. Dropping or calling [`MixedProxy::stop`]
/// closes the listening socket cleanly.
pub struct MixedProxy {
    addr: SocketAddr,
    counters: Arc<TrafficCounters>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MixedProxy {
    /// Starts a mixed proxy on `127.0.0.1:0` that automatically chains through
    /// desktop environment / system proxies (when enabled) or connects directly.
    pub fn start_system() -> io::Result<Self> {
        let initial = UpstreamConfig::from_system();
        Self::start_with_source(
            "127.0.0.1:0",
            Arc::new(UpstreamSource::System(Mutex::new((
                Instant::now(),
                initial,
            )))),
        )
    }

    /// Starts a mixed proxy on `listen` with a fixed [`UpstreamConfig`] (useful in tests
    /// or explicit upstream chaining).
    pub fn start_with_upstream(listen: &str, upstream: UpstreamConfig) -> io::Result<Self> {
        Self::start_with_source(listen, Arc::new(UpstreamSource::Fixed(upstream)))
    }

    /// Starts a mixed proxy on `127.0.0.1:0` with direct outbound connections only.
    pub fn start_direct() -> io::Result<Self> {
        Self::start_with_upstream("127.0.0.1:0", UpstreamConfig::direct())
    }

    fn start_with_source(listen: &str, upstream: Arc<UpstreamSource>) -> io::Result<Self> {
        let listener = TcpListener::bind(listen)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let counters = TrafficCounters::new(TrafficSource::ReverseShare);
        let accept_counters = Arc::clone(&counters);

        let handle = thread::Builder::new()
            .name("retty-mixed-proxy".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    match incoming {
                        Ok(stream) => {
                            configure_tcp(&stream);
                            let upstream = Arc::clone(&upstream);
                            let stats = Arc::clone(&accept_counters);
                            let _ = thread::Builder::new()
                                .name("retty-proxy-conn".into())
                                .spawn(move || handle_client(stream, addr, &upstream, stats));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;

        Ok(Self {
            addr,
            counters,
            stop,
            handle: Some(handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn traffic(&self) -> TrafficSnapshot {
        self.counters.snapshot()
    }

    pub fn counters(&self) -> Arc<TrafficCounters> {
        Arc::clone(&self.counters)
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

impl Drop for MixedProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---- Connection Dispatch -------------------------------------------------------------------

fn configure_tcp(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(30))
        .with_interval(Duration::from_secs(10));
    let _ = SockRef::from(stream).set_tcp_keepalive(&keepalive);
}

fn handle_client(
    mut client: TcpStream,
    self_addr: SocketAddr,
    upstream: &UpstreamSource,
    counters: Arc<TrafficCounters>,
) {
    let _active = counters.enter_conn();
    let _ = client.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let _ = client.set_write_timeout(Some(HANDSHAKE_TIMEOUT));

    let mut first = [0u8; 1];
    if let Err(err) = client.read_exact(&mut first) {
        counters.record_io_failure(&err);
        return;
    }
    let cfg = upstream.current();
    match first[0] {
        0x05 => handle_socks5(client, self_addr, &cfg, &counters),
        0x04 => handle_socks4(client, self_addr, &cfg, &counters),
        b if b.is_ascii_alphabetic() => handle_http(client, b, self_addr, &cfg, &counters),
        _ => counters.record_failure(TrafficErrorKind::ProtocolError),
    }
}

// ---- SOCKS5 (RFC 1928) ---------------------------------------------------------------------

fn handle_socks5(
    mut client: TcpStream,
    self_addr: SocketAddr,
    cfg: &UpstreamConfig,
    counters: &Arc<TrafficCounters>,
) {
    let mut nmethods = [0u8; 1];
    if client.read_exact(&mut nmethods).is_err() {
        return;
    }
    let mut methods = vec![0u8; usize::from(nmethods[0])];
    if !methods.is_empty() && client.read_exact(&mut methods).is_err() {
        return;
    }
    if !methods.contains(&0x00) {
        let _ = client.write_all(&[0x05, 0xFF]);
        let _ = client.flush();
        return;
    }
    if client.write_all(&[0x05, 0x00]).is_err() || client.flush().is_err() {
        return;
    }

    let mut hdr = [0u8; 4];
    if client.read_exact(&mut hdr).is_err() {
        return;
    }
    if hdr[0] != 0x05 {
        return;
    }
    if hdr[1] != 0x01 {
        // Only TCP CONNECT is supported over reverse TCP forwarding.
        let _ = send_socks5_reply(&mut client, 0x07);
        return;
    }
    let host = match hdr[3] {
        0x01 => {
            let mut ip = [0u8; 4];
            if client.read_exact(&mut ip).is_err() {
                return;
            }
            Ipv4Addr::from(ip).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            if client.read_exact(&mut len).is_err() {
                return;
            }
            let mut domain = vec![0u8; usize::from(len[0])];
            if client.read_exact(&mut domain).is_err() {
                return;
            }
            let Ok(text) = String::from_utf8(domain) else {
                let _ = send_socks5_reply(&mut client, 0x04);
                return;
            };
            text
        }
        0x04 => {
            let mut ip = [0u8; 16];
            if client.read_exact(&mut ip).is_err() {
                return;
            }
            let v6 = Ipv6Addr::from(ip);
            match v6.to_ipv4_mapped() {
                Some(v4) => v4.to_string(),
                None => v6.to_string(),
            }
        }
        _ => {
            counters.record_failure(TrafficErrorKind::ProtocolError);
            let _ = send_socks5_reply(&mut client, 0x08);
            return;
        }
    };
    let mut port_buf = [0u8; 2];
    if client.read_exact(&mut port_buf).is_err() {
        return;
    }
    let port = u16::from_be_bytes(port_buf);
    if port == 0 || host.is_empty() {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = send_socks5_reply(&mut client, 0x04);
        return;
    }

    match dial_target(&host, port, cfg.select_for_tunnel(&host, self_addr)) {
        Ok(remote) => {
            if send_socks5_reply(&mut client, 0x00).is_ok() {
                splice_tcp(client, remote, counters);
            }
        }
        Err(err) => {
            counters.record_io_failure(&err);
            let _ = send_socks5_reply(&mut client, socks5_error_code(&err));
        }
    }
}

fn send_socks5_reply(stream: &mut TcpStream, rep: u8) -> io::Result<()> {
    stream.write_all(&[0x05, rep, 0x00, 0x01, 0, 0, 0, 0, 0, 0])?;
    stream.flush()
}

fn socks5_error_code(err: &io::Error) -> u8 {
    match err.kind() {
        io::ErrorKind::ConnectionRefused => 0x05,
        io::ErrorKind::HostUnreachable | io::ErrorKind::AddrNotAvailable => 0x04,
        io::ErrorKind::NetworkUnreachable => 0x03,
        io::ErrorKind::TimedOut => 0x06,
        _ => 0x01,
    }
}

// ---- SOCKS4 / SOCKS4a ----------------------------------------------------------------------

fn handle_socks4(
    mut client: TcpStream,
    self_addr: SocketAddr,
    cfg: &UpstreamConfig,
    counters: &Arc<TrafficCounters>,
) {
    let mut hdr = [0u8; 7];
    if client.read_exact(&mut hdr).is_err() {
        return;
    }
    if hdr[0] != 0x01 {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = client.write_all(&[0x00, 0x5B, 0, 0, 0, 0, 0, 0]);
        return;
    }
    let port = u16::from_be_bytes([hdr[1], hdr[2]]);
    let ip = [hdr[3], hdr[4], hdr[5], hdr[6]];
    if read_nul_string(&mut client, 512).is_err() {
        return;
    }
    // SOCKS4a: IP 0.0.0.x (x != 0) indicates a NUL-terminated domain follows USERID.
    let host = if ip[0] == 0 && ip[1] == 0 && ip[2] == 0 && ip[3] != 0 {
        let Ok(domain) = read_nul_string(&mut client, 512) else {
            return;
        };
        domain
    } else {
        Ipv4Addr::from(ip).to_string()
    };
    if port == 0 || host.is_empty() {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = client.write_all(&[0x00, 0x5B, 0, 0, 0, 0, 0, 0]);
        return;
    }

    match dial_target(&host, port, cfg.select_for_tunnel(&host, self_addr)) {
        Ok(remote) => {
            if client.write_all(&[0x00, 0x5A, 0, 0, 0, 0, 0, 0]).is_ok() && client.flush().is_ok() {
                splice_tcp(client, remote, counters);
            }
        }
        Err(err) => {
            counters.record_io_failure(&err);
            let _ = client.write_all(&[0x00, 0x5B, 0, 0, 0, 0, 0, 0]);
            let _ = client.flush();
        }
    }
}

fn read_nul_string(stream: &mut TcpStream, limit: usize) -> io::Result<String> {
    let mut out = Vec::new();
    let mut peek_buf = [0u8; 512];
    loop {
        let cap = peek_buf
            .len()
            .min(limit.saturating_sub(out.len()).saturating_add(1));
        let n = stream.peek(&mut peek_buf[..cap])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading SOCKS4 field",
            ));
        }
        if let Some(nul) = peek_buf[..n].iter().position(|&b| b == 0) {
            if out.len() + nul > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "SOCKS4 field too long",
                ));
            }
            stream.read_exact(&mut peek_buf[..=nul])?;
            out.extend_from_slice(&peek_buf[..nul]);
            break;
        }
        if out.len() + n > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SOCKS4 field too long",
            ));
        }
        stream.read_exact(&mut peek_buf[..n])?;
        out.extend_from_slice(&peek_buf[..n]);
    }
    String::from_utf8(out).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8"))
}

// ---- HTTP CONNECT & Plain HTTP Forward Proxy -----------------------------------------------

fn handle_http(
    mut client: TcpStream,
    first_byte: u8,
    self_addr: SocketAddr,
    cfg: &UpstreamConfig,
    counters: &Arc<TrafficCounters>,
) {
    let Ok((head_bytes, tail)) = read_http_head(&mut client, Some(first_byte)) else {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        return;
    };
    let Ok(head) = std::str::from_utf8(&head_bytes) else {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = write_http_error(&mut client, 400, "Bad Request");
        return;
    };
    let mut lines = head.split("\r\n");
    let Some(request_line) = lines.next() else {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = write_http_error(&mut client, 400, "Bad Request");
        return;
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = write_http_error(&mut client, 400, "Bad Request");
        return;
    };
    if !version.starts_with("HTTP/1.") {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = write_http_error(&mut client, 505, "HTTP Version Not Supported");
        return;
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_host_port(target, None) else {
            counters.record_failure(TrafficErrorKind::ProtocolError);
            let _ = write_http_error(&mut client, 400, "Bad Request");
            return;
        };
        match dial_target(&host, port, cfg.select_for_tunnel(&host, self_addr)) {
            Ok(mut remote) => {
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .is_err()
                    || client.flush().is_err()
                {
                    return;
                }
                if !tail.is_empty() {
                    if remote.write_all(&tail).is_err() || remote.flush().is_err() {
                        return;
                    }
                    counters.record_tx(tail.len() as u64);
                }
                splice_tcp(client, remote, counters);
            }
            Err(err) => {
                counters.record_io_failure(&err);
                let _ = write_http_error(&mut client, 502, "Bad Gateway");
            }
        }
        return;
    }

    // Plain HTTP forward proxy (`GET http://host[:port]/path HTTP/1.1`, POST, HEAD, etc.).
    let headers: Vec<&str> = lines.filter(|l| !l.is_empty()).collect();
    let Some((host, port, origin_path, absolute_uri)) = parse_http_target(target, &headers) else {
        counters.record_failure(TrafficErrorKind::ProtocolError);
        let _ = write_http_error(&mut client, 400, "Bad Request");
        return;
    };

    let upstream_choice = cfg.select_for_http(&host, self_addr);
    // If chaining through an upstream HTTP proxy, forward the absolute-form HTTP request
    // directly so strict corporate proxies that reject `CONNECT :80` work seamlessly.
    if let Some(UpstreamProxy::Http {
        host: phost,
        port: pport,
        auth,
    }) = upstream_choice
    {
        match connect_tcp_direct(phost, *pport) {
            Ok(mut remote) => {
                let mut wire = build_forwarded_http_request(
                    method,
                    &absolute_uri,
                    version,
                    &headers,
                    &host,
                    port,
                    auth.as_ref(),
                )
                .into_bytes();
                wire.extend_from_slice(&tail);
                if let Err(err) = remote.write_all(&wire).and_then(|()| remote.flush()) {
                    counters.record_io_failure(&err);
                    let _ = write_http_error(&mut client, 502, "Bad Gateway");
                    return;
                }
                counters.record_tx(wire.len() as u64);
                splice_tcp(client, remote, counters);
            }
            Err(err) => {
                counters.record_io_failure(&err);
                let _ = write_http_error(&mut client, 502, "Bad Gateway");
            }
        }
        return;
    }

    match dial_target(&host, port, upstream_choice) {
        Ok(mut remote) => {
            let mut wire = build_forwarded_http_request(
                method,
                &origin_path,
                version,
                &headers,
                &host,
                port,
                None,
            )
            .into_bytes();
            wire.extend_from_slice(&tail);
            if let Err(err) = remote.write_all(&wire).and_then(|()| remote.flush()) {
                counters.record_io_failure(&err);
                let _ = write_http_error(&mut client, 502, "Bad Gateway");
                return;
            }
            counters.record_tx(wire.len() as u64);
            splice_tcp(client, remote, counters);
        }
        Err(err) => {
            counters.record_io_failure(&err);
            let _ = write_http_error(&mut client, 502, "Bad Gateway");
        }
    }
}

fn read_http_head(stream: &mut TcpStream, first: Option<u8>) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    if let Some(b) = first {
        buf.push(b);
    }
    let mut chunk = [0u8; 4096];
    let mut scanned_from = 0usize;
    loop {
        if let Some(end) = find_header_end(&buf, scanned_from) {
            let tail = buf.split_off(end);
            return Ok((buf, tail));
        }
        scanned_from = buf.len().saturating_sub(3);
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header exceeds limit",
            ));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading HTTP header",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_header_end(buf: &[u8], start: usize) -> Option<usize> {
    buf.get(start..)?
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| start + pos + 4)
}

fn parse_http_target(target: &str, headers: &[&str]) -> Option<(String, u16, String, String)> {
    if let Some(rest) = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("HTTP://"))
    {
        let (authority, path) = match rest.find(['/', '?']) {
            Some(idx) => {
                let tail = &rest[idx..];
                let origin = if tail.starts_with('/') {
                    tail.to_owned()
                } else {
                    format!("/{tail}")
                };
                (&rest[..idx], origin)
            }
            None => (rest, "/".to_owned()),
        };
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        let (host, port) = parse_host_port(hostport, Some(80))?;
        return Some((host, port, path, target.to_owned()));
    }
    if target.starts_with('/') {
        let host_hdr = headers.iter().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case("host").then(|| v.trim())
        })?;
        let (host, port) = parse_host_port(host_hdr, Some(80))?;
        let abs = if port == 80 {
            format!("http://{}{}", format_host_for_url(&host), target)
        } else {
            format!("http://{}:{port}{}", format_host_for_url(&host), target)
        };
        return Some((host, port, target.to_owned(), abs));
    }
    None
}

fn build_forwarded_http_request(
    method: &str,
    request_target: &str,
    version: &str,
    headers: &[&str],
    host: &str,
    port: u16,
    proxy_auth: Option<&(String, String)>,
) -> String {
    let mut out = String::with_capacity(512);
    out.push_str(method);
    out.push(' ');
    out.push_str(request_target);
    out.push(' ');
    out.push_str(version);
    out.push_str("\r\n");

    let mut has_host = false;
    for line in headers {
        let Some((name, _)) = line.split_once(':') else {
            continue;
        };
        let key = name.trim();
        if key.eq_ignore_ascii_case("proxy-connection")
            || key.eq_ignore_ascii_case("proxy-authorization")
            || key.eq_ignore_ascii_case("connection")
            || key.eq_ignore_ascii_case("keep-alive")
        {
            continue;
        }
        if key.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    if !has_host {
        let host_fmt = format_host_for_url(host);
        if port == 80 {
            out.push_str(&format!("Host: {host_fmt}\r\n"));
        } else {
            out.push_str(&format!("Host: {host_fmt}:{port}\r\n"));
        }
    }
    if let Some((user, pass)) = proxy_auth {
        let token = base64_encode(format!("{user}:{pass}").as_bytes());
        out.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
        out.push_str("Proxy-Connection: close\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    out
}

fn write_http_error(stream: &mut TcpStream, code: u16, reason: &str) -> io::Result<()> {
    let resp =
        format!("HTTP/1.1 {code} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

// ---- Outbound Dialing & Upstream Chaining --------------------------------------------------

fn connect_tcp_direct(host: &str, port: u16) -> io::Result<TcpStream> {
    let addr = format_host_port(host, port);
    let candidates: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
    let per_attempt = if candidates.len() > 1 {
        CONNECT_TIMEOUT.min(Duration::from_secs(5))
    } else {
        CONNECT_TIMEOUT
    };
    let mut last_err = None;
    for sock in candidates {
        match TcpStream::connect_timeout(&sock, per_attempt) {
            Ok(stream) => {
                configure_tcp(&stream);
                return Ok(stream);
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("could not resolve target address")))
}

fn dial_target(host: &str, port: u16, upstream: Option<&UpstreamProxy>) -> io::Result<TcpStream> {
    let Some(proxy) = upstream else {
        return connect_tcp_direct(host, port);
    };
    match proxy {
        UpstreamProxy::Http {
            host: phost,
            port: pport,
            auth,
        } => dial_via_http_connect(phost, *pport, auth.as_ref(), host, port),
        UpstreamProxy::Socks5 {
            host: phost,
            port: pport,
            auth,
            remote_dns,
        } => dial_via_socks5(phost, *pport, auth.as_ref(), *remote_dns, host, port),
        UpstreamProxy::Socks4 {
            host: phost,
            port: pport,
            remote_dns,
        } => dial_via_socks4(phost, *pport, *remote_dns, host, port),
    }
}

fn dial_via_http_connect(
    proxy_host: &str,
    proxy_port: u16,
    auth: Option<&(String, String)>,
    target_host: &str,
    target_port: u16,
) -> io::Result<TcpStream> {
    let mut stream = connect_tcp_direct(proxy_host, proxy_port)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;

    let authority = format_host_port(target_host, target_port);
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some((user, pass)) = auth {
        let token = base64_encode(format!("{user}:{pass}").as_bytes());
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    // Peek in chunks and consume only through `\r\n\r\n` so we never over-read
    // any application payload sent immediately after the proxy's `200` response.
    let mut head = Vec::with_capacity(256);
    let mut peek_buf = [0u8; 2048];
    let mut scanned_from = 0usize;
    loop {
        let remain = MAX_HTTP_HEADER_BYTES.saturating_sub(head.len());
        if remain == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "upstream HTTP proxy header too large",
            ));
        }
        let peek_cap = peek_buf.len().min(remain);
        let n = stream.peek(&mut peek_buf[..peek_cap])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF reading upstream HTTP proxy response",
            ));
        }
        let prev_len = head.len();
        head.extend_from_slice(&peek_buf[..n]);
        if let Some(end) = find_header_end(&head, scanned_from) {
            let consume = end - prev_len;
            stream.read_exact(&mut peek_buf[..consume])?;
            head.truncate(end);
            break;
        }
        stream.read_exact(&mut peek_buf[..n])?;
        scanned_from = head.len().saturating_sub(3);
    }
    let status_line = std::str::from_utf8(&head)
        .ok()
        .and_then(|s| s.lines().next())
        .unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(io::Error::other(format!(
            "upstream HTTP proxy rejected CONNECT ({status_line})"
        )));
    }
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

fn dial_via_socks5(
    proxy_host: &str,
    proxy_port: u16,
    auth: Option<&(String, String)>,
    remote_dns: bool,
    target_host: &str,
    target_port: u16,
) -> io::Result<TcpStream> {
    let mut stream = connect_tcp_direct(proxy_host, proxy_port)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;

    if auth.is_some() {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02])?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00])?;
    }
    stream.flush()?;

    let mut choice = [0u8; 2];
    stream.read_exact(&mut choice)?;
    if choice[0] != 0x05 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid upstream SOCKS5 greeting",
        ));
    }
    match choice[1] {
        0x00 => {}
        0x02 => {
            let Some((user, pass)) = auth else {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "upstream SOCKS5 proxy requires authentication",
                ));
            };
            if user.len() > 255 || pass.len() > 255 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SOCKS5 credentials exceed 255 bytes",
                ));
            }
            let mut req = Vec::with_capacity(3 + user.len() + pass.len());
            req.push(0x01);
            req.push(user.len() as u8);
            req.extend_from_slice(user.as_bytes());
            req.push(pass.len() as u8);
            req.extend_from_slice(pass.as_bytes());
            stream.write_all(&req)?;
            stream.flush()?;
            let mut auth_rep = [0u8; 2];
            stream.read_exact(&mut auth_rep)?;
            if auth_rep[1] != 0x00 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "upstream SOCKS5 authentication failed",
                ));
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "upstream SOCKS5 rejected auth method",
            ));
        }
    }

    let mut req = Vec::with_capacity(7 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    if let Ok(ip) = target_host.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else if remote_dns {
        if target_host.len() > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "target hostname exceeds 255 bytes",
            ));
        }
        req.push(0x03);
        req.push(target_host.len() as u8);
        req.extend_from_slice(target_host.as_bytes());
    } else {
        let resolved = format_host_port(target_host, target_port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| io::Error::other("could not resolve target host"))?;
        match resolved.ip() {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&req)?;
    stream.flush()?;

    let mut rep = [0u8; 4];
    stream.read_exact(&mut rep)?;
    if rep[0] != 0x05 || rep[1] != 0x00 {
        return Err(io::Error::other(format!(
            "upstream SOCKS5 CONNECT failed (code {})",
            rep[1]
        )));
    }
    match rep[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip)?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip)?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len)?;
            let mut skip = vec![0u8; usize::from(len[0]) + 2];
            stream.read_exact(&mut skip)?;
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid upstream SOCKS5 address type",
            ));
        }
    }
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

fn dial_via_socks4(
    proxy_host: &str,
    proxy_port: u16,
    remote_dns: bool,
    target_host: &str,
    target_port: u16,
) -> io::Result<TcpStream> {
    let mut stream = connect_tcp_direct(proxy_host, proxy_port)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;

    let mut req = Vec::with_capacity(16 + target_host.len());
    req.push(0x04);
    req.push(0x01);
    req.extend_from_slice(&target_port.to_be_bytes());
    if let Ok(v4) = target_host.parse::<Ipv4Addr>() {
        req.extend_from_slice(&v4.octets());
        req.push(0x00); // empty USERID
    } else if remote_dns {
        req.extend_from_slice(&[0, 0, 0, 1]);
        req.push(0x00); // empty USERID
        req.extend_from_slice(target_host.as_bytes());
        req.push(0x00);
    } else {
        let v4 = format_host_port(target_host, target_port)
            .to_socket_addrs()?
            .find_map(|s| match s.ip() {
                IpAddr::V4(v4) => Some(v4),
                IpAddr::V6(_) => None,
            })
            .ok_or_else(|| io::Error::other("SOCKS4 requires an IPv4 address"))?;
        req.extend_from_slice(&v4.octets());
        req.push(0x00);
    }
    stream.write_all(&req)?;
    stream.flush()?;

    let mut rep = [0u8; 8];
    stream.read_exact(&mut rep)?;
    if rep[1] != 0x5A {
        return Err(io::Error::other(format!(
            "upstream SOCKS4 CONNECT failed (code {})",
            rep[1]
        )));
    }
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

fn splice_tcp(a: TcpStream, b: TcpStream, counters: &Arc<TrafficCounters>) {
    let _ = a.set_read_timeout(None);
    let _ = a.set_write_timeout(None);
    let _ = b.set_read_timeout(None);
    let _ = b.set_write_timeout(None);

    let (Ok(mut a_read), Ok(mut b_write)) = (a.try_clone(), b.try_clone()) else {
        return;
    };
    let tx_counters = Arc::clone(counters);
    let forward = thread::spawn(move || {
        let _ = copy_counted(&mut a_read, &mut b_write, Some(&tx_counters), true);
        let _ = b_write.shutdown(Shutdown::Write);
    });
    let mut b_read = b;
    let mut a_write = a;
    let _ = copy_counted(&mut b_read, &mut a_write, Some(counters), false);
    let _ = a_write.shutdown(Shutdown::Write);
    let _ = forward.join();
}

// ---- Parsing & Helpers ---------------------------------------------------------------------

fn parse_host_port(raw: &str, default_port: Option<u16>) -> Option<(String, u16)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = if tail.is_empty() {
            default_port?
        } else {
            tail.strip_prefix(':')?.parse::<u16>().ok()?
        };
        if port == 0 {
            return None;
        }
        return Some((host.to_owned(), port));
    }
    if let Some((host, port_str)) = s.rsplit_once(':')
        && !host.contains(':')
    {
        if host.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        if port == 0 {
            return None;
        }
        return Some((host.to_owned(), port));
    }
    let port = default_port?;
    if port == 0 {
        return None;
    }
    Some((s.to_owned(), port))
}

fn format_host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

fn format_host_port(host: &str, port: u16) -> String {
    format!("{}:{port}", format_host_for_url(host))
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_matches(['[', ']']);
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    h.parse::<IpAddr>().is_ok_and(|ip| match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    })
}

fn matches_no_proxy(host: &str, patterns: &[String]) -> bool {
    let h = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    let parsed_ip = h.parse::<IpAddr>().ok().map(|ip| match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        other => other,
    });
    for raw in patterns {
        let pat = raw.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" {
            return true;
        }
        if let Some((net_str, bits_str)) = pat.split_once('/') {
            let net_str = net_str.trim_matches(['[', ']']);
            if let (Some(IpAddr::V4(ip)), Ok(net), Ok(bits)) = (
                parsed_ip,
                net_str.parse::<Ipv4Addr>(),
                bits_str.parse::<u32>(),
            ) && bits <= 32
            {
                let mask = if bits == 0 {
                    0u32
                } else {
                    !0u32 << (32 - bits)
                };
                if (u32::from(ip) & mask) == (u32::from(net) & mask) {
                    return true;
                }
                continue;
            }
            if let (Some(IpAddr::V6(ip)), Ok(net), Ok(bits)) = (
                parsed_ip,
                net_str.parse::<Ipv6Addr>(),
                bits_str.parse::<u32>(),
            ) && bits <= 128
            {
                let mask = if bits == 0 {
                    0u128
                } else {
                    !0u128 << (128 - bits)
                };
                if (u128::from(ip) & mask) == (u128::from(net) & mask) {
                    return true;
                }
                continue;
            }
        }
        let suffix = pat.trim_start_matches('*').trim_start_matches('.');
        if suffix.is_empty() {
            continue;
        }
        if h == suffix || h.ends_with(&format!(".{suffix}")) {
            return true;
        }
    }
    false
}

/// Parses macOS `scutil --proxy` output into an [`UpstreamConfig`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_macos_scutil_proxy(output: &str) -> UpstreamConfig {
    let mut http_enable = false;
    let mut http_host = None;
    let mut http_port = None;
    let mut https_enable = false;
    let mut https_host = None;
    let mut https_port = None;
    let mut socks_enable = false;
    let mut socks_host = None;
    let mut socks_port = None;
    let mut exceptions = Vec::new();
    let mut in_exceptions = false;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if in_exceptions {
            if line == "}" {
                in_exceptions = false;
                continue;
            }
            if let Some((_, val)) = line.split_once(':') {
                let val = val.trim();
                if !val.is_empty() {
                    exceptions.push(val.to_owned());
                }
            }
            continue;
        }
        if line.starts_with("ExceptionsList") && line.contains("<array>") {
            in_exceptions = true;
            continue;
        }
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "HTTPEnable" => http_enable = val == "1",
            "HTTPProxy" => http_host = (!val.is_empty()).then(|| val.to_owned()),
            "HTTPPort" => http_port = val.parse::<u16>().ok().filter(|&p| p > 0),
            "HTTPSEnable" => https_enable = val == "1",
            "HTTPSProxy" => https_host = (!val.is_empty()).then(|| val.to_owned()),
            "HTTPSPort" => https_port = val.parse::<u16>().ok().filter(|&p| p > 0),
            "SOCKSEnable" => socks_enable = val == "1",
            "SOCKSProxy" => socks_host = (!val.is_empty()).then(|| val.to_owned()),
            "SOCKSPort" => socks_port = val.parse::<u16>().ok().filter(|&p| p > 0),
            _ => {}
        }
    }

    let http_p = (http_enable)
        .then(|| {
            Some(UpstreamProxy::Http {
                host: http_host?,
                port: http_port?,
                auth: None,
            })
        })
        .flatten();
    let https_p = (https_enable)
        .then(|| {
            Some(UpstreamProxy::Http {
                host: https_host?,
                port: https_port?,
                auth: None,
            })
        })
        .flatten();
    let socks_p = (socks_enable)
        .then(|| {
            Some(UpstreamProxy::Socks5 {
                host: socks_host?,
                port: socks_port?,
                auth: None,
                remote_dns: true,
            })
        })
        .flatten();

    let http = http_p
        .clone()
        .or_else(|| socks_p.clone())
        .or_else(|| https_p.clone());
    let tunnel = https_p.or(socks_p).or(http_p);
    UpstreamConfig {
        http,
        tunnel,
        no_proxy: exceptions,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawn_echo_server() -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 256];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(b"ECHO:").unwrap();
            conn.write_all(&buf[..n]).unwrap();
            let _ = conn.shutdown(Shutdown::Write);
        });
        (port, handle)
    }

    fn spawn_http_origin() -> (u16, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let (head, mut body) = read_http_head(&mut conn, None).unwrap();
            let mut req = String::from_utf8(head).unwrap();
            let content_len = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if body.len() < content_len {
                let mut rest = vec![0u8; content_len - body.len()];
                conn.read_exact(&mut rest).unwrap();
                body.extend_from_slice(&rest);
            }
            req.push_str(&String::from_utf8_lossy(&body));
            conn.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nHTTP_OK",
            )
            .unwrap();
            let _ = conn.shutdown(Shutdown::Write);
            req
        });
        (port, handle)
    }

    #[test]
    fn single_port_handles_http_connect_plain_http_socks5_and_socks4a() {
        let proxy = MixedProxy::start_direct().unwrap();
        let proxy_addr = proxy.local_addr();

        // 1. HTTP CONNECT tunnel.
        let (echo_port, echo_t) = spawn_echo_server();
        let mut c = TcpStream::connect(proxy_addr).unwrap();
        write!(
            c,
            "CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\nHost: 127.0.0.1:{echo_port}\r\n\r\n"
        )
        .unwrap();
        let mut resp = [0u8; 39];
        c.read_exact(&mut resp).unwrap();
        assert_eq!(&resp, b"HTTP/1.1 200 Connection Established\r\n\r\n");
        c.write_all(b"via-connect").unwrap();
        c.shutdown(Shutdown::Write).unwrap();
        let mut body = Vec::new();
        c.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"ECHO:via-connect");
        echo_t.join().unwrap();

        // 2. Plain HTTP forward proxy (GET with absolute URI, Proxy-Connection stripped).
        let (http_port, http_t) = spawn_http_origin();
        let mut c = TcpStream::connect(proxy_addr).unwrap();
        write!(
            c,
            "GET http://127.0.0.1:{http_port}/hello?x=1 HTTP/1.1\r\nHost: 127.0.0.1:{http_port}\r\nProxy-Connection: Keep-Alive\r\n\r\n"
        )
        .unwrap();
        let mut resp = String::new();
        c.read_to_string(&mut resp).unwrap();
        assert!(resp.ends_with("HTTP_OK"), "resp={resp:?}");
        let origin_req = http_t.join().unwrap();
        assert!(origin_req.starts_with("GET /hello?x=1 HTTP/1.1\r\n"));
        assert!(!origin_req.to_ascii_lowercase().contains("proxy-connection"));
        assert!(
            origin_req
                .to_ascii_lowercase()
                .contains("connection: close")
        );

        // 3. SOCKS5 with domain name (socks5h).
        let (echo_port, echo_t) = spawn_echo_server();
        let mut c = TcpStream::connect(proxy_addr).unwrap();
        c.write_all(&[0x05, 0x01, 0x00]).unwrap();
        let mut greeting = [0u8; 2];
        c.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [0x05, 0x00]);
        let mut req = vec![0x05, 0x01, 0x00, 0x03, 9];
        req.extend_from_slice(b"localhost");
        req.extend_from_slice(&echo_port.to_be_bytes());
        c.write_all(&req).unwrap();
        let mut rep = [0u8; 10];
        c.read_exact(&mut rep).unwrap();
        assert_eq!(&rep[..2], &[0x05, 0x00]);
        c.write_all(b"via-socks5h").unwrap();
        c.shutdown(Shutdown::Write).unwrap();
        let mut body = Vec::new();
        c.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"ECHO:via-socks5h");
        echo_t.join().unwrap();

        // 4. SOCKS4a with domain name.
        let (echo_port, echo_t) = spawn_echo_server();
        let mut c = TcpStream::connect(proxy_addr).unwrap();
        let mut req = vec![0x04, 0x01];
        req.extend_from_slice(&echo_port.to_be_bytes());
        req.extend_from_slice(&[0, 0, 0, 1, 0]);
        req.extend_from_slice(b"localhost\0");
        c.write_all(&req).unwrap();
        let mut rep = [0u8; 8];
        c.read_exact(&mut rep).unwrap();
        assert_eq!(&rep[..2], &[0x00, 0x5A]);
        c.write_all(b"via-socks4a").unwrap();
        c.shutdown(Shutdown::Write).unwrap();
        let mut body = Vec::new();
        c.read_to_end(&mut body).unwrap();
        assert_eq!(body, b"ECHO:via-socks4a");
        echo_t.join().unwrap();
    }

    #[test]
    fn chains_through_upstream_http_and_socks5_proxies_and_parses_macos_scutil() {
        // Upstream proxy #1: acts as desktop Clash/Surge mixed proxy.
        let upstream_srv = MixedProxy::start_direct().unwrap();
        let up_port = upstream_srv.port();

        // Downstream proxy #2 chained via HTTP CONNECT upstream.
        let http_chain = UpstreamConfig {
            http: Some(UpstreamProxy::parse(&format!("http://127.0.0.1:{up_port}")).unwrap()),
            tunnel: Some(UpstreamProxy::parse(&format!("http://127.0.0.1:{up_port}")).unwrap()),
            no_proxy: vec![],
        };
        let (echo_port, echo_t) = spawn_echo_server();
        let mut via_http =
            dial_via_http_connect("127.0.0.1", up_port, None, "127.0.0.1", echo_port).unwrap();
        via_http.write_all(b"chained-http").unwrap();
        via_http.shutdown(Shutdown::Write).unwrap();
        let mut out = Vec::new();
        via_http.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"ECHO:chained-http");
        echo_t.join().unwrap();
        assert!(http_chain.http.is_some());

        // Chained via SOCKS5 upstream.
        let (echo_port, echo_t) = spawn_echo_server();
        let mut via_s5 =
            dial_via_socks5("127.0.0.1", up_port, None, true, "localhost", echo_port).unwrap();
        via_s5.write_all(b"chained-s5").unwrap();
        via_s5.shutdown(Shutdown::Write).unwrap();
        let mut out = Vec::new();
        via_s5.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"ECHO:chained-s5");
        echo_t.join().unwrap();

        // Chained via SOCKS4a upstream.
        let (echo_port, echo_t) = spawn_echo_server();
        let mut via_s4 =
            dial_via_socks4("127.0.0.1", up_port, true, "localhost", echo_port).unwrap();
        via_s4.write_all(b"chained-s4").unwrap();
        via_s4.shutdown(Shutdown::Write).unwrap();
        let mut out = Vec::new();
        via_s4.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"ECHO:chained-s4");
        echo_t.join().unwrap();

        // macOS `scutil --proxy` parser test.
        let scutil_sample = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : localhost
    2 : *.local
    3 : 10.0.0.0/8
  }
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7891
  SOCKSProxy : 127.0.0.1
}
"#;
        let parsed = parse_macos_scutil_proxy(scutil_sample);
        assert_eq!(
            parsed.http,
            Some(UpstreamProxy::Http {
                host: "127.0.0.1".into(),
                port: 7890,
                auth: None,
            })
        );
        assert_eq!(
            parsed.tunnel,
            Some(UpstreamProxy::Http {
                host: "127.0.0.1".into(),
                port: 7890,
                auth: None,
            })
        );
        assert!(matches_no_proxy("foo.local", &parsed.no_proxy));
        assert!(matches_no_proxy("10.1.2.3", &parsed.no_proxy));
        assert!(!matches_no_proxy("github.com", &parsed.no_proxy));
    }

    #[test]
    fn preserves_pipelined_post_body_and_supports_upstream_auth() {
        // 1. Pipelined HTTP POST (headers + body in one write) through MixedProxy.
        let proxy = MixedProxy::start_direct().unwrap();
        let (http_port, http_t) = spawn_http_origin();
        let mut c = TcpStream::connect(proxy.local_addr()).unwrap();
        write!(
            c,
            "POST http://127.0.0.1:{http_port}/upload HTTP/1.1\r\nHost: 127.0.0.1:{http_port}\r\nContent-Length: 11\r\n\r\nhello-world"
        )
        .unwrap();
        c.flush().unwrap();
        c.shutdown(Shutdown::Write).unwrap();
        let mut resp = String::new();
        c.read_to_string(&mut resp).unwrap();
        assert!(resp.ends_with("HTTP_OK"));
        let received = http_t.join().unwrap();
        assert!(received.starts_with("POST /upload HTTP/1.1\r\n"));
        assert!(received.ends_with("hello-world"));

        // 2. Upstream HTTP proxy Basic auth (`Proxy-Authorization: Basic ...`).
        let auth_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let auth_port = auth_listener.local_addr().unwrap().port();
        let auth_t = thread::spawn(move || {
            let (mut conn, _) = auth_listener.accept().unwrap();
            let (head, _) = read_http_head(&mut conn, None).unwrap();
            let text = String::from_utf8(head).unwrap();
            assert!(text.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));
            let expected_tok = base64_encode(b"alice:s:ecret");
            assert!(
                text.contains(&format!("Proxy-Authorization: Basic {expected_tok}\r\n")),
                "missing Basic auth header: {text:?}"
            );
            conn.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .unwrap();
            conn.write_all(b"AUTH_OK").unwrap();
            let _ = conn.shutdown(Shutdown::Write);
        });
        let parsed_http =
            UpstreamProxy::parse(&format!("http://alice:s%3Aecret@127.0.0.1:{auth_port}")).unwrap();
        let mut s = dial_target("example.com", 443, Some(&parsed_http)).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"AUTH_OK");
        auth_t.join().unwrap();

        // 3. Upstream SOCKS5 RFC 1929 username/password auth.
        let s5_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let s5_port = s5_listener.local_addr().unwrap().port();
        let s5_t = thread::spawn(move || {
            let (mut conn, _) = s5_listener.accept().unwrap();
            let mut g = [0u8; 4];
            conn.read_exact(&mut g).unwrap();
            assert_eq!(g, [0x05, 0x02, 0x00, 0x02]);
            conn.write_all(&[0x05, 0x02]).unwrap();
            let mut ver_ulen = [0u8; 2];
            conn.read_exact(&mut ver_ulen).unwrap();
            assert_eq!(ver_ulen, [0x01, 3]);
            let mut user = [0u8; 3];
            conn.read_exact(&mut user).unwrap();
            assert_eq!(&user, b"bob");
            let mut plen = [0u8; 1];
            conn.read_exact(&mut plen).unwrap();
            assert_eq!(plen[0], 4);
            let mut pass = [0u8; 4];
            conn.read_exact(&mut pass).unwrap();
            assert_eq!(&pass, b"pass");
            conn.write_all(&[0x01, 0x00]).unwrap();
            let mut req_hdr = [0u8; 5];
            conn.read_exact(&mut req_hdr).unwrap();
            assert_eq!(&req_hdr[..4], &[0x05, 0x01, 0x00, 0x03]);
            let mut rest = vec![0u8; usize::from(req_hdr[4]) + 2];
            conn.read_exact(&mut rest).unwrap();
            assert_eq!(&rest[..rest.len() - 2], b"example.com");
            assert_eq!(&rest[rest.len() - 2..], &443u16.to_be_bytes());
            conn.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .unwrap();
            conn.write_all(b"S5_AUTH_OK").unwrap();
            let _ = conn.shutdown(Shutdown::Write);
        });
        let parsed_s5 =
            UpstreamProxy::parse(&format!("socks5h://bob:pass@127.0.0.1:{s5_port}")).unwrap();
        let mut s = dial_target("example.com", 443, Some(&parsed_s5)).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"S5_AUTH_OK");
        s5_t.join().unwrap();
    }

    #[test]
    fn mixed_proxy_tracks_traffic_ipv6_socks5_and_ipv6_no_proxy() {
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("::ffff:127.0.0.1"));
        assert!(matches_no_proxy("fd12:3456::9", &["fc00::/7".into()]));
        assert!(!matches_no_proxy("2606:4700::1111", &["fc00::/7".into()]));

        let proxy = MixedProxy::start_direct().unwrap();

        // 1. Trigger a clean SOCKS5 refusal and verify failure counter + sanitized error kind.
        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);
        let mut fail_c = TcpStream::connect(proxy.local_addr()).unwrap();
        fail_c.write_all(&[0x05, 0x01, 0x00]).unwrap();
        let mut g = [0u8; 2];
        fail_c.read_exact(&mut g).unwrap();
        let mut req = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
        req.extend_from_slice(&closed_port.to_be_bytes());
        fail_c.write_all(&req).unwrap();
        let mut rep = [0u8; 10];
        fail_c.read_exact(&mut rep).unwrap();
        assert_ne!(rep[1], 0x00);
        drop(fail_c);

        // 2. If IPv6 loopback is available, verify SOCKS5 ATYP=0x04 literal echo + byte counters.
        if let Ok(echo6) = TcpListener::bind("[::1]:0") {
            let port6 = echo6.local_addr().unwrap().port();
            let echo_t = thread::spawn(move || {
                if let Ok((mut s, _)) = echo6.accept() {
                    let mut buf = [0u8; 32];
                    if let Ok(n) = s.read(&mut buf) {
                        let _ = s.write_all(&buf[..n]);
                    }
                }
            });
            let mut c = TcpStream::connect(proxy.local_addr()).unwrap();
            c.write_all(&[0x05, 0x01, 0x00]).unwrap();
            c.read_exact(&mut g).unwrap();
            let mut req6 = vec![0x05, 0x01, 0x00, 0x04];
            req6.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
            req6.extend_from_slice(&port6.to_be_bytes());
            c.write_all(&req6).unwrap();
            c.read_exact(&mut rep).unwrap();
            assert_eq!(rep[1], 0x00);
            c.write_all(b"ipv6-socks5").unwrap();
            let mut out = [0u8; 16];
            let n = c.read(&mut out).unwrap();
            assert_eq!(&out[..n], b"ipv6-socks5");
            drop(c);
            let _ = echo_t.join();
        }

        thread::sleep(Duration::from_millis(50));
        let snap = proxy.traffic();
        assert_eq!(snap.source, TrafficSource::ReverseShare);
        assert!(snap.failed_conns >= 1);
        assert_eq!(snap.active_conns, 0);
        assert_ne!(snap.last_error, TrafficErrorKind::None);
    }

    #[test]
    fn mixed_proxy_stops_promptly_without_polling() {
        let mut proxy = MixedProxy::start_direct().unwrap();
        let started = Instant::now();
        proxy.stop();
        assert!(started.elapsed() < Duration::from_millis(100));
    }
}
