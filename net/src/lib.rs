//! Link detection, on-demand port forwarding and network sharing for Retty.
//!
//! * [`links`] finds URLs in terminal text ([`links::link_at`],
//!   [`links::links_in`]), recognises links to a loopback service on the
//!   machine that printed them ([`links::classify`]) and rewrites them to the
//!   local end of a forward ([`links::rewrite`]), keeping path, query and
//!   fragment byte-for-byte.
//! * [`forward`] creates a `127.0.0.1` listener per clicked target on demand
//!   ([`ForwardManager::ensure`]) and forwards every accepted connection
//!   through a [`Connector`] — normally [`SshConnector`], i.e. `ssh -W` over
//!   the machine's OpenSSH ControlMaster. Mappings without connections are
//!   reclaimed after an idle lease (default 15 min, checked every 5 s);
//!   pinned mappings are kept.
//! * [`share`] builds the `ssh` arguments and remote environment for the
//!   optional "use my network" feature (reverse dynamic SOCKS forward).
//!
//! Everything is std-only and thread based; no async runtime is required.
//!
//! ```no_run
//! use std::sync::Arc;
//! use retty_net::{links, ForwardManager, SshConnector};
//!
//! let manager = ForwardManager::default();
//! let line = "    http://localhost:8888/lab?token=abc#section";
//! if let Some(link) = links::link_at(line, 10) {
//!     let target = links::classify(&link.url);
//!     if let (Some(host), Some(port)) = (target.connect_host(), target.port()) {
//!         let ssh = Arc::new(SshConnector::new("devbox", "/tmp/retty-cm-devbox"));
//!         let mapping = manager.ensure("devbox", ssh, host, port).unwrap();
//!         let local_url = links::rewrite(&target, mapping.local_port).unwrap();
//!         println!("open {local_url}");
//!     }
//! }
//! ```
#![forbid(unsafe_code)]

pub mod fake_dns;
pub mod forward;
pub mod links;
pub mod proxy;
pub mod relay;
pub mod share;
pub mod traffic;
pub mod transparent;

pub use fake_dns::{FakeDnsPool, FakeDnsServer, is_fake_ip, is_fake_ip_addr, is_fake_ipv6};
pub use forward::{
    Connector, DEFAULT_IDLE_LEASE, DEFAULT_REAP_INTERVAL, ForwardManager, Mapping, RemoteStream,
    SshConnector, StreamControl, TcpConnector,
};
pub use links::{Link, Target};
pub use proxy::{MixedProxy, UpstreamConfig, UpstreamProxy};
pub use share::NetworkShare;
pub use traffic::{
    TrafficCounters, TrafficErrorKind, TrafficRateTracker, TrafficRates, TrafficSnapshot,
    TrafficSource,
};
pub use transparent::{
    OrigDstResolver, SocksTarget, TransparentBridge, is_bypass_ip, is_bypass_ipv4, is_bypass_ipv6,
};

/// Negotiate compression once, when OpenSSH opens the transport. Multiplexed
/// clients inherit that choice, including scp, rsync and socket forwards.
pub fn compression_option() -> &'static str {
    match std::env::var("RETTY_SSH_COMPRESSION").as_deref() {
        Ok("0" | "no" | "off") => "-oCompression=no",
        _ => "-oCompression=yes",
    }
}

/// Wakes a blocking loopback or wildcard [`std::net::TcpListener::accept`] loop
/// during shutdown without requiring non-blocking polling sleeps.
pub(crate) fn wake_tcp_listener(addr: std::net::SocketAddr) {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
    let target = match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), addr.port())
        }
        _ => addr,
    };
    let _ = TcpStream::connect_timeout(&target, std::time::Duration::from_millis(200));
}
