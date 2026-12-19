//! Non-privileged dual-stack TCP transparent proxy bridge and IP bypass classifier
//! for Retty.
//!
//! Shared across privileged Linux cgroup v2 eBPF redirection (`retty-net-helper`) and
//! future rootless TUN drivers:
//! 1. Accepts redirected TCP connections on `127.0.0.1:<bridge_port>` and optionally
//!    `[::1]:<bridge6_port>`.
//! 2. Resolves each connection's original `(dst_ip, dst_port)` via [`OrigDstResolver`],
//!    keyed by `(address_family, client_port)` so concurrent IPv4 and IPv6 clients
//!    never collide.
//! 3. Normalizes IPv4-mapped IPv6 addresses and reverse-maps both Fake-IPv4
//!    (`198.18.0.0/15`) and Fake-IPv6 (`2001:2:0:7e77::/64`) back to their domain
//!    name via [`crate::fake_dns::FakeDnsPool`].
//! 4. Dials Retty's upstream reverse-forwarded [`crate::proxy::MixedProxy`] over
//!    SOCKS5 (`ATYP=DOMAINNAME` for Fake-IPs, `ATYP=IPv4/IPv6` for raw external IPs)
//!    and relays bytes bidirectionally with atomic [`TrafficCounters`]. Never falls
//!    back to a direct host socket when the shared upstream fails.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

use crate::fake_dns::{FakeDnsPool, is_fake_ip, is_fake_ip_addr, is_fake_ipv6};
use crate::traffic::{TrafficCounters, TrafficSnapshot, TrafficSource, copy_counted};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns `true` iff traffic to `ip` should stay direct on the remote host rather than
/// entering Retty's shared desktop network tunnel.
///
/// Mirrors the exact IPv4 + IPv6 bypass table enforced inside `retty-net-helper`'s eBPF
/// `cgroup/connect4` and `cgroup/connect6` hooks:
/// - Loopback (`127.0.0.0/8`, `::1`)
/// - RFC 1918 private LANs (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`)
/// - Link-local & cloud metadata (`169.254.0.0/16`, `fe80::/10`, deprecated `fec0::/10`)
/// - IPv6 ULA (`fc00::/7`), unspecified (`0.0.0.0/8`, `::`), multicast, broadcast/reserved
/// - IPv4-mapped IPv6 (`::ffff:0:0/96`) delegated to [`is_bypass_ipv4`]
///
/// Strictly returns `false` for Fake-IPv4 (`198.18.0.0/15`), Fake-IPv6
/// (`2001:2:0:7e77::/64`), and public external addresses.
pub fn is_bypass_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_bypass_ipv4(v4),
        IpAddr::V6(v6) => is_bypass_ipv6(v6),
    }
}

pub fn is_bypass_ipv4(v4: Ipv4Addr) -> bool {
    if is_fake_ip(v4) {
        return false;
    }
    let [a, b, ..] = v4.octets();
    a == 0 // 0.0.0.0/8 unspecified
        || a == 127 // 127.0.0.0/8 loopback
        || a == 10 // 10.0.0.0/8 RFC1918
        || (a == 172 && (16..=31).contains(&b)) // 172.16.0.0/12 RFC1918
        || (a == 192 && b == 168) // 192.168.0.0/16 RFC1918
        || (a == 169 && b == 254) // 169.254.0.0/16 link-local / IMDS
        || a >= 224 // 224.0.0.0/4 multicast + 240.0.0.0/4 reserved/broadcast
}

pub fn is_bypass_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_bypass_ipv4(mapped);
    }
    if is_fake_ipv6(v6) {
        return false;
    }
    let seg0 = v6.segments()[0];
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (seg0 & 0xffc0) == 0xfec0 // fec0::/10 deprecated site-local
        || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 ULA
}

/// Resolves the pre-redirection original destination `(ip, port)` for an accepted
/// loopback client TCP connection (`127.0.0.1:client_port` or `[::1]:client_port`).
pub trait OrigDstResolver: Send + Sync + 'static {
    fn resolve(&self, client_port: u16) -> io::Result<SocketAddr>;

    /// Address-family-aware resolution avoiding ephemeral-port collisions between
    /// concurrent IPv4 and IPv6 clients. Defaults to [`Self::resolve`].
    fn resolve_peer(&self, peer: SocketAddr) -> io::Result<SocketAddr> {
        self.resolve(peer.port())
    }
}

/// Target handed to Retty's upstream SOCKS5 reverse proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SocksTarget {
    Domain(String, u16),
    Addr(SocketAddr),
}

/// Dials an RFC 1928 no-auth SOCKS5 `CONNECT` tunnel through `proxy_addr` to `target`.
pub fn dial_socks5(
    proxy_addr: SocketAddr,
    target: &SocksTarget,
    timeout: Duration,
) -> io::Result<TcpStream> {
    let mut stream = TcpStream::connect_timeout(&proxy_addr, timeout)?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    // Greeting: VER=5, NMETHODS=1, METHOD=NO_AUTH(0)
    stream.write_all(&[0x05, 0x01, 0x00])?;
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting)?;
    if greeting != [0x05, 0x00] {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("SOCKS5 greeting rejected: {greeting:?}"),
        ));
    }

    // Request: VER=5, CMD=CONNECT(1), RSV=0, ATYP, DST.ADDR, DST.PORT
    let mut req = Vec::with_capacity(32);
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    match target {
        SocksTarget::Domain(host, port) => {
            let bytes = host.as_bytes();
            let len = u8::try_from(bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "domain exceeds 255 bytes")
            })?;
            req.push(0x03);
            req.push(len);
            req.extend_from_slice(bytes);
            req.extend_from_slice(&port.to_be_bytes());
        }
        SocksTarget::Addr(SocketAddr::V4(v4)) => {
            req.push(0x01);
            req.extend_from_slice(&v4.ip().octets());
            req.extend_from_slice(&v4.port().to_be_bytes());
        }
        SocksTarget::Addr(SocketAddr::V6(v6)) => {
            req.push(0x04);
            req.extend_from_slice(&v6.ip().octets());
            req.extend_from_slice(&v6.port().to_be_bytes());
        }
    }
    stream.write_all(&req)?;

    // Reply header: VER, REP, RSV, ATYP
    let mut head = [0u8; 4];
    stream.read_exact(&mut head)?;
    if head[0] != 0x05 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid SOCKS5 version {}", head[0]),
        ));
    }
    if head[1] != 0x00 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("SOCKS5 CONNECT failed with code {}", head[1]),
        ));
    }
    // Consume BND.ADDR + BND.PORT cleanly so zero header bytes leak into payload.
    match head[3] {
        0x01 => {
            let mut rest = [0u8; 6];
            stream.read_exact(&mut rest)?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len)?;
            let mut rest = vec![0u8; usize::from(len[0]) + 2];
            stream.read_exact(&mut rest)?;
        }
        0x04 => {
            let mut rest = [0u8; 18];
            stream.read_exact(&mut rest)?;
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported SOCKS5 ATYP {other}"),
            ));
        }
    }

    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);
    Ok(stream)
}

fn normalize_orig_dst(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => addr,
        },
        SocketAddr::V4(_) => addr,
    }
}

/// Resolves an accepted connection's original destination into a [`SocksTarget`], enforcing
/// bypass & anti-loop guards, unwrapping IPv4-mapped IPv6 addresses, and reverse-mapping
/// both `198.18.0.0/15` Fake-IPv4 and `2001:2:0:7e77::/64` Fake-IPv6 back to domains.
pub fn resolve_socks_target(
    orig_dst: SocketAddr,
    upstream_socks: SocketAddr,
    dns_pool: &Mutex<FakeDnsPool>,
) -> io::Result<SocksTarget> {
    let normalized = normalize_orig_dst(orig_dst);
    if normalized.port() == 0
        || normalized == upstream_socks
        || orig_dst == upstream_socks
        || is_bypass_ip(normalized.ip())
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing redirected destination {orig_dst}"),
        ));
    }
    if is_fake_ip_addr(normalized.ip()) {
        let mut pool = dns_pool.lock().unwrap_or_else(|e| e.into_inner());
        let domain = pool.lookup_domain_ip(normalized.ip()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown or evicted Fake-IP {}", normalized.ip()),
            )
        })?;
        return Ok(SocksTarget::Domain(domain, normalized.port()));
    }
    Ok(SocksTarget::Addr(normalized))
}

fn bind_v6_tcp_loopback() -> io::Result<TcpListener> {
    let sock = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    let _ = sock.set_only_v6(true);
    let addr = SocketAddr::from((Ipv6Addr::LOCALHOST, 0));
    sock.bind(&addr.into())?;
    sock.listen(128)?;
    Ok(TcpListener::from(sock))
}

fn spawn_bridge_listener(
    name: &str,
    listener: TcpListener,
    upstream_socks: SocketAddr,
    dns_pool: Arc<Mutex<FakeDnsPool>>,
    resolver: Arc<dyn OrigDstResolver>,
    counters: Arc<TrafficCounters>,
    stop: Arc<AtomicBool>,
) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new().name(name.into()).spawn(move || {
        for incoming in listener.incoming() {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok(client) = incoming else {
                continue;
            };
            let pool = Arc::clone(&dns_pool);
            let res = Arc::clone(&resolver);
            let stats = Arc::clone(&counters);
            let _ = thread::Builder::new()
                .name("retty-bridge-conn".into())
                .spawn(move || {
                    if let Err(err) =
                        handle_client(client, upstream_socks, &pool, res.as_ref(), &stats)
                    {
                        stats.record_io_failure(&err);
                    }
                });
        }
    })
}

/// Loopback TCP bridge translating redirected connections into upstream SOCKS5 tunnels.
pub struct TransparentBridge {
    addr: SocketAddr,
    addr6: Option<SocketAddr>,
    counters: Arc<TrafficCounters>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    handle6: Option<thread::JoinHandle<()>>,
}

impl TransparentBridge {
    /// Starts a loopback `127.0.0.1:0` bridge relaying redirected TCP connections to
    /// `upstream_socks` (typically Retty's reverse-forwarded `MixedProxy` port).
    pub fn start(
        upstream_socks: SocketAddr,
        dns_pool: Arc<Mutex<FakeDnsPool>>,
        resolver: Arc<dyn OrigDstResolver>,
    ) -> io::Result<Self> {
        Self::start_inner(upstream_socks, dns_pool, resolver, false)
    }

    /// Starts `127.0.0.1:0` and opportunistically `[::1]:0` for dual-stack eBPF
    /// transparent redirection. On IPv4-only hosts where `[::1]` is unavailable,
    /// degrades cleanly with `port6() == None`.
    pub fn start_dual_stack(
        upstream_socks: SocketAddr,
        dns_pool: Arc<Mutex<FakeDnsPool>>,
        resolver: Arc<dyn OrigDstResolver>,
    ) -> io::Result<Self> {
        Self::start_inner(upstream_socks, dns_pool, resolver, true)
    }

    fn start_inner(
        upstream_socks: SocketAddr,
        dns_pool: Arc<Mutex<FakeDnsPool>>,
        resolver: Arc<dyn OrigDstResolver>,
        try_ipv6: bool,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let counters = TrafficCounters::new(TrafficSource::TransparentBridge);

        let handle = spawn_bridge_listener(
            "retty-transparent-bridge",
            listener,
            upstream_socks,
            Arc::clone(&dns_pool),
            Arc::clone(&resolver),
            Arc::clone(&counters),
            Arc::clone(&stop),
        )?;

        let (addr6, handle6) = if try_ipv6 {
            match bind_v6_tcp_loopback() {
                Ok(listener6) => {
                    let a6 = listener6.local_addr().ok();
                    match (
                        a6,
                        spawn_bridge_listener(
                            "retty-transparent-bridge6",
                            listener6,
                            upstream_socks,
                            dns_pool,
                            resolver,
                            Arc::clone(&counters),
                            Arc::clone(&stop),
                        ),
                    ) {
                        (Some(a6), Ok(h6)) => (Some(a6), Some(h6)),
                        _ => (None, None),
                    }
                }
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

        Ok(Self {
            addr,
            addr6,
            counters,
            stop,
            handle: Some(handle),
            handle6,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn local_addr6(&self) -> Option<SocketAddr> {
        self.addr6
    }

    pub fn port6(&self) -> Option<u16> {
        self.addr6.map(|a| a.port())
    }

    pub fn traffic(&self) -> TrafficSnapshot {
        self.counters.snapshot()
    }

    pub fn counters(&self) -> Arc<TrafficCounters> {
        Arc::clone(&self.counters)
    }
}

impl Drop for TransparentBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Unblock `listener.incoming()` immediately via loopback self-connect.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(addr6) = self.addr6 {
            let _ = TcpStream::connect_timeout(&addr6, Duration::from_millis(100));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(handle6) = self.handle6.take() {
            let _ = handle6.join();
        }
    }
}

fn handle_client(
    client: TcpStream,
    upstream_socks: SocketAddr,
    dns_pool: &Mutex<FakeDnsPool>,
    resolver: &dyn OrigDstResolver,
    counters: &Arc<TrafficCounters>,
) -> io::Result<()> {
    let _ = client.set_nodelay(true);
    let peer = client.peer_addr()?;
    if !peer.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "transparent bridge accepts loopback peers only",
        ));
    }
    let _active = counters.enter_conn();
    let orig_dst = resolver.resolve_peer(peer)?;
    let target = resolve_socks_target(orig_dst, upstream_socks, dns_pool)?;
    let upstream = dial_socks5(upstream_socks, &target, HANDSHAKE_TIMEOUT)?;
    relay_bidirectional(client, upstream, counters)
}

fn relay_bidirectional(
    mut a: TcpStream,
    mut b: TcpStream,
    counters: &Arc<TrafficCounters>,
) -> io::Result<()> {
    let mut a_read = a.try_clone()?;
    let mut b_write = b.try_clone()?;
    let tx_counters = Arc::clone(counters);
    let forward = thread::Builder::new()
        .name("retty-bridge-fwd".into())
        .spawn(move || {
            let _ = copy_counted(&mut a_read, &mut b_write, Some(&tx_counters), true);
            let _ = b_write.shutdown(Shutdown::Write);
        })?;
    let _ = copy_counted(&mut b, &mut a, Some(counters), false);
    let _ = a.shutdown(Shutdown::Write);
    let _ = forward.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::MixedProxy;
    use std::collections::HashMap;

    struct DualStackMapResolver {
        map: Mutex<HashMap<(bool, u16), SocketAddr>>,
    }

    impl DualStackMapResolver {
        fn new() -> Self {
            Self {
                map: Mutex::new(HashMap::new()),
            }
        }
        fn insert(&self, is_v6: bool, client_port: u16, orig_dst: SocketAddr) {
            self.map
                .lock()
                .unwrap()
                .insert((is_v6, client_port), orig_dst);
        }
    }

    impl OrigDstResolver for DualStackMapResolver {
        fn resolve(&self, client_port: u16) -> io::Result<SocketAddr> {
            self.map
                .lock()
                .unwrap()
                .get(&(false, client_port))
                .copied()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown client_port"))
        }

        fn resolve_peer(&self, peer: SocketAddr) -> io::Result<SocketAddr> {
            self.map
                .lock()
                .unwrap()
                .get(&(peer.is_ipv6(), peer.port()))
                .copied()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown client peer"))
        }
    }

    #[test]
    fn bypass_classifier_protects_loopback_and_private_while_allowing_fake_ips_and_public() {
        // Bypassed (direct on remote host):
        for ip in [
            IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(127, 255, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 31, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(255, 255, 255, 255)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V6("fe80::1".parse().unwrap()),
            IpAddr::V6("fec0::1".parse().unwrap()),
            IpAddr::V6("fd12:3456::1".parse().unwrap()),
            IpAddr::V6("fc00::1".parse().unwrap()),
            IpAddr::V6("ff02::1".parse().unwrap()),
            IpAddr::V6("::ffff:10.1.2.3".parse().unwrap()),
            IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
        ] {
            assert!(is_bypass_ip(ip), "{ip} must be bypassed");
        }

        // Routed through desktop tunnel (Fake-IPv4, Fake-IPv6, public Internet):
        for ip in [
            IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(198, 19, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(172, 15, 255, 255)),
            IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1)),
            IpAddr::V6("2001:2:0:7e77::1".parse().unwrap()),
            IpAddr::V6("2606:4700:4700::1111".parse().unwrap()),
            IpAddr::V6("::ffff:198.18.0.5".parse().unwrap()),
            IpAddr::V6("::ffff:1.1.1.1".parse().unwrap()),
        ] {
            assert!(!is_bypass_ip(ip), "{ip} must NOT be bypassed");
        }
    }

    #[test]
    fn resolve_socks_target_handles_fake_ipv4_fake_ipv6_mapped_and_guards() {
        let pool = Mutex::new(FakeDnsPool::with_capacity(8));
        let upstream = SocketAddr::from(([127, 0, 0, 1], 20001));
        let (fake4, fake6) = pool
            .lock()
            .unwrap()
            .allocate_pair("api.github.com")
            .unwrap();

        // Fake-IPv4, Fake-IPv6, and IPv4-mapped Fake-IPv4 all reverse-map to Domain.
        assert_eq!(
            resolve_socks_target(SocketAddr::from((fake4, 443)), upstream, &pool).unwrap(),
            SocksTarget::Domain("api.github.com".into(), 443)
        );
        assert_eq!(
            resolve_socks_target(SocketAddr::from((fake6, 443)), upstream, &pool).unwrap(),
            SocksTarget::Domain("api.github.com".into(), 443)
        );
        assert_eq!(
            resolve_socks_target(
                SocketAddr::from((fake4.to_ipv6_mapped(), 443)),
                upstream,
                &pool
            )
            .unwrap(),
            SocksTarget::Domain("api.github.com".into(), 443)
        );

        // Public IPv4, public IPv6 literal, and IPv4-mapped public IPv4 preserve exact target.
        assert_eq!(
            resolve_socks_target(SocketAddr::from(([1, 1, 1, 1], 443)), upstream, &pool).unwrap(),
            SocksTarget::Addr(SocketAddr::from(([1, 1, 1, 1], 443)))
        );
        let pub_v6: SocketAddr = "[2606:4700:4700::1111]:443".parse().unwrap();
        assert_eq!(
            resolve_socks_target(pub_v6, upstream, &pool).unwrap(),
            SocksTarget::Addr(pub_v6)
        );
        assert_eq!(
            resolve_socks_target(
                SocketAddr::from((Ipv4Addr::new(1, 1, 1, 1).to_ipv6_mapped(), 80)),
                upstream,
                &pool
            )
            .unwrap(),
            SocksTarget::Addr(SocketAddr::from(([1, 1, 1, 1], 80)))
        );

        // Bypass IPs, port 0, upstream loop, and unknown/evicted Fake-IPv4 / Fake-IPv6 fail closed.
        for bad in [
            SocketAddr::from(([127, 0, 0, 1], 8080)),
            SocketAddr::from(([10, 0, 0, 5], 22)),
            SocketAddr::from(([1, 1, 1, 1], 0)),
            SocketAddr::from(([198, 18, 9, 9], 443)),
            "[::1]:8080".parse().unwrap(),
            "[fe80::1]:443".parse().unwrap(),
            "[fd00::1]:443".parse().unwrap(),
            "[2001:2:0:7e77::9999]:443".parse().unwrap(),
            "[::ffff:127.0.0.1]:8080".parse().unwrap(),
        ] {
            assert!(
                resolve_socks_target(bad, upstream, &pool).is_err(),
                "{bad} must be rejected"
            );
        }
    }

    #[test]
    fn end_to_end_dual_stack_fake_dns_through_transparent_bridge_and_mixed_proxy() {
        // 1. Start local TCP echo server(s) on IPv4 (and IPv6 if available).
        let echo4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo4_port = echo4.local_addr().unwrap().port();
        let echo4_thread = thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = echo4.accept() {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = stream.read(&mut buf) {
                        let _ = stream.write_all(&buf[..n]);
                    }
                }
            }
        });

        // 2. Start Retty's real MixedProxy (direct upstream).
        let proxy = MixedProxy::start_direct().unwrap();
        let proxy_addr = SocketAddr::from(([127, 0, 0, 1], proxy.port()));

        // 3. Allocate paired Fake-IPv4 + Fake-IPv6 for `"localhost"`.
        let pool = Arc::new(Mutex::new(FakeDnsPool::with_capacity(32)));
        let (fake4, fake6) = pool.lock().unwrap().allocate_pair("localhost").unwrap();

        // 4. Start dual-stack TransparentBridge with family-aware resolver.
        let resolver = Arc::new(DualStackMapResolver::new());
        let bridge = TransparentBridge::start_dual_stack(
            proxy_addr,
            Arc::clone(&pool),
            Arc::clone(&resolver) as _,
        )
        .unwrap();

        // 5a. IPv4 Fake-IP connection round-trip.
        let sock4 = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).unwrap();
        sock4
            .bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())
            .unwrap();
        let port4 = sock4.local_addr().unwrap().as_socket_ipv4().unwrap().port();
        resolver.insert(false, port4, SocketAddr::from((fake4, echo4_port)));
        sock4.connect(&bridge.local_addr().into()).unwrap();
        let mut client4: TcpStream = sock4.into();
        client4
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client4.write_all(b"retty-v4-ok").unwrap();
        let mut reply = [0u8; 32];
        let n = client4.read(&mut reply).unwrap();
        assert_eq!(&reply[..n], b"retty-v4-ok");
        drop(client4);

        // 5b. IPv6 Fake-IPv6 connection round-trip (reverse-maps Fake-IPv6 -> "localhost" ->
        //     shared MixedProxy resolves & connects to echo4 even if only IPv4 echo listens!).
        if let Some(bridge6) = bridge.local_addr6() {
            let sock6 = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)).unwrap();
            sock6
                .bind(&SocketAddr::from((Ipv6Addr::LOCALHOST, 0)).into())
                .unwrap();
            let port6 = sock6.local_addr().unwrap().as_socket_ipv6().unwrap().port();
            resolver.insert(true, port6, SocketAddr::from((fake6, echo4_port)));
            sock6.connect(&bridge6.into()).unwrap();
            let mut client6: TcpStream = sock6.into();
            client6
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            client6.write_all(b"retty-v6-fakeip-ok").unwrap();
            let n6 = client6.read(&mut reply).unwrap();
            assert_eq!(&reply[..n6], b"retty-v6-fakeip-ok");
            drop(client6);
        }

        // Wait briefly for relay threads to flush and verify exact traffic counters.
        thread::sleep(Duration::from_millis(50));
        let snap = bridge.traffic();
        assert_eq!(snap.source, TrafficSource::TransparentBridge);
        assert!(snap.total_conns >= 1);
        assert!(snap.tx_bytes >= 11);
        assert!(snap.rx_bytes >= 11);
        assert_eq!(snap.active_conns, 0);

        let _ = echo4_thread.join();
    }
}
