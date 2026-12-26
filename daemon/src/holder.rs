//! Private PTY service. The public daemon may retire or crash without closing
//! the PTYs, their parsers or history. Only the public daemon owns the outbox.
use crate::{
    Client, PROTOCOL_VERSION, SessionId, Status,
    protocol::{self, REQUEST_LIMIT, RESPONSE_LIMIT, Request, Response},
};
use std::os::unix::process::CommandExt;
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

// Keep the original .h address and use equally short sibling names for
// overlapping builds (macOS has a short sockaddr_un path limit).
const SLOTS: &str = "hijklmnopqrstuvwxyz";

pub(crate) fn path(socket: &Path, slot: usize) -> io::Result<PathBuf> {
    let suffix = SLOTS
        .as_bytes()
        .get(slot)
        .ok_or_else(|| io::Error::other("no free PTY holder slot"))?;
    Ok(socket.with_added_extension(char::from(*suffix).to_string()))
}

#[derive(Clone)]
pub(crate) struct Holder {
    pub path: PathBuf,
    pub protocol: u32,
}

struct Routing {
    previous: Vec<Holder>,
    owners: HashMap<SessionId, PathBuf>,
    /// A last Close has succeeded and this empty holder is being stopped.
    /// Its watcher must not mistake that EOF for a crash.
    retiring: HashSet<PathBuf>,
}

/// Existing PTYs cannot change parser in place. Only the current build
/// accepts Create, so ownership of older IDs is fixed for this core's life.
pub(crate) struct Pool {
    pub current: Holder,
    routing: Mutex<Routing>,
    /// Serializes whole-pool shutdown with last-session reclamation. Network
    /// calls happen here, never while holding the routing lock or a runtime worker.
    lifecycle: Mutex<()>,
}

impl Pool {
    fn new(current: Holder, previous: Vec<Holder>, owners: HashMap<SessionId, PathBuf>) -> Self {
        Self {
            current,
            routing: Mutex::new(Routing {
                previous,
                owners,
                retiring: HashSet::new(),
            }),
            lifecycle: Mutex::new(()),
        }
    }

    pub fn owner_by_id(&self, id: &SessionId) -> Holder {
        let routing = self.routing.lock().unwrap();
        routing
            .owners
            .get(id)
            .and_then(|path| routing.previous.iter().find(|h| &h.path == path))
            .cloned()
            .unwrap_or_else(|| self.current.clone())
    }

    pub fn owner(&self, req: &Request) -> Holder {
        let id = match req {
            Request::Palette { id, .. }
            | Request::Input { id, .. }
            | Request::Resize { id, .. }
            | Request::Snapshot { id, .. }
            | Request::History { id, .. }
            | Request::ClearHistory { id }
            | Request::Close { id }
            | Request::Signal { id, .. }
            | Request::Inspect { id }
            | Request::Attach { id, .. }
            | Request::Observe { id, .. } => id,
            _ => return self.current.clone(),
        };
        self.owner_by_id(id)
    }

    /// Live holders that can answer aggregate queries. An empty holder that is
    /// already retiring is deliberately omitted while its socket drains.
    pub fn all(&self) -> Vec<Holder> {
        let routing = self.routing.lock().unwrap();
        routing
            .previous
            .iter()
            .filter(|h| !routing.retiring.contains(&h.path))
            .chain([&self.current])
            .cloned()
            .collect()
    }

    pub fn has_previous(&self) -> bool {
        let routing = self.routing.lock().unwrap();
        routing
            .previous
            .iter()
            .any(|h| !routing.retiring.contains(&h.path))
    }

    /// Whether EOF from this holder should tear down the public service.
    pub fn is_live(&self, path: &Path) -> bool {
        if self.current.path == path {
            return true;
        }
        let routing = self.routing.lock().unwrap();
        routing
            .previous
            .iter()
            .any(|h| h.path == path && !routing.retiring.contains(&h.path))
    }

    /// Forget only a crashed previous generation. Current sessions and their
    /// connections continue on the current holder.
    pub fn forget(&self, path: &Path) {
        let mut routing = self.routing.lock().unwrap();
        routing.previous.retain(|h| h.path != path);
        routing.owners.retain(|_, owner| owner != path);
        routing.retiring.remove(path);
    }

    /// Reclaim a previous holder after its last Close was acknowledged. The
    /// holder is asked only once; a failed list or shutdown is never retried by
    /// replaying the Close. A fresh empty check also protects against a private
    /// client racing this reclamation with a Create.
    pub fn closed(&self, id: SessionId) {
        let _lifecycle = self.lifecycle.lock().unwrap();
        let holder = {
            let mut routing = self.routing.lock().unwrap();
            let Some(path) = routing.owners.remove(&id) else {
                return;
            };
            if routing.owners.values().any(|owner| owner == &path) {
                return;
            }
            let Some(holder) = routing.previous.iter().find(|h| h.path == path).cloned() else {
                return;
            };
            routing.retiring.insert(path);
            holder
        };
        let result = (|| {
            let mut peer = match Client::connect(&holder.path) {
                Ok(peer) => peer,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            let sessions = peer.list()?;
            if sessions.is_empty() {
                peer.shutdown(false)?;
                Ok(None)
            } else {
                Ok(Some(sessions))
            }
        })();
        let mut routing = self.routing.lock().unwrap();
        routing.retiring.remove(&holder.path);
        match result {
            Ok(Some(sessions)) => {
                // A direct private Create won the race. Keep every returned ID
                // routable instead of discarding the holder or its new session.
                for session in sessions {
                    routing.owners.insert(session.id, holder.path.clone());
                }
            }
            Ok(None) => {
                routing.previous.retain(|h| h.path != holder.path);
                routing.owners.retain(|_, owner| owner != &holder.path);
            }
            Err(_) => {
                // Keep the generation visible. A later public restart will
                // rediscover it; never kill a process after a failed handshake.
            }
        }
    }

    pub fn shutdown(&self, force: bool) -> io::Result<()> {
        let _lifecycle = self.lifecycle.lock().unwrap();
        let all = self.all();
        // Check every generation before stopping even one. A raced Create
        // can only go to the current holder, which is stopped last.
        if !force {
            for h in &all {
                if Client::connect(&h.path)?
                    .list()?
                    .iter()
                    .any(|s| s.status == Status::Running)
                {
                    return Err(io::ErrorKind::ResourceBusy.into());
                }
            }
        }
        for h in all {
            Client::connect(&h.path)?.shutdown(force)?;
        }
        Ok(())
    }
}

/// Called under the public listener lock. Rediscover all generations after
/// a crash or retirement, without changing sockets under running shells.
pub(crate) fn ensure(socket: &Path) -> io::Result<Pool> {
    let mut current = None;
    let mut free = None;
    let mut previous = Vec::new();
    let mut owners = HashMap::new();
    for slot in 0..SLOTS.len() {
        let private = path(socket, slot)?;
        let mut peer = match Client::connect(&private) {
            Ok(peer) => peer,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                free.get_or_insert(slot);
                continue;
            }
            Err(e) => return Err(e),
        };
        let hello = peer.hello()?;
        if !hello.supports_retire() {
            return Err(io::Error::other(
                "incompatible PTY holder, sessions left untouched",
            ));
        }
        if hello.build == crate::build_id() && current.is_none() {
            current = Some(Holder {
                path: private,
                protocol: hello.protocol,
            });
        } else if hello.sessions > 0 {
            for session in peer.list()? {
                owners.insert(session.id, private.clone());
            }
            previous.push(Holder {
                path: private,
                protocol: hello.protocol,
            });
        } else {
            peer.shutdown(false)?;
            let deadline = Instant::now() + Duration::from_secs(3);
            while private.exists() {
                if Instant::now() >= deadline {
                    return Err(io::Error::other("waiting for idle holder to exit"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            free.get_or_insert(slot);
        }
    }
    let current = match current {
        Some(h) => h,
        None => start(
            socket,
            free.ok_or_else(|| io::Error::other("all PTY holder slots in use"))?,
        )?,
    };
    Ok(Pool::new(current, previous, owners))
}

fn start(socket: &Path, slot: usize) -> io::Result<Holder> {
    let private = path(socket, slot)?;
    let mut cmd = if let Some(runner) = std::env::var_os("RETTY_TEST_RUNNER") {
        let mut cmd = Command::new(runner);
        cmd.arg(std::env::current_exe()?);
        cmd
    } else {
        Command::new(std::env::current_exe()?)
    };
    let mut child = cmd
        .arg("--pty-holder")
        .arg(socket)
        .arg(slot.to_string())
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "PTY holder startup failed: {status}"
            )));
        }
        if let Ok(mut peer) = Client::connect(&private) {
            peer.hello()?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(Holder {
                path: private,
                protocol: PROTOCOL_VERSION,
            });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("PTY holder startup timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn terminal(request: &Request) -> bool {
    matches!(
        request,
        Request::List
            | Request::Create { .. }
            | Request::Palette { .. }
            | Request::Input { .. }
            | Request::Resize { .. }
            | Request::Snapshot { .. }
            | Request::History { .. }
            | Request::ClearHistory { .. }
            | Request::Close { .. }
            | Request::Signal { .. }
            | Request::Inspect { .. }
            | Request::Attach { .. }
            | Request::Observe { .. }
    )
}

/// Keep one ordered command pipe per client. Never reconnect and replay a
/// mutating request after a short read, even if its reply was lost.
pub(crate) async fn request(stream: &mut UnixStream, request: &Request) -> io::Result<Response> {
    stream
        .write_all(&protocol::encode(request, REQUEST_LIMIT)?)
        .await?;
    let mut header = [0; 5];
    stream.read_exact(&mut header).await?;
    let mut body = vec![0; protocol::length(header, RESPONSE_LIMIT)?];
    stream.read_exact(&mut body).await?;
    protocol::decode(&body)
}
