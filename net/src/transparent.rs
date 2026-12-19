//! Non-privileged TCP transparent proxy bridge and IP bypass classifier for Retty.
//!
//! Shared across privileged Linux cgroup v2 eBPF redirection (`retty-net-helper`) and
//! future rootless TUN drivers:
//! 1. Accepts redirected TCP connections on `127.0.0.1:<bridge_port>`.
//! 2. Resolves each connection's original `(dst_ip, dst_port)` via [`OrigDstResolver`].
//! 3. Maps synthetic Fake-IPs (`198.18.0.0/15`) back to their domain name via
//!    [`crate::fake_dns::FakeDnsPool`].
//! 4. Dials Retty's upstream reverse-forwarded [`crate::proxy::MixedProxy`] over
//!    SOCKS5 (`ATYP=DOMAINNAME` for Fake-IPs, `ATYP=IPv4/IPv6` for raw external IPs)
//!    and relays bytes bidirectionally.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::fake_dns::{FakeDnsPool, is_fake_ip};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Returns `true` iff traffic to `ip` should stay direct on the remote host rather than
/// entering Retty's shared desktop network tunnel.
///
/// Mirrors the exact IPv4 bypass table enforced inside `retty-net-helper`'s eBPF
/// `cgroup/connect4` hook:
/// - Loopback (`127.0.0.0/8`, `::1`)
/// - RFC 1918 private LANs (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`)
/// - Link-local & cloud metadata (`169.254.0.0/16`, `fe80::/10`)
/// - IPv6 ULA (`fc00::/7`), unspecified (`0.0.0.0/8`, `::`), multicast, broadcast/reserved
///
/// Strictly returns `false` for Fake-IP (`198.18.0.0/15`) and public external addresses.
pub fn is_bypass_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_bypass_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_bypass_ipv4(mapped);
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 ULA
        }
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

/// Resolves the pre-redirection original destination `(ip, port)` for an accepted
/// loopback client TCP port (`127.0.0.1:client_port`).
pub trait OrigDstResolver: Send + Sync + 'static {
    fn resolve(&self, client_port: u16) -> io::Result<SocketAddr>;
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

/// Resolves an accepted connection's original destination into a [`SocksTarget`], enforcing
/// bypass & anti-loop guards and reverse-mapping `198.18.0.0/15` Fake-IPs back to domains.
pub fn resolve_socks_target(
    orig_dst: SocketAddr,
    upstream_socks: SocketAddr,
    dns_pool: &Mutex<FakeDnsPool>,
) -> io::Result<SocksTarget> {
    if orig_dst.port() == 0 || orig_dst == upstream_socks || is_bypass_ip(orig_dst.ip()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing redirected destination {orig_dst}"),
        ));
    }
    if let IpAddr::V4(v4) = orig_dst.ip()
        && is_fake_ip(v4)
    {
        let mut pool = dns_pool.lock().unwrap_or_else(|e| e.into_inner());
        let domain = pool.lookup_domain(v4).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown or evicted Fake-IP {v4}"),
            )
        })?;
        return Ok(SocksTarget::Domain(domain, orig_dst.port()));
    }
    Ok(SocksTarget::Addr(orig_dst))
}

/// Loopback TCP bridge translating redirected connections into upstream SOCKS5 tunnels.
pub struct TransparentBridge {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TransparentBridge {
    /// Starts a loopback `127.0.0.1:0` bridge relaying redirected TCP connections to
    /// `upstream_socks` (typically Retty's reverse-forwarded `MixedProxy` port).
    pub fn start(
        upstream_socks: SocketAddr,
        dns_pool: Arc<Mutex<FakeDnsPool>>,
        resolver: Arc<dyn OrigDstResolver>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("retty-transparent-bridge".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if stop_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(client) = incoming else {
                        continue;
                    };
                    let pool = Arc::clone(&dns_pool);
                    let res = Arc::clone(&resolver);
                    let _ = thread::Builder::new()
                        .name("retty-bridge-conn".into())
                        .spawn(move || {
                            let _ = handle_client(client, upstream_socks, &pool, res.as_ref());
                        });
                }
            })?;

        Ok(Self {
            addr,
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
}

impl Drop for TransparentBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Unblock `listener.incoming()` immediately via loopback self-connect.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_client(
    client: TcpStream,
    upstream_socks: SocketAddr,
    dns_pool: &Mutex<FakeDnsPool>,
    resolver: &dyn OrigDstResolver,
) -> io::Result<()> {
    let _ = client.set_nodelay(true);
    let peer = client.peer_addr()?;
    if !peer.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "transparent bridge accepts loopback peers only",
        ));
    }
    let orig_dst = resolver.resolve(peer.port())?;
    let target = resolve_socks_target(orig_dst, upstream_socks, dns_pool)?;
    let upstream = dial_socks5(upstream_socks, &target, HANDSHAKE_TIMEOUT)?;
    relay_bidirectional(client, upstream)
}

fn relay_bidirectional(mut a: TcpStream, mut b: TcpStream) -> io::Result<()> {
    let mut a_read = a.try_clone()?;
    let mut b_write = b.try_clone()?;
    let forward = thread::Builder::new()
        .name("retty-bridge-fwd".into())
        .spawn(move || {
            let _ = io::copy(&mut a_read, &mut b_write);
            let _ = b_write.shutdown(Shutdown::Write);
        })?;
    let _ = io::copy(&mut b, &mut a);
    let _ = a.shutdown(Shutdown::Write);
    let _ = forward.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::MixedProxy;
    use std::collections::HashMap;
    use std::net::Ipv6Addr;

    struct MapResolver {
        map: Mutex<HashMap<u16, SocketAddr>>,
    }

    impl MapResolver {
        fn new() -> Self {
            Self {
                map: Mutex::new(HashMap::new()),
            }
        }
        fn insert(&self, client_port: u16, orig_dst: SocketAddr) {
            self.map.lock().unwrap().insert(client_port, orig_dst);
        }
    }

    impl OrigDstResolver for MapResolver {
        fn resolve(&self, client_port: u16) -> io::Result<SocketAddr> {
            self.map
                .lock()
                .unwrap()
                .get(&client_port)
                .copied()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown client_port"))
        }
    }

    #[test]
    fn bypass_classifier_protects_loopback_and_rfc1918_while_allowing_fake_ip_and_public() {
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
            IpAddr::V6("fd12:3456::1".parse().unwrap()),
            IpAddr::V6("ff02::1".parse().unwrap()),
            IpAddr::V6("::ffff:10.1.2.3".parse().unwrap()),
        ] {
            assert!(is_bypass_ip(ip), "{ip} must be bypassed");
        }

        // Routed through desktop tunnel (Fake-IP + public Internet):
        for ip in [
            IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(198, 19, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(172, 15, 255, 255)),
            IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1)),
            IpAddr::V6("2606:4700:4700::1111".parse().unwrap()),
            IpAddr::V6("::ffff:198.18.0.5".parse().unwrap()),
        ] {
            assert!(!is_bypass_ip(ip), "{ip} must NOT be bypassed");
        }
    }

    #[test]
    fn resolve_socks_target_enforces_bypass_and_evicted_fake_ip_guards() {
        let pool = Mutex::new(FakeDnsPool::with_capacity(8));
        let upstream = SocketAddr::from(([127, 0, 0, 1], 20001));
        let fake = pool.lock().unwrap().allocate("api.github.com").unwrap();

        assert_eq!(
            resolve_socks_target(SocketAddr::from((fake, 443)), upstream, &pool).unwrap(),
            SocksTarget::Domain("api.github.com".into(), 443)
        );
        assert_eq!(
            resolve_socks_target(SocketAddr::from(([1, 1, 1, 1], 443)), upstream, &pool).unwrap(),
            SocksTarget::Addr(SocketAddr::from(([1, 1, 1, 1], 443)))
        );
        // Bypass IPs, port 0, upstream loop, and unknown Fake-IPs are strictly refused.
        assert!(
            resolve_socks_target(SocketAddr::from(([127, 0, 0, 1], 8080)), upstream, &pool)
                .is_err()
        );
        assert!(
            resolve_socks_target(SocketAddr::from(([10, 0, 0, 5], 22)), upstream, &pool).is_err()
        );
        assert!(
            resolve_socks_target(SocketAddr::from(([1, 1, 1, 1], 0)), upstream, &pool).is_err()
        );
        assert!(
            resolve_socks_target(SocketAddr::from(([198, 18, 9, 9], 443)), upstream, &pool)
                .is_err()
        );
    }

    #[test]
    fn end_to_end_fake_dns_through_transparent_bridge_and_mixed_proxy() {
        // 1. Start a local TCP echo server simulating a remote destination.
        let echo_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_port = echo_listener.local_addr().unwrap().port();
        let echo_thread = thread::spawn(move || {
            if let Ok((mut stream, _)) = echo_listener.accept() {
                let mut buf = [0u8; 64];
                if let Ok(n) = stream.read(&mut buf) {
                    let _ = stream.write_all(&buf[..n]);
                }
            }
        });

        // 2. Start Retty's real MixedProxy (direct upstream).
        let proxy = MixedProxy::start_direct().unwrap();
        let proxy_addr = SocketAddr::from(([127, 0, 0, 1], proxy.port()));

        // 3. Allocate a Fake-IP mapping `"localhost"` -> `198.18.0.1`.
        let pool = Arc::new(Mutex::new(FakeDnsPool::with_capacity(32)));
        let fake_ip = pool.lock().unwrap().allocate("localhost").unwrap();

        // 4. Start TransparentBridge with an in-memory OrigDstResolver.
        let resolver = Arc::new(MapResolver::new());
        let bridge =
            TransparentBridge::start(proxy_addr, Arc::clone(&pool), Arc::clone(&resolver) as _)
                .unwrap();

        // 5. Simulate an eBPF-redirected client: bind ephemeral source port, register
        //    its pre-redirect destination `(fake_ip, echo_port)`, connect to bridge!
        let sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .unwrap();
        sock.bind(&SocketAddr::from(([127, 0, 0, 1], 0)).into())
            .unwrap();
        let client_port = sock.local_addr().unwrap().as_socket_ipv4().unwrap().port();
        resolver.insert(client_port, SocketAddr::from((fake_ip, echo_port)));

        sock.connect(&bridge.local_addr().into()).unwrap();
        let mut client: TcpStream = sock.into();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        client.write_all(b"retty-transparent-ok").unwrap();
        let mut reply = [0u8; 32];
        let n = client.read(&mut reply).unwrap();
        assert_eq!(&reply[..n], b"retty-transparent-ok");
        drop(client);
        let _ = echo_thread.join();
    }
}
