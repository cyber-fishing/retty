//! Non-blocking machine connections. A shared lock serializes bootstrap and SSH
//! changes per machine, never on the Rune thread. No input is queued during login.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};

use crate::app::AppState;
use crate::config::{Machine, WorkPage};
use crate::deploy::Connection;
use crate::terminal::{SessionStatus, SharedWaker, TerminalSession, wake};
use retty_daemon::{CreateSpec, SessionId, Size};

// The UI reads published metadata only. Opening another tab must not hide
// a live master or make a link fall back to a different SSH connection.
struct Host {
    connection: Mutex<Option<Connection>>,
    published: Mutex<Option<(PathBuf, String)>>,
    share: AtomicBool,
    syncing: AtomicBool,
}

type Shared = Arc<Host>;

impl Host {
    fn new(share: bool) -> Shared {
        Arc::new(Self {
            connection: Mutex::new(None),
            published: Mutex::new(None),
            share: AtomicBool::new(share),
            syncing: AtomicBool::new(false),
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
        // An SSH control process can outlive the service behind its Unix
        // socket. Probe the service before attempting to reuse the tunnel.
        let ready = slot.as_mut().is_some_and(|c| {
            c.alive()
                && c.link
                    .client()
                    .is_ok_and(|mut client| client.hello().is_ok_and(|hello| hello.compatible()))
        });
        let mut machine = machine.clone();
        machine.share_network = terminal && self.share.load(Ordering::Acquire);
        if !ready {
            *self.published.lock().unwrap() = None;
            *slot = None;
            check()?;
            let connection = Connection::connect(&machine, &progress)?;
            *self.published.lock().unwrap() =
                Some((connection.control(), connection.description.clone()));
            *slot = Some(connection);
        }
        let conn = slot.as_mut().unwrap();
        if terminal {
            conn.share(machine.network_share())?;
        }
        let link = conn.link.clone();
        let home = conn.home.clone();
        drop(slot);
        check()?;
        Ok((link, home))
    }
}

// A newly created shell has no durable owner until the GUI accepts it. If
// disconnect or cancellation wins, close only that shell, never an old PTY.
struct Opened {
    session: Option<Box<TerminalSession>>,
    created: bool,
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
    Inbox(Result<PathBuf, String>),
    Failed(String),
    Share { requested: bool, error: String },
}

struct Update {
    host: String,
    source: Shared,
    id: usize,
    event: Event,
}

pub struct Hosts {
    entries: HashMap<String, Shared>,
    pending: HashMap<usize, Arc<()>>,
    tx: mpsc::Sender<Update>,
    rx: mpsc::Receiver<Update>,
}

impl Default for Hosts {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            entries: HashMap::new(),
            pending: HashMap::new(),
            tx,
            rx,
        }
    }
}

impl Hosts {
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

    pub fn syncing(&self, host: &str) -> bool {
        self.entries
            .get(host)
            .is_some_and(|h| h.syncing.load(Ordering::Acquire))
    }

    pub fn cancel(&mut self, id: usize) {
        self.pending.remove(&id);
    }

    pub fn share(&self, machine: &Machine, waker: SharedWaker) {
        let Some(source) = self.entries.get(&machine.id).cloned() else {
            return;
        };
        let tx = self.tx.clone();
        let host = machine.id.clone();
        let requested = machine.share_network;
        source.share.store(requested, Ordering::Release);
        let share = machine.network_share();
        std::thread::spawn(move || {
            let mut slot = source.connection.lock().unwrap();
            if source.share.load(Ordering::Acquire) != requested {
                return;
            }
            if let Some(connection) = slot.as_mut()
                && let Err(error) = connection.share(share)
            {
                drop(slot);
                let _ = tx.send(Update {
                    host,
                    source,
                    id: 0,
                    event: Event::Share { requested, error },
                });
                wake(&waker);
            }
        });
    }
}

struct Request {
    id: usize,
    page: WorkPage,
    machine: Machine,
    size: (u16, u16),
    cwd: PathBuf,
    previous: Option<SessionId>,
    inherit: Option<SessionId>,
    pending: Weak<()>,
    waker: SharedWaker,
}

impl Request {
    fn open(&self, source: &Shared, progress: impl Fn(&str)) -> Result<Opened, String> {
        let check_pending = || {
            self.pending
                .upgrade()
                .map(|_| ())
                .ok_or(tr!("host.cancelled"))
        };
        let (link, home) = source.prepare(&self.machine, true, &progress, check_pending)?;
        let mut machine = self.machine.clone();
        machine.share_network = source.share.load(Ordering::Acquire);
        let mut client = link.client()?;
        let existing = if let Some(previous) = self.previous {
            progress(tr!("host.resume"));
            let list = client.list().map_err(|e| tr!("host.list", error = e))?;
            list.into_iter().find(|i| i.id == previous)
        } else {
            None
        };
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
                .create(CreateSpec {
                    cwd: Some(cwd),
                    size: Size {
                        rows: self.size.0.clamp(2, 200),
                        cols: self.size.1.clamp(10, 400),
                    },
                    env,
                    ..Default::default()
                })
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
        Ok(Opened {
            session: Some(Box::new(session)),
            created,
        })
    }
}

impl AppState {
    pub fn connect_remote(&mut self, id: usize) {
        self.connect_remote_from(id, None);
    }

    pub(crate) fn connect_remote_from(&mut self, id: usize, inherit: Option<SessionId>) {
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
            pending: Arc::downgrade(&pending),
            id,
            page,
            machine,
            size: session.size(),
            cwd: session.cwd.clone(),
            previous: session.daemon_id(),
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
                        event,
                    });
                    wake(&request.waker);
                };
                match request.open(&source, |message| send(Event::Progress(message.into()))) {
                    Ok(opened) => send(Event::Ready(opened)),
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
        self.hosts.entries.remove(host);
        self.forwards.close_machine(host);
        for session in &mut self.sessions {
            if session.hosted_remote
                && self
                    .config
                    .page(&session.page_id)
                    .is_some_and(|p| p.machine_id == host)
            {
                self.hosts.cancel(session.id);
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

    pub fn poll_hosts(&mut self) -> bool {
        let mut changed = false;
        while let Ok(Update {
            host,
            source,
            id,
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
                            self.notice =
                                Some(tr!("host.inbox", name = machine.name, error = error))
                        }
                    }
                }
                continue;
            }
            if let Event::Share { requested, error } = event {
                if let Some(m) = self.config.machines.iter_mut().find(|m| m.id == host)
                    && m.share_network == requested
                {
                    self.notice = Some(error);
                    m.share_network = !requested;
                    source.share.store(!requested, Ordering::Release);
                    self.save();
                }
                continue;
            }
            if !self.hosts.pending.contains_key(&id) {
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
                Event::Failed(e) => slot.disconnect(SessionStatus::Lost(e)),
                Event::Ready(mut opened) => {
                    let rebuilt = opened.created && slot.daemon_id().is_some();
                    *slot = *opened.session.take().unwrap();
                    let socket = slot.daemon().map(|s| s.socket.clone());
                    if rebuilt {
                        self.selections.remove(&id);
                        self.bells_seen.remove(&id);
                    }
                    if let Some(socket) = socket
                        && let Some(machine) = self.config.machine(&host)
                    {
                        self.inbox.watch(&host, &machine.name, socket);
                    }
                    if opened.created
                        && let Some(session) = self.session(id)
                        && let Some(page) = self.config.page(&session.page_id)
                    {
                        for command in page.init.iter().filter(|cmd| !cmd.trim().is_empty()) {
                            session.send(format!("{}\r", command.trim_end()));
                        }
                    }
                    if rebuilt {
                        self.notice = Some(tr!("host.recreated").into());
                    }
                    if self.focused_id() == Some(id) {
                        self.focus_requested = true;
                    }
                    self.save();
                }
                Event::Share { .. } | Event::Inbox(_) => unreachable!(),
            }
        }
        changed
    }
}
