//! Non-blocking machine connections. A shared lock serializes bootstrap and SSH
//! changes per machine, never on the Rune thread. No input is queued during login.
mod direct;

use std::collections::HashMap;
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

// The UI reads published metadata only. Opening another tab must not hide
// a live master or make a link fall back to a different SSH connection.
struct Host {
    connection: Mutex<Option<Connection>>,
    published: Mutex<Option<(PathBuf, String)>>,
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
            *self.published.lock().unwrap() =
                Some((connection.control(), connection.description.clone()));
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

enum Event {
    Progress(String),
    Ready(Opened),
    Missing,
    Inbox(Result<PathBuf, String>),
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
    last_share_error: Option<(String, String)>,
    entries: HashMap<String, Shared>,
    pending: HashMap<usize, Arc<()>>,
    tx: mpsc::Sender<Update>,
    rx: mpsc::Receiver<Update>,
}

impl Default for Hosts {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            direct: HashMap::new(),
            last_share_error: None,
            entries: HashMap::new(),
            pending: HashMap::new(),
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
                .0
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
                .1
                .clone(),
        )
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

    pub fn disconnect_host(&mut self, host: &str) {
        self.inbox.disconnect(host);
        self.cancel_host_recovery(host);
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
                    match result {
                        Ok(socket) => self.inbox.watch(&host, &machine.name, socket),
                        Err(error) => {
                            self.warn(tr!("host.inbox", name = machine.name, error = error))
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
                        self.deferred.remove(&id);
                        self.selections.remove(&id);
                        self.bells_seen.remove(&id);
                        #[cfg(unix)]
                        self.signals_seen.remove(&id);
                    }
                    if let Some(socket) = socket
                        && let Some(machine) = self.config.machine(&host)
                    {
                        self.inbox.watch(&host, &machine.name, socket);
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
                    self.save();
                }
                Event::Share { .. } | Event::Inbox(_) | Event::Health { .. } => unreachable!(),
            }
        }
        changed
    }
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
}
