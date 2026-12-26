//! Adaptive, protocol-compatible pacing for complete observation frames.
//!
//! The pure [`AdaptivePacer`] makes scheduling decisions from input ACKs and
//! downstream frame pressure. [`LatestMailbox`] is the other half: a producer
//! never waits for a slow UI, and only self-contained frames are superseded.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

pub(crate) const MIN_INTERVAL: Duration = Duration::from_millis(16);
const MAX_INTERVAL: Duration = Duration::from_millis(250);
const INTERACTIVE_HOLD: Duration = Duration::from_millis(500);
const CHANGE_COOLDOWN: Duration = Duration::from_millis(250);
const SLOW_ACK: Duration = Duration::from_millis(120);
const FAST_ACK: Duration = Duration::from_millis(80);
const SLOW_DELIVERY: Duration = Duration::from_millis(12);
const FAST_DELIVERY: Duration = Duration::from_millis(4);
const SLOW_HANDLING: Duration = Duration::from_millis(20);
const FAST_HANDLING: Duration = Duration::from_millis(8);
const SAMPLE_WINDOW: usize = 120;
const ACK_FRESH: Duration = Duration::from_secs(2);

/// One delivered frame. `coalesced` counts complete stale frames replaced in
/// the mailbox, not terminal bytes or protocol messages dropped by the daemon.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameSample {
    pub at: Duration,
    pub payload_bytes: usize,
    pub handling: Duration,
    pub downstream_wait: Duration,
    pub coalesced: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LatencySummary {
    pub samples: usize,
    pub p50: Option<Duration>,
    pub p95: Option<Duration>,
    pub p99: Option<Duration>,
    pub max: Option<Duration>,
}

/// Bounded recent observations for diagnostics and the #13 sampling hook.
/// Percentiles use nearest rank and never include an idle period as a sample.
#[derive(Debug)]
struct Latencies {
    recent: VecDeque<Duration>,
    total: u64,
}

impl Default for Latencies {
    fn default() -> Self {
        Self {
            recent: VecDeque::with_capacity(SAMPLE_WINDOW),
            total: 0,
        }
    }
}

impl Latencies {
    fn push(&mut self, value: Duration) {
        self.total = self.total.saturating_add(1);
        if self.recent.len() == SAMPLE_WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(value);
    }

    fn summary(&self) -> LatencySummary {
        if self.recent.is_empty() {
            return LatencySummary {
                samples: self.total.min(usize::MAX as u64) as usize,
                ..LatencySummary::default()
            };
        }
        let mut ordered: Vec<_> = self.recent.iter().copied().collect();
        ordered.sort_unstable();
        let percentile = |percent: usize| {
            let rank = (ordered.len() * percent).div_ceil(100);
            ordered[rank.saturating_sub(1).min(ordered.len() - 1)]
        };
        LatencySummary {
            samples: self.total.min(usize::MAX as u64) as usize,
            p50: Some(percentile(50)),
            p95: Some(percentile(95)),
            p99: Some(percentile(99)),
            max: ordered.last().copied(),
        }
    }
}

/// A point-in-time metrics snapshot. `input_to_frame` is the first complete
/// frame delivered after input, an echo proxy rather than proof that the frame
/// contains that key's echo. Exact key-to-echo/paint timing belongs to #13.
#[derive(Clone, Debug, Default)]
pub(crate) struct PacingSnapshot {
    pub interval: Duration,
    pub first_frame: Option<Duration>,
    pub input_ack: LatencySummary,
    pub smoothed_ack: Option<Duration>,
    pub input_to_frame: LatencySummary,
    pub frame_interval: LatencySummary,
    pub frames: u64,
    pub payload_bytes: u64,
    pub coalesced_frames: u64,
    pub peak_coalesced: usize,
    pub downstream_wait: Duration,
    pub peak_downstream_wait: Duration,
    pub handling: Duration,
    pub peak_handling: Duration,
}

impl PacingSnapshot {
    /// The summary is generated only on a copy action. No host, terminal output
    /// or typed input is included. The next frame may contain unrelated output.
    pub(crate) fn summary(&self) -> String {
        let ms = |sample: Option<Duration>| {
            sample.map_or_else(
                || "n/a".to_owned(),
                |d| format!("{:.1}", d.as_secs_f64() * 1000.0),
            )
        };
        format!(
            "interval_ms={} smoothed_ack_ms={} ack_p50_ms={} ack_p95_ms={} next_frame_p50_ms={} frame_interval_p50_ms={} frames={} coalesced={}",
            self.interval.as_millis(),
            ms(self.smoothed_ack),
            ms(self.input_ack.p50),
            ms(self.input_ack.p95),
            ms(self.input_to_frame.p50),
            ms(self.frame_interval.p50),
            self.frames,
            self.coalesced_frames
        )
    }
}

#[derive(Debug)]
pub(crate) struct AdaptivePacer {
    visible: bool,
    interval: Duration,
    last_change: Option<Duration>,
    interactive_until: Option<Duration>,
    waiting_for_frame: Option<Duration>,
    last_frame: Option<Duration>,
    pressured: u8,
    healthy: u8,
    smoothed_ack: Option<Duration>,
    last_ack_at: Option<Duration>,
    ack: Latencies,
    input_to_frame: Latencies,
    frame_interval: Latencies,
    snapshot: PacingSnapshot,
}

impl Default for AdaptivePacer {
    fn default() -> Self {
        Self {
            visible: true,
            interval: MIN_INTERVAL,
            last_change: None,
            interactive_until: None,
            waiting_for_frame: None,
            last_frame: None,
            pressured: 0,
            healthy: 0,
            smoothed_ack: None,
            last_ack_at: None,
            ack: Latencies::default(),
            input_to_frame: Latencies::default(),
            frame_interval: Latencies::default(),
            snapshot: PacingSnapshot {
                interval: MIN_INTERVAL,
                ..PacingSnapshot::default()
            },
        }
    }
}

impl AdaptivePacer {
    /// Keyboard activity bypasses the normal cooldown. This only speeds up a
    /// visible terminal; hidden terminals retain their explicit low rate.
    pub fn input_started(&mut self, at: Duration) -> Option<Duration> {
        if !self.visible {
            return None;
        }
        self.interactive_until = Some(at.saturating_add(INTERACTIVE_HOLD));
        self.waiting_for_frame.get_or_insert(at);
        self.pressured = 0;
        self.healthy = 0;
        self.set_interval(MIN_INTERVAL, at)
    }

    /// ACK RTT includes the real daemon control path, not a TCP connect probe.
    /// A single sample never changes the frame rate by itself.
    pub fn input_acked(&mut self, at: Duration, round_trip: Duration) {
        self.ack.push(round_trip);
        self.last_ack_at = Some(at);
        self.smoothed_ack = Some(match self.smoothed_ack {
            None => round_trip,
            Some(previous) => previous.mul_f64(0.875) + round_trip.mul_f64(0.125),
        });
    }

    pub fn set_visible(&mut self, visible: bool, at: Duration) -> Option<Duration> {
        self.visible = visible;
        self.pressured = 0;
        self.healthy = 0;
        self.interactive_until = visible.then(|| at.saturating_add(INTERACTIVE_HOLD));
        self.waiting_for_frame = None;
        self.last_frame = None;
        self.set_interval(
            if visible {
                MIN_INTERVAL
            } else {
                super::BACKGROUND_INTERVAL
            },
            at,
        )
    }

    /// Returns a new daemon interval only when hysteresis and cooldown permit
    /// a change. Complete frames keep flowing even when the UI is congested.
    pub fn frame_delivered(&mut self, sample: FrameSample) -> Option<Duration> {
        self.snapshot.frames = self.snapshot.frames.saturating_add(1);
        self.snapshot.payload_bytes = self
            .snapshot
            .payload_bytes
            .saturating_add(sample.payload_bytes.min(u64::MAX as usize) as u64);
        self.snapshot.coalesced_frames = self
            .snapshot
            .coalesced_frames
            .saturating_add(sample.coalesced.min(u64::MAX as usize) as u64);
        self.snapshot.peak_coalesced = self.snapshot.peak_coalesced.max(sample.coalesced);
        self.snapshot.downstream_wait = self
            .snapshot
            .downstream_wait
            .saturating_add(sample.downstream_wait);
        self.snapshot.peak_downstream_wait = self
            .snapshot
            .peak_downstream_wait
            .max(sample.downstream_wait);
        self.snapshot.handling = self.snapshot.handling.saturating_add(sample.handling);
        self.snapshot.peak_handling = self.snapshot.peak_handling.max(sample.handling);
        self.snapshot.first_frame.get_or_insert(sample.at);
        if let Some(previous) = self.last_frame.replace(sample.at)
            && self.visible
        {
            self.frame_interval.push(sample.at.saturating_sub(previous));
        }
        if let Some(input) = self.waiting_for_frame.take() {
            self.input_to_frame.push(sample.at.saturating_sub(input));
        }

        if !self.visible
            || self
                .interactive_until
                .is_some_and(|until| sample.at < until)
        {
            return None;
        }
        let ack = if self.ack.total >= 3
            && self
                .last_ack_at
                .is_some_and(|at| sample.at.saturating_sub(at) <= ACK_FRESH)
        {
            self.smoothed_ack
        } else {
            None
        };
        let pressured = sample.coalesced > 0
            || sample.downstream_wait >= SLOW_DELIVERY
            || sample.handling >= SLOW_HANDLING
            || ack.is_some_and(|rtt| rtt >= SLOW_ACK);
        let healthy = sample.coalesced == 0
            && sample.downstream_wait <= FAST_DELIVERY
            && sample.handling <= FAST_HANDLING
            && ack.is_none_or(|rtt| rtt <= FAST_ACK);
        if pressured {
            self.pressured = self.pressured.saturating_add(1);
            self.healthy = 0;
        } else if healthy {
            self.healthy = self.healthy.saturating_add(1);
            self.pressured = 0;
        } else {
            // Neutral samples form the hysteresis band instead of contributing
            // to alternating enter/exit counters.
            self.pressured = 0;
            self.healthy = 0;
        }
        let cooled = self
            .last_change
            .is_none_or(|changed| sample.at.saturating_sub(changed) >= CHANGE_COOLDOWN);
        if !cooled {
            return None;
        }
        if self.pressured >= 3 && self.interval < MAX_INTERVAL {
            self.pressured = 0;
            return self.set_interval(
                (self.interval + self.interval / 2).min(MAX_INTERVAL),
                sample.at,
            );
        }
        if self.healthy >= 6 && self.interval > MIN_INTERVAL {
            self.healthy = 0;
            return self.set_interval((self.interval * 3 / 4).max(MIN_INTERVAL), sample.at);
        }
        None
    }

    pub fn snapshot(&mut self) -> PacingSnapshot {
        self.snapshot.interval = self.interval;
        self.snapshot.smoothed_ack = self.smoothed_ack;
        self.snapshot.input_ack = self.ack.summary();
        self.snapshot.input_to_frame = self.input_to_frame.summary();
        self.snapshot.frame_interval = self.frame_interval.summary();
        self.snapshot.clone()
    }

    fn set_interval(&mut self, interval: Duration, at: Duration) -> Option<Duration> {
        let interval = interval.clamp(MIN_INTERVAL, super::BACKGROUND_INTERVAL);
        if interval == self.interval {
            return None;
        }
        self.interval = interval;
        self.last_change = Some(at);
        Some(interval)
    }
}

/// Bounded mailbox bridging the daemon attach reader straight to the UI poll loop.
/// Full snapshots supersede queued stale frames with zero wait; incremental diffs
/// are delivered in order and apply gentle backpressure (`cap = 2`) so no diff is
/// ever dropped mid-stream.
#[derive(Debug)]
pub(crate) struct FrameMailbox<T, E> {
    state: Mutex<FrameMailboxState<T, E>>,
    space: Condvar,
}

#[derive(Debug)]
struct FrameMailboxState<T, E> {
    queue: VecDeque<T>,
    superseded: usize,
    ended: Option<E>,
    closed: bool,
}

impl<T, E> Default for FrameMailbox<T, E> {
    fn default() -> Self {
        Self {
            state: Mutex::new(FrameMailboxState {
                queue: VecDeque::with_capacity(2),
                superseded: 0,
                ended: None,
                closed: false,
            }),
            space: Condvar::new(),
        }
    }
}

impl<T, E> FrameMailbox<T, E> {
    pub fn offer(&self, value: T, incremental: bool) -> (bool, Duration) {
        let Ok(mut state) = self.state.lock() else {
            return (false, Duration::ZERO);
        };
        if state.closed {
            return (false, Duration::ZERO);
        }
        if !incremental {
            if !state.queue.is_empty() {
                state.superseded = state.superseded.saturating_add(state.queue.len());
                state.queue.clear();
            }
            state.queue.push_back(value);
            self.space.notify_all();
            return (true, Duration::ZERO);
        }
        let started = std::time::Instant::now();
        while !state.closed && state.queue.len() >= 2 {
            let Ok(next) = self.space.wait(state) else {
                return (false, started.elapsed());
            };
            state = next;
        }
        if state.closed {
            return (false, started.elapsed());
        }
        state.queue.push_back(value);
        (true, started.elapsed())
    }

    pub fn try_drain(&self, out: &mut Vec<T>) -> (usize, Option<E>) {
        let Ok(mut state) = self.state.lock() else {
            return (0, None);
        };
        let had = !state.queue.is_empty();
        out.extend(state.queue.drain(..));
        let superseded = std::mem::take(&mut state.superseded);
        let ended = if state.queue.is_empty() {
            state.ended.take()
        } else {
            None
        };
        if had {
            self.space.notify_all();
        }
        (superseded, ended)
    }

    pub fn close_with(&self, ended: Option<E>) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            if let Some(status) = ended {
                state.ended = Some(status);
            }
            self.space.notify_all();
        }
    }
}

/// A one-slot rendezvous for values that are safe to replace wholesale.
/// Closing preserves the last value, which is essential for terminal exit
/// frames. There is no unbounded producer queue and no producer-side wait.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct LatestMailbox<T> {
    state: Mutex<MailboxState<T>>,
    ready: Condvar,
}

#[cfg(test)]
#[derive(Debug)]
struct MailboxState<T> {
    value: Option<T>,
    superseded: usize,
    closed: bool,
}

#[cfg(test)]
impl<T> Default for LatestMailbox<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(MailboxState {
                value: None,
                superseded: 0,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }
}

#[cfg(test)]
impl<T> LatestMailbox<T> {
    /// Returns false after close. The count returned to the consumer includes
    /// every replacement since the previously delivered value.
    pub fn offer(&self, value: T) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.closed {
            return false;
        }
        if state.value.replace(value).is_some() {
            state.superseded = state.superseded.saturating_add(1);
        }
        self.ready.notify_one();
        true
    }

    /// Waits for a value, or returns `None` once closed and drained.
    pub fn recv(&self) -> Option<(T, usize)> {
        let mut state = self.state.lock().ok()?;
        loop {
            if let Some(value) = state.value.take() {
                let superseded = std::mem::take(&mut state.superseded);
                return Some((value, superseded));
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).ok()?;
        }
    }

    pub fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            self.ready.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(at: u64, rtt_pressure: bool) -> FrameSample {
        FrameSample {
            at: Duration::from_millis(at),
            payload_bytes: 100,
            downstream_wait: if rtt_pressure {
                SLOW_DELIVERY
            } else {
                Duration::ZERO
            },
            coalesced: usize::from(rtt_pressure),
            ..FrameSample::default()
        }
    }

    #[test]
    fn latency_spike_alone_does_not_slow_frames() {
        let mut pacer = AdaptivePacer::default();
        pacer.input_acked(Duration::ZERO, Duration::from_secs(2));
        for index in 0..3 {
            assert_eq!(pacer.frame_delivered(frame(index * 100, false)), None);
        }
        assert_eq!(pacer.snapshot().interval, MIN_INTERVAL);
        assert_eq!(pacer.snapshot().input_ack.samples, 1);
    }

    #[test]
    fn congestion_is_bounded_and_needs_sustained_pressure() {
        let mut pacer = AdaptivePacer::default();
        for (index, expected) in [(1, None), (2, None), (3, Some(24))] {
            let changed = pacer.frame_delivered(frame(index * 20, true));
            assert_eq!(
                changed.map(|d| d.as_millis()),
                expected.map(|v: u64| v.into())
            );
        }
        assert_eq!(pacer.frame_delivered(frame(500, true)), None);
        for index in 0..200 {
            pacer.frame_delivered(frame(800 + index * 300, true));
        }
        assert_eq!(pacer.snapshot().interval, MAX_INTERVAL);
    }

    #[test]
    fn neutral_band_prevents_flapping_and_health_recovers_gradually() {
        let mut pacer = AdaptivePacer::default();
        for index in 0..3 {
            pacer.frame_delivered(frame(index * 100, true));
        }
        assert_eq!(pacer.snapshot().interval, Duration::from_millis(24));
        // Neither side may accumulate decisions inside the hysteresis band.
        for index in 0..20 {
            let mut sample = frame(500 + index * 300, false);
            sample.downstream_wait = Duration::from_millis(7);
            assert_eq!(pacer.frame_delivered(sample), None);
        }
        assert_eq!(pacer.snapshot().interval, Duration::from_millis(24));
        let mut recovered = None;
        for index in 0..20 {
            if let Some(interval) = pacer.frame_delivered(frame(7_000 + index * 300, false)) {
                recovered = Some(interval);
                break;
            }
        }
        assert_eq!(recovered, Some(Duration::from_millis(18)));
    }

    #[test]
    fn network_changes_do_not_oscillate_and_low_latency_recovers() {
        let mut pacer = AdaptivePacer::default();
        let mut at = 0;
        for _ in 0..12 {
            pacer.input_acked(Duration::from_millis(at), Duration::from_millis(160));
            pacer.frame_delivered(frame(at, false));
            at += 300;
        }
        assert!(pacer.snapshot().interval > MIN_INTERVAL);
        // The 80..120 ms band deliberately holds the previous decision.
        for _ in 0..30 {
            pacer.input_acked(Duration::from_millis(at), Duration::from_millis(100));
            let mut sample = frame(at, false);
            sample.downstream_wait = Duration::from_millis(7);
            pacer.frame_delivered(sample);
            at += 300;
        }
        let held = pacer.snapshot().interval;
        for _ in 0..20 {
            pacer.input_acked(Duration::from_millis(at), Duration::from_millis(100));
            let mut sample = frame(at, false);
            sample.downstream_wait = Duration::from_millis(7);
            assert_eq!(pacer.frame_delivered(sample), None);
            at += 300;
        }
        assert_eq!(pacer.snapshot().interval, held);
        for _ in 0..100 {
            pacer.input_acked(Duration::from_millis(at), Duration::from_millis(30));
            pacer.frame_delivered(frame(at, false));
            at += 300;
        }
        assert_eq!(pacer.snapshot().interval, MIN_INTERVAL);
    }

    #[test]
    fn stale_ack_does_not_prevent_healthy_frame_recovery() {
        let mut pacer = AdaptivePacer::default();
        for index in 0..12 {
            pacer.input_acked(
                Duration::from_millis(index * 100),
                Duration::from_millis(500),
            );
            pacer.frame_delivered(frame(index * 100, false));
        }
        assert!(pacer.snapshot().interval > MIN_INTERVAL);
        for index in 0..100 {
            pacer.frame_delivered(frame(3_000 + index * 300, false));
        }
        assert_eq!(pacer.snapshot().interval, MIN_INTERVAL);
    }

    #[test]
    fn input_and_visibility_restore_refresh_without_cooldown() {
        let mut pacer = AdaptivePacer::default();
        for index in 0..3 {
            pacer.frame_delivered(frame(index * 100, true));
        }
        assert!(pacer.snapshot().interval > MIN_INTERVAL);
        assert_eq!(
            pacer.input_started(Duration::from_millis(250)),
            Some(MIN_INTERVAL)
        );
        for index in 0..20 {
            assert_eq!(
                pacer.frame_delivered(frame(300 + index * 10, true)),
                None,
                "interactive hold must avoid immediate re-throttling"
            );
        }
        assert_eq!(
            pacer.set_visible(false, Duration::from_millis(600)),
            Some(super::super::BACKGROUND_INTERVAL)
        );
        assert_eq!(pacer.input_started(Duration::from_millis(601)), None);
        assert_eq!(
            pacer.set_visible(true, Duration::from_millis(602)),
            Some(MIN_INTERVAL)
        );
    }

    #[test]
    fn visibility_changes_do_not_mix_frame_interval_populations() {
        let mut pacer = AdaptivePacer::default();
        pacer.frame_delivered(frame(0, false));
        pacer.set_visible(false, Duration::from_millis(10));
        pacer.frame_delivered(frame(1_000, false));
        assert_eq!(pacer.snapshot().frame_interval.samples, 0);
        pacer.set_visible(true, Duration::from_millis(1_010));
        pacer.frame_delivered(frame(1_020, false));
        assert_eq!(pacer.snapshot().frame_interval.samples, 0);
        pacer.frame_delivered(frame(1_040, false));
        assert_eq!(
            pacer.snapshot().frame_interval.p50,
            Some(Duration::from_millis(20))
        );
    }

    #[test]
    fn mailbox_replaces_stale_values_but_drains_the_final_one() {
        let mailbox = LatestMailbox::default();
        assert!(mailbox.offer(1));
        assert!(mailbox.offer(2));
        assert!(mailbox.offer(3));
        assert_eq!(mailbox.recv(), Some((3, 2)));
        assert!(mailbox.offer(4));
        mailbox.close();
        assert!(!mailbox.offer(5));
        assert_eq!(mailbox.recv(), Some((4, 0)));
        assert_eq!(mailbox.recv(), None);
    }

    #[test]
    fn summaries_separate_first_frame_echo_and_stable_refresh() {
        let mut pacer = AdaptivePacer::default();
        pacer.input_started(Duration::from_millis(10));
        pacer.input_acked(Duration::from_millis(10), Duration::from_millis(30));
        pacer.frame_delivered(FrameSample {
            at: Duration::from_millis(60),
            payload_bytes: 500,
            ..FrameSample::default()
        });
        pacer.frame_delivered(frame(100, false));
        let snapshot = pacer.snapshot();
        assert_eq!(snapshot.first_frame, Some(Duration::from_millis(60)));
        assert_eq!(snapshot.input_to_frame.p50, Some(Duration::from_millis(50)));
        assert_eq!(snapshot.frame_interval.p50, Some(Duration::from_millis(40)));
        assert_eq!(snapshot.input_ack.p99, Some(Duration::from_millis(30)));
        assert_eq!(snapshot.payload_bytes, 600);
        assert_eq!(snapshot.frames, 2);
    }

    #[test]
    fn frame_mailbox_preserves_incrementals_supersedes_full_and_unblocks_close() {
        use std::sync::Arc;
        let mailbox = Arc::new(FrameMailbox::<u32, &'static str>::default());
        assert!(mailbox.offer(1, true).0);
        assert!(mailbox.offer(2, true).0);
        // Third incremental blocks until drained.
        let producer = Arc::clone(&mailbox);
        let handle = std::thread::spawn(move || producer.offer(3, true).0);
        std::thread::sleep(Duration::from_millis(15));
        let mut out = Vec::new();
        assert_eq!(mailbox.try_drain(&mut out), (0, None));
        assert_eq!(out, vec![1, 2]);
        assert!(handle.join().unwrap());
        out.clear();
        assert_eq!(mailbox.try_drain(&mut out), (0, None));
        assert_eq!(out, vec![3]);

        // Full snapshot supersedes queued incremental frames.
        assert!(mailbox.offer(10, true).0);
        assert!(mailbox.offer(11, true).0);
        assert!(mailbox.offer(20, false).0);
        out.clear();
        assert_eq!(mailbox.try_drain(&mut out), (2, None));
        assert_eq!(out, vec![20]);

        // close_with unblocks a waiting incremental producer immediately.
        assert!(mailbox.offer(30, true).0);
        assert!(mailbox.offer(31, true).0);
        let producer2 = Arc::clone(&mailbox);
        let handle2 = std::thread::spawn(move || producer2.offer(32, true).0);
        std::thread::sleep(Duration::from_millis(15));
        mailbox.close_with(Some("eof"));
        assert!(!handle2.join().unwrap());
        out.clear();
        assert_eq!(mailbox.try_drain(&mut out), (0, Some("eof")));
        assert_eq!(out, vec![30, 31]);
    }

    #[test]
    fn percentile_window_is_bounded_and_uses_nearest_rank() {
        let mut values = Latencies::default();
        for value in 1..=200 {
            values.push(Duration::from_millis(value));
        }
        let summary = values.summary();
        assert_eq!(summary.samples, 200);
        assert_eq!(summary.p50, Some(Duration::from_millis(140)));
        assert_eq!(summary.p95, Some(Duration::from_millis(194)));
        assert_eq!(summary.p99, Some(Duration::from_millis(199)));
        assert_eq!(summary.max, Some(Duration::from_millis(200)));
    }
}
