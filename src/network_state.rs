//! Cross-platform per-terminal network sharing state, helper deployment status,
//! and low-frequency UI traffic sampling (#39, #35, #40).
//!
//! Keeps pure state resolution and version comparison independent of Unix-only
//! daemon/SSH code so Linux, macOS, and Windows compile cleanly with one model.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use retty_net::{TrafficRateTracker, TrafficRates, TrafficSnapshot, TrafficSource};

/// The 8 standard proxy environment variables injected in Env mode and stripped
/// in Linux cgroup v2 eBPF mode (#39).
pub const STANDARD_PROXY_ENV_VARS: [(&str, &str); 8] = [
    ("HTTP_PROXY", "http://127.0.0.1:<port>"),
    ("http_proxy", "http://127.0.0.1:<port>"),
    ("HTTPS_PROXY", "http://127.0.0.1:<port>"),
    ("https_proxy", "http://127.0.0.1:<port>"),
    ("ALL_PROXY", "socks5h://127.0.0.1:<port>"),
    ("all_proxy", "socks5h://127.0.0.1:<port>"),
    ("NO_PROXY", "localhost,127.0.0.1,::1"),
    ("no_proxy", "localhost,127.0.0.1,::1"),
];

/// Network sharing mode requested at the moment a terminal was spawned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub enum TerminalNetRequested {
    #[default]
    Off,
    EnvOnly,
    Auto,
    Tun,
}

/// Actual network driver applied when a terminal was spawned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalNetDriver {
    None,
    Env,
    Ebpf,
    #[default]
    Unknown,
}

/// Effective live health of one terminal's network sharing binding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalNetHealth {
    NotShared,
    Working,
    Degraded,
    StaleUpstream,
    #[default]
    Unknown,
}

/// Active address-family coverage for one terminal's shared network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalNetCapability {
    #[default]
    None,
    Ipv4Only,
    DualStack,
}

/// Raw spawn-time network metadata captured for one terminal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalNetworkInfo {
    pub requested: TerminalNetRequested,
    pub actual_driver: TerminalNetDriver,
    pub health: TerminalNetHealth,
    pub capability: TerminalNetCapability,
    pub reason: Option<String>,
    pub upstream_port: Option<u16>,
    pub upstream_generation: u64,
    pub cgroup_id: Option<u64>,
}

#[cfg(unix)]
impl From<&retty_daemon::SessionNetworkInfo> for TerminalNetworkInfo {
    fn from(info: &retty_daemon::SessionNetworkInfo) -> Self {
        use retty_daemon::{
            ActualNetDriver, RequestedNetMode, SessionNetCapability, SessionNetHealth,
        };
        Self {
            requested: match info.requested {
                RequestedNetMode::Off => TerminalNetRequested::Off,
                RequestedNetMode::EnvOnly => TerminalNetRequested::EnvOnly,
                RequestedNetMode::Auto => TerminalNetRequested::Auto,
                RequestedNetMode::Tun => TerminalNetRequested::Tun,
            },
            actual_driver: match info.actual_driver {
                ActualNetDriver::None => TerminalNetDriver::None,
                ActualNetDriver::Env => TerminalNetDriver::Env,
                ActualNetDriver::Ebpf => TerminalNetDriver::Ebpf,
                ActualNetDriver::Unknown => TerminalNetDriver::Unknown,
            },
            health: match info.health {
                SessionNetHealth::NotShared => TerminalNetHealth::NotShared,
                SessionNetHealth::Working => TerminalNetHealth::Working,
                SessionNetHealth::Degraded => TerminalNetHealth::Degraded,
                SessionNetHealth::StaleUpstream => TerminalNetHealth::StaleUpstream,
                SessionNetHealth::Unknown => TerminalNetHealth::Unknown,
            },
            capability: match info.capability {
                SessionNetCapability::None => TerminalNetCapability::None,
                SessionNetCapability::Ipv4Only => TerminalNetCapability::Ipv4Only,
                SessionNetCapability::DualStack => TerminalNetCapability::DualStack,
            },
            reason: info.reason.clone(),
            upstream_port: info.upstream_port,
            upstream_generation: info.upstream_generation,
            cgroup_id: info.cgroup_id,
        }
    }
}

/// Compact visual classification used by the Pane floating pill (#40) and tabs (#39).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetBadgeKind {
    EbpfWorking,
    EnvWorking,
    NotShared,
    EnvDegraded,
    StaleUpstream,
    Unknown,
}

/// Why a terminal's spawn-time proxy binding became stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleReason {
    TunnelClosed,
    UpstreamChanged,
    HelperRestarted,
}

/// Resolved effective state of a single terminal after combining its spawn-time
/// binding with the host's live reverse-share port/generation and helper lifecycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTerminalNetwork {
    pub requested: TerminalNetRequested,
    pub actual_driver: TerminalNetDriver,
    pub health: TerminalNetHealth,
    pub capability: TerminalNetCapability,
    pub reason: Option<String>,
    pub stale_reason: Option<StaleReason>,
    pub upstream_port: Option<u16>,
    pub upstream_generation: u64,
    pub cgroup_id: Option<u64>,
    pub is_local: bool,
}

impl ResolvedTerminalNetwork {
    pub fn local() -> Self {
        Self {
            requested: TerminalNetRequested::Off,
            actual_driver: TerminalNetDriver::None,
            health: TerminalNetHealth::NotShared,
            capability: TerminalNetCapability::None,
            reason: None,
            stale_reason: None,
            upstream_port: None,
            upstream_generation: 0,
            cgroup_id: None,
            is_local: true,
        }
    }

    pub fn unknown() -> Self {
        Self {
            requested: TerminalNetRequested::Off,
            actual_driver: TerminalNetDriver::Unknown,
            health: TerminalNetHealth::Unknown,
            capability: TerminalNetCapability::None,
            reason: None,
            stale_reason: None,
            upstream_port: None,
            upstream_generation: 0,
            cgroup_id: None,
            is_local: false,
        }
    }

    pub fn badge_kind(&self) -> NetBadgeKind {
        match (self.actual_driver, self.health) {
            (_, TerminalNetHealth::StaleUpstream) => NetBadgeKind::StaleUpstream,
            (TerminalNetDriver::Ebpf, TerminalNetHealth::Working) => NetBadgeKind::EbpfWorking,
            (TerminalNetDriver::Env, TerminalNetHealth::Working) => NetBadgeKind::EnvWorking,
            (TerminalNetDriver::None, TerminalNetHealth::NotShared) => NetBadgeKind::NotShared,
            (
                TerminalNetDriver::Env | TerminalNetDriver::None | TerminalNetDriver::Ebpf,
                TerminalNetHealth::Degraded,
            ) => NetBadgeKind::EnvDegraded,
            _ => NetBadgeKind::Unknown,
        }
    }

    /// Whether background tabs should show an anomaly indicator for this terminal (#39/#40).
    pub fn has_background_anomaly(&self) -> bool {
        !self.is_local
            && matches!(
                self.health,
                TerminalNetHealth::StaleUpstream | TerminalNetHealth::Degraded
            )
    }
}

/// Combines one terminal's immutable spawn-time [`TerminalNetworkInfo`] with the host's
/// live upstream port/generation and helper restart generation (#39).
pub fn resolve_terminal_network(
    raw: Option<&TerminalNetworkInfo>,
    is_local: bool,
    live_shared_port: Option<u16>,
    live_share_generation: u64,
    helper_restart_generation: u64,
    session_helper_generation: u64,
) -> ResolvedTerminalNetwork {
    if is_local {
        return ResolvedTerminalNetwork::local();
    }
    let Some(info) = raw else {
        return ResolvedTerminalNetwork::unknown();
    };
    let mut resolved = ResolvedTerminalNetwork {
        requested: info.requested,
        actual_driver: info.actual_driver,
        health: info.health,
        capability: info.capability,
        reason: info.reason.clone(),
        stale_reason: None,
        upstream_port: info.upstream_port,
        upstream_generation: info.upstream_generation,
        cgroup_id: info.cgroup_id,
        is_local: false,
    };

    // Never classify a terminal that was never shared as stale upstream.
    if resolved.actual_driver == TerminalNetDriver::None
        && resolved.health == TerminalNetHealth::NotShared
    {
        return resolved;
    }

    // eBPF attach failure recorded at spawn stays Degraded (never promoted to Working).
    if resolved.actual_driver == TerminalNetDriver::None
        && resolved.health == TerminalNetHealth::Degraded
    {
        return resolved;
    }

    if matches!(
        resolved.actual_driver,
        TerminalNetDriver::Env | TerminalNetDriver::Ebpf
    ) {
        let port_missing = live_shared_port.is_none();
        let port_changed = match (resolved.upstream_port, live_shared_port) {
            (Some(bound), Some(live)) => bound != live,
            _ => false,
        };
        let generation_changed = resolved.upstream_generation > 0
            && live_share_generation > 0
            && resolved.upstream_generation != live_share_generation;

        if port_missing || port_changed || generation_changed {
            resolved.health = TerminalNetHealth::StaleUpstream;
            resolved.stale_reason = Some(if port_missing {
                StaleReason::TunnelClosed
            } else {
                StaleReason::UpstreamChanged
            });
            resolved.reason = Some(if port_missing {
                "Shared network reverse tunnel is closed; proxy binding is stale".into()
            } else {
                "Shared network upstream changed after this terminal started; open a new terminal"
                    .into()
            });
            return resolved;
        }

        if resolved.actual_driver == TerminalNetDriver::Ebpf
            && helper_restart_generation > session_helper_generation
        {
            resolved.health = TerminalNetHealth::StaleUpstream;
            resolved.stale_reason = Some(StaleReason::HelperRestarted);
            resolved.reason = Some(
                "retty-net-helper was restarted or updated; open a new terminal for eBPF".into(),
            );
            return resolved;
        }
    }

    resolved
}

/// Summary of every terminal belonging to a host, shown in Connections & Ports (#39).
#[derive(Clone, Debug, Default)]
pub struct HostNetworkSummary {
    pub ebpf_working: usize,
    pub env_working: usize,
    pub env_degraded: usize,
    pub not_shared: usize,
    pub stale_upstream: usize,
    pub unknown: usize,
    pub items: Vec<TerminalNetEntry>,
}

#[derive(Clone, Debug)]
pub struct TerminalNetEntry {
    pub id: usize,
    pub page_name: String,
    pub title: String,
    pub detail: String,
    pub resolved: ResolvedTerminalNetwork,
}

impl HostNetworkSummary {
    pub fn push(&mut self, entry: TerminalNetEntry) {
        match entry.resolved.badge_kind() {
            NetBadgeKind::EbpfWorking => self.ebpf_working += 1,
            NetBadgeKind::EnvWorking => self.env_working += 1,
            NetBadgeKind::EnvDegraded => self.env_degraded += 1,
            NetBadgeKind::NotShared => self.not_shared += 1,
            NetBadgeKind::StaleUpstream => self.stale_upstream += 1,
            NetBadgeKind::Unknown => self.unknown += 1,
        }
        self.items.push(entry);
    }

    pub fn total(&self) -> usize {
        self.items.len()
    }
}

/// Cached spawn-time network metadata for a local terminal ID so plain-SSH and
/// temporarily disconnected/dormant tabs keep their original driver and binding.
#[derive(Clone, Debug)]
pub struct CachedTerminalNet {
    pub info: TerminalNetworkInfo,
    pub helper_generation: u64,
}

/// Recorded when the user toggles sharing or switches Auto/Env on a machine (#39).
#[derive(Clone, Debug)]
pub struct ModeChangeNotice {
    pub share_enabled: bool,
    pub mode: crate::core::network_mode::NetworkShareMode,
}

/// Version relationship between a remote running helper and this desktop's expected build (#35).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub enum HelperVersionRelation {
    Match,
    Outdated,
    NewerIncompatible,
}

/// Parses `MAJOR.MINOR.PATCH` prefix from a version string (ignoring `-pre` / `+build`).
#[cfg_attr(not(unix), allow(dead_code))]
pub fn parse_semver_triple(version: &str) -> Option<(u64, u64, u64)> {
    let core = version.split(['+', '-']).next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// Compares a remote helper's `(version, build)` against this desktop's expected build (#35).
///
/// - Exact build fingerprint match -> [`HelperVersionRelation::Match`]
/// - Older semver OR same semver with different build -> [`HelperVersionRelation::Outdated`]
///   (direct upgrade, never stepping through intermediate releases!)
/// - Strictly newer semver with mismatched build -> [`HelperVersionRelation::NewerIncompatible`]
///   (never auto-downgrade; prompt user to update desktop!)
#[cfg_attr(not(unix), allow(dead_code))]
pub fn compare_helper_builds(
    running_version: Option<&str>,
    running_build: Option<&str>,
    expected_version: &str,
    expected_build: &str,
) -> HelperVersionRelation {
    if running_build == Some(expected_build) {
        return HelperVersionRelation::Match;
    }
    let remote_ver = running_version
        .or_else(|| running_build.and_then(|b| b.split('+').next()))
        .and_then(parse_semver_triple);
    let local_ver = parse_semver_triple(expected_version);
    if let (Some(remote), Some(local)) = (remote_ver, local_ver)
        && remote > local
    {
        return HelperVersionRelation::NewerIncompatible;
    }
    HelperVersionRelation::Outdated
}

/// UI-visible lifecycle of `retty-net-helper` for one hosted Linux machine (#35).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub enum HelperDeployStatus {
    #[default]
    Idle,
    UnsupportedPlatform,
    Probing,
    Missing,
    Outdated {
        running: Option<String>,
    },
    NewerIncompatible {
        running: String,
    },
    Staging,
    AwaitingSudo {
        terminal_id: usize,
        staged_path: PathBuf,
    },
    Verifying,
    Healthy {
        ipv6_ready: bool,
        build: String,
    },
    Failed {
        reason: String,
    },
}

/// Per-host helper deployment state fenced by monotonic `operation_id` and
/// `connection_revision` (#35).
#[derive(Clone, Debug, Default)]
#[cfg_attr(not(unix), allow(dead_code))]
pub struct HelperHostState {
    pub operation_id: u64,
    pub connection_revision: u64,
    pub status: HelperDeployStatus,
    pub helper_restart_generation: u64,
    pub was_installed_before_install: bool,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl HelperHostState {
    pub fn next_operation(&mut self, connection_revision: u64) -> u64 {
        self.operation_id = self.operation_id.wrapping_add(1).max(1);
        self.connection_revision = connection_revision;
        self.operation_id
    }

    pub fn invalidate(&mut self) {
        self.operation_id = self.operation_id.wrapping_add(1).max(1);
        self.status = HelperDeployStatus::Idle;
    }
}

/// Low-frequency host traffic rate sampler polled at ~1 Hz when the drawer is open (#40).
#[derive(Clone, Debug)]
pub struct HostTrafficSampler {
    pub snapshot: TrafficSnapshot,
    pub rates: TrafficRates,
    pub tracker: TrafficRateTracker,
    pub last_sampled: Option<Instant>,
}

impl Default for HostTrafficSampler {
    fn default() -> Self {
        Self {
            snapshot: TrafficSnapshot::empty(TrafficSource::ReverseShare),
            rates: TrafficRates::default(),
            tracker: TrafficRateTracker::new(),
            last_sampled: None,
        }
    }
}

impl HostTrafficSampler {
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn update(&mut self, snap: TrafficSnapshot, now: Instant) {
        if self
            .last_sampled
            .is_some_and(|prev| now.saturating_duration_since(prev) < Duration::from_millis(250))
        {
            return;
        }
        self.rates = self.tracker.sample_at(&snap, now);
        self.snapshot = snap;
        self.last_sampled = Some(now);
    }

    pub fn clear(&mut self) {
        self.snapshot = TrafficSnapshot::empty(TrafficSource::ReverseShare);
        self.rates = TrafficRates::default();
        self.tracker.reset();
        self.last_sampled = None;
    }
}

/// Aggregated desktop-side network UI state stored as one field inside `AppState`.
#[derive(Default)]
pub struct AppNetworkState {
    pub session_meta: HashMap<usize, CachedTerminalNet>,
    pub mode_change_notice: HashMap<String, ModeChangeNotice>,
    pub helper: HashMap<String, HelperHostState>,
    pub traffic: HashMap<String, HostTrafficSampler>,
    pub env_vars_expanded: bool,
    pub terminals_expanded: HashSet<String>,
    pub forward_form_open: bool,
    pub forward_remote: rune::TextEdit,
    pub forward_local: rune::TextEdit,
    pub forward_error: Option<String>,
}

impl AppNetworkState {
    pub fn remove_terminal(&mut self, id: usize) {
        self.session_meta.remove(&id);
    }

    pub fn invalidate_host(&mut self, host: &str) {
        if let Some(entry) = self.helper.get_mut(host) {
            entry.invalidate();
        }
        if let Some(sampler) = self.traffic.get_mut(host) {
            sampler.clear();
        }
    }

    pub fn helper_restart_generation(&self, host: &str) -> u64 {
        self.helper
            .get(host)
            .map_or(0, |h| h.helper_restart_generation)
    }
}

/// Human-friendly byte count formatting (B / KB / MB / GB) for traffic UI (#40).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
    }
}

pub fn format_rate(bytes_per_sec: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_sec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_39_terminal_state_distinguishes_unshared_stale_degraded_ebpf_and_unknown() {
        // 1. Terminal opened before sharing stays NotShared even when share turns ON or OFF.
        let unshared = TerminalNetworkInfo {
            requested: TerminalNetRequested::Off,
            actual_driver: TerminalNetDriver::None,
            health: TerminalNetHealth::NotShared,
            capability: TerminalNetCapability::None,
            reason: None,
            upstream_port: None,
            upstream_generation: 0,
            cgroup_id: None,
        };
        let r_unshared_on = resolve_terminal_network(Some(&unshared), false, Some(21000), 1, 0, 0);
        assert_eq!(r_unshared_on.badge_kind(), NetBadgeKind::NotShared);
        assert!(!r_unshared_on.has_background_anomaly());
        let r_unshared_off = resolve_terminal_network(Some(&unshared), false, None, 0, 0, 0);
        assert_eq!(r_unshared_off.badge_kind(), NetBadgeKind::NotShared);

        // 2. Env terminal becomes StaleUpstream when share closes, NOT NotShared!
        let env_term = TerminalNetworkInfo {
            requested: TerminalNetRequested::EnvOnly,
            actual_driver: TerminalNetDriver::Env,
            health: TerminalNetHealth::Working,
            capability: TerminalNetCapability::DualStack,
            reason: None,
            upstream_port: Some(21000),
            upstream_generation: 1,
            cgroup_id: None,
        };
        let r_env_working = resolve_terminal_network(Some(&env_term), false, Some(21000), 1, 0, 0);
        assert_eq!(r_env_working.badge_kind(), NetBadgeKind::EnvWorking);
        let r_env_closed = resolve_terminal_network(Some(&env_term), false, None, 1, 0, 0);
        assert_eq!(r_env_closed.badge_kind(), NetBadgeKind::StaleUpstream);
        assert!(r_env_closed.has_background_anomaly());

        // 3. Reopening share on a new port OR new generation does NOT falsely restore old Env terminal!
        let r_new_port = resolve_terminal_network(Some(&env_term), false, Some(21005), 2, 0, 0);
        assert_eq!(r_new_port.badge_kind(), NetBadgeKind::StaleUpstream);
        let r_new_gen_same_port =
            resolve_terminal_network(Some(&env_term), false, Some(21000), 2, 0, 0);
        assert_eq!(
            r_new_gen_same_port.badge_kind(),
            NetBadgeKind::StaleUpstream
        );

        // 4. Auto degraded to Env shows EnvDegraded with exact reason.
        let degraded_env = TerminalNetworkInfo {
            requested: TerminalNetRequested::Auto,
            actual_driver: TerminalNetDriver::Env,
            health: TerminalNetHealth::Degraded,
            capability: TerminalNetCapability::DualStack,
            reason: Some("helper missing".into()),
            upstream_port: Some(21000),
            upstream_generation: 1,
            cgroup_id: None,
        };
        let r_deg = resolve_terminal_network(Some(&degraded_env), false, Some(21000), 1, 0, 0);
        assert_eq!(r_deg.badge_kind(), NetBadgeKind::EnvDegraded);
        assert_eq!(r_deg.reason.as_deref(), Some("helper missing"));

        // 5. eBPF attach failure NEVER displays EbpfWorking.
        let attach_failed = TerminalNetworkInfo {
            requested: TerminalNetRequested::Auto,
            actual_driver: TerminalNetDriver::None,
            health: TerminalNetHealth::Degraded,
            capability: TerminalNetCapability::None,
            reason: Some("eBPF cgroup attach failed: EPERM".into()),
            upstream_port: Some(21000),
            upstream_generation: 1,
            cgroup_id: None,
        };
        let r_fail = resolve_terminal_network(Some(&attach_failed), false, Some(21000), 1, 0, 0);
        assert_eq!(r_fail.badge_kind(), NetBadgeKind::EnvDegraded);
        assert_ne!(r_fail.badge_kind(), NetBadgeKind::EbpfWorking);

        // 6. eBPF session marks StaleUpstream when helper is restarted/upgraded after spawn.
        let ebpf_term = TerminalNetworkInfo {
            requested: TerminalNetRequested::Auto,
            actual_driver: TerminalNetDriver::Ebpf,
            health: TerminalNetHealth::Working,
            capability: TerminalNetCapability::DualStack,
            reason: None,
            upstream_port: Some(21000),
            upstream_generation: 1,
            cgroup_id: Some(42),
        };
        assert_eq!(
            resolve_terminal_network(Some(&ebpf_term), false, Some(21000), 1, 0, 0).badge_kind(),
            NetBadgeKind::EbpfWorking
        );
        assert_eq!(
            resolve_terminal_network(Some(&ebpf_term), false, Some(21000), 1, 1, 0).badge_kind(),
            NetBadgeKind::StaleUpstream
        );

        // 7. Missing metadata from older daemon -> Unknown (never guessed Working).
        let r_old_daemon = resolve_terminal_network(None, false, Some(21000), 1, 0, 0);
        assert_eq!(r_old_daemon.badge_kind(), NetBadgeKind::Unknown);
    }

    #[test]
    fn issue_35_helper_version_comparison_handles_direct_jump_same_semver_and_newer() {
        let expected_v = "1.2.0";
        let expected_b = "1.2.0+helper.2+aaaa";

        // Exact match.
        assert_eq!(
            compare_helper_builds(Some("1.2.0"), Some(expected_b), expected_v, expected_b),
            HelperVersionRelation::Match
        );
        // Direct jump from much older version (1.0.1 -> 1.2.0).
        assert_eq!(
            compare_helper_builds(
                Some("1.0.1"),
                Some("1.0.1+helper.1+0000"),
                expected_v,
                expected_b
            ),
            HelperVersionRelation::Outdated
        );
        // Same semver with different source build fingerprint triggers update!
        assert_eq!(
            compare_helper_builds(
                Some("1.2.0"),
                Some("1.2.0+helper.2+bbbb"),
                expected_v,
                expected_b
            ),
            HelperVersionRelation::Outdated
        );
        // Remote helper newer than desktop -> NewerIncompatible (do NOT auto-downgrade!).
        assert_eq!(
            compare_helper_builds(
                Some("1.3.0"),
                Some("1.3.0+helper.2+cccc"),
                expected_v,
                expected_b
            ),
            HelperVersionRelation::NewerIncompatible
        );
    }

    #[test]
    fn byte_and_rate_formatting_is_readable() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_rate(2048), "2.0 KB/s");
    }
}
