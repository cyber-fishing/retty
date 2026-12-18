//! Non-blocking machine connections. A shared lock serializes bootstrap and SSH
//! changes per machine, never on the Rune thread. No input is queued during login.
mod direct;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};

use crate::app::AppState;
use crate::config::{Machine, WorkPage};
use crate::deploy::Connection;
use crate::terminal::{SessionStatus, SharedWaker, TerminalSession, wake};
use retty_daemon::{CreateSpec, SessionId, Size};

/// A boolean alone cannot distinguish two requests separated by a quick off/on.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct ShareRequest {
    revision: u64,
    enabled: bool,
}

impl ShareRequest {
    fn next(&mut self, enabled: bool) -> Self {
        self.revision = self.revision.wrapping_add(1);
        self.enabled = enabled;
        *self
    }
}

#[derive(Clone)]
struct PublishedHost {
    control: PathBuf,
    description: String,
    home: PathBuf,
    route_id: String,
    route_label: String,
    daemon_build: Option<String>,
    daemon_protocol: Option<u32>,
    daemon_pid: Option<u32>,
    platform_os: &'static str,
    platform_arch: &'static str,
}

impl PublishedHost {
    fn from_connection(connection: &Connection) -> Self {
        let info = connection.link.info.as_ref();
        Self {
            control: connection.control(),
            description: connection.description.clone(),
            home: connection.home.clone(),
            route_id: connection.route_id.clone(),
            route_label: connection.route_label.clone(),
            daemon_build: info.map(|i| i.build.clone()),
            daemon_protocol: info.map(|i| i.protocol),
            daemon_pid: info.map(|i| i.pid),
            platform_os: connection.platform_os,
            platform_arch: connection.platform_arch,
        }
    }
}

// The UI reads published metadata only. Opening another tab must not hide
// a live master or make a link fall back to a different SSH connection.
struct Host {
    connection: Mutex<Option<Connection>>,
    published: Mutex<Option<PublishedHost>>,
    share: Mutex<ShareRequest>,
    shared_port: AtomicU16,
    connection_revision: AtomicU64,
    syncing: AtomicBool,
    logout_risk: AtomicBool,
    warn_logout: AtomicBool,
}

type Shared = Arc<Host>;

impl Host {
    fn new(share: bool) -> Shared {
        Arc::new(Self {
            connection: Mutex::new(None),
            published: Mutex::new(None),
            share: Mutex::new(ShareRequest {
                revision: 0,
                enabled: share,
            }),
            shared_port: AtomicU16::new(0),
            connection_revision: AtomicU64::new(0),
            syncing: AtomicBool::new(false),
            logout_risk: Default::default(),
            warn_logout: Default::default(),
        })
    }

    /// Inbox-only connections reuse the same machine lease, without opening
    /// a PTY, executing page initialization, or starting a new network share.
    fn prepare(
        &self,
        machine: &Machine,
        terminal: bool,
        progress: impl Fn(&str),
        check: impl Fn() -> Result<(), &'static str>,
    ) -> Result<(crate::remote::DaemonLink, PathBuf), String> {
        let mut slot = self
            .connection
            .lock()
            .map_err(|_| tr!("host.interrupted"))?;
        check()?;
        // Force a round trip through both OpenSSH and the daemon. A master
        // process and its Unix socket can survive after the network is gone.
        let ready = slot.as_mut().is_some_and(|c| c.probe().is_ok());
        let mut machine = machine.clone();
        machine.share_network = terminal && self.share.lock().unwrap().enabled;
        if !ready {
            self.shared_port.store(0, Ordering::Release);
            *self.published.lock().unwrap() = None;
            *slot = None;
            check()?;
            let connection = Connection::connect(&machine, &progress)?;
            let risk = connection.logout_risk();
            self.logout_risk.store(risk, Ordering::Release);
            self.warn_logout.store(risk, Ordering::Release);
            *self.published.lock().unwrap() = Some(PublishedHost::from_connection(&connection));
            *slot = Some(connection);
            self.connection_revision.fetch_add(1, Ordering::AcqRel);
        }
        let conn = slot.as_mut().unwrap();
        if terminal {
            let result = conn.share(machine.network_share());
            self.shared_port
                .store(conn.shared_port().unwrap_or(0), Ordering::Release);
            result?;
        }
        let link = conn.link.clone();
        let home = conn.home.clone();
        drop(slot);
        check()?;
        Ok((link, home))
    }

    /// Run on a recovery worker. Return the connection generation alongside
    /// the result so a late failure cannot tear down its replacement.
    fn probe(&self) -> (u64, Result<(), String>) {
        let revision = self.connection_revision.load(Ordering::Acquire);
        let result = (|| {
            let mut slot = self
                .connection
                .lock()
                .map_err(|_| tr!("host.interrupted"))?;
            let result = slot
                .as_mut()
                .ok_or_else(|| tr!("host.interrupted").into())
                .and_then(Connection::probe);
            if result.is_err() {
                self.shared_port.store(0, Ordering::Release);
                *self.published.lock().unwrap() = None;
                *slot = None;
            }
            result
        })();
        (revision, result)
    }
}

// A newly created shell has no durable owner until the GUI accepts it. If
// disconnect or cancellation wins, close only that shell, never an old PTY.
struct Opened {
    session: Option<Box<TerminalSession>>,
    created: bool,
    run_init: bool,
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.created
            && let Some(session) = self.session.as_mut()
        {
            session.terminate();
        }
    }
}

struct Discovered {
    socket: PathBuf,
    sessions: Vec<(SessionId, Box<TerminalSession>)>,
}

struct RouteSwitched {
    route_label: String,
    socket: PathBuf,
    sessions: Vec<(usize, Box<TerminalSession>)>,
    previous: Option<Connection>,
}

enum Event {
    Progress(String),
    Ready(Opened),
    Missing,
    Inbox(Result<PathBuf, String>),
    Discovered(Discovered),
    RouteSwitched(Box<RouteSwitched>),
    RouteSwitchFailed {
        route_label: String,
        error: String,
    },
    RelayProvisioned {
        ok: bool,
        message: String,
    },
    DaemonUpgraded(Result<(String, crate::core::host_lifecycle::HostIdentity), String>),
    Health {
        probe: u64,
        connection: u64,
        result: Result<(), String>,
    },
    Failed(String),
    Share {
        requested: ShareRequest,
        error: Option<String>,
    },
}

struct Update {
    host: String,
    source: Shared,
    id: usize,
    request: Weak<()>,
    event: Event,
}

pub struct Hosts {
    direct: HashMap<String, direct::DirectShare>,
    /// Shared desktop-side mixed proxy reused across retries and hosts so OpenSSH's
    /// ControlMaster never retains a stale `permitted_opens` target after a refused `-O forward`.
    share_proxy: Arc<Mutex<Option<Arc<retty_net::MixedProxy>>>>,
    last_share_error: Option<(String, String)>,
    entries: HashMap<String, Shared>,
    pending: HashMap<usize, Arc<()>>,
    discovery: HashMap<String, Arc<()>>,
    route_switches: HashMap<String, (String, Arc<()>)>,
    upgrading: HashSet<String>,
    startup_reconcile: HashSet<String>,
    tx: mpsc::Sender<Update>,
    rx: mpsc::Receiver<Update>,
}

impl Default for Hosts {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            direct: HashMap::new(),
            share_proxy: Arc::new(Mutex::new(None)),
            last_share_error: None,
            entries: HashMap::new(),
            pending: HashMap::new(),
            discovery: HashMap::new(),
            route_switches: HashMap::new(),
            upgrading: HashSet::new(),
            startup_reconcile: HashSet::new(),
            tx,
            rx,
        }
    }
}

struct Network(Weak<Host>);

impl retty_net::Connector for Network {
    fn connect(&self, host: &str, port: u16) -> std::io::Result<retty_net::RemoteStream> {
        let offline = || std::io::Error::from(std::io::ErrorKind::NotConnected);
        let machine = self.0.upgrade().ok_or_else(offline)?;
        let mut guard = machine.connection.lock().map_err(|_| offline())?;
        let connection = guard.as_mut().ok_or_else(offline)?;
        if !connection.alive() {
            return Err(offline());
        }
        connection.forward_stream(host, port)
    }
}

impl Hosts {
    pub(super) fn ensure_share_proxy(
        slot: &Mutex<Option<Arc<retty_net::MixedProxy>>>,
    ) -> std::io::Result<Arc<retty_net::MixedProxy>> {
        let mut guard = slot.lock().unwrap();
        if let Some(proxy) = guard.as_ref() {
            return Ok(Arc::clone(proxy));
        }
        let proxy = Arc::new(retty_net::MixedProxy::start_system()?);
        *guard = Some(Arc::clone(&proxy));
        Ok(proxy)
    }

    pub fn network(&self, host: &str) -> Option<Arc<dyn retty_net::Connector>> {
        self.entries
            .get(host)
            .map(|h| Arc::new(Network(Arc::downgrade(h))) as Arc<dyn retty_net::Connector>)
    }

    pub fn logout_risk(&self, host: &str) -> bool {
        self.entries
            .get(host)
            .is_some_and(|h| h.logout_risk.load(Ordering::Acquire))
    }

    pub fn connected(&self, host: &str) -> bool {
        self.entries
            .get(host)
            .is_some_and(|entry| entry.published.lock().is_ok_and(|info| info.is_some()))
    }

    pub fn control(&self, host: &str) -> Option<PathBuf> {
        Some(
            self.entries
                .get(host)?
                .published
                .lock()
                .ok()?
                .as_ref()?
                .control
                .clone(),
        )
    }

    pub fn label(&self, host: &str) -> Option<String> {
        Some(
            self.entries
                .get(host)?
                .published
                .lock()
                .ok()?
                .as_ref()?
                .description
                .clone(),
        )
    }

    pub fn daemon_info(
        &self,
        host: &str,
    ) -> Option<(String, u32, u32, &'static str, &'static str)> {
        let guard = self.entries.get(host)?.published.lock().ok()?;
        let pub_host = guard.as_ref()?;
        Some((
            pub_host.daemon_build.clone()?,
            pub_host.daemon_protocol?,
            pub_host.daemon_pid?,
            pub_host.platform_os,
            pub_host.platform_arch,
        ))
    }

    pub fn is_upgrading(&self, host: &str) -> bool {
        self.upgrading.contains(host)
    }

    pub fn home(&self, host: &str) -> Option<PathBuf> {
        Some(
            self.entries
                .get(host)?
                .published
                .lock()
                .ok()?
                .as_ref()?
                .home
                .clone(),
        )
    }

    pub fn route_id(&self, host: &str) -> Option<String> {
        Some(
            self.entries
                .get(host)?
                .published
                .lock()
                .ok()?
                .as_ref()?
                .route_id
                .clone(),
        )
    }

    pub fn route_label(&self, host: &str) -> Option<String> {
        Some(
            self.entries
                .get(host)?
                .published
                .lock()
                .ok()?
                .as_ref()?
                .route_label
                .clone(),
        )
    }

    pub fn switching_route(&self, host: &str) -> Option<&str> {
        self.route_switches
            .get(host)
            .map(|(route_id, _)| route_id.as_str())
    }

    pub fn shared_port(&self, host: &str) -> Option<u16> {
        if let Some(plain) = self.direct.get(host) {
            return plain.port;
        }
        let port = self.entries.get(host)?.shared_port.load(Ordering::Acquire);
        (port != 0).then_some(port)
    }

    pub fn has_connections(&self) -> bool {
        self.entries
            .values()
            .any(|entry| entry.published.lock().is_ok_and(|s| s.is_some()))
    }

    // A control process can exit even with no visible terminal. Never wait on an SSH
    // operation here, nor destroy the connection from the UI thread.
    pub fn expire_disconnected(&self) -> bool {
        let mut changed = false;
        for source in self.entries.values() {
            if let Ok(mut lock) = source.connection.try_lock()
                && let Some(connection) = lock.as_mut()
            {
                connection.check_network();
                if !connection.alive() {
                    source.shared_port.store(0, Ordering::Release);
                    changed |= source.published.lock().unwrap().take().is_some();
                } else if connection.shared_port().is_none() {
                    changed |= source.shared_port.swap(0, Ordering::AcqRel) != 0;
                }
            }
        }
        changed
    }

    pub fn syncing(&self, host: &str) -> bool {
        self.entries
            .get(host)
            .is_some_and(|h| h.syncing.load(Ordering::Acquire))
    }

    pub fn cancel(&mut self, id: usize) {
        self.pending.remove(&id);
    }

    /// Coalesced by `Recovery`: at most one probe for a machine at a time.
    pub(crate) fn probe(&self, host: &str, probe: u64, waker: SharedWaker) -> bool {
        let Some(source) = self.entries.get(host).cloned() else {
            return false;
        };
        let tx = self.tx.clone();
        let host = host.to_owned();
        std::thread::spawn(move || {
            let (connection, result) = source.probe();
            let _ = tx.send(Update {
                host,
                source,
                id: 0,
                request: Weak::new(),
                event: Event::Health {
                    probe,
                    connection,
                    result,
                },
            });
            wake(&waker);
        });
        true
    }

    pub fn share(&self, machine: &Machine, waker: SharedWaker) {
        let Some(source) = self.entries.get(&machine.id).cloned() else {
            return;
        };
        let tx = self.tx.clone();
        let host = machine.id.clone();
        let requested = source.share.lock().unwrap().next(machine.share_network);
        let share = machine.network_share();
        std::thread::spawn(move || {
            let mut slot = source.connection.lock().unwrap();
            if *source.share.lock().unwrap() != requested {
                return;
            }
            if let Some(connection) = slot.as_mut() {
                let error = connection.share(share).err();
                source
                    .shared_port
                    .store(connection.shared_port().unwrap_or(0), Ordering::Release);
                drop(slot);
                let _ = tx.send(Update {
                    host,
                    source,
                    id: 0,
                    request: Weak::new(),
                    event: Event::Share { requested, error },
                });
                wake(&waker);
            }
        });
    }
}

struct Request {
    colors: crate::queries::Colors,
    id: usize,
    page: WorkPage,
    machine: Machine,
    size: (u16, u16),
    cwd: PathBuf,
    previous: Option<SessionId>,
    recovering: bool,
    initialize: bool,
    inherit: Option<SessionId>,
    pending: Weak<()>,
    waker: SharedWaker,
}

impl Request {
    fn open(&self, source: &Shared, progress: impl Fn(&str)) -> Result<Option<Opened>, String> {
        let check_pending = || {
            self.pending
                .upgrade()
                .map(|_| ())
                .ok_or(tr!("host.cancelled"))
        };
        let (link, home) = source.prepare(&self.machine, true, &progress, check_pending)?;
        let mut machine = self.machine.clone();
        machine.share_network = source.share.lock().unwrap().enabled;
        let mut client = link.client()?;
        let existing = if let Some(previous) = self.previous {
            progress(tr!("host.resume"));
            let list = client.list().map_err(|e| tr!("host.list", error = e))?;
            list.into_iter().find(|i| i.id == previous)
        } else {
            None
        };
        if self.recovering && existing.is_none() {
            return Ok(None);
        }
        let created = existing.is_none();
        let info = if let Some(info) = existing {
            info
        } else {
            check_pending()?;
            progress(tr!("host.creating"));
            // A plain shell does not necessarily emit OSC 7. Its cached
            // prompt directory may still be the original working directory.
            let inherited = if let Some(parent) = self.inherit {
                client
                    .list()
                    .map_err(|e| tr!("host.cwd", error = e))?
                    .into_iter()
                    .find(|i| i.id == parent)
                    .and_then(|i| i.cwd)
            } else {
                None
            };
            let cwd = inherited
                .unwrap_or_else(|| home.join(self.cwd.strip_prefix("~").unwrap_or(&self.cwd)));
            check_pending()?;
            let mut env = machine.network_share().map(|s| s.env()).unwrap_or_default();
            env.push(("TERM_PROGRAM".into(), "Retty".into()));
            env.extend(self.page.env.iter().map(|(k, v)| (k.clone(), v.clone())));
            client
                .create_with_colors(
                    CreateSpec {
                        cwd: Some(cwd),
                        size: Size {
                            rows: self.size.0.clamp(2, 200),
                            cols: self.size.1.clamp(10, 400),
                        },
                        env,
                        ..Default::default()
                    },
                    link.modern().then_some(self.colors),
                )
                .map_err(|e| tr!("host.create", error = e))?
        };
        let session = TerminalSession::from_daemon(
            self.id,
            self.page.id.clone(),
            info.initial_cwd.clone(),
            self.machine.target().display_name(),
            (info.size.rows, info.size.cols),
            info.pid,
            true,
            |frames, ended| link.open_guarded(&info, frames, ended, source.clone()),
            self.waker.clone(),
        );
        let mut session = match session {
            Ok(session) => session,
            Err(e) => {
                if created {
                    link.close(info.id);
                }
                return Err(e);
            }
        };
        session.hosted_remote = true;
        Ok(Some(Opened {
            session: Some(Box::new(session)),
            created,
            run_init: created && self.initialize,
        }))
    }
}

impl AppState {
    pub fn connect_remote(&mut self, id: usize) {
        self.connect_remote_from(id, None, true);
    }

    pub(crate) fn connect_remote_from(
        &mut self,
        id: usize,
        inherit: Option<SessionId>,
        initialize: bool,
    ) {
        self.connect_mode(id, inherit, false, initialize);
    }

    pub(crate) fn recover_remote(&mut self, id: usize) {
        self.connect_mode(id, None, true, false);
    }

    fn connect_mode(
        &mut self,
        id: usize,
        inherit: Option<SessionId>,
        recovering: bool,
        initialize: bool,
    ) {
        let Some(session) = self.session(id) else {
            return;
        };
        if !session.hosted_remote || matches!(session.status(), SessionStatus::Connecting(_)) {
            return;
        }
        let Some(page) = self.config.page(&session.page_id).cloned() else {
            return;
        };
        let Some(machine) = self.config.machine(&page.machine_id).cloned() else {
            return;
        };
        let host = machine.id.clone();
        let pending = Arc::new(());
        let request = Request {
            colors: self.terminal_colors(),
            pending: Arc::downgrade(&pending),
            id,
            page,
            machine,
            size: session.size(),
            cwd: session.cwd.clone(),
            previous: session.daemon_id(),
            recovering,
            initialize,
            inherit,
            waker: self.wake.clone(),
        };
        self.session_mut(id)
            .unwrap()
            .disconnect(SessionStatus::Connecting(tr!("host.connecting").into()));
        self.hosts.pending.insert(id, pending);
        let source = self
            .hosts
            .entries
            .entry(host.clone())
            .or_insert_with(|| Host::new(request.machine.share_network))
            .clone();
        let tx = self.hosts.tx.clone();
        let result = std::thread::Builder::new()
            .name(format!("retty-connect-{id}"))
            .spawn(move || {
                let send = |event| {
                    let _ = tx.send(Update {
                        host: host.clone(),
                        source: source.clone(),
                        id,
                        request: request.pending.clone(),
                        event,
                    });
                    wake(&request.waker);
                };
                match request.open(&source, |message| send(Event::Progress(message.into()))) {
                    Ok(Some(opened)) => send(Event::Ready(opened)),
                    Ok(None) => send(Event::Missing),
                    Err(error) => send(Event::Failed(error)),
                }
            });
        if let Err(e) = result {
            self.hosts.cancel(id);
            self.session_mut(id)
                .unwrap()
                .disconnect(SessionStatus::Lost(e.to_string()));
        }
    }

    /// Connect one explicitly selected server while staying in the inbox.
    pub fn sync_inbox(&mut self, host: &str) {
        let Some(machine) = self.config.machine(host).cloned() else {
            return;
        };
        if self.inbox.watching(host) || machine.is_local() || !machine.remote_daemon {
            return;
        }
        let source = self
            .hosts
            .entries
            .entry(host.to_owned())
            .or_insert_with(|| Host::new(machine.share_network))
            .clone();
        if source.syncing.swap(true, Ordering::AcqRel) {
            return;
        }
        let tx = self.hosts.tx.clone();
        let waker = self.wake.clone();
        std::thread::spawn(move || {
            let result = source
                .prepare(&machine, false, |_| {}, || Ok(()))
                .map(|(link, _)| link.socket);
            let _ = tx.send(Update {
                host: machine.id,
                source,
                id: 0,
                request: Weak::new(),
                event: Event::Inbox(result),
            });
            wake(&waker);
        });
    }

    pub fn inbox_only(&self, host: &str) -> bool {
        !self.sessions.iter().any(|s| {
            s.hosted_remote
                && (s.alive() || matches!(s.status(), SessionStatus::Connecting(_)))
                && self
                    .config
                    .page(&s.page_id)
                    .is_some_and(|p| p.machine_id == host)
        }) && !self.forwards.list().iter().any(|m| m.machine_id == host)
    }

    /// Make-Before-Break live route switch (or explicit route connect when offline).
    /// Builds the replacement SSH tunnel in the background, verifies it reaches the
    /// exact same running `retty-daemon`, pre-attaches all active terminals, and swaps
    /// atomically without closing any tab or dropping scrollback.
    pub fn switch_route(&mut self, host: &str, route_id: &str) {
        let Some(machine) = self.config.machine(host).cloned() else {
            return;
        };
        if machine.is_local() {
            return;
        }
        if !machine.remote_daemon {
            self.warn(tr!("route.needsDaemon"));
            return;
        }
        let Some(target_route) = machine.route_by_id(route_id) else {
            return;
        };
        if self.hosts.connected(host)
            && self.hosts.route_id(host).as_deref() == Some(target_route.id.as_str())
        {
            return;
        }
        let source = self
            .hosts
            .entries
            .entry(host.to_owned())
            .or_insert_with(|| Host::new(machine.share_network))
            .clone();
        let token = Arc::new(());
        let request = Arc::downgrade(&token);
        self.hosts
            .route_switches
            .insert(host.to_owned(), (target_route.id.clone(), token));
        let tracked: Vec<(usize, String, SessionId)> = self
            .sessions
            .iter()
            .filter(|s| {
                s.hosted_remote
                    && (s.alive()
                        || matches!(s.status(), SessionStatus::Dormant | SessionStatus::Lost(_)))
                    && self
                        .config
                        .page(&s.page_id)
                        .is_some_and(|p| p.machine_id == host)
            })
            .filter_map(|s| Some((s.id, s.page_id.clone(), s.daemon_id()?)))
            .collect();
        let route_label = target_route.display_label(&crate::i18n::APP);
        let tx = self.hosts.tx.clone();
        let waker = self.wake.clone();
        let host_id = host.to_owned();
        let _ = std::thread::Builder::new()
            .name(format!("retty-switch-{host_id}"))
            .spawn(move || {
                let fail = |error: String| {
                    let _ = tx.send(Update {
                        host: host_id.clone(),
                        source: Arc::clone(&source),
                        id: 0,
                        request: request.clone(),
                        event: Event::RouteSwitchFailed {
                            route_label: route_label.clone(),
                            error,
                        },
                    });
                    wake(&waker);
                };
                if request.upgrade().is_none() {
                    return;
                }
                // Defer reverse-SOCKS binding until the atomic swap below so
                // dialing the new tunnel never collides with old_conn's listen port.
                let mut dial_machine = machine.clone();
                dial_machine.share_network = false;
                let mut new_conn =
                    match Connection::connect_route(&dial_machine, &target_route, |_| {}) {
                        Ok(conn) => conn,
                        Err(error) => {
                            fail(error);
                            return;
                        }
                    };
                if request.upgrade().is_none() {
                    return;
                }
                let remote_sessions = match new_conn.link.sessions() {
                    Ok(list) => list,
                    Err(error) => {
                        fail(error);
                        return;
                    }
                };
                // Verify same host / same daemon before touching the live connection.
                let mismatch = {
                    let mut slot = source.connection.lock().unwrap();
                    if let Some(old_conn) = slot.as_mut()
                        && old_conn.alive()
                    {
                        let same_info = match (&old_conn.link.info, &new_conn.link.info) {
                            (Some(old), Some(new)) => {
                                old.pid == new.pid
                                    && old.build == new.build
                                    && old_conn.home == new_conn.home
                            }
                            _ => false,
                        };
                        let all_tracked_present = tracked
                            .iter()
                            .all(|(_, _, sid)| remote_sessions.iter().any(|info| info.id == *sid));
                        !(same_info && all_tracked_present)
                    } else {
                        false
                    }
                };
                if mismatch {
                    fail(tr!("route.mismatch").into());
                    return;
                }
                let share_enabled = source.share.lock().unwrap().enabled;
                // Pre-attach every tracked session on the new tunnel before swapping.
                let mut reattached = Vec::new();
                for (local_id, page_id, sid) in &tracked {
                    let Some(info) = remote_sessions.iter().find(|info| info.id == *sid) else {
                        continue;
                    };
                    let Ok(mut session) = TerminalSession::from_daemon(
                        *local_id,
                        page_id.clone(),
                        info.initial_cwd.clone(),
                        machine.target().display_name(),
                        (info.size.rows, info.size.cols),
                        info.pid,
                        true,
                        |frames, ended| {
                            new_conn
                                .link
                                .open_guarded(info, frames, ended, Arc::clone(&source))
                        },
                        waker.clone(),
                    ) else {
                        continue;
                    };
                    session.hosted_remote = true;
                    reattached.push((*local_id, Box::new(session)));
                }
                let socket = new_conn.link.socket.clone();
                let swapped = {
                    let mut slot = source.connection.lock().unwrap();
                    if request.upgrade().is_none() {
                        None
                    } else {
                        // Hand off the reverse SOCKS listener before dropping the
                        // old master so the remote listen port is freed cleanly
                        // while terminal streams stay alive until UI reattach.
                        if share_enabled {
                            if let Some(old_conn) = slot.as_mut() {
                                let _ = old_conn.share(None);
                            }
                            let mut share_machine = machine.clone();
                            share_machine.share_network = true;
                            let _ = new_conn.share(share_machine.network_share());
                        }
                        let risk = new_conn.logout_risk();
                        source.logout_risk.store(risk, Ordering::Release);
                        source
                            .shared_port
                            .store(new_conn.shared_port().unwrap_or(0), Ordering::Release);
                        *source.published.lock().unwrap() =
                            Some(PublishedHost::from_connection(&new_conn));
                        let previous = slot.replace(new_conn);
                        source.connection_revision.fetch_add(1, Ordering::AcqRel);
                        Some(previous)
                    }
                };
                let Some(previous) = swapped else {
                    return;
                };
                let _ = tx.send(Update {
                    host: host_id,
                    source,
                    id: 0,
                    request,
                    event: Event::RouteSwitched(Box::new(RouteSwitched {
                        route_label,
                        socket,
                        sessions: reattached,
                        previous,
                    })),
                });
                wake(&waker);
            });
    }

    /// Auto-provisions the built-in relay inside the Jump Server's `retty-daemon`
    /// (and, if the target intranet host is currently connected, inside the target's
    /// `retty-daemon` as well) so neither machine needs manual foreground relay commands.
    pub fn provision_jump_relay(
        &mut self,
        target_host_id: &str,
        jump_machine_id: &str,
        relay: &crate::config::RelayRoute,
    ) {
        let Some(jump_machine) = self.config.machine(jump_machine_id).cloned() else {
            return;
        };
        if jump_machine.is_local() || !jump_machine.remote_daemon || !relay.is_valid() {
            return;
        }
        let jump_name = jump_machine.name.clone();
        let jump_source = self
            .hosts
            .entries
            .entry(jump_machine.id.clone())
            .or_insert_with(|| Host::new(jump_machine.share_network))
            .clone();
        let target_source = self.hosts.entries.get(target_host_id).cloned();
        let listen_port = relay
            .server
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(retty_net::relay::DEFAULT_RELAY_PORT);
        let listen = format!("0.0.0.0:{listen_port}");
        let relay = relay.clone();
        let tx = self.hosts.tx.clone();
        let waker = self.wake.clone();
        let host_id = target_host_id.to_owned();

        let _ = std::thread::Builder::new()
            .name("retty-relay-provision".into())
            .spawn(move || {
                let notify = |ok: bool, message: String| {
                    let _ = tx.send(Update {
                        host: host_id.clone(),
                        source: Arc::clone(&jump_source),
                        id: 0,
                        request: Weak::new(),
                        event: Event::RelayProvisioned { ok, message },
                    });
                    wake(&waker);
                };

                // 1. Enable the built-in Jump Relay Server inside the jump machine's daemon.
                let jump_result: Result<(), String> = (|| {
                    let existing_socket = {
                        let mut slot = jump_source.connection.lock().unwrap();
                        slot.as_mut()
                            .and_then(|c| c.alive().then(|| c.link.socket.clone()))
                    };
                    if let Some(socket) = existing_socket {
                        let mut client =
                            retty_daemon::Client::connect(&socket).map_err(|e| e.to_string())?;
                        client
                            .set_relay_server(true, Some(listen.clone()), Some(relay.token.clone()))
                            .map_err(|e| e.to_string())?;
                        return Ok(());
                    }
                    let conn = Connection::connect(&jump_machine, |_| {})?;
                    let mut client = conn.link.client()?;
                    client
                        .set_relay_server(true, Some(listen.clone()), Some(relay.token.clone()))
                        .map_err(|e| e.to_string())?;
                    Ok(())
                })();

                if let Err(error) = jump_result {
                    notify(
                        false,
                        tr!(
                            "machine.relayProvisionFailed",
                            jump = jump_name,
                            error = error
                        ),
                    );
                    return;
                }

                // 2. If the target intranet host is currently connected in Retty,
                // immediately persist & start its outbound mirror agent inside its daemon too.
                let target_ok = target_source
                    .and_then(|src| {
                        let mut slot = src.connection.lock().unwrap();
                        slot.as_mut()
                            .and_then(|c| c.alive().then(|| c.link.socket.clone()))
                    })
                    .is_some_and(|socket| {
                        retty_daemon::Client::connect(&socket)
                            .and_then(|mut client| {
                                client.set_relay_agent(
                                    relay.server.clone(),
                                    relay.node.clone(),
                                    relay.token.clone(),
                                    None,
                                    false,
                                )
                            })
                            .is_ok()
                    });

                let message = if target_ok {
                    tr!("machine.relayProvisionBoth", jump = jump_name)
                } else {
                    tr!("machine.relayProvisionJumpOnly", jump = jump_name)
                };
                notify(true, message);
            });
    }

    pub(crate) fn upgrade_remote_daemon(&mut self, host: &str) {
        if self.hosts.upgrading.contains(host) {
            return;
        }
        let Some(source) = self.hosts.entries.get(host).cloned() else {
            return;
        };
        self.hosts.upgrading.insert(host.to_owned());
        let host = host.to_owned();
        let tx = self.hosts.tx.clone();
        let waker = self.wake.clone();
        let _ = std::thread::Builder::new()
            .name(format!("retty-upgrade-{host}"))
            .spawn(move || {
                let result = (|| {
                    let mut slot = source
                        .connection
                        .lock()
                        .map_err(|_| tr!("host.interrupted").to_owned())?;
                    let conn = slot
                        .as_mut()
                        .ok_or_else(|| tr!("session.disconnected").to_owned())?;
                    let info = conn.upgrade_daemon()?;
                    let identity = crate::core::host_lifecycle::HostIdentity {
                        socket: conn.link.socket.clone(),
                        daemon_pid: Some(info.pid),
                        daemon_protocol: Some(info.protocol),
                        daemon_build: Some(info.build.clone()),
                    };
                    *source.published.lock().unwrap() = Some(PublishedHost::from_connection(conn));
                    Ok((retty_daemon::short_build_id(&info.build), identity))
                })();
                let _ = tx.send(Update {
                    host,
                    source,
                    id: 0,
                    request: Weak::new(),
                    event: Event::DaemonUpgraded(result),
                });
                wake(&waker);
            });
    }

    fn remote_host_identity(
        &self,
        host: &str,
        socket: PathBuf,
    ) -> crate::core::host_lifecycle::HostIdentity {
        let published = self
            .hosts
            .entries
            .get(host)
            .and_then(|entry| entry.published.lock().ok()?.clone());
        crate::core::host_lifecycle::HostIdentity {
            socket,
            daemon_pid: published.as_ref().and_then(|p| p.daemon_pid),
            daemon_protocol: published.as_ref().and_then(|p| p.daemon_protocol),
            daemon_build: published.and_then(|p| p.daemon_build),
        }
    }

    pub fn disconnect_host(&mut self, host: &str) {
        self.apply_host_lifecycle(crate::core::host_lifecycle::HostEvent::Disconnected {
            host: host.to_owned(),
        });
        self.cancel_host_recovery(host);
        self.hosts.discovery.remove(host);
        self.hosts.route_switches.remove(host);
        self.hosts.upgrading.remove(host);
        self.hosts.startup_reconcile.remove(host);
        self.hosts.entries.remove(host);
        self.forwards.close_machine(host);
        let ids: Vec<usize> = self
            .sessions
            .iter()
            .filter(|session| {
                session.hosted_remote
                    && self
                        .config
                        .page(&session.page_id)
                        .is_some_and(|p| p.machine_id == host)
            })
            .map(|session| session.id)
            .collect();
        for id in ids {
            self.hosts.cancel(id);
            self.cancel_recovery(id);
            if let Some(session) = self.session_mut(id) {
                session.disconnect(SessionStatus::Dormant);
            }
        }
        self.save();
    }

    pub fn resume_page(&mut self) {
        for id in self.active_view().tabs {
            if self
                .session(id)
                .is_some_and(|s| matches!(s.status(), SessionStatus::Dormant))
            {
                self.connect_remote(id);
            }
        }
    }

    /// Probes every configured hosted-remote server in the background on startup
    /// for an already-running `retty-daemon`, reattaching saved tabs and adopting
    /// unclaimed running sessions without stealing focus or warning on offline hosts.
    pub fn discover_remote_daemons(&mut self) {
        const MAX_WORKERS: usize = 4;

        let candidates: Vec<Machine> = self
            .config
            .machines
            .iter()
            .filter(|m| !m.is_local() && m.remote_daemon && m.destination().is_some())
            .cloned()
            .collect();
        if candidates.is_empty() {
            return;
        }
        let mut jobs = VecDeque::new();
        for machine in candidates {
            let host = machine.id.clone();
            let active_now = self.hosts.connected(&host)
                || self.sessions.iter().any(|s| {
                    s.hosted_remote
                        && (s.alive() || matches!(s.status(), SessionStatus::Connecting(_)))
                        && self
                            .config
                            .page(&s.page_id)
                            .is_some_and(|p| p.machine_id == host)
                });
            if active_now {
                // The active startup page is already opening this host; reconcile
                // any other dormant pages or unclaimed daemon sessions once ready.
                self.hosts.startup_reconcile.insert(host);
                continue;
            }
            let source = self
                .hosts
                .entries
                .entry(host.clone())
                .or_insert_with(|| Host::new(machine.share_network))
                .clone();
            let token = Arc::new(());
            let weak = Arc::downgrade(&token);
            self.hosts.discovery.insert(host.clone(), token);
            jobs.push_back((host, machine, source, weak));
        }
        if jobs.is_empty() {
            return;
        }
        let workers = jobs.len().min(MAX_WORKERS);
        let queue = Arc::new(Mutex::new(jobs));
        for worker in 0..workers {
            let queue = Arc::clone(&queue);
            let tx = self.hosts.tx.clone();
            let waker = self.wake.clone();
            let _ = std::thread::Builder::new()
                .name(format!("retty-discover-{worker}"))
                .spawn(move || {
                    loop {
                        let next = queue.lock().unwrap().pop_front();
                        let Some((host, machine, source, request)) = next else {
                            break;
                        };
                        if request.upgrade().is_none() {
                            continue;
                        }
                        let Ok(Some(mut connection)) = Connection::probe_existing(&machine) else {
                            continue;
                        };
                        if request.upgrade().is_none() {
                            continue;
                        }
                        let has_running = connection.link.sessions().is_ok_and(|list| {
                            list.iter()
                                .any(|info| info.status == retty_daemon::Status::Running)
                        });
                        let has_outbox = connection
                            .link
                            .client()
                            .ok()
                            .and_then(|mut c| c.outbox().ok())
                            .is_some_and(|items| !items.is_empty());
                        if !has_running && !has_outbox {
                            continue;
                        }
                        let link = {
                            let Ok(mut slot) = source.connection.lock() else {
                                continue;
                            };
                            if request.upgrade().is_none() {
                                continue;
                            }
                            if slot.is_none() {
                                let risk = connection.logout_risk();
                                source.logout_risk.store(risk, Ordering::Release);
                                *source.published.lock().unwrap() =
                                    Some(PublishedHost::from_connection(&connection));
                                let share_enabled = source.share.lock().unwrap().enabled;
                                if share_enabled && has_running {
                                    let _ = connection.share(machine.network_share());
                                    source.shared_port.store(
                                        connection.shared_port().unwrap_or(0),
                                        Ordering::Release,
                                    );
                                }
                                let link = connection.link.clone();
                                *slot = Some(connection);
                                source.connection_revision.fetch_add(1, Ordering::AcqRel);
                                link
                            } else {
                                slot.as_ref().unwrap().link.clone()
                            }
                        };
                        if request.upgrade().is_none() {
                            continue;
                        }
                        if let Ok(Some(discovered)) =
                            discover_from_link(&link, &machine, &source, &waker)
                        {
                            let _ = tx.send(Update {
                                host,
                                source,
                                id: 0,
                                request,
                                event: Event::Discovered(discovered),
                            });
                            wake(&waker);
                        }
                    }
                });
        }
    }

    fn reconcile_connected_host(&mut self, host: &str, source: Shared) {
        let Some(machine) = self
            .config
            .machine(host)
            .cloned()
            .filter(|m| !m.is_local() && m.remote_daemon)
        else {
            return;
        };
        let token = Arc::new(());
        let request = Arc::downgrade(&token);
        self.hosts.discovery.insert(host.to_owned(), token);
        let tx = self.hosts.tx.clone();
        let waker = self.wake.clone();
        let host = host.to_owned();
        let _ = std::thread::Builder::new()
            .name("retty-reconcile".into())
            .spawn(move || {
                let link = {
                    let Ok(slot) = source.connection.lock() else {
                        return;
                    };
                    slot.as_ref().map(|c| c.link.clone())
                };
                let Some(link) = link else {
                    return;
                };
                if request.upgrade().is_none() {
                    return;
                }
                if let Ok(Some(discovered)) = discover_from_link(&link, &machine, &source, &waker) {
                    let _ = tx.send(Update {
                        host,
                        source,
                        id: 0,
                        request,
                        event: Event::Discovered(discovered),
                    });
                    wake(&waker);
                }
            });
    }

    fn apply_discovered(&mut self, host: &str, discovered: Discovered) {
        let Some(machine) = self
            .config
            .machine(host)
            .cloned()
            .filter(|m| !m.is_local() && m.remote_daemon)
        else {
            return;
        };
        let identity = self.remote_host_identity(host, discovered.socket);
        self.apply_host_lifecycle(crate::core::host_lifecycle::HostEvent::Connected {
            host: host.to_owned(),
            machine_name: machine.name.clone(),
            identity,
        });
        let mut attached: HashSet<SessionId> = self
            .sessions
            .iter()
            .filter(|s| {
                s.hosted_remote
                    && (s.alive() || matches!(s.status(), SessionStatus::Connecting(_)))
                    && self
                        .config
                        .page(&s.page_id)
                        .is_some_and(|p| p.machine_id == host)
            })
            .filter_map(TerminalSession::daemon_id)
            .collect();
        let mut modified = false;
        for (daemon_id, mut fresh) in discovered.sessions {
            if !attached.insert(daemon_id) {
                continue;
            }
            if let Some(existing_id) = self
                .sessions
                .iter()
                .find(|s| {
                    s.hosted_remote
                        && s.daemon_id() == Some(daemon_id)
                        && self
                            .config
                            .page(&s.page_id)
                            .is_some_and(|p| p.machine_id == host)
                })
                .map(|s| s.id)
                && let Some(slot) = self.session_mut(existing_id)
            {
                fresh.id = slot.id;
                fresh.page_id = slot.page_id.clone();
                slot.reattach(*fresh);
                if self.focused_id() == Some(existing_id) {
                    self.focus_requested = true;
                }
                modified = true;
                continue;
            }
            let root_id = match self
                .config
                .pages
                .iter()
                .find(|p| p.machine_id == host && p.is_root())
                .map(|p| p.id.clone())
            {
                Some(id) => id,
                None => {
                    let page = WorkPage::default_for(&machine);
                    let id = page.id.clone();
                    self.config.pages.push(page);
                    id
                }
            };
            let new_id = self.next_id;
            self.next_id += 1;
            fresh.id = new_id;
            fresh.page_id = root_id.clone();
            self.sessions.push(*fresh);
            let view = self.pages.entry(root_id).or_default();
            view.tabs.push(new_id);
            view.active.get_or_insert(new_id);
            modified = true;
        }
        if modified {
            self.save();
        }
    }

    pub(crate) fn retry_share(&mut self, host: &str) {
        if let Some((id, previous)) = &self.hosts.last_share_error
            && id == host
        {
            if self.notice.as_deref() == Some(previous.as_str()) {
                self.notice = None;
            }
            self.hosts.last_share_error = None;
        }
    }

    fn share_failed(&mut self, host: &str, requested: bool, error: String) {
        if let Some(machine) = self.config.machines.iter_mut().find(|m| m.id == host)
            && machine.share_network == requested
        {
            machine.share_network = !requested;
            self.hosts.last_share_error = Some((host.to_owned(), error.clone()));
            self.warn(error);
            self.save();
        }
    }

    pub fn poll_hosts(&mut self) -> bool {
        let mut changed = false;
        while let Ok(Update {
            host,
            source,
            id,
            request,
            event,
        }) = self.hosts.rx.try_recv()
        {
            if !self
                .hosts
                .entries
                .get(&host)
                .is_some_and(|entry| Arc::ptr_eq(entry, &source))
            {
                continue;
            }
            changed = true;
            if let Event::Inbox(result) = event {
                source.syncing.store(false, Ordering::Release);
                if let Some(machine) = self.config.machine(&host) {
                    let machine_name = machine.name.clone();
                    match result {
                        Ok(socket) => {
                            let identity = self.remote_host_identity(&host, socket);
                            self.apply_host_lifecycle(
                                crate::core::host_lifecycle::HostEvent::Connected {
                                    host: host.clone(),
                                    machine_name,
                                    identity,
                                },
                            );
                        }
                        Err(error) => {
                            self.warn(tr!("host.inbox", name = machine_name, error = error))
                        }
                    }
                }
                continue;
            }
            if let Event::Share { requested, error } = event {
                let current = *source.share.lock().unwrap();
                if let Some(error) = error
                    && current == requested
                    && self
                        .config
                        .machine(&host)
                        .is_some_and(|m| m.share_network == requested.enabled)
                {
                    source.share.lock().unwrap().next(!requested.enabled);
                    self.share_failed(&host, requested.enabled, error);
                }
                continue;
            }
            if let Event::DaemonUpgraded(result) = event {
                self.hosts.upgrading.remove(&host);
                match result {
                    Ok((version, identity)) => {
                        if let Some(machine) = self.config.machine(&host) {
                            let machine_name = machine.name.clone();
                            self.apply_host_lifecycle(
                                crate::core::host_lifecycle::HostEvent::DaemonUpgraded {
                                    host: host.clone(),
                                    machine_name,
                                    identity,
                                },
                            );
                        }
                        self.acknowledge(tr!("daemon.upgraded", version = version));
                    }
                    Err(error) => self.warn(error),
                }
                continue;
            }
            if let Event::RouteSwitched(switched) = event {
                let valid = self
                    .hosts
                    .route_switches
                    .get(&host)
                    .is_some_and(|(_, token)| {
                        request
                            .upgrade()
                            .is_some_and(|req| Arc::ptr_eq(&req, token))
                    });
                if valid {
                    self.hosts.route_switches.remove(&host);
                    self.cancel_host_recovery(&host);
                    let mut handled = HashSet::new();
                    for (local_id, fresh) in switched.sessions {
                        handled.insert(local_id);
                        if let Some(slot) = self.session_mut(local_id) {
                            let saved_scroll = slot.scroll_offset();
                            slot.reattach(*fresh);
                            if saved_scroll > 0 {
                                slot.scroll_to(saved_scroll);
                            }
                            if self.focused_id() == Some(local_id) {
                                self.focus_requested = true;
                            }
                        }
                    }
                    // Also resume any dormant/lost tabs on this host over the newly established tunnel.
                    let pending_tabs: Vec<usize> = self
                        .sessions
                        .iter()
                        .filter(|s| {
                            !handled.contains(&s.id)
                                && s.hosted_remote
                                && matches!(
                                    s.status(),
                                    SessionStatus::Dormant | SessionStatus::Lost(_)
                                )
                                && self
                                    .config
                                    .page(&s.page_id)
                                    .is_some_and(|p| p.machine_id == host)
                        })
                        .map(|s| s.id)
                        .collect();
                    for tab_id in pending_tabs {
                        self.connect_remote(tab_id);
                    }
                    if let Some(machine) = self.config.machine(&host) {
                        let machine_name = machine.name.clone();
                        let identity = self.remote_host_identity(&host, switched.socket);
                        self.apply_host_lifecycle(
                            crate::core::host_lifecycle::HostEvent::RouteSwitched {
                                host: host.clone(),
                                machine_name: machine_name.clone(),
                                identity,
                            },
                        );
                        self.acknowledge(tr!(
                            "route.switched",
                            name = machine_name,
                            route = switched.route_label
                        ));
                    }
                }
                if let Some(previous) = switched.previous {
                    // Tear down the replaced SSH master off the UI thread after
                    // every live terminal has already reattached to the new socket.
                    let _ = std::thread::Builder::new()
                        .name("retty-route-close".into())
                        .spawn(move || drop(previous));
                }
                continue;
            }
            if let Event::RouteSwitchFailed { route_label, error } = event {
                let valid = self
                    .hosts
                    .route_switches
                    .get(&host)
                    .is_some_and(|(_, token)| {
                        request
                            .upgrade()
                            .is_some_and(|req| Arc::ptr_eq(&req, token))
                    });
                if valid {
                    self.hosts.route_switches.remove(&host);
                    self.warn(tr!(
                        "route.switchFailed",
                        route = route_label,
                        error = error
                    ));
                }
                continue;
            }
            if let Event::RelayProvisioned { ok, message } = event {
                if ok {
                    self.acknowledge(message);
                } else {
                    self.warn(message);
                }
                continue;
            }
            if let Event::Discovered(discovered) = event {
                let valid = self.hosts.discovery.get(&host).is_some_and(|token| {
                    request
                        .upgrade()
                        .is_some_and(|req| Arc::ptr_eq(&req, token))
                });
                if valid {
                    self.hosts.discovery.remove(&host);
                    self.apply_discovered(&host, discovered);
                }
                continue;
            }
            if let Event::Health {
                probe,
                connection,
                result,
            } = event
            {
                let current = source.connection_revision.load(Ordering::Acquire) == connection;
                self.finish_probe(&host, probe, current, result);
                continue;
            }
            let valid_request = self.hosts.pending.get(&id).is_some_and(|pending| {
                request
                    .upgrade()
                    .is_some_and(|request| Arc::ptr_eq(&request, pending))
            });
            if !valid_request {
                continue;
            }
            if !matches!(event, Event::Progress(_)) {
                self.hosts.cancel(id);
            }
            let Some(slot) = self.session_mut(id) else {
                continue;
            };
            match event {
                Event::Progress(message) => slot.disconnect(SessionStatus::Connecting(message)),
                Event::Missing => slot.disconnect(SessionStatus::Missing),
                Event::Failed(e) => slot.disconnect(SessionStatus::Lost(e)),
                Event::Ready(mut opened) => {
                    let rebuilt = opened.created && slot.daemon_id().is_some();
                    slot.reattach(*opened.session.take().unwrap());
                    let socket = slot.daemon().map(|s| s.socket.clone());
                    if rebuilt {
                        self.reset_terminal_paste(id);
                        self.selections.remove(&id);
                        self.bells_seen.remove(&id);
                        #[cfg(unix)]
                        self.signals_seen.remove(&id);
                        self.notify_session_removed(id);
                    }
                    if let Some(socket) = socket
                        && let Some(machine) = self.config.machine(&host)
                    {
                        let machine_name = machine.name.clone();
                        let identity = self.remote_host_identity(&host, socket);
                        self.apply_host_lifecycle(
                            crate::core::host_lifecycle::HostEvent::Connected {
                                host: host.clone(),
                                machine_name,
                                identity,
                            },
                        );
                    }
                    if opened.run_init
                        && let Some(session) = self.session(id)
                        && let Some(page) = self.config.page(&session.page_id)
                    {
                        for command in page.init.iter().filter(|cmd| !cmd.trim().is_empty()) {
                            session.send(format!("{}\r", command.trim_end()));
                        }
                    }
                    if rebuilt {
                        self.acknowledge(tr!("host.recreated"));
                    }
                    if source.warn_logout.swap(false, Ordering::AcqRel) {
                        self.warn(tr!("host.logout"));
                    }
                    if self.focused_id() == Some(id) {
                        self.focus_requested = true;
                    }
                    if self.hosts.startup_reconcile.remove(&host) {
                        self.reconcile_connected_host(&host, source.clone());
                    }
                    self.save();
                }
                Event::Share { .. }
                | Event::Inbox(_)
                | Event::Discovered(_)
                | Event::RouteSwitched(_)
                | Event::RouteSwitchFailed { .. }
                | Event::RelayProvisioned { .. }
                | Event::DaemonUpgraded(_)
                | Event::Health { .. } => unreachable!(),
            }
        }
        changed
    }
}

fn discover_from_link(
    link: &crate::remote::DaemonLink,
    machine: &Machine,
    source: &Shared,
    waker: &SharedWaker,
) -> Result<Option<Discovered>, String> {
    let running: Vec<_> = link
        .sessions()?
        .into_iter()
        .filter(|info| info.status == retty_daemon::Status::Running)
        .collect();
    let has_outbox = link
        .client()
        .ok()
        .and_then(|mut c| c.outbox().ok())
        .is_some_and(|items| !items.is_empty());
    if running.is_empty() && !has_outbox {
        return Ok(None);
    }
    let display = machine.target().display_name();
    let mut sessions = Vec::with_capacity(running.len());
    for info in running {
        if let Ok(mut session) = TerminalSession::from_daemon(
            0,
            String::new(),
            info.initial_cwd.clone(),
            display.clone(),
            (info.size.rows, info.size.cols),
            info.pid,
            true,
            |frames, ended| link.open_guarded(&info, frames, ended, source.clone()),
            waker.clone(),
        ) {
            session.hosted_remote = true;
            sessions.push((info.id, Box::new(session)));
        }
    }
    if sessions.is_empty() && !has_outbox {
        return Ok(None);
    }
    Ok(Some(Discovered {
        socket: link.socket.clone(),
        sessions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn late_share_failures_cannot_cancel_a_retry_or_dismiss_other_notices() {
        let mut cfg = AppConfig::default();
        let mut machine = Machine::ssh("Test", "example.invalid");
        machine.share_network = true;
        let host = machine.id.clone();
        cfg.upsert_machine(machine);
        let mut state = AppState::with_config(cfg);
        let source = Host::new(false);
        state.hosts.entries.insert(host.clone(), source.clone());
        let mut desired = source.share.lock().unwrap();
        let first = desired.next(true);
        desired.next(false);
        let retry = desired.next(true);
        drop(desired);
        let reject = |s: &mut AppState, requested| {
            s.hosts
                .tx
                .send(Update {
                    host: host.clone(),
                    source: source.clone(),
                    id: 0,
                    request: Weak::new(),
                    event: Event::Share {
                        requested,
                        error: Some("refused".into()),
                    },
                })
                .unwrap();
            s.poll_hosts();
        };
        reject(&mut state, first);
        assert!(state.config.machine(&host).unwrap().share_network);
        assert!(state.notice.is_none());
        reject(&mut state, retry);
        assert!(!state.config.machine(&host).unwrap().share_network);
        assert_eq!(state.notice.as_deref(), Some("refused"));
        state.retry_share("another");
        assert_eq!(state.notice.as_deref(), Some("refused"));
        state.warn("different failure");
        state.retry_share(&host);
        assert_eq!(state.notice.as_deref(), Some("different failure"));
    }

    #[test]
    fn late_terminal_updates_cannot_overtake_a_new_request() {
        let machine = Machine::ssh("request-generation", "example.invalid");
        let host = machine.id.clone();
        let page = crate::config::WorkPage::new("request-generation", &machine);
        let page_id = page.id.clone();
        let mut config = AppConfig::default();
        config.upsert_machine(machine);
        config.pages.push(page);
        let mut state = AppState::with_config(config);
        state.sessions.push(TerminalSession::pending(
            7,
            page_id,
            "/tmp".into(),
            "ssh".into(),
            Some(SessionId::new_v4()),
        ));
        let source = Host::new(false);
        state.hosts.entries.insert(host.clone(), source.clone());
        let old = Arc::new(());
        let current = Arc::new(());
        state.hosts.pending.insert(7, current.clone());
        for (request, event) in [
            (Arc::downgrade(&old), Event::Progress("old request".into())),
            (
                Arc::downgrade(&current),
                Event::Progress("current request".into()),
            ),
            (Arc::downgrade(&old), Event::Failed("old failure".into())),
        ] {
            state
                .hosts
                .tx
                .send(Update {
                    host: host.clone(),
                    source: source.clone(),
                    id: 7,
                    request,
                    event,
                })
                .unwrap();
        }
        state.poll_hosts();
        assert!(matches!(
            state.session(7).unwrap().status(),
            SessionStatus::Connecting(message) if message == "current request"
        ));
        assert!(state.hosts.pending.contains_key(&7));
    }

    #[test]
    fn startup_discovery_reattaches_saved_and_adopts_unclaimed_without_stealing_focus() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("remote-daemon.sock");
        let path = socket.clone();
        let handle = std::thread::spawn(move || retty_daemon::run_blocking(&path));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let link = loop {
            if let Ok(link) = crate::remote::DaemonLink::connect(socket.clone()) {
                break link;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for test daemon"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let machine = Machine::ssh("prod", "prod.invalid");
        let host = machine.id.clone();

        // Idle daemon with 0 running sessions and 0 queued files must not surface.
        let source = Host::new(false);
        let idle = discover_from_link(&link, &machine, &source, &SharedWaker::default()).unwrap();
        assert!(idle.is_none());

        // Spawn two running remote sessions: one previously saved on a secondary page,
        // and one completely unclaimed session running on the server.
        let mut client = link.client().unwrap();
        let saved_info = client
            .create(CreateSpec {
                shell: Some("/bin/sh".into()),
                cwd: Some(dir.path().to_path_buf()),
                size: Size { rows: 24, cols: 80 },
                ..Default::default()
            })
            .unwrap();
        let unclaimed_info = client
            .create(CreateSpec {
                shell: Some("/bin/sh".into()),
                cwd: Some(dir.path().to_path_buf()),
                size: Size { rows: 24, cols: 80 },
                ..Default::default()
            })
            .unwrap();

        let mut config = AppConfig {
            persist_sessions: false,
            ..AppConfig::default()
        };
        config.machines[0].shell = Some("/bin/sh".into());
        config.pages[0].cwd = dir.path().to_path_buf();
        let secondary_page = WorkPage::new("logs", &machine);
        let secondary_page_id = secondary_page.id.clone();
        config.upsert_machine(machine.clone());
        config.pages.push(secondary_page);
        let mut state = AppState::with_config(config);
        state.add_terminal();
        let local_focus = state.focused_id().unwrap();
        let local_page = state.active_page_id();

        // Add a dormant saved tab for `saved_info.id` on the secondary page.
        let saved_tab_id = state.next_id;
        state.next_id += 1;
        state.sessions.push(TerminalSession::pending(
            saved_tab_id,
            secondary_page_id.clone(),
            dir.path().to_path_buf(),
            "ssh".into(),
            Some(saved_info.id),
        ));
        state
            .pages
            .entry(secondary_page_id.clone())
            .or_default()
            .tabs
            .push(saved_tab_id);
        assert!(!state.machine_active(&host));

        let discovered = discover_from_link(&link, &machine, &source, &state.wake)
            .unwrap()
            .expect("expected live sessions to be discovered");
        assert_eq!(discovered.sessions.len(), 2);

        let token = Arc::new(());
        state.hosts.entries.insert(host.clone(), source.clone());
        state.hosts.discovery.insert(host.clone(), token.clone());
        state
            .hosts
            .tx
            .send(Update {
                host: host.clone(),
                source: source.clone(),
                id: 0,
                request: Arc::downgrade(&token),
                event: Event::Discovered(discovered),
            })
            .unwrap();
        assert!(state.poll_hosts());

        // Focus stays on the local terminal; remote machine now surfaces in sidebar.
        assert_eq!(state.active_page_id(), local_page);
        assert_eq!(state.focused_id(), Some(local_focus));
        assert!(state.machine_active(&host));

        // Saved tab reattached cleanly to its original daemon session id.
        let reattached = state.session(saved_tab_id).unwrap();
        assert!(reattached.alive());
        assert_eq!(reattached.daemon_id(), Some(saved_info.id));
        assert_eq!(reattached.page_id, secondary_page_id);

        // Unclaimed session was adopted onto the machine's newly created root page.
        let root_page = state
            .config
            .pages
            .iter()
            .find(|p| p.machine_id == host && p.is_root())
            .expect("root page created for adopted session");
        let adopted = state
            .sessions
            .iter()
            .find(|s| s.daemon_id() == Some(unclaimed_info.id))
            .expect("unclaimed session adopted");
        assert!(adopted.alive());
        assert_eq!(adopted.page_id, root_page.id);
        assert!(state.pages[&root_page.id].tabs.contains(&adopted.id));

        client.shutdown(true).unwrap();
        let _ = handle.join();
    }
}
