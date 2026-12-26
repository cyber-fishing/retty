//! Non-privileged dual-stack Fake-IP DNS responder (`198.18.0.0/15`, RFC 2544, and
//! `2001:2:0:7e77::/64`, RFC 5180 benchmarking space) used by transparent network
//! sharing drivers (Linux cgroup v2 eBPF and future rootless TUN).
//!
//! Instead of letting remote stub resolvers fail on an isolated intranet (or leak
//! DNS queries locally), `FakeDnsServer` hands back a synthetic IPv4 address for `A`
//! queries and (when IPv6 transparent redirection is active) a paired synthetic IPv6
//! address for `AAAA` queries, recording `slot <-> domain` in a bounded LRU
//! `FakeDnsPool`. When [`crate::transparent::TransparentBridge`] receives a redirected
//! TCP connection to either synthetic IP, it reverse-maps the domain and dials Retty's
//! upstream SOCKS5 reverse tunnel with `ATYP=DOMAINNAME`, so DNS resolution and
//! IPv6/IPv4 address selection always happen inside the desktop's shared network.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

/// Default bounded capacity for `FakeDnsPool` (`198.18.0.1`..`198.19.255.254` and
/// paired `2001:2:0:7e77::1`..`2001:2:0:7e77::1:fffe`).
pub const DEFAULT_FAKE_DNS_CAPACITY: usize = 4096;

/// Short TTL advertised on synthetic `A` / `AAAA` / `PTR` records so restarted daemons
/// never leave stale Fake-IP entries cached in remote stub resolvers.
pub const FAKE_DNS_TTL_SECS: u32 = 30;

const FAKE_IP_BASE: u32 = u32::from_be_bytes([198, 18, 0, 1]);
/// Usable host count in `198.18.0.1 ..= 198.19.255.254`.
const FAKE_IP_SPAN: u32 = (1 << 17) - 2;

/// High 64 bits of Retty's RFC 5180 IPv6 benchmarking Fake-IP prefix (`2001:2:0:7e77::/64`).
/// Strictly disjoint from loopback (`::1`), link-local (`fe80::/10`), ULA (`fc00::/7`),
/// multicast (`ff00::/8`), and IPv4-mapped (`::ffff:0:0/96`).
pub const FAKE_IPV6_PREFIX_HI: u64 = 0x2001_0002_0000_7e77;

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

/// Returns `true` iff `ip` belongs to Retty's RFC 5180 Fake-IPv6 block `2001:2:0:7e77::/64`.
pub fn is_fake_ipv6(ip: Ipv6Addr) -> bool {
    let bits = u128::from(ip);
    (bits >> 64) as u64 == FAKE_IPV6_PREFIX_HI && (bits as u64) != 0
}

/// Returns `true` iff `ip` is a Fake-IPv4, Fake-IPv6, or IPv4-mapped Fake-IPv4.
pub fn is_fake_ip_addr(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_fake_ip(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_fake_ip(mapped);
            }
            is_fake_ipv6(v6)
        }
    }
}

fn slot_to_v4(slot: u32) -> Ipv4Addr {
    Ipv4Addr::from(FAKE_IP_BASE + slot)
}

fn slot_to_v6(slot: u32) -> Ipv6Addr {
    let lo = u64::from(slot) + 1;
    Ipv6Addr::from((u128::from(FAKE_IPV6_PREFIX_HI) << 64) | u128::from(lo))
}

fn v4_to_slot(ip: Ipv4Addr) -> Option<u32> {
    if !is_fake_ip(ip) {
        return None;
    }
    let raw = u32::from(ip);
    let offset = raw.checked_sub(FAKE_IP_BASE)?;
    (offset < FAKE_IP_SPAN).then_some(offset)
}

fn v6_to_slot(ip: Ipv6Addr) -> Option<u32> {
    if !is_fake_ipv6(ip) {
        return None;
    }
    let lo = u128::from(ip) as u64;
    let offset = lo.checked_sub(1)?;
    (offset < u64::from(FAKE_IP_SPAN)).then_some(offset as u32)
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

/// Bounded LRU allocator mapping normalized domains bidirectionally onto paired
/// IPv4 (`198.18.0.0/15`) and IPv6 (`2001:2:0:7e77::/64`) synthetic addresses.
///
/// Sharing one slot per domain guarantees A and AAAA mappings stay synchronized
/// across refreshes and LRU evictions.
#[derive(Debug)]
pub struct FakeDnsPool {
    capacity: usize,
    ipv6_enabled: bool,
    next_offset: u32,
    domain_to_slot: HashMap<String, u32>,
    slot_to_domain: HashMap<u32, String>,
    lru_links: HashMap<u32, (Option<u32>, Option<u32>)>,
    lru_head: Option<u32>,
    lru_tail: Option<u32>,
}

impl Default for FakeDnsPool {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_FAKE_DNS_CAPACITY)
    }
}

impl FakeDnsPool {
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_ipv6(capacity, true)
    }

    pub fn with_capacity_and_ipv6(capacity: usize, ipv6_enabled: bool) -> Self {
        let cap = capacity.clamp(1, FAKE_IP_SPAN as usize);
        Self {
            capacity: cap,
            ipv6_enabled,
            next_offset: 0,
            domain_to_slot: HashMap::with_capacity(cap.min(256)),
            slot_to_domain: HashMap::with_capacity(cap.min(256)),
            lru_links: HashMap::with_capacity(cap.min(256)),
            lru_head: None,
            lru_tail: None,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn ipv6_enabled(&self) -> bool {
        self.ipv6_enabled
    }

    pub fn set_ipv6_enabled(&mut self, enabled: bool) {
        self.ipv6_enabled = enabled;
    }

    pub fn len(&self) -> usize {
        self.slot_to_domain.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slot_to_domain.is_empty()
    }

    fn allocate_slot(&mut self, domain: &str) -> Option<u32> {
        let norm = normalize_domain(domain)?;
        if let Some(&existing) = self.domain_to_slot.get(&norm) {
            self.touch(existing);
            return Some(existing);
        }

        let slot = if self.slot_to_domain.len() >= self.capacity {
            // Reuse the least-recently-used slot cleanly (evicts paired v4 + v6 atomically).
            let evicted = self.pop_front()?;
            if let Some(old_domain) = self.slot_to_domain.remove(&evicted) {
                self.domain_to_slot.remove(&old_domain);
            }
            evicted
        } else {
            self.alloc_fresh_slot()?
        };

        self.domain_to_slot.insert(norm.clone(), slot);
        self.slot_to_domain.insert(slot, norm);
        self.push_back(slot);
        Some(slot)
    }

    /// Allocates or refreshes a Fake-IPv4 in `198.18.0.0/15` for `domain`.
    pub fn allocate(&mut self, domain: &str) -> Option<Ipv4Addr> {
        self.allocate_slot(domain).map(slot_to_v4)
    }

    /// Allocates or refreshes a Fake-IPv6 in `2001:2:0:7e77::/64` for `domain`.
    pub fn allocate_v6(&mut self, domain: &str) -> Option<Ipv6Addr> {
        self.allocate_slot(domain).map(slot_to_v6)
    }

    /// Allocates or refreshes the paired `(Fake-IPv4, Fake-IPv6)` for `domain`.
    pub fn allocate_pair(&mut self, domain: &str) -> Option<(Ipv4Addr, Ipv6Addr)> {
        self.allocate_slot(domain)
            .map(|slot| (slot_to_v4(slot), slot_to_v6(slot)))
    }

    /// Looks up the domain associated with IPv4 `ip` and refreshes its LRU recency.
    pub fn lookup_domain(&mut self, ip: Ipv4Addr) -> Option<String> {
        let slot = v4_to_slot(ip)?;
        let domain = self.slot_to_domain.get(&slot)?.clone();
        self.touch(slot);
        Some(domain)
    }

    /// Looks up the domain associated with IPv6 `ip` and refreshes its LRU recency.
    pub fn lookup_domain_v6(&mut self, ip: Ipv6Addr) -> Option<String> {
        if let Some(mapped) = ip.to_ipv4_mapped() {
            return self.lookup_domain(mapped);
        }
        let slot = v6_to_slot(ip)?;
        let domain = self.slot_to_domain.get(&slot)?.clone();
        self.touch(slot);
        Some(domain)
    }

    /// Looks up the domain associated with either Fake-IPv4, Fake-IPv6, or
    /// IPv4-mapped Fake-IPv4 and refreshes its LRU recency.
    pub fn lookup_domain_ip(&mut self, ip: IpAddr) -> Option<String> {
        match ip {
            IpAddr::V4(v4) => self.lookup_domain(v4),
            IpAddr::V6(v6) => self.lookup_domain_v6(v6),
        }
    }

    /// Non-mutating lookup of the domain associated with Fake-IPv4 `ip`.
    pub fn peek_domain(&self, ip: Ipv4Addr) -> Option<&str> {
        let slot = v4_to_slot(ip)?;
        self.slot_to_domain.get(&slot).map(String::as_str)
    }

    /// Non-mutating lookup of the domain associated with Fake-IPv6 `ip`.
    pub fn peek_domain_v6(&self, ip: Ipv6Addr) -> Option<&str> {
        if let Some(mapped) = ip.to_ipv4_mapped() {
            return self.peek_domain(mapped);
        }
        let slot = v6_to_slot(ip)?;
        self.slot_to_domain.get(&slot).map(String::as_str)
    }

    /// Non-mutating lookup of the domain associated with any Fake-IP.
    pub fn peek_domain_ip(&self, ip: IpAddr) -> Option<&str> {
        match ip {
            IpAddr::V4(v4) => self.peek_domain(v4),
            IpAddr::V6(v6) => self.peek_domain_v6(v6),
        }
    }

    /// Non-mutating lookup of the Fake-IPv4 currently assigned to `domain`.
    pub fn lookup_ip(&self, domain: &str) -> Option<Ipv4Addr> {
        let norm = normalize_domain(domain)?;
        self.domain_to_slot.get(&norm).copied().map(slot_to_v4)
    }

    /// Non-mutating lookup of the Fake-IPv6 currently assigned to `domain`.
    pub fn lookup_ipv6(&self, domain: &str) -> Option<Ipv6Addr> {
        let norm = normalize_domain(domain)?;
        self.domain_to_slot.get(&norm).copied().map(slot_to_v6)
    }

    fn alloc_fresh_slot(&mut self) -> Option<u32> {
        for _ in 0..FAKE_IP_SPAN {
            let candidate = self.next_offset;
            self.next_offset = (self.next_offset + 1) % FAKE_IP_SPAN;
            if !self.slot_to_domain.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    fn pop_front(&mut self) -> Option<u32> {
        let head = self.lru_head?;
        let (_, next) = self.lru_links.remove(&head).unwrap_or((None, None));
        self.lru_head = next;
        match next {
            Some(n) => {
                if let Some(link) = self.lru_links.get_mut(&n) {
                    link.0 = None;
                }
            }
            None => self.lru_tail = None,
        }
        Some(head)
    }

    fn push_back(&mut self, slot: u32) {
        let prev = self.lru_tail;
        if let Some(p) = prev
            && let Some(link) = self.lru_links.get_mut(&p)
        {
            link.1 = Some(slot);
        } else {
            self.lru_head = Some(slot);
        }
        self.lru_links.insert(slot, (prev, None));
        self.lru_tail = Some(slot);
    }

    fn touch(&mut self, slot: u32) {
        if self.lru_tail == Some(slot) {
            return;
        }
        let Some(&(prev, next)) = self.lru_links.get(&slot) else {
            return;
        };
        match prev {
            Some(p) => {
                if let Some(link) = self.lru_links.get_mut(&p) {
                    link.1 = next;
                }
            }
            None => self.lru_head = next,
        }
        match next {
            Some(n) => {
                if let Some(link) = self.lru_links.get_mut(&n) {
                    link.0 = prev;
                }
            }
            None => self.lru_tail = prev,
        }
        self.push_back(slot);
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
        QTYPE_AAAA => {
            if !pool.ipv6_enabled() {
                // IPv4-only mode: return NOERROR + 0 answers so dual-stack resolvers proceed
                // cleanly over the IPv4 Fake-IP without handing out an unroutable Fake-IPv6.
                return Some(build_response(tx_id, rd, 0, question, &[]));
            }
            let Some(ip6) = pool.allocate_v6(&raw_name) else {
                return Some(build_response(tx_id, rd, 3, question, &[]));
            };
            let mut answer = Vec::with_capacity(28);
            answer.extend_from_slice(&[0xc0, DNS_HEADER_LEN as u8]); // pointer to QNAME
            answer.extend_from_slice(&QTYPE_AAAA.to_be_bytes());
            answer.extend_from_slice(&QCLASS_IN.to_be_bytes());
            answer.extend_from_slice(&FAKE_DNS_TTL_SECS.to_be_bytes());
            answer.extend_from_slice(&16u16.to_be_bytes());
            answer.extend_from_slice(&ip6.octets());
            Some(build_response(tx_id, rd, 0, question, &[answer]))
        }
        QTYPE_PTR => {
            let domain = if let Some(ip4) = parse_in_addr_arpa(&raw_name) {
                pool.lookup_domain(ip4)
            } else if let Some(ip6) = parse_ip6_arpa(&raw_name) {
                pool.lookup_domain_v6(ip6)
            } else {
                None
            };
            let Some(domain) = domain else {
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

fn parse_ip6_arpa(name: &str) -> Option<Ipv6Addr> {
    let lower = name.trim_end_matches('.').to_ascii_lowercase();
    let prefix = lower.strip_suffix(".ip6.arpa")?;
    let parts: Vec<&str> = prefix.split('.').collect();
    if parts.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != 1 {
            return None;
        }
        let nibble = u8::from_str_radix(part, 16).ok()?;
        let rev = 31 - i;
        let byte_idx = rev / 2;
        if rev % 2 == 0 {
            bytes[byte_idx] |= nibble << 4;
        } else {
            bytes[byte_idx] |= nibble;
        }
    }
    Some(Ipv6Addr::from(bytes))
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

fn bind_v6_udp_loopback() -> io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_only_v6(true);
    let addr = SocketAddr::from((Ipv6Addr::LOCALHOST, 0));
    sock.bind(&addr.into())?;
    Ok(UdpSocket::from(sock))
}

fn spawn_dns_worker(
    name: &str,
    socket: UdpSocket,
    pool: Arc<Mutex<FakeDnsPool>>,
    stop: Arc<AtomicBool>,
) -> io::Result<thread::JoinHandle<()>> {
    socket.set_read_timeout(Some(Duration::from_millis(80)))?;
    thread::Builder::new().name(name.into()).spawn(move || {
        let mut buf = [0u8; 1500];
        while !stop.load(Ordering::Relaxed) {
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
    })
}

/// Loopback UDP Fake-IP DNS responder running on dedicated std background thread(s).
pub struct FakeDnsServer {
    addr: SocketAddr,
    addr6: Option<SocketAddr>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
    handle6: Option<thread::JoinHandle<()>>,
}

impl FakeDnsServer {
    /// Binds an ephemeral `127.0.0.1:0` UDP socket backed by shared `pool`.
    pub fn start(pool: Arc<Mutex<FakeDnsPool>>) -> io::Result<Self> {
        Self::start_inner(pool, false)
    }

    /// Binds `127.0.0.1:0` and opportunistically `[::1]:0` backed by shared `pool`.
    /// On IPv4-only hosts where `[::1]` is unavailable, degrades cleanly with `port6() == None`.
    pub fn start_dual_stack(pool: Arc<Mutex<FakeDnsPool>>) -> io::Result<Self> {
        Self::start_inner(pool, true)
    }

    fn start_inner(pool: Arc<Mutex<FakeDnsPool>>, try_ipv6: bool) -> io::Result<Self> {
        let socket = UdpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
        let addr = socket.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let handle = spawn_dns_worker(
            "retty-fake-dns",
            socket,
            Arc::clone(&pool),
            Arc::clone(&stop),
        )?;

        let (addr6, handle6) = if try_ipv6 {
            match bind_v6_udp_loopback() {
                Ok(sock6) => {
                    let a6 = sock6.local_addr().ok();
                    match (
                        a6,
                        spawn_dns_worker("retty-fake-dns6", sock6, pool, Arc::clone(&stop)),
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
}

impl Drop for FakeDnsServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(handle6) = self.handle6.take() {
            let _ = handle6.join();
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

    fn format_ip6_arpa(ip: Ipv6Addr) -> String {
        let mut parts = Vec::with_capacity(34);
        for b in ip.octets().iter().rev() {
            parts.push(format!("{:x}", b & 0x0f));
            parts.push(format!("{:x}", b >> 4));
        }
        parts.push("ip6".into());
        parts.push("arpa".into());
        parts.join(".")
    }

    #[test]
    fn pool_allocates_paired_v4_v6_and_evicts_atomically() {
        let mut pool = FakeDnsPool::with_capacity(3);
        assert_eq!(pool.capacity(), 3);
        assert!(pool.is_empty());
        assert!(pool.ipv6_enabled());

        let (v4_a, v6_a) = pool.allocate_pair("API.Example.COM.").unwrap();
        let v4_b = pool.allocate("b.example.com").unwrap();
        let v6_b = pool.lookup_ipv6("b.example.com").unwrap();
        let v6_c = pool.allocate_v6("c.example.com").unwrap();
        let v4_c = pool.lookup_ip("c.example.com").unwrap();

        assert!(is_fake_ip(v4_a) && is_fake_ipv6(v6_a));
        assert!(is_fake_ip_addr(IpAddr::V4(v4_a)) && is_fake_ip_addr(IpAddr::V6(v6_a)));
        assert!(is_fake_ip_addr(IpAddr::V6(v4_a.to_ipv6_mapped())));
        assert_ne!(v4_a, v4_b);
        assert_ne!(v6_a, v6_b);
        assert_ne!(v6_b, v6_c);
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.peek_domain_v6(v6_c), Some("c.example.com"));
        assert_eq!(pool.peek_domain_ip(IpAddr::V4(v4_c)), Some("c.example.com"));
        assert_eq!(
            pool.peek_domain_ip(IpAddr::V6(v4_a.to_ipv6_mapped())),
            Some("api.example.com")
        );

        // Refresh `a` so `b` becomes LRU; allocating `d` evicts BOTH v4_b and v6_b atomically.
        assert_eq!(pool.allocate("api.example.com"), Some(v4_a));
        assert_eq!(pool.allocate_v6("api.example.com"), Some(v6_a));
        let (v4_d, v6_d) = pool.allocate_pair("d.example.com").unwrap();
        assert_eq!(v4_d, v4_b);
        assert_eq!(v6_d, v6_b);
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.lookup_ip("b.example.com"), None);
        assert_eq!(pool.lookup_ipv6("b.example.com"), None);
        assert_eq!(
            pool.lookup_domain_v6(v6_d).as_deref(),
            Some("d.example.com")
        );
        assert_eq!(
            pool.lookup_domain_ip(IpAddr::V6(v6_a)).as_deref(),
            Some("api.example.com")
        );
        assert_eq!(
            pool.lookup_domain_ip(IpAddr::V6(v4_a.to_ipv6_mapped()))
                .as_deref(),
            Some("api.example.com")
        );

        // Prefix disjointness & invalid domain guards.
        assert_eq!(pool.allocate(""), None);
        assert_eq!(pool.allocate("bad..domain"), None);
        assert_eq!(pool.allocate("bad space.com"), None);
        assert!(!is_fake_ip(Ipv4Addr::new(198, 20, 0, 1)));
        assert!(!is_fake_ip(Ipv4Addr::LOCALHOST));
        assert!(!is_fake_ipv6(Ipv6Addr::LOCALHOST));
        assert!(!is_fake_ipv6("fe80::1".parse().unwrap()));
        assert!(!is_fake_ipv6("fd00::1".parse().unwrap()));
        assert!(!is_fake_ipv6("2001:2:0:7e77::".parse().unwrap())); // zero host rejected
        assert!(!is_fake_ip_addr(IpAddr::V6(
            "2606:4700::1111".parse().unwrap()
        )));
    }

    #[test]
    fn multi_session_pools_stay_strictly_isolated() {
        let mut session_a = FakeDnsPool::with_capacity(8);
        let mut session_b = FakeDnsPool::with_capacity(8);
        let v6_a = session_a.allocate_v6("alpha.ipv6.test").unwrap();
        let v6_b = session_b.allocate_v6("beta.ipv6.test").unwrap();
        assert_eq!(v6_a, v6_b); // Same synthetic address in separate pools
        assert_eq!(session_a.peek_domain_v6(v6_a), Some("alpha.ipv6.test"));
        assert_eq!(session_b.peek_domain_v6(v6_b), Some("beta.ipv6.test"));
    }

    #[test]
    fn dns_codec_handles_a_aaaa_dual_stack_ipv4_only_ptr_and_fuzz_inputs() {
        let mut pool = FakeDnsPool::with_capacity(16);

        // 1. A query allocates Fake-IPv4 and returns valid A RR.
        let q_a = build_query(0x1234, "github.com", QTYPE_A);
        let r_a = handle_dns_query(&q_a, &mut pool).expect("A reply");
        assert_eq!(&r_a[0..2], &[0x12, 0x34]);
        assert_eq!(r_a[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_a[6], r_a[7]]), 1);
        let ip4 = Ipv4Addr::new(
            r_a[r_a.len() - 4],
            r_a[r_a.len() - 3],
            r_a[r_a.len() - 2],
            r_a[r_a.len() - 1],
        );
        assert!(is_fake_ip(ip4));
        assert_eq!(pool.peek_domain(ip4), Some("github.com"));

        // 2. AAAA query in dual-stack mode returns paired 16-byte Fake-IPv6 RR.
        let q_aaaa = build_query(0x2345, "github.com", QTYPE_AAAA);
        let r_aaaa = handle_dns_query(&q_aaaa, &mut pool).expect("AAAA reply");
        assert_eq!(r_aaaa[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_aaaa[6], r_aaaa[7]]), 1);
        let ip6_bytes: [u8; 16] = r_aaaa[r_aaaa.len() - 16..].try_into().unwrap();
        let ip6 = Ipv6Addr::from(ip6_bytes);
        assert!(is_fake_ipv6(ip6));
        assert_eq!(pool.peek_domain_v6(ip6), Some("github.com"));
        assert_eq!(pool.lookup_ipv6("github.com"), Some(ip6));

        // 3. AAAA-only domain allocates directly without needing an A query first.
        let r_v6_only = handle_dns_query(
            &build_query(0x2346, "v6only.example", QTYPE_AAAA),
            &mut pool,
        )
        .expect("AAAA-only reply");
        assert_eq!(u16::from_be_bytes([r_v6_only[6], r_v6_only[7]]), 1);
        let v6_only =
            Ipv6Addr::from(<[u8; 16]>::try_from(&r_v6_only[r_v6_only.len() - 16..]).unwrap());
        assert_eq!(pool.peek_domain_v6(v6_only), Some("v6only.example"));

        // 4. PTR queries resolve both in-addr.arpa (v4) and ip6.arpa (v6).
        let [a, b, c, d] = ip4.octets();
        let ptr4 = format!("{d}.{c}.{b}.{a}.in-addr.arpa");
        let r_ptr4 =
            handle_dns_query(&build_query(0x3456, &ptr4, QTYPE_PTR), &mut pool).expect("PTR4");
        assert_eq!(r_ptr4[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_ptr4[6], r_ptr4[7]]), 1);

        let ptr6 = format_ip6_arpa(ip6);
        let r_ptr6 =
            handle_dns_query(&build_query(0x3457, &ptr6, QTYPE_PTR), &mut pool).expect("PTR6");
        assert_eq!(r_ptr6[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_ptr6[6], r_ptr6[7]]), 1);

        let r_nx = handle_dns_query(
            &build_query(0x4567, "99.99.19.198.in-addr.arpa", QTYPE_PTR),
            &mut pool,
        )
        .expect("NXDOMAIN reply");
        assert_eq!(r_nx[3] & 0x0f, 3);

        // 5. IPv4-only pool disables AAAA answers (NOERROR + ANCOUNT=0) so no unroutable
        //    Fake-IPv6 is handed out on IPv4-only hosts.
        pool.set_ipv6_enabled(false);
        let r_v4_only_aaaa =
            handle_dns_query(&build_query(0x5555, "dual.example", QTYPE_AAAA), &mut pool)
                .expect("IPv4-only AAAA empty reply");
        assert_eq!(r_v4_only_aaaa[3] & 0x0f, 0);
        assert_eq!(
            u16::from_be_bytes([r_v4_only_aaaa[6], r_v4_only_aaaa[7]]),
            0
        );
        assert_eq!(pool.lookup_ipv6("dual.example"), None);

        // 6. Randomized adversarial byte streams never panic.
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
    fn udp_fake_dns_server_responds_round_trip_v4_and_v6() {
        let pool = Arc::new(Mutex::new(FakeDnsPool::with_capacity(64)));
        let server = FakeDnsServer::start_dual_stack(Arc::clone(&pool)).expect("start fake dns");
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

        // If host supports IPv6 loopback, verify UDP AAAA over [::1] as well.
        if let Some(addr6) = server.local_addr6() {
            let client6 = UdpSocket::bind("[::1]:0").unwrap();
            client6
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let q6 = build_query(0xcafe, "ipv6.crates.io", QTYPE_AAAA);
            client6.send_to(&q6, addr6).unwrap();
            let (n6, _) = client6.recv_from(&mut buf).unwrap();
            let ip6 = Ipv6Addr::from(<[u8; 16]>::try_from(&buf[n6 - 16..n6]).unwrap());
            assert!(is_fake_ipv6(ip6));
            assert_eq!(
                pool.lock().unwrap().peek_domain_v6(ip6),
                Some("ipv6.crates.io")
            );
        }
    }
}
