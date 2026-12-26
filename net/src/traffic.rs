//! Lock-free, sanitized data-plane traffic counters shared across Retty's
//! network components (`MixedProxy`, `TransparentBridge`, `ForwardManager`).
//!
//! Design invariants (#40):
//! - Counts only bytes and connections actually handled by Retty's data plane.
//! - Uses explicit [`TrafficSource`] tags so reverse share, transparent bridge,
//!   and port-forwarding counters are never merged or double-counted.
//! - Stores zero URLs, DNS queries, hostnames, IP addresses, or payload bytes;
//!   errors are reduced to a small sanitized [`TrafficErrorKind`] enum.
//! - Never persists metadata to disk and never emits per-packet IPC; UI polls
//!   lightweight [`TrafficSnapshot`] values at low frequency and computes rates
//!   through [`TrafficRateTracker`].

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Origin of a [`TrafficCounters`] instance, preventing cross-source confusion
/// or double-counting between reverse-shared proxy traffic and port forwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrafficSource {
    /// Desktop-side `MixedProxy` serving a host's reverse network share.
    ReverseShare,
    /// Remote-side `TransparentBridge` relaying eBPF-redirected TCP streams.
    TransparentBridge,
    /// One local-to-remote port-forwarding mapping in `ForwardManager`.
    PortForward,
}

/// Sanitized error classification for the most recent data-plane failure.
/// Deliberately omits hostnames, IPs, URLs, and raw OS error strings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum TrafficErrorKind {
    #[default]
    None = 0,
    ConnectionRefused = 1,
    TimedOut = 2,
    HostUnreachable = 3,
    NetworkUnreachable = 4,
    ProtocolError = 5,
    PermissionDenied = 6,
    UpstreamClosed = 7,
    Other = 8,
}

impl TrafficErrorKind {
    pub fn from_io_error(err: &io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::ConnectionRefused => Self::ConnectionRefused,
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Self::TimedOut,
            io::ErrorKind::HostUnreachable | io::ErrorKind::AddrNotAvailable => {
                Self::HostUnreachable
            }
            io::ErrorKind::NetworkUnreachable => Self::NetworkUnreachable,
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => Self::ProtocolError,
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected => Self::UpstreamClosed,
            _ => Self::Other,
        }
    }

    pub fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::None,
            1 => Self::ConnectionRefused,
            2 => Self::TimedOut,
            3 => Self::HostUnreachable,
            4 => Self::NetworkUnreachable,
            5 => Self::ProtocolError,
            6 => Self::PermissionDenied,
            7 => Self::UpstreamClosed,
            _ => Self::Other,
        }
    }

    pub fn as_code(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ConnectionRefused => "connection_refused",
            Self::TimedOut => "timed_out",
            Self::HostUnreachable => "host_unreachable",
            Self::NetworkUnreachable => "network_unreachable",
            Self::ProtocolError => "protocol_error",
            Self::PermissionDenied => "permission_denied",
            Self::UpstreamClosed => "upstream_closed",
            Self::Other => "other",
        }
    }
}

#[repr(align(64))]
#[derive(Debug)]
struct CachePadded<T>(T);

/// Shared lock-free atomic counter bank for one data-plane component.
#[derive(Debug)]
pub struct TrafficCounters {
    source: TrafficSource,
    epoch: Instant,
    tx_bytes: CachePadded<AtomicU64>,
    rx_bytes: CachePadded<AtomicU64>,
    active_conns: AtomicU64,
    total_conns: AtomicU64,
    failed_conns: AtomicU64,
    /// `0` means no activity recorded yet; otherwise `1 + elapsed_ms_since_epoch`.
    last_activity_ms: AtomicU64,
    last_error: AtomicU8,
}

impl TrafficCounters {
    pub fn new(source: TrafficSource) -> Arc<Self> {
        Arc::new(Self {
            source,
            epoch: Instant::now(),
            tx_bytes: CachePadded(AtomicU64::new(0)),
            rx_bytes: CachePadded(AtomicU64::new(0)),
            active_conns: AtomicU64::new(0),
            total_conns: AtomicU64::new(0),
            failed_conns: AtomicU64::new(0),
            last_activity_ms: AtomicU64::new(0),
            last_error: AtomicU8::new(TrafficErrorKind::None as u8),
        })
    }

    pub fn source(&self) -> TrafficSource {
        self.source
    }

    /// Registers an accepted/opened connection and returns an RAII guard that
    /// decrements `active_conns` when the connection finishes.
    pub fn enter_conn(self: &Arc<Self>) -> ActiveConnGuard {
        self.active_conns.fetch_add(1, Ordering::Relaxed);
        self.total_conns.fetch_add(1, Ordering::Relaxed);
        self.touch_activity();
        ActiveConnGuard {
            counters: Arc::clone(self),
        }
    }

    pub fn record_tx(&self, bytes: u64) {
        if bytes > 0 {
            self.tx_bytes.0.fetch_add(bytes, Ordering::Relaxed);
            self.touch_activity();
        }
    }

    pub fn record_rx(&self, bytes: u64) {
        if bytes > 0 {
            self.rx_bytes.0.fetch_add(bytes, Ordering::Relaxed);
            self.touch_activity();
        }
    }

    fn record_bytes_quiet(&self, bytes: u64, is_tx: bool) {
        if is_tx {
            self.tx_bytes.0.fetch_add(bytes, Ordering::Relaxed);
        } else {
            self.rx_bytes.0.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    pub fn record_failure(&self, kind: TrafficErrorKind) {
        self.failed_conns.fetch_add(1, Ordering::Relaxed);
        self.last_error.store(kind as u8, Ordering::Relaxed);
        self.touch_activity();
    }

    pub fn record_io_failure(&self, err: &io::Error) {
        self.record_failure(TrafficErrorKind::from_io_error(err));
    }

    pub fn snapshot(&self) -> TrafficSnapshot {
        let raw_activity = self.last_activity_ms.load(Ordering::Relaxed);
        let idle_for = if raw_activity == 0 {
            None
        } else {
            let now_ms = self.epoch.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let last_ms = raw_activity - 1;
            Some(Duration::from_millis(now_ms.saturating_sub(last_ms)))
        };
        TrafficSnapshot {
            source: self.source,
            tx_bytes: self.tx_bytes.0.load(Ordering::Relaxed),
            rx_bytes: self.rx_bytes.0.load(Ordering::Relaxed),
            active_conns: self.active_conns.load(Ordering::Relaxed),
            total_conns: self.total_conns.load(Ordering::Relaxed),
            failed_conns: self.failed_conns.load(Ordering::Relaxed),
            last_error: TrafficErrorKind::from_u8(self.last_error.load(Ordering::Relaxed)),
            idle_for,
        }
    }

    fn touch_activity(&self) {
        let elapsed_ms = self.epoch.elapsed().as_millis().min((u64::MAX - 1) as u128) as u64;
        self.last_activity_ms
            .store(elapsed_ms.saturating_add(1), Ordering::Relaxed);
    }
}

/// RAII guard tracking one active data-plane connection.
pub struct ActiveConnGuard {
    counters: Arc<TrafficCounters>,
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        let prev = self.counters.active_conns.fetch_sub(1, Ordering::Relaxed);
        debug_assert!(prev > 0);
        self.counters.touch_activity();
    }
}

/// Point-in-time read-only snapshot polled at low frequency by the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrafficSnapshot {
    pub source: TrafficSource,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub active_conns: u64,
    pub total_conns: u64,
    pub failed_conns: u64,
    pub last_error: TrafficErrorKind,
    pub idle_for: Option<Duration>,
}

impl TrafficSnapshot {
    pub fn empty(source: TrafficSource) -> Self {
        Self {
            source,
            tx_bytes: 0,
            rx_bytes: 0,
            active_conns: 0,
            total_conns: 0,
            failed_conns: 0,
            last_error: TrafficErrorKind::None,
            idle_for: None,
        }
    }
}

/// Instantaneous throughput derived from consecutive [`TrafficSnapshot`] samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrafficRates {
    pub tx_bytes_per_sec: u64,
    pub rx_bytes_per_sec: u64,
}

/// Low-frequency rate estimator for UI polling. Rates decay strictly to `0`
/// once active connections close and no new bytes arrive.
#[derive(Clone, Debug, Default)]
pub struct TrafficRateTracker {
    prev: Option<(Instant, u64, u64)>,
    last_rates: TrafficRates,
}

impl TrafficRateTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sample(&mut self, snap: &TrafficSnapshot) -> TrafficRates {
        self.sample_at(snap, Instant::now())
    }

    pub fn sample_at(&mut self, snap: &TrafficSnapshot, now: Instant) -> TrafficRates {
        let Some((prev_at, prev_tx, prev_rx)) = self.prev else {
            self.prev = Some((now, snap.tx_bytes, snap.rx_bytes));
            self.last_rates = TrafficRates::default();
            return self.last_rates;
        };
        let dt = now.saturating_duration_since(prev_at);
        if dt < Duration::from_millis(50) {
            if snap.active_conns == 0 && snap.tx_bytes == prev_tx && snap.rx_bytes == prev_rx {
                self.last_rates = TrafficRates::default();
            }
            return self.last_rates;
        }
        let d_tx = snap.tx_bytes.saturating_sub(prev_tx);
        let d_rx = snap.rx_bytes.saturating_sub(prev_rx);
        self.prev = Some((now, snap.tx_bytes, snap.rx_bytes));

        if d_tx == 0 && d_rx == 0 {
            self.last_rates = TrafficRates::default();
            return self.last_rates;
        }
        let secs = dt.as_secs_f64();
        self.last_rates = TrafficRates {
            tx_bytes_per_sec: (d_tx as f64 / secs).round() as u64,
            rx_bytes_per_sec: (d_rx as f64 / secs).round() as u64,
        };
        self.last_rates
    }

    pub fn reset(&mut self) {
        self.prev = None;
        self.last_rates = TrafficRates::default();
    }
}

/// Copies bytes from `reader` to `writer` while updating `counters` incrementally
/// on every chunk so live throughput reflects in-flight transfers.
pub fn copy_counted<R: Read + ?Sized, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
    counters: Option<&TrafficCounters>,
    is_tx: bool,
) -> io::Result<u64> {
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    let mut chunks = 0u64;
    let mut dirty_activity = false;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => {
                if dirty_activity && let Some(c) = counters {
                    c.touch_activity();
                }
                return Ok(total);
            }
            Ok(n) => {
                if let Err(err) = writer.write_all(&buf[..n]) {
                    if dirty_activity && let Some(c) = counters {
                        c.touch_activity();
                    }
                    return Err(err);
                }
                let added = n as u64;
                total = total.saturating_add(added);
                if let Some(c) = counters {
                    c.record_bytes_quiet(added, is_tx);
                    if chunks == 0 || chunks.is_multiple_of(16) {
                        c.touch_activity();
                        dirty_activity = false;
                    } else {
                        dirty_activity = true;
                    }
                    chunks += 1;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                if dirty_activity && let Some(c) = counters {
                    c.touch_activity();
                }
                return Err(err);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_track_connections_bytes_and_sanitized_errors() {
        let c = TrafficCounters::new(TrafficSource::ReverseShare);
        assert_eq!(c.source(), TrafficSource::ReverseShare);
        let init = c.snapshot();
        assert_eq!(init, TrafficSnapshot::empty(TrafficSource::ReverseShare));
        assert!(init.idle_for.is_none());

        {
            let _g1 = c.enter_conn();
            let _g2 = c.enter_conn();
            c.record_tx(1024);
            c.record_rx(4096);
            c.record_tx(0);
            c.record_rx(0);
            let mid = c.snapshot();
            assert_eq!(mid.active_conns, 2);
            assert_eq!(mid.total_conns, 2);
            assert_eq!(mid.tx_bytes, 1024);
            assert_eq!(mid.rx_bytes, 4096);
            assert!(mid.idle_for.is_some());
        }

        c.record_io_failure(&io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "secret.internal:443 refused",
        ));
        let done = c.snapshot();
        assert_eq!(done.active_conns, 0);
        assert_eq!(done.total_conns, 2);
        assert_eq!(done.failed_conns, 1);
        assert_eq!(done.last_error, TrafficErrorKind::ConnectionRefused);
        assert_eq!(done.last_error.as_code(), "connection_refused");
    }

    #[test]
    fn error_kind_round_trips_every_variant() {
        let cases = [
            (
                io::ErrorKind::ConnectionRefused,
                TrafficErrorKind::ConnectionRefused,
                "connection_refused",
            ),
            (
                io::ErrorKind::TimedOut,
                TrafficErrorKind::TimedOut,
                "timed_out",
            ),
            (
                io::ErrorKind::HostUnreachable,
                TrafficErrorKind::HostUnreachable,
                "host_unreachable",
            ),
            (
                io::ErrorKind::NetworkUnreachable,
                TrafficErrorKind::NetworkUnreachable,
                "network_unreachable",
            ),
            (
                io::ErrorKind::InvalidData,
                TrafficErrorKind::ProtocolError,
                "protocol_error",
            ),
            (
                io::ErrorKind::PermissionDenied,
                TrafficErrorKind::PermissionDenied,
                "permission_denied",
            ),
            (
                io::ErrorKind::UnexpectedEof,
                TrafficErrorKind::UpstreamClosed,
                "upstream_closed",
            ),
            (io::ErrorKind::Other, TrafficErrorKind::Other, "other"),
        ];
        assert_eq!(TrafficErrorKind::from_u8(0), TrafficErrorKind::None);
        assert_eq!(TrafficErrorKind::None.as_code(), "none");
        for (io_kind, expected, code) in cases {
            let parsed = TrafficErrorKind::from_io_error(&io::Error::new(io_kind, "msg"));
            assert_eq!(parsed, expected);
            assert_eq!(TrafficErrorKind::from_u8(parsed as u8), expected);
            assert_eq!(parsed.as_code(), code);
        }
        assert_eq!(TrafficErrorKind::from_u8(255), TrafficErrorKind::Other);
    }

    #[test]
    fn rate_tracker_computes_throughput_and_decays_to_zero_when_idle() {
        let mut tracker = TrafficRateTracker::new();
        let t0 = Instant::now();
        let mut snap = TrafficSnapshot::empty(TrafficSource::ReverseShare);
        snap.active_conns = 1;

        assert_eq!(tracker.sample_at(&snap, t0), TrafficRates::default());

        snap.tx_bytes = 2000;
        snap.rx_bytes = 6000;
        let r1 = tracker.sample_at(&snap, t0 + Duration::from_secs(2));
        assert_eq!(
            r1,
            TrafficRates {
                tx_bytes_per_sec: 1000,
                rx_bytes_per_sec: 3000,
            }
        );

        // Sub-50ms duplicate sample while still active keeps last rate.
        assert_eq!(
            tracker.sample_at(&snap, t0 + Duration::from_millis(2010)),
            r1
        );

        // Once connections drop to 0 and no new bytes arrive, rate falls back to 0.
        snap.active_conns = 0;
        assert_eq!(
            tracker.sample_at(&snap, t0 + Duration::from_millis(2020)),
            TrafficRates::default()
        );
        assert_eq!(
            tracker.sample_at(&snap, t0 + Duration::from_secs(3)),
            TrafficRates::default()
        );

        tracker.reset();
        assert_eq!(
            tracker.sample_at(&snap, t0 + Duration::from_secs(4)),
            TrafficRates::default()
        );
    }

    #[test]
    fn copy_counted_tracks_tx_and_rx_precisely() {
        let c = TrafficCounters::new(TrafficSource::TransparentBridge);
        let mut src_tx = io::Cursor::new(vec![0x41u8; 40_000]);
        let mut dst_tx = Vec::new();
        let n_tx = copy_counted(&mut src_tx, &mut dst_tx, Some(&c), true).unwrap();
        assert_eq!(n_tx, 40_000);

        let mut src_rx = io::Cursor::new(vec![0x42u8; 12_345]);
        let mut dst_rx = Vec::new();
        let n_rx = copy_counted(&mut src_rx, &mut dst_rx, Some(&c), false).unwrap();
        assert_eq!(n_rx, 12_345);

        let snap = c.snapshot();
        assert_eq!(snap.tx_bytes, 40_000);
        assert_eq!(snap.rx_bytes, 12_345);
    }
}
