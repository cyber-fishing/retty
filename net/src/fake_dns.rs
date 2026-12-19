//! Non-privileged Fake-IP DNS responder (`198.18.0.0/15`, RFC 2544) used by
//! transparent network sharing drivers (Linux cgroup v2 eBPF and future rootless TUN).
//!
//! Instead of letting remote stub resolvers fail on an isolated intranet (or leak
//! DNS queries locally), `FakeDnsServer` hands back a synthetic address in
//! `198.18.0.0/15` for every `A` query and records `synthetic_ip -> domain` in a
//! bounded LRU `FakeDnsPool`. When [`crate::transparent::TransparentBridge`] receives
//! a redirected TCP connection to that synthetic IP, it looks up the original domain
//! and dials Retty's upstream SOCKS5 reverse tunnel with `ATYP=DOMAINNAME`, so DNS
//! resolution always happens on the desktop side.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Default bounded capacity for `FakeDnsPool` (`198.18.0.1`..`198.19.255.254`).
pub const DEFAULT_FAKE_DNS_CAPACITY: usize = 4096;

/// Short TTL advertised on synthetic `A` / `PTR` records so restarted daemons never leave
/// stale Fake-IP entries cached in remote stub resolvers.
pub const FAKE_DNS_TTL_SECS: u32 = 30;

const FAKE_IP_BASE: u32 = u32::from_be_bytes([198, 18, 0, 1]);
/// Usable host count in `198.18.0.1 ..= 198.19.255.254`.
const FAKE_IP_SPAN: u32 = (1 << 17) - 2;

const DNS_HEADER_LEN: usize = 12;
const QTYPE_A: u16 = 1;
const QTYPE_PTR: u16 = 12;
const QTYPE_AAAA: u16 = 28;
const QCLASS_IN: u16 = 1;

/// Returns `true` iff `ip` belongs to the RFC 2544 Fake-IP block `198.18.0.0/15`.
pub fn is_fake_ip(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

/// Validates and normalizes an RFC 1035 domain name (lowercased ASCII, no trailing dot).
pub fn normalize_domain(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len());
    for (idx, label) in trimmed.split('.').enumerate() {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        if idx > 0 {
            out.push('.');
        }
        out.push_str(&label.to_ascii_lowercase());
    }
    Some(out)
}

/// Bounded LRU allocator mapping normalized domains bidirectionally onto `198.18.0.0/15`.
#[derive(Debug)]
pub struct FakeDnsPool {
    capacity: usize,
    next_offset: u32,
    domain_to_ip: HashMap<String, Ipv4Addr>,
    ip_to_domain: HashMap<Ipv4Addr, String>,
    lru_order: VecDeque<Ipv4Addr>,
}

impl Default for FakeDnsPool {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_FAKE_DNS_CAPACITY)
    }
}

impl FakeDnsPool {
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.clamp(1, FAKE_IP_SPAN as usize);
        Self {
            capacity: cap,
            next_offset: 0,
            domain_to_ip: HashMap::with_capacity(cap.min(256)),
            ip_to_domain: HashMap::with_capacity(cap.min(256)),
            lru_order: VecDeque::with_capacity(cap.min(256)),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.ip_to_domain.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ip_to_domain.is_empty()
    }

    /// Allocates or refreshes a Fake-IP in `198.18.0.0/15` for `domain`.
    pub fn allocate(&mut self, domain: &str) -> Option<Ipv4Addr> {
        let norm = normalize_domain(domain)?;
        if let Some(&existing) = self.domain_to_ip.get(&norm) {
            self.touch(existing);
            return Some(existing);
        }

        let ip = if self.ip_to_domain.len() >= self.capacity {
            // Reuse the least-recently-used Fake-IP slot cleanly.
            let evicted = self.lru_order.pop_front()?;
            if let Some(old_domain) = self.ip_to_domain.remove(&evicted) {
                self.domain_to_ip.remove(&old_domain);
            }
            evicted
        } else {
            self.alloc_fresh_ip()?
        };

        self.domain_to_ip.insert(norm.clone(), ip);
        self.ip_to_domain.insert(ip, norm);
        self.lru_order.push_back(ip);
        Some(ip)
    }

    /// Looks up the domain associated with `ip` and refreshes its LRU recency.
    pub fn lookup_domain(&mut self, ip: Ipv4Addr) -> Option<String> {
        let domain = self.ip_to_domain.get(&ip)?.clone();
        self.touch(ip);
        Some(domain)
    }

    /// Non-mutating lookup of the domain associated with `ip`.
    pub fn peek_domain(&self, ip: Ipv4Addr) -> Option<&str> {
        self.ip_to_domain.get(&ip).map(String::as_str)
    }

    /// Non-mutating lookup of the Fake-IP currently assigned to `domain`.
    pub fn lookup_ip(&self, domain: &str) -> Option<Ipv4Addr> {
        let norm = normalize_domain(domain)?;
        self.domain_to_ip.get(&norm).copied()
    }

    fn alloc_fresh_ip(&mut self) -> Option<Ipv4Addr> {
        for _ in 0..FAKE_IP_SPAN {
            let candidate = Ipv4Addr::from(FAKE_IP_BASE + self.next_offset);
            self.next_offset = (self.next_offset + 1) % FAKE_IP_SPAN;
            if !self.ip_to_domain.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    fn touch(&mut self, ip: Ipv4Addr) {
        if let Some(pos) = self.lru_order.iter().position(|&v| v == ip) {
            self.lru_order.remove(pos);
            self.lru_order.push_back(ip);
        }
    }
}

/// Parses an RFC 1035 standard UDP DNS query and constructs a synthetic Fake-IP reply.
///
/// Returns `None` for malformed packets, response packets (`QR=1`), or non-standard opcodes
/// so adversarial/garbage UDP datagrams are silently dropped without ever panicking.
pub fn handle_dns_query(packet: &[u8], pool: &mut FakeDnsPool) -> Option<Vec<u8>> {
    if packet.len() < DNS_HEADER_LEN {
        return None;
    }
    let tx_id = [packet[0], packet[1]];
    let flags_hi = packet[2];
    let qr = (flags_hi & 0x80) != 0;
    let opcode = (flags_hi >> 3) & 0x0f;
    let rd = flags_hi & 0x01;
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);

    if qr || opcode != 0 || qdcount == 0 {
        return None;
    }

    let (raw_name, qname_end) = parse_qname(packet, DNS_HEADER_LEN)?;
    if qname_end + 4 > packet.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([packet[qname_end], packet[qname_end + 1]]);
    let qclass = u16::from_be_bytes([packet[qname_end + 2], packet[qname_end + 3]]);
    let question = &packet[DNS_HEADER_LEN..qname_end + 4];

    if qclass != QCLASS_IN {
        return Some(build_response(tx_id, rd, 0, question, &[]));
    }

    match qtype {
        QTYPE_A => {
            let Some(ip) = pool.allocate(&raw_name) else {
                return Some(build_response(tx_id, rd, 3, question, &[]));
            };
            let mut answer = Vec::with_capacity(16);
            answer.extend_from_slice(&[0xc0, DNS_HEADER_LEN as u8]); // pointer to QNAME
            answer.extend_from_slice(&QTYPE_A.to_be_bytes());
            answer.extend_from_slice(&QCLASS_IN.to_be_bytes());
            answer.extend_from_slice(&FAKE_DNS_TTL_SECS.to_be_bytes());
            answer.extend_from_slice(&4u16.to_be_bytes());
            answer.extend_from_slice(&ip.octets());
            Some(build_response(tx_id, rd, 0, question, &[answer]))
        }
        QTYPE_PTR => {
            let Some(ip) = parse_in_addr_arpa(&raw_name) else {
                return Some(build_response(tx_id, rd, 3, question, &[]));
            };
            let Some(domain) = pool.lookup_domain(ip) else {
                return Some(build_response(tx_id, rd, 3, question, &[]));
            };
            let rdata = encode_dns_name(&domain)?;
            let mut answer = Vec::with_capacity(12 + rdata.len());
            answer.extend_from_slice(&[0xc0, DNS_HEADER_LEN as u8]);
            answer.extend_from_slice(&QTYPE_PTR.to_be_bytes());
            answer.extend_from_slice(&QCLASS_IN.to_be_bytes());
            answer.extend_from_slice(&FAKE_DNS_TTL_SECS.to_be_bytes());
            answer.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            answer.extend_from_slice(&rdata);
            Some(build_response(tx_id, rd, 0, question, &[answer]))
        }
        // Return NOERROR with 0 answers for AAAA / HTTPS / SVCB / TXT so dual-stack
        // clients immediately proceed over the IPv4 Fake-IP without waiting for timeouts.
        QTYPE_AAAA => Some(build_response(tx_id, rd, 0, question, &[])),
        _ => Some(build_response(tx_id, rd, 0, question, &[])),
    }
}

fn parse_qname(packet: &[u8], start: usize) -> Option<(String, usize)> {
    let mut pos = start;
    let mut name = String::new();
    let mut total_wire = 0usize;
    loop {
        let &len_byte = packet.get(pos)?;
        // Reject compression pointers / reserved label types in Question QNAME.
        if (len_byte & 0xc0) != 0 {
            return None;
        }
        let len = usize::from(len_byte);
        pos += 1;
        total_wire += 1;
        if len == 0 {
            break;
        }
        if len > 63 || total_wire + len > 255 {
            return None;
        }
        let end = pos.checked_add(len)?;
        let label = packet.get(pos..end)?;
        if !label.iter().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(std::str::from_utf8(label).ok()?);
        pos = end;
        total_wire += len;
    }
    Some((name, pos))
}

fn encode_dns_name(domain: &str) -> Option<Vec<u8>> {
    let norm = normalize_domain(domain)?;
    let mut out = Vec::with_capacity(norm.len() + 2);
    for label in norm.split('.') {
        let len = u8::try_from(label.len()).ok()?;
        out.push(len);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    Some(out)
}

fn parse_in_addr_arpa(name: &str) -> Option<Ipv4Addr> {
    let lower = name.trim_end_matches('.').to_ascii_lowercase();
    let prefix = lower.strip_suffix(".in-addr.arpa")?;
    let mut octets = [0u8; 4];
    let parts: Vec<&str> = prefix.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    for (i, part) in parts.iter().enumerate() {
        octets[3 - i] = part.parse::<u8>().ok()?;
    }
    Some(Ipv4Addr::from(octets))
}

fn build_response(
    tx_id: [u8; 2],
    rd: u8,
    rcode: u8,
    question: &[u8],
    answers: &[Vec<u8>],
) -> Vec<u8> {
    let ans_bytes: usize = answers.iter().map(Vec::len).sum();
    let mut resp = Vec::with_capacity(DNS_HEADER_LEN + question.len() + ans_bytes);
    resp.extend_from_slice(&tx_id);
    resp.push(0x80 | 0x04 | (rd & 0x01)); // QR=1, AA=1, RD echoed
    resp.push(0x80 | (rcode & 0x0f)); // RA=1, RCODE
    resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    resp.extend_from_slice(&(answers.len() as u16).to_be_bytes()); // ANCOUNT
    resp.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    resp.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    resp.extend_from_slice(question);
    for ans in answers {
        resp.extend_from_slice(ans);
    }
    resp
}

/// Loopback UDP Fake-IP DNS responder running on a dedicated std background thread.
pub struct FakeDnsServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeDnsServer {
    /// Binds an ephemeral `127.0.0.1:0` UDP socket backed by shared `pool`.
    pub fn start(pool: Arc<Mutex<FakeDnsPool>>) -> io::Result<Self> {
        let socket = UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
        let addr = socket.local_addr()?;
        socket.set_read_timeout(Some(Duration::from_millis(80)))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("retty-fake-dns".into())
            .spawn(move || {
                let mut buf = [0u8; 1500];
                while !stop_flag.load(Ordering::Relaxed) {
                    match socket.recv_from(&mut buf) {
                        Ok((n, peer)) => {
                            let reply = {
                                let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
                                handle_dns_query(&buf[..n], &mut guard)
                            };
                            if let Some(resp) = reply {
                                let _ = socket.send_to(&resp, peer);
                            }
                        }
                        Err(err)
                            if matches!(
                                err.kind(),
                                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => break,
                    }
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

impl Drop for FakeDnsServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_query(tx_id: u16, domain: &str, qtype: u16) -> Vec<u8> {
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&tx_id.to_be_bytes());
        pkt.extend_from_slice(&[0x01, 0x00]); // RD=1
        pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
        pkt.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        for label in domain.trim_end_matches('.').split('.') {
            pkt.push(label.len() as u8);
            pkt.extend_from_slice(label.as_bytes());
        }
        pkt.push(0);
        pkt.extend_from_slice(&qtype.to_be_bytes());
        pkt.extend_from_slice(&QCLASS_IN.to_be_bytes());
        pkt
    }

    #[test]
    fn pool_allocates_in_fake_range_and_evicts_lru_cleanly() {
        let mut pool = FakeDnsPool::with_capacity(3);
        assert_eq!(pool.capacity(), 3);
        assert!(pool.is_empty());

        let ip_a = pool.allocate("API.Example.COM.").unwrap();
        let ip_b = pool.allocate("b.example.com").unwrap();
        let ip_c = pool.allocate("c.example.com").unwrap();
        assert!(is_fake_ip(ip_a) && is_fake_ip(ip_b) && is_fake_ip(ip_c));
        assert_ne!(ip_a, ip_b);
        assert_ne!(ip_b, ip_c);
        assert_eq!(pool.len(), 3);

        // Re-allocating `a` returns identical IP and refreshes its recency (so `b` becomes LRU).
        assert_eq!(pool.allocate("api.example.com"), Some(ip_a));
        assert_eq!(pool.lookup_ip("api.example.com"), Some(ip_a));

        // Allocating `d` evicts `b` and reuses `ip_b`.
        let ip_d = pool.allocate("d.example.com").unwrap();
        assert_eq!(ip_d, ip_b);
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.lookup_ip("b.example.com"), None);
        assert_eq!(pool.peek_domain(ip_d), Some("d.example.com"));
        assert_eq!(pool.lookup_domain(ip_a).as_deref(), Some("api.example.com"));

        // Invalid domain names are rejected cleanly.
        assert_eq!(pool.allocate(""), None);
        assert_eq!(pool.allocate("bad..domain"), None);
        assert_eq!(pool.allocate("bad space.com"), None);
        assert!(!is_fake_ip(Ipv4Addr::new(198, 20, 0, 1)));
        assert!(!is_fake_ip(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn dns_codec_handles_a_aaaa_ptr_and_malformed_fuzz_inputs_without_panicking() {
        let mut pool = FakeDnsPool::with_capacity(16);

        // 1. A query allocates Fake-IP and returns valid A RR.
        let q_a = build_query(0x1234, "github.com", QTYPE_A);
        let r_a = handle_dns_query(&q_a, &mut pool).expect("A reply");
        assert_eq!(&r_a[0..2], &[0x12, 0x34]);
        assert_eq!(r_a[3] & 0x0f, 0); // NOERROR
        assert_eq!(u16::from_be_bytes([r_a[6], r_a[7]]), 1); // ANCOUNT=1
        let ip = Ipv4Addr::new(
            r_a[r_a.len() - 4],
            r_a[r_a.len() - 3],
            r_a[r_a.len() - 2],
            r_a[r_a.len() - 1],
        );
        assert!(is_fake_ip(ip));
        assert_eq!(pool.peek_domain(ip), Some("github.com"));

        // 2. AAAA query returns NOERROR with ANCOUNT=0 so clients use IPv4 Fake-IP.
        let q_aaaa = build_query(0x2345, "github.com", QTYPE_AAAA);
        let r_aaaa = handle_dns_query(&q_aaaa, &mut pool).expect("AAAA reply");
        assert_eq!(r_aaaa[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_aaaa[6], r_aaaa[7]]), 0);

        // 3. PTR query resolves allocated Fake-IP back to domain, unknown IP returns NXDOMAIN.
        let [a, b, c, d] = ip.octets();
        let ptr_name = format!("{d}.{c}.{b}.{a}.in-addr.arpa");
        let r_ptr = handle_dns_query(&build_query(0x3456, &ptr_name, QTYPE_PTR), &mut pool)
            .expect("PTR reply");
        assert_eq!(r_ptr[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_ptr[6], r_ptr[7]]), 1);

        let r_nx = handle_dns_query(
            &build_query(0x4567, "99.99.19.198.in-addr.arpa", QTYPE_PTR),
            &mut pool,
        )
        .expect("NXDOMAIN reply");
        assert_eq!(r_nx[3] & 0x0f, 3); // NXDOMAIN

        // 4. Randomized adversarial byte streams never panic.
        let mut seed = 0xD15_F022_u64;
        for len in 0..=96 {
            let mut garbage = vec![0u8; len];
            for byte in &mut garbage {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                *byte = (seed & 0xff) as u8;
            }
            let _ = handle_dns_query(&garbage, &mut pool);
        }
    }

    #[test]
    fn udp_fake_dns_server_responds_round_trip() {
        let pool = Arc::new(Mutex::new(FakeDnsPool::with_capacity(64)));
        let server = FakeDnsServer::start(Arc::clone(&pool)).expect("start fake dns");
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        let query = build_query(0xbeef, "crates.io", QTYPE_A);
        client.send_to(&query, server.local_addr()).unwrap();
        let mut buf = [0u8; 512];
        let (n, _) = client.recv_from(&mut buf).unwrap();
        let ip = Ipv4Addr::new(buf[n - 4], buf[n - 3], buf[n - 2], buf[n - 1]);
        assert!(is_fake_ip(ip));
        assert_eq!(pool.lock().unwrap().peek_domain(ip), Some("crates.io"));
    }
}
