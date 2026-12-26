//! Measure a selected SSH destination without logging in. Once a hosted
//! terminal is running, time a round trip through its actual SSH tunnel.
//!
//! `Endpoint::Ssh` latency is TCP connect time only. The bounded banner read
//! classifies the service and is never presented as authentication success.
//! `Endpoint::Tunnel` latency is the existing daemon's hello round trip.
use crate::app::{AppState, Panel, SwitchMode};
use crate::config::Machine;
use crate::import::{parse_address, valid_host, valid_user};
use crate::terminal::{SharedWaker, wake};
use std::collections::VecDeque;
use std::io::{self, Read, Seek};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(700);
const BANNER_TIMEOUT: Duration = Duration::from_millis(700);
const BANNER_LINE_LIMIT: usize = 255;
const BANNER_BYTE_LIMIT: usize = 2 * 1024;
const BANNER_LINE_COUNT: usize = 9;
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const HISTORY_LIMIT: usize = 24;
const MAX_WORKERS: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Endpoint {
    Ssh(String, Option<u16>),
    #[cfg(unix)]
    Tunnel(std::path::PathBuf),
    Relay {
        server: String,
        node: String,
        token: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    Pending,
    Timed(Duration),
    Unreachable,
    TimedOut,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Service {
    /// An SSH protocol 1.99 or 2.0 identification line was received.
    Ssh,
    /// The peer answered, but not with a valid SSH identification line.
    Other,
    /// The hosted daemon answered its existing authenticated SSH tunnel.
    #[cfg(unix)]
    Tunnel,
    /// No reliable service classification is available (including proxies).
    Unknown,
}

#[derive(Clone, Copy, Debug)]
struct Measurement {
    reading: Reading,
    service: Service,
}

/// One completed probe. `at` is a monotonic completion timestamp, not wall
/// time. Failed samples deliberately have no duration; in particular a
/// timeout is not a zero-millisecond measurement.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Observation {
    pub at: Instant,
    pub reading: Reading,
}

/// Aggregate semantics for #14 and other consumers: jitter is the mean
/// absolute difference between successive successful RTTs (failures omitted);
/// timeout_rate is timed-out attempts divided by all completed attempts.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Statistics {
    pub jitter: Option<Duration>,
    pub timeout_rate: Option<f64>,
    pub timeout_count: usize,
    pub sample_count: usize,
}

/// An owned, stable view for details and future network-quality consumers.
/// History is oldest first and capped at `HISTORY_LIMIT` entries.
#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub reading: Reading,
    pub service: Service,
    pub history: Vec<Observation>,
    pub statistics: Statistics,
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteProbe {
    Reachable(Duration),
    Proxied,
    Unavailable,
}

/// Lightweight reachability + RTT pre-probe for a single route (no login).
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn probe_route(route: &crate::config::ResolvedRoute) -> RouteProbe {
    if let Some(relay) = &route.relay {
        return match retty_net::relay::probe_node(
            &relay.server,
            &relay.node,
            &relay.token,
            Duration::from_secs(2),
        ) {
            Ok(rtt) => RouteProbe::Reachable(rtt),
            Err(_) => RouteProbe::Unavailable,
        };
    }
    if route.proxy_jump.is_some() {
        return RouteProbe::Proxied;
    }
    let Some(endpoint) = Endpoint::route(route) else {
        return RouteProbe::Unavailable;
    };
    let measurement = endpoint.measure();
    match (measurement.reading, measurement.service) {
        (Reading::Timed(rtt), Service::Ssh | Service::Unknown) => RouteProbe::Reachable(rtt),
        (Reading::Unknown, _) => RouteProbe::Proxied,
        _ => RouteProbe::Unavailable,
    }
}

impl Endpoint {
    pub fn machine(machine: &Machine) -> Option<Self> {
        if let Some(relay) = machine.relay.as_ref().filter(|r| r.is_valid()) {
            return Some(Self::Relay {
                server: relay.server.clone(),
                node: relay.node.clone(),
                token: relay.token.clone(),
            });
        }
        if !valid_host(machine.host.as_deref()?)
            || machine.user.as_deref().is_some_and(|u| !valid_user(u))
        {
            return None;
        }
        Some(Self::Ssh(machine.destination()?, machine.port))
    }

    pub fn route(route: &crate::config::ResolvedRoute) -> Option<Self> {
        if let Some(relay) = route.relay.as_ref().filter(|r| r.is_valid()) {
            return Some(Self::Relay {
                server: relay.server.clone(),
                node: relay.node.clone(),
                token: relay.token.clone(),
            });
        }
        if route.proxy_jump.is_some()
            || !valid_host(&route.host)
            || route.user.as_deref().is_some_and(|u| !valid_user(u))
        {
            return None;
        }
        Some(Self::Ssh(route.destination(), route.port))
    }

    pub fn draft(form: &crate::manage::MachineForm) -> Option<Self> {
        let field = |i: usize| form.fields[i].text.trim();
        let mut machine = if form.id.is_none() {
            parse_address(field(1))?
        } else if let Some(first) = form
            .routes
            .iter()
            .find(|r| !r.is_relay && !r.host.text.trim().is_empty())
        {
            let mut m = parse_address(first.host.text.trim())?;
            if let Ok(port) = first.port.text.trim().parse::<u16>()
                && port > 0
            {
                m.port = Some(port);
            }
            if !first.proxy_jump.text.trim().is_empty() {
                return None;
            }
            m
        } else if !field(1).is_empty() {
            Machine::ssh("", field(1))
        } else {
            return None;
        };
        if !field(2).is_empty() {
            if machine.user.as_ref().is_some_and(|u| u != field(2)) {
                return None;
            }
            machine.user = Some(field(2).into());
        }
        if !field(3).is_empty() {
            let port = field(3).parse().ok()?;
            if port == 0 || machine.port.is_some_and(|p| p != port) {
                return None;
            }
            machine.port = Some(port);
        }
        Self::machine(&machine)
    }

    fn measure(&self) -> Measurement {
        match self {
            Self::Ssh(destination, port) => {
                let Some((host, port)) = ssh_address(destination, *port) else {
                    return Measurement {
                        reading: Reading::Unknown,
                        service: Service::Unknown,
                    };
                };
                tcp_measurement(&host, port)
            }
            #[cfg(unix)]
            Self::Tunnel(path) => {
                let Ok(mut client) = retty_daemon::Client::connect(path) else {
                    return Measurement {
                        reading: Reading::Unreachable,
                        service: Service::Unknown,
                    };
                };
                let start = Instant::now();
                match client.hello() {
                    Ok(_) => Measurement {
                        reading: Reading::Timed(start.elapsed()),
                        service: Service::Tunnel,
                    },
                    Err(e) if timeout(&e) => Measurement {
                        reading: Reading::TimedOut,
                        service: Service::Unknown,
                    },
                    Err(_) => Measurement {
                        reading: Reading::Unreachable,
                        service: Service::Unknown,
                    },
                }
            }
            Self::Relay {
                server,
                node,
                token,
            } => match retty_net::relay::probe_node(server, node, token, PROBE_TIMEOUT) {
                Ok(duration) => Measurement {
                    reading: Reading::Timed(duration),
                    service: Service::Ssh,
                },
                Err(e) if timeout(&e) => Measurement {
                    reading: Reading::TimedOut,
                    service: Service::Unknown,
                },
                Err(_) => Measurement {
                    reading: Reading::Unreachable,
                    service: Service::Unknown,
                },
            },
        }
    }
}

/// Resolves the effective hostname/IP for an SSH host or `~/.ssh/config` alias
/// using `ssh -G` so jump-server aliases (e.g. `forgets`) map to a real public
/// address reachable by intranet agents.
pub(crate) fn resolve_ssh_hostname(host: &str) -> Option<String> {
    ssh_address(host, None).map(|(resolved, _)| resolved)
}

// Ask OpenSSH for effective HostName and Port (including aliases and
// Includes). A direct connection would bypass ProxyJump/ProxyCommand.
fn ssh_address(destination: &str, port: Option<u16>) -> Option<(String, u16)> {
    #[cfg(unix)]
    use wait_timeout::ChildExt;
    let mut cmd = Command::new("ssh");
    #[cfg(test)]
    if let Some(config) = std::env::var_os("RETTY_TEST_SSH_CONFIG") {
        cmd.arg("-F").arg(config);
    }
    if let Some(p) = port {
        cmd.arg("-p").arg(p.to_string());
    }
    let mut file = tempfile::tempfile().ok()?;
    let mut child = cmd
        .args(["-G", "--", destination])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(file.try_clone().ok()?)
        .spawn()
        .ok()?;
    #[cfg(unix)]
    if !matches!(child.wait_timeout(Duration::from_millis(1500)), Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    if !child.wait().ok()?.success() || file.metadata().ok()?.len() > 128 * 1024 {
        return None;
    }
    file.rewind().ok()?;
    let mut output = String::new();
    file.read_to_string(&mut output).ok()?;
    parse_config(&output)
}

fn parse_config(output: &str) -> Option<(String, u16)> {
    let (mut host, mut port) = (None, None);
    for line in output.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "hostname" => host = Some(value.to_owned()),
            "port" => port = value.parse().ok(),
            "proxyjump" | "proxycommand" if value != "none" => return None,
            _ => {}
        }
    }
    Some((host?, port?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Banner {
    Ssh,
    Other,
    Unknown,
}

/// Read only the bounded identification exchange; never write to the socket.
/// RFC 4253 permits a few lines before the SSH identification, each capped at
/// 255 bytes. Oversized or excessive input is not accepted as SSH.
fn read_banner(reader: &mut impl Read) -> Banner {
    read_banner_before(reader, Instant::now() + BANNER_TIMEOUT)
}

fn read_banner_before(reader: &mut impl Read, deadline: Instant) -> Banner {
    let mut total = 0;
    for line_index in 0..BANNER_LINE_COUNT {
        let mut line = Vec::new();
        loop {
            if Instant::now() >= deadline {
                return Banner::Unknown;
            }
            if total >= BANNER_BYTE_LIMIT || line.len() >= BANNER_LINE_LIMIT {
                return Banner::Other;
            }
            let mut byte = [0];
            match reader.read(&mut byte) {
                Ok(0) => {
                    return if total == 0 {
                        Banner::Unknown
                    } else {
                        Banner::Other
                    };
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Banner::Unknown,
            }
            total += 1;
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.starts_with(b"SSH-") {
            let software = line
                .strip_prefix(b"SSH-2.0-")
                .or_else(|| line.strip_prefix(b"SSH-1.99-"));
            return if software.is_some_and(|version| !version.is_empty())
                && line.iter().all(|b| (0x20..=0x7e).contains(b))
            {
                Banner::Ssh
            } else {
                Banner::Other
            };
        }
        if line_index + 1 == BANNER_LINE_COUNT {
            return Banner::Unknown;
        }
    }
    Banner::Unknown
}

fn timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

#[cfg(test)]
fn tcp(host: &str, port: u16) -> Reading {
    tcp_measurement(host, port).reading
}

fn tcp_measurement(host: &str, port: u16) -> Measurement {
    let addresses = match (host, port).to_socket_addrs() {
        Ok(addresses) => addresses,
        Err(e) if timeout(&e) => {
            return Measurement {
                reading: Reading::TimedOut,
                service: Service::Unknown,
            };
        }
        Err(_) => {
            return Measurement {
                reading: Reading::Unreachable,
                service: Service::Unknown,
            };
        }
    };
    let mut saw_timeout = false;
    for addr in addresses.take(2) {
        let start = Instant::now();
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(mut stream) => {
                let connect_time = start.elapsed();
                let _ = stream.set_read_timeout(Some(BANNER_TIMEOUT));
                let service = match read_banner(&mut stream) {
                    Banner::Ssh => Service::Ssh,
                    Banner::Other => Service::Other,
                    Banner::Unknown => Service::Unknown,
                };
                return Measurement {
                    reading: Reading::Timed(connect_time),
                    service,
                };
            }
            Err(e) => saw_timeout |= timeout(&e),
        }
    }
    Measurement {
        reading: if saw_timeout {
            Reading::TimedOut
        } else {
            Reading::Unreachable
        },
        service: Service::Unknown,
    }
}

#[derive(Default)]
struct History(VecDeque<Observation>);

impl History {
    fn push(&mut self, reading: Reading, at: Instant) {
        if self.0.len() == HISTORY_LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(Observation { at, reading });
    }

    fn statistics(&self) -> Statistics {
        let mut statistics = Statistics {
            sample_count: self.0.len(),
            timeout_count: self
                .0
                .iter()
                .filter(|sample| sample.reading == Reading::TimedOut)
                .count(),
            ..Default::default()
        };
        if !self.0.is_empty() {
            statistics.timeout_rate = Some(statistics.timeout_count as f64 / self.0.len() as f64);
        }
        let successful: Vec<f64> = self
            .0
            .iter()
            .filter_map(|sample| match sample.reading {
                Reading::Timed(duration) => Some(duration.as_secs_f64()),
                _ => None,
            })
            .collect();
        if successful.len() >= 2 {
            let change: f64 = successful
                .windows(2)
                .map(|pair| (pair[1] - pair[0]).abs())
                .sum();
            statistics.jitter = Some(Duration::from_secs_f64(
                change / (successful.len() - 1) as f64,
            ));
        }
        statistics
    }
}

struct Pending {
    result: mpsc::Receiver<Measurement>,
    started: Instant,
    expired: bool,
}

struct Sample {
    target: Endpoint,
    reading: Reading,
    service: Service,
    due: f64,
    pending: Option<Pending>,
    history: History,
}

impl Sample {
    fn new(target: Endpoint, clock: f64) -> Self {
        Self {
            target,
            reading: Reading::Pending,
            service: Service::Unknown,
            due: clock + 0.55,
            pending: None,
            history: History::default(),
        }
    }

    fn apply(&mut self, measurement: Measurement, clock: f64) {
        self.reading = measurement.reading;
        self.service = measurement.service;
        self.history.push(measurement.reading, Instant::now());
        self.due = clock
            + match &self.target {
                Endpoint::Ssh(..) => 30.,
                #[cfg(unix)]
                Endpoint::Tunnel(_) => 10.,
                Endpoint::Relay { .. } => 20.,
            };
    }

    fn receive(&mut self, clock: f64) -> bool {
        if self.pending.is_none() {
            return false;
        }
        let result = self.pending.as_ref().unwrap().result.try_recv();
        match result {
            Err(mpsc::TryRecvError::Empty) => {
                let expired = self.pending.as_ref().unwrap().expired;
                if self.pending.as_ref().unwrap().started.elapsed() < PROBE_TIMEOUT || expired {
                    return false;
                }
                self.pending.as_mut().unwrap().expired = true;
                self.apply(
                    Measurement {
                        reading: Reading::TimedOut,
                        service: Service::Unknown,
                    },
                    clock,
                );
            }
            result => {
                let expired = self.pending.as_ref().unwrap().expired;
                self.pending = None;
                if expired {
                    // The watchdog already recorded this attempt. A late
                    // reply must not turn its timeout into an RTT.
                    return false;
                }
                self.apply(
                    result.unwrap_or(Measurement {
                        reading: Reading::Unknown,
                        service: Service::Unknown,
                    }),
                    clock,
                );
            }
        }
        true
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            reading: self.reading,
            service: self.service,
            history: self.history.0.iter().copied().collect(),
            statistics: self.history.statistics(),
        }
    }
}

#[derive(Default)]
pub(crate) struct Probes(Vec<Sample>);

impl Probes {
    pub fn get(&self, target: &Endpoint) -> Option<Reading> {
        self.0
            .iter()
            .find(|s| &s.target == target)
            .map(|s| s.reading)
    }

    pub fn service(&self, target: &Endpoint) -> Service {
        self.0
            .iter()
            .find(|s| &s.target == target)
            .map_or(Service::Unknown, |s| s.service)
    }

    pub fn snapshot(&self, target: &Endpoint) -> Option<Snapshot> {
        self.0
            .iter()
            .find(|s| &s.target == target)
            .map(Sample::snapshot)
    }

    /// Request an immediate refresh without clearing the last completed
    /// history. An in-flight worker is left alone, preserving the worker cap.
    pub fn retry(&mut self, target: &Endpoint) -> bool {
        let Some(sample) = self.0.iter_mut().find(|s| &s.target == target) else {
            return false;
        };
        if sample.pending.is_some() {
            return false;
        }
        sample.due = f64::NEG_INFINITY;
        true
    }

    fn poll(
        &mut self,
        targets: &[Endpoint],
        clock: f64,
        tx: &mut rune::Tx,
        waker: &SharedWaker,
    ) -> bool {
        let mut changed = false;
        for s in &mut self.0 {
            changed |= s.receive(clock);
        }
        // Retain in-flight jobs even after an edit so a slow DNS resolver
        // cannot cause unbounded worker creation. Never apply to a new key.
        self.0.retain(|s| {
            s.pending.is_some()
                || targets.contains(&s.target)
                || (s.reading != Reading::Pending && clock < s.due)
        });
        for target in targets {
            let busy = self.0.iter().filter(|s| s.pending.is_some()).count();
            let sample = if let Some(s) = self.0.iter_mut().find(|s| s.target == *target) {
                s
            } else {
                self.0.push(Sample::new(target.clone(), clock));
                changed = true;
                self.0.last_mut().unwrap()
            };
            if clock >= sample.due && sample.pending.is_none() && busy < MAX_WORKERS {
                let (send, rx) = mpsc::channel();
                let key = target.clone();
                let waker = waker.clone();
                sample.pending = Some(Pending {
                    result: rx,
                    started: Instant::now(),
                    expired: false,
                });
                sample.due = clock + PROBE_TIMEOUT.as_secs_f64();
                std::thread::spawn(move || {
                    let _ = send.send(key.measure());
                    wake(&waker);
                });
            }
            if let Some(pending) = &sample.pending
                && !pending.expired
            {
                tx.wake_after(
                    PROBE_TIMEOUT
                        .saturating_sub(pending.started.elapsed())
                        .max(Duration::from_millis(10)),
                );
            }
            if sample.due > clock {
                tx.wake_after(
                    Duration::from_secs_f64((sample.due - clock).min(30.))
                        .max(Duration::from_millis(10)),
                );
            }
        }
        changed
    }
}

impl AppState {
    pub(crate) fn machine_endpoint(&self, machine: &Machine) -> Option<Endpoint> {
        if machine.is_local() {
            return None;
        }
        let mut connecting = false;
        for session in &self.sessions {
            let belongs = self
                .config
                .page(&session.page_id)
                .is_some_and(|p| p.machine_id == machine.id);
            if !belongs {
                continue;
            }
            #[cfg(unix)]
            if session.hosted_remote && session.alive() {
                return Some(Endpoint::Tunnel(session.daemon()?.socket.clone()));
            }
            if session.alive() {
                return Endpoint::machine(machine);
            }
            if matches!(
                session.status(),
                crate::terminal::SessionStatus::Connecting(_)
            ) {
                connecting = true;
            }
        }
        if connecting {
            return Endpoint::machine(machine);
        }
        None
    }

    pub(crate) fn status_endpoint(&self) -> Option<Endpoint> {
        let machine = self.config.machine(&self.config.active_page().machine_id)?;
        if machine.is_local() {
            return None;
        }
        let session = self.focused_session()?;
        if !session.alive()
            && !matches!(
                session.status(),
                crate::terminal::SessionStatus::Connecting(_)
            )
        {
            return None;
        }
        #[cfg(unix)]
        if session.hosted_remote && session.alive() {
            return Some(Endpoint::Tunnel(session.daemon()?.socket.clone()));
        }
        Endpoint::machine(machine)
    }

    pub(crate) fn retry_latency(&mut self) {
        if let Some(target) = self.status_endpoint() {
            self.probes.retry(&target);
        }
        if self.connections_open() {
            let machine_id = self
                .tools_machine
                .as_deref()
                .unwrap_or(&self.config.active_page().machine_id);
            if let Some(machine) = self.config.machine(machine_id).cloned() {
                if let Some(target) = self.machine_endpoint(&machine) {
                    self.probes.retry(&target);
                }
                if machine.has_multiple_routes() {
                    for route in machine.all_routes() {
                        if let Some(target) = Endpoint::route(&route) {
                            self.probes.retry(&target);
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn poll_latency(&mut self, clock: f64, tx: &mut rune::Tx) -> bool {
        if self.probes.0.is_empty()
            && matches!(self.panel, Panel::None)
            && self.config.machines.iter().all(Machine::is_local)
        {
            return false;
        }
        let mut targets = Vec::new();
        targets.extend(self.status_endpoint());
        if self.sidebar_open {
            for machine in &self.config.machines {
                if !machine.is_local()
                    && self.machine_active(&machine.id)
                    && let Some(endpoint) = self.machine_endpoint(machine)
                    && !targets.contains(&endpoint)
                {
                    targets.push(endpoint);
                }
            }
        }
        if self.connections_open() {
            let machine_id = self
                .tools_machine
                .as_deref()
                .unwrap_or(&self.config.active_page().machine_id);
            if let Some(machine) = self.config.machine(machine_id) {
                if let Some(endpoint) = self.machine_endpoint(machine)
                    && !targets.contains(&endpoint)
                {
                    targets.push(endpoint);
                }
                if machine.has_multiple_routes() {
                    for route in machine.all_routes() {
                        if let Some(endpoint) = Endpoint::route(&route)
                            && !targets.contains(&endpoint)
                        {
                            targets.push(endpoint);
                        }
                    }
                }
            }
        }
        match &self.panel {
            Panel::Machine(form) => targets.extend(Endpoint::draft(form)),
            Panel::Settings(form) if form.tab == crate::manage::SettingsTab::Servers => {
                let mut added = 0usize;
                for machine in &self.config.machines {
                    if machine.is_local() {
                        continue;
                    }
                    for route in machine.all_routes() {
                        if added >= 24 {
                            break;
                        }
                        if let Some(endpoint) = Endpoint::route(&route)
                            && !targets.contains(&endpoint)
                        {
                            targets.push(endpoint);
                            added += 1;
                        }
                    }
                    if added >= 24 {
                        break;
                    }
                }
            }
            Panel::Switcher {
                mode: SwitchMode::Connect,
                query,
                selected,
                selected_for,
            } => {
                let current = if *selected_for == query.text {
                    *selected
                } else {
                    0
                };
                let mut options = self.connection_options(&query.text);
                if let Some(machine) = options.nth(current) {
                    targets.extend(Endpoint::machine(machine));
                }
                if let Some(id) = self.probe_hover.as_deref() {
                    targets.extend(self.config.machine(id).and_then(Endpoint::machine));
                }
            }
            _ => self.probe_hover = None,
        }
        self.probes.poll(&targets, clock, tx, &self.wake)
    }

    pub(crate) fn connection_options(&self, query: &str) -> impl Iterator<Item = &Machine> {
        let terms = query.to_lowercase();
        self.config.machines.iter().filter(move |m| {
            if m.is_local() || self.machine_active(&m.id) {
                return false;
            }
            let label =
                format!("{} {}", m.name, m.destination().unwrap_or_default()).to_lowercase();
            terms.split_whitespace().all(|word| label.contains(word))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn ssh_alias_ports_ipv6_and_proxies() {
        let config = "host alias\nhostname server.internal\nport 2222\n";
        assert_eq!(parse_config(config), Some(("server.internal".into(), 2222)));
        assert_eq!(
            parse_config("hostname ::1\nport 22\n"),
            Some(("::1".into(), 22))
        );
        for proxy in ["proxyjump gateway", "proxycommand ssh -W %h:%p jump"] {
            assert_eq!(parse_config(&format!("{config}{proxy}\n")), None);
        }
        assert_eq!(
            parse_config("proxycommand none\nhostname host\nport 22\n"),
            Some(("host".into(), 22))
        );
        assert_eq!(parse_config("hostname missing-port"), None);
    }

    #[test]
    fn ssh_banner_is_bounded_and_distinguishes_other_protocols() {
        assert_eq!(
            read_banner(&mut Cursor::new(b"SSH-2.0-OpenSSH_9.9\r\n")),
            Banner::Ssh
        );
        assert_eq!(
            read_banner(&mut Cursor::new(b"SSH-1.99-test\n")),
            Banner::Ssh
        );
        assert_eq!(
            read_banner(&mut Cursor::new(b"notice\r\nSSH-2.0-test\r\n")),
            Banner::Ssh
        );
        assert_eq!(
            read_banner(&mut Cursor::new(b"HTTP/1.1 200 OK\r\n")),
            Banner::Other
        );
        assert_eq!(
            read_banner(&mut Cursor::new(b"SSH-1.5-old\n")),
            Banner::Other
        );
        assert_eq!(read_banner(&mut Cursor::new(b"")), Banner::Unknown);
        assert_eq!(read_banner(&mut Cursor::new(b"partial")), Banner::Other);
        let oversized = vec![b'x'; BANNER_BYTE_LIMIT + 100];
        assert_eq!(read_banner(&mut Cursor::new(oversized)), Banner::Other);
        let excessive = b"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nSSH-2.0-late\n";
        assert_eq!(read_banner(&mut Cursor::new(excessive)), Banner::Unknown);
    }

    fn listener_with_reply(reply: &'static [u8]) -> (u16, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            if !reply.is_empty() {
                stream.write_all(reply).unwrap();
            } else {
                thread::sleep(BANNER_TIMEOUT + Duration::from_millis(100));
            }
        });
        (port, worker)
    }

    #[test]
    fn local_ports_distinguish_ssh_non_ssh_silent_and_refused() {
        let (port, worker) = listener_with_reply(b"SSH-2.0-local_test\r\n");
        let ssh = tcp_measurement("127.0.0.1", port);
        assert!(matches!(ssh.reading, Reading::Timed(_)));
        assert_eq!(ssh.service, Service::Ssh);
        worker.join().unwrap();

        let (port, worker) = listener_with_reply(b"HTTP/1.1 400 Bad Request\r\n");
        let other = tcp_measurement("127.0.0.1", port);
        assert!(matches!(other.reading, Reading::Timed(_)));
        assert_eq!(other.service, Service::Other);
        worker.join().unwrap();

        let (port, worker) = listener_with_reply(b"");
        let silent = tcp_measurement("127.0.0.1", port);
        assert!(matches!(silent.reading, Reading::Timed(_)));
        assert_eq!(silent.service, Service::Unknown);
        worker.join().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let refused = tcp("127.0.0.1", port);
        if cfg!(windows) {
            // Windows loopback TCP SYN retries take ~1–2s before returning WSAECONNREFUSED,
            // which exceeds CONNECT_TIMEOUT (700ms).
            assert!(
                matches!(refused, Reading::Unreachable | Reading::TimedOut),
                "unexpected reading for closed loopback port: {refused:?}"
            );
        } else {
            assert_eq!(refused, Reading::Unreachable);
        }
    }

    #[test]
    fn full_endpoint_uses_custom_port_and_local_ssh_banner() {
        let (port, worker) = listener_with_reply(b"SSH-2.0-local_test\r\n");
        let started = Instant::now();
        let result = Endpoint::Ssh("demo@127.0.0.1".into(), Some(port)).measure();
        let Reading::Timed(rtt) = result.reading else {
            panic!("expected timed local SSH probe, got {result:?}");
        };
        assert_eq!(result.service, Service::Ssh);
        assert!(
            rtt < CONNECT_TIMEOUT,
            "local loopback RTT too high: {rtt:?}"
        );
        // Cold `ssh.exe -G` launch under Windows Defender on CI runners can exceed 4s even when
        // the TCP probe itself completes in <1ms; allow a generous wall-clock bound on Windows.
        let wall_limit = if cfg!(windows) {
            Duration::from_secs(15)
        } else {
            PROBE_TIMEOUT
        };
        assert!(
            started.elapsed() < wall_limit,
            "probe exceeded wall-clock bound ({wall_limit:?}): {:?}",
            started.elapsed()
        );
        worker.join().unwrap();

        let (port, worker) = listener_with_reply(b"");
        let result = Endpoint::Ssh("demo@127.0.0.1".into(), Some(port)).measure();
        assert!(matches!(result.reading, Reading::Timed(_)), "{result:?}");
        assert_eq!(result.service, Service::Unknown);
        worker.join().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let result = Endpoint::Ssh("demo@127.0.0.1".into(), Some(port)).measure();
        assert!(matches!(result.reading, Reading::Timed(_)), "{result:?}");
        assert_eq!(result.service, Service::Unknown);
    }

    #[test]
    fn history_is_bounded_and_timeouts_are_not_latency_samples() {
        let mut history = History::default();
        let now = Instant::now();
        for (index, reading) in [
            Reading::Timed(Duration::from_millis(10)),
            Reading::Timed(Duration::from_millis(14)),
            Reading::TimedOut,
            Reading::Timed(Duration::from_millis(9)),
            Reading::Unreachable,
        ]
        .into_iter()
        .enumerate()
        {
            history.push(reading, now + Duration::from_secs(index as u64));
        }
        let stats = history.statistics();
        assert_eq!(stats.sample_count, 5);
        assert_eq!(stats.timeout_count, 1);
        assert_eq!(stats.timeout_rate, Some(0.2));
        // |14 - 10| + |9 - 14|, divided by two successful transitions.
        assert_eq!(stats.jitter, Some(Duration::from_micros(4_500)));
        assert_eq!(history.0[2].reading, Reading::TimedOut);
        assert!(!matches!(history.0[2].reading, Reading::Timed(_)));

        for _ in 0..HISTORY_LIMIT {
            history.push(Reading::Timed(Duration::from_millis(20)), now);
        }
        assert_eq!(history.0.len(), HISTORY_LIMIT);
        assert!(
            history
                .0
                .iter()
                .all(|sample| { sample.reading == Reading::Timed(Duration::from_millis(20)) })
        );
        assert_eq!(history.statistics().jitter, Some(Duration::ZERO));
    }

    #[test]
    fn watchdog_ignores_late_results_and_retry_preserves_history() {
        let (send, receiver) = mpsc::channel();
        let target = Endpoint::Ssh("demo@127.0.0.1".into(), Some(22));
        let mut sample = Sample::new(target.clone(), 0.);
        sample.pending = Some(Pending {
            result: receiver,
            started: Instant::now() - PROBE_TIMEOUT - Duration::from_millis(1),
            expired: false,
        });
        assert!(sample.receive(5.));
        assert_eq!(sample.reading, Reading::TimedOut);
        assert_eq!(sample.history.statistics().timeout_rate, Some(1.));

        send.send(Measurement {
            reading: Reading::Timed(Duration::from_millis(80)),
            service: Service::Ssh,
        })
        .unwrap();
        assert!(!sample.receive(6.));
        assert!(sample.pending.is_none());
        assert_eq!(sample.reading, Reading::TimedOut);
        assert_eq!(sample.service, Service::Unknown);
        assert_eq!(sample.history.0.len(), 1);

        let mut probes = Probes(vec![sample]);
        assert!(probes.retry(&target));
        assert_eq!(probes.0[0].due, f64::NEG_INFINITY);
        assert_eq!(probes.0[0].history.0.len(), 1);
    }

    #[test]
    fn read_timeouts_are_classified_without_fabricating_a_duration() {
        struct Stalled;
        impl Read for Stalled {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            }
        }
        assert_eq!(read_banner(&mut Stalled), Banner::Unknown);
        assert_eq!(
            read_banner_before(
                &mut Cursor::new(b"SSH-2.0-too-late\n"),
                Instant::now() - Duration::from_millis(1),
            ),
            Banner::Unknown
        );
        assert!(timeout(&io::Error::from(io::ErrorKind::TimedOut)));
        assert!(timeout(&io::Error::from(io::ErrorKind::WouldBlock)));
    }
}
