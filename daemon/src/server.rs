//! Unix socket server: session table, request dispatch and coalesced frame streams.
use crate::protocol::{
    self, DaemonInfo, INPUT_LIMIT, MAX_FRAME_INTERVAL_MS, MIN_FRAME_INTERVAL_MS, PROTOCOL_VERSION,
    REQUEST_LIMIT, RESPONSE_LIMIT, Request, Response, SessionId, Status,
};
use crate::session::{CreateSpec, Session};
use std::collections::HashMap;
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Notify, watch};
use tokio::time::{Instant, sleep, sleep_until};

/// How long teardown waits for hung-up shells before killing them.
const TEARDOWN_GRACE: Duration = Duration::from_secs(2);

struct Shared {
    holder: Option<Arc<crate::holder::Pool>>,
    private: bool,
    exe: Option<std::path::PathBuf>,
    skill_path: Option<std::path::PathBuf>,
    stopping: std::sync::atomic::AtomicBool,
    outbox: crate::transfer::Outbox,
    notes: crate::notes::Notes,
    prefs: crate::agents::PrefsStore,
    agents: crate::agents::AgentRegistry,
    relay: crate::relay_host::RelayHost,
    socket: std::path::PathBuf,
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    /// Signalled after a `shutdown` request was acknowledged.
    shutdown: Notify,
}

type State = Arc<Shared>;

/// Serves until SIGTERM, SIGINT or an accepted `shutdown` request, then ends all sessions and
/// removes the socket. SIGHUP is ignored.
pub async fn serve(path: &Path) -> io::Result<()> {
    run(path, path, false, false).await
}

pub(crate) async fn native(path: &Path, private: Option<usize>) -> io::Result<()> {
    if let Some(slot) = private {
        run(&crate::holder::path(path, slot)?, path, true, false).await
    } else {
        run(path, path, false, true).await
    }
}

async fn run(path: &Path, public: &Path, private: bool, split: bool) -> io::Result<()> {
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = bind(path).await?;
    let holder = if split {
        let socket = path.to_owned();
        match blocking(move || crate::holder::ensure(&socket)).await {
            Ok(p) => Some(Arc::new(p)),
            Err(e) => {
                let _ = std::fs::remove_file(path);
                return Err(e);
            }
        }
    } else {
        None
    };
    // A crashed current holder makes the public core restart on reconnect;
    // an old generation can be forgotten without disturbing current sessions.
    // Dropping watchers never stops the sessions on surviving holders.
    let mut watchers = tokio::task::JoinSet::new();
    if let Some(pool) = &holder {
        for h in pool.all() {
            let mut stream = UnixStream::connect(&h.path).await?;
            watchers.spawn(async move {
                let _ = stream.read_u8().await;
                h.path
            });
        }
    }
    let abs_public = std::path::absolute(public)?;
    let skill_path = crate::skill::sync_skill_file(&abs_public).ok();
    let state = Arc::new(Shared {
        holder,
        private,
        exe: std::env::current_exe().ok(),
        skill_path,
        stopping: Default::default(),
        outbox: crate::transfer::Outbox::open(path),
        notes: crate::notes::Notes::open(path),
        prefs: crate::agents::PrefsStore::open(&abs_public),
        agents: crate::agents::AgentRegistry::open(&abs_public),
        relay: if private {
            crate::relay_host::RelayHost::disabled()
        } else {
            crate::relay_host::RelayHost::open(path)
        },
        socket: abs_public,
        sessions: Mutex::default(),
        shutdown: Notify::new(),
    });
    let uid = nix::unistd::Uid::effective().as_raw();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                if stream.peer_cred().map(|cred| cred.uid()).ok() != Some(uid) {
                    continue;
                }
                let state = Arc::clone(&state);
                tokio::spawn(async move { let _ = handle(stream, state).await; });
            }
            // A deleted runtime directory cannot be reattached. Avoid
            // orphaning PTYs after cleanup of an isolated runtime.
            _ = sleep(Duration::from_secs(2)), if private => {
                if !path.exists() { break; }
            }
            finished = watchers.join_next(), if !watchers.is_empty() => {
                // An intentional shutdown sends the client its ACK first.
                if state.stopping.load(std::sync::atomic::Ordering::Acquire) {
                    let _ = tokio::time::timeout(TEARDOWN_GRACE,state.shutdown.notified()).await;
                    break;
                }
                let Some(Ok(path)) = finished else { continue };
                let Some(pool) = &state.holder else { continue };
                if !pool.is_live(&path) {
                    // Last-session reclamation removes only this old watcher.
                    continue;
                }
                if path == pool.current.path {
                    // Preserve every surviving generation for the next core.
                    state.stopping.store(true,std::sync::atomic::Ordering::Release);
                    break;
                }
                pool.forget(&path);
            }
            _ = hangup.recv() => {}
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = state.shutdown.notified() => break,
        }
    }
    if !state.stopping.load(std::sync::atomic::Ordering::Acquire)
        && let Some(holder) = state.holder.clone()
    {
        let _ = blocking(move || holder.shutdown(true)).await;
    }
    let _ = state.outbox.shutdown(true);
    state.relay.shutdown();
    drop(listener);
    let _ = std::fs::remove_file(path);
    close_all(&state).await;
    Ok(())
}

/// Hangs up every shell, waits briefly for them to exit and kills the rest.
async fn close_all(state: &Shared) {
    let closing: Vec<_> = state
        .sessions
        .lock()
        .unwrap()
        .drain()
        .map(|(_, s)| s)
        .collect();
    for session in &closing {
        session.close();
    }
    let deadline = Instant::now() + TEARDOWN_GRACE;
    while Instant::now() < deadline && !closing.iter().all(|s| s.is_reaped()) {
        sleep(Duration::from_millis(20)).await;
    }
    for session in &closing {
        session.kill_now();
    }
}

async fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Some(dir) = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty() && !dir.exists())
    {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    // Serialize stale-socket recovery with bind/chmod/listen. A competing
    // launcher must not unlink a bound socket that isn't listening yet.
    use std::os::unix::fs::OpenOptionsExt;
    let guard = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path.with_added_extension("lock"))?;
    guard
        .try_lock()
        .map_err(|_| io::Error::new(io::ErrorKind::AddrInUse, "another daemon is starting"))?;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if UnixStream::connect(path).await.is_ok() {
            let message = format!("another daemon is listening on {}", path.display());
            return Err(io::Error::new(io::ErrorKind::AddrInUse, message));
        }
        if !meta.file_type().is_socket() {
            let message = format!("{} exists and is not a socket", path.display());
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, message));
        }
        std::fs::remove_file(path)?;
    }
    // UnixListener::bind listens immediately. Set permissions before the
    // socket accepts its first connection, even under a permissive umask.
    use nix::sys::socket::{self, AddressFamily, Backlog, SockFlag, SockType, UnixAddr};
    use std::os::fd::AsRawFd;
    let fd = socket::socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )?;
    nix::fcntl::fcntl(
        fd.as_raw_fd(),
        nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
    )?;
    socket::bind(fd.as_raw_fd(), &UnixAddr::new(path)?)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    socket::listen(&fd, Backlog::MAXCONN)?;
    let listener = std::os::unix::net::UnixListener::from(fd);
    listener.set_nonblocking(true)?;
    UnixListener::from_std(listener)
}

/// `Ok(None)` when the peer closed the connection between messages.
async fn read_raw_frame(
    reader: &mut (impl AsyncRead + Unpin),
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0; 5];
    match reader.read_exact(&mut header).await {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    };
    let (_, body_len) = protocol::raw_frame_length(header, limit)?;
    let mut raw = vec![0; 5 + body_len];
    raw[..5].copy_from_slice(&header);
    reader.read_exact(&mut raw[5..]).await?;
    Ok(Some(raw))
}

async fn write_response(
    writer: &mut (impl AsyncWrite + Unpin),
    response: &Response,
) -> io::Result<()> {
    writer
        .write_all(&protocol::encode(response, RESPONSE_LIMIT)?)
        .await
}

fn not_found(id: SessionId) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("session {id} lost"))
}

fn find(state: &Shared, id: SessionId) -> io::Result<Arc<Session>> {
    state
        .sessions
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| not_found(id))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

fn clamp_interval(ms: Option<u64>) -> Duration {
    Duration::from_millis(
        ms.unwrap_or(MIN_FRAME_INTERVAL_MS)
            .clamp(MIN_FRAME_INTERVAL_MS, MAX_FRAME_INTERVAL_MS),
    )
}

async fn handle(stream: UnixStream, state: State) -> io::Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let mut pipe = None;
    while let Some(raw) = read_raw_frame(&mut reader, REQUEST_LIMIT).await? {
        if raw[0] == protocol::BINARY_INPUT_FRAME {
            let (id, bytes) = match protocol::decode_binary_input_body(&raw[5..]) {
                Ok(parsed) => parsed,
                Err(error) => {
                    write_response(&mut writer, &Response::error(&error)).await?;
                    continue;
                }
            };
            if let Some(pool) = &state.holder {
                let h = pool.owner_by_id(&id);
                if !matches!(&pipe, Some((path, _)) if path == &h.path) {
                    pipe = Some((h.path.clone(), UnixStream::connect(&h.path).await?));
                }
                let (_, upstream) = pipe.as_mut().unwrap();
                if h.protocol >= 18 {
                    upstream.write_all(&raw).await?;
                    let raw_resp = read_raw_frame(upstream, RESPONSE_LIMIT)
                        .await?
                        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
                    writer.write_all(&raw_resp).await?;
                    continue;
                }
                let req = Request::Input {
                    id,
                    bytes: bytes.to_vec(),
                };
                let response = crate::holder::request(upstream, &req).await?;
                write_response(&mut writer, &response).await?;
                continue;
            }
            let response = match find(&state, id) {
                Ok(session) => {
                    let payload = bytes.to_vec();
                    blocking(move || session.input(&payload))
                        .await
                        .map(|()| Response::Ack)
                }
                Err(error) => Err(error),
            };
            write_response(
                &mut writer,
                &response.unwrap_or_else(|error| Response::error(&error)),
            )
            .await?;
            continue;
        }
        let request: io::Result<Request> = protocol::decode(&raw[5..]);
        let mut reclaim = None;
        if state.private
            && let Ok(req) = &request
            && !crate::holder::terminal(req)
            && !matches!(req, Request::Hello | Request::Shutdown { .. })
        {
            return Err(protocol::invalid("invalid holder request"));
        }
        let response = match request {
            Ok(Request::List) if state.holder.as_ref().is_some_and(|p| p.has_previous()) => {
                let mut sessions = Vec::new();
                for h in state.holder.as_ref().unwrap().all() {
                    let mut stream = UnixStream::connect(&h.path).await?;
                    let Response::Sessions(list) =
                        crate::holder::request(&mut stream, &Request::List).await?
                    else {
                        return Err(protocol::invalid("holder list failed"));
                    };
                    sessions.extend(list);
                }
                sessions.sort_by_key(|s| s.pid);
                Ok(Response::Sessions(sessions))
            }
            Ok(mut req) if state.holder.is_some() && crate::holder::terminal(&req) => {
                let pool = state.holder.as_ref().unwrap();
                let h = pool.owner(&req);
                if h.protocol < 9 {
                    match &mut req {
                        Request::Palette { .. } => {
                            write_response(&mut writer, &Response::Ack).await?;
                            continue;
                        }
                        Request::History { logical, .. } => *logical = false,
                        _ => {}
                    }
                }
                let mut downgrade_observe = false;
                if h.protocol < 18
                    && let Request::Observe { delta, .. } = &mut req
                {
                    *delta = false;
                    downgrade_observe = true;
                }
                if !matches!(&pipe, Some((path, _)) if path == &h.path) {
                    pipe = Some((h.path.clone(), UnixStream::connect(&h.path).await?));
                }
                let (_, upstream) = pipe.as_mut().unwrap();
                if matches!(req, Request::Attach { .. } | Request::Observe { .. }) {
                    if downgrade_observe {
                        upstream
                            .write_all(&protocol::encode(&req, REQUEST_LIMIT)?)
                            .await?;
                    } else {
                        upstream.write_all(&raw).await?;
                    }
                    let mut socket = reader.reunite(writer).map_err(io::Error::other)?;
                    // Forward the frame stream verbatim, including credits.
                    tokio::io::copy_bidirectional(&mut socket, upstream).await?;
                    return Ok(());
                }
                if h.protocol >= 9 {
                    upstream.write_all(&raw).await?;
                    let raw_resp = read_raw_frame(upstream, RESPONSE_LIMIT)
                        .await?
                        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
                    if let Request::Close { id } = &req
                        && matches!(
                            protocol::decode::<Response>(&raw_resp[5..]),
                            Ok(Response::Ack)
                        )
                    {
                        forget_agent(&state, *id).await;
                        let pool = Arc::clone(pool);
                        let id = *id;
                        tokio::task::spawn_blocking(move || pool.closed(id));
                    }
                    writer.write_all(&raw_resp).await?;
                    continue;
                }
                let response = crate::holder::request(upstream, &req).await?;
                if let Request::Close { id } = &req
                    && matches!(response, Response::Ack)
                {
                    forget_agent(&state, *id).await;
                    reclaim = Some((Arc::clone(pool), *id));
                }
                Ok(response)
            }
            Ok(req @ (Request::Offer { .. } | Request::Fetch { .. })) => {
                let socket = reader
                    .reunite(writer)
                    .map_err(io::Error::other)?
                    .into_std()?;
                return blocking(move || state.outbox.serve(socket, req)).await;
            }
            Ok(Request::MeshSend { node, name, bytes }) => {
                let socket = reader
                    .reunite(writer)
                    .map_err(io::Error::other)?
                    .into_std()?;
                return blocking(move || state.relay.serve_mesh_send(socket, node, name, bytes))
                    .await;
            }
            Ok(Request::PostNote {
                binding_id,
                title,
                session_id,
                prompt,
                body_bytes,
                images,
            }) => {
                let socket = reader
                    .reunite(writer)
                    .map_err(io::Error::other)?
                    .into_std()?;
                return blocking(move || {
                    state.notes.serve_post(
                        socket,
                        title,
                        (session_id, binding_id, &state.agents),
                        prompt,
                        body_bytes,
                        images,
                    )
                })
                .await;
            }
            Ok(Request::FetchNoteImage { note_id, sha256 }) => {
                let socket = reader
                    .reunite(writer)
                    .map_err(io::Error::other)?
                    .into_std()?;
                return blocking(move || state.notes.serve_fetch_image(socket, note_id, &sha256))
                    .await;
            }
            Ok(Request::Notes { watch: true }) => {
                let mut updates = state.notes.changed.subscribe();
                loop {
                    let list = Response::Notes(state.notes.list());
                    write_response(&mut writer, &list).await?;
                    tokio::select! {
                        _ = reader.read_u8() => return Ok(()),
                        _ = updates.changed() => {}
                    }
                }
            }
            Ok(Request::Agents { watch: true }) => {
                let mut updates = state.agents.changed.subscribe();
                loop {
                    let list = active_agents(&state).await?;
                    write_response(&mut writer, &list).await?;
                    tokio::select! {
                        _ = reader.read_u8() => return Ok(()),
                        _ = updates.changed() => {}
                    }
                }
            }
            Ok(Request::Outbox { watch: true }) => {
                // The initial list and each change are pushed over one SSH
                // channel. An idle inbox sends no polling traffic.
                let mut updates = state.outbox.changed.subscribe();
                loop {
                    let list = Response::Files(state.outbox.list());
                    write_response(&mut writer, &list).await?;
                    tokio::select! {
                        _ = reader.read_u8() => return Ok(()),
                        _ = updates.changed() => {}
                    }
                }
            }
            Ok(req @ (Request::Attach { id, .. } | Request::Observe { id, .. })) => {
                match find(&state, id) {
                    Ok(session) => {
                        let (interval, paced, delta) = match req {
                            Request::Attach { interval_ms, .. } => {
                                (clamp_interval(interval_ms), false, false)
                            }
                            Request::Observe { delta, .. } => (clamp_interval(None), true, delta),
                            _ => unreachable!(),
                        };
                        return stream_frames(session, interval, paced, delta, reader, writer)
                            .await;
                    }
                    Err(error) => Err(error),
                }
            }
            Ok(req @ (Request::Shutdown { .. } | Request::Retire)) => match stop(&state, req).await
            {
                Ok(()) => {
                    // Acknowledge first: the runtime and this task end once `serve` returns.
                    let result = write_response(&mut writer, &Response::Ack).await;
                    state.shutdown.notify_one();
                    return result;
                }
                Err(error) => Err(error),
            },
            Ok(request) => dispatch(&state, request).await,
            Err(error) => Err(error),
        };
        if let Some((pool, id)) = reclaim {
            // The Close is already durable. Reclaim independently of the client
            // ACK write, and never replay a mutating request after a disconnect.
            tokio::task::spawn_blocking(move || pool.closed(id));
        }
        write_response(
            &mut writer,
            &response.unwrap_or_else(|error| Response::error(&error)),
        )
        .await?;
    }
    Ok(())
}

async fn stop(state: &Shared, request: Request) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    if state.stopping.swap(true, Ordering::AcqRel) {
        return Err(io::ErrorKind::ResourceBusy.into());
    }
    let result = match (state.holder.clone(), request) {
        (Some(_), Request::Retire) => state.outbox.shutdown(false),
        (Some(path), Request::Shutdown { force }) => match state.outbox.shutdown(force) {
            Err(e) => Err(e),
            Ok(()) => {
                let result = blocking(move || path.shutdown(force)).await;
                if result.is_err() {
                    state.outbox.resume();
                }
                result
            }
        },
        (None, Request::Shutdown { force }) => prepare_shutdown(state, force),
        _ => Err(io::ErrorKind::ResourceBusy.into()),
    };
    if result.is_err() {
        state.stopping.store(false, Ordering::Release);
    }
    result
}

/// Refuses while any shell is still running, unless forced. Sessions are ended by `serve`.
fn prepare_shutdown(state: &Shared, force: bool) -> io::Result<()> {
    let running = (state.sessions.lock().unwrap().values())
        .filter(|s| s.info().status == Status::Running)
        .count();
    if running > 0 && !force {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("{running} session(s) still running; shut down with force to end them"),
        ));
    }
    state.outbox.shutdown(force)
}

// The public core routes PTYs to one or more holders across rolling upgrades.
// Never bind a profile to a UUID supplied by a caller without checking that owner.
// Closing a PTY already succeeded. A failed profile cleanup must not undo the close.
async fn forget_agent(state: &State, id: SessionId) {
    let state = state.clone();
    let _ = blocking(move || state.agents.forget_session(id)).await;
}

async fn running_sessions(state: &State) -> io::Result<Vec<SessionId>> {
    if let Some(pool) = &state.holder {
        let mut ids = vec![];
        for holder in pool.all() {
            let mut stream = UnixStream::connect(&holder.path).await?;
            let Response::Sessions(sessions) =
                crate::holder::request(&mut stream, &Request::List).await?
            else {
                return Err(protocol::invalid("holder list failed"));
            };
            ids.extend(
                sessions
                    .into_iter()
                    .filter(|s| s.status == Status::Running)
                    .map(|s| s.id),
            );
        }
        Ok(ids)
    } else {
        Ok(state
            .sessions
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, s)| (s.info().status == Status::Running).then_some(*id))
            .collect())
    }
}

// Persist across daemon upgrades that preserve PTYs, never across a lost session.
async fn active_agents(state: &State) -> io::Result<Response> {
    let mut agents = state.agents.list();
    if !agents.is_empty() {
        let live = running_sessions(state).await?;
        agents.retain(|p| p.session_id.is_some_and(|sid| live.contains(&sid)));
    }
    Ok(Response::Agents(agents))
}

async fn dispatch(state: &State, request: Request) -> io::Result<Response> {
    Ok(match request {
        Request::Hello => Response::Hello(DaemonInfo {
            protocol: PROTOCOL_VERSION,
            build: protocol::build_id().to_owned(),
            pid: std::process::id(),
            sessions: if let Some(pool) = &state.holder {
                let mut total = 0;
                for h in pool.all() {
                    let mut stream = UnixStream::connect(&h.path).await?;
                    let Response::Hello(info) =
                        crate::holder::request(&mut stream, &Request::Hello).await?
                    else {
                        return Err(protocol::invalid("holder handshake failed"));
                    };
                    total += info.sessions;
                }
                total
            } else {
                state.sessions.lock().unwrap().len()
            },
        }),
        Request::Outbox { watch: false } => Response::Files(state.outbox.list()),
        Request::Notes { watch: false } => Response::Notes(state.notes.list()),
        Request::ConversationHistory {
            session_id,
            binding_id,
            after,
        } => {
            let state = state.clone();
            let key = state
                .agents
                .with_binding(Some(session_id), Some(binding_id), Ok)?
                .ok_or_else(|| protocol::invalid("missing conversation binding"))?;
            Response::Notes(blocking(move || state.notes.history(&key, after)).await?)
        }
        Request::DeleteNote { id } => {
            let state = state.clone();
            blocking(move || state.notes.delete(id)).await?;
            Response::Ack
        }
        Request::ClearNotes => {
            let state = state.clone();
            blocking(move || state.notes.clear()).await?;
            Response::Ack
        }
        Request::SetPrefs { text } => {
            let state = state.clone();
            let saved = blocking(move || state.prefs.set(&text)).await?;
            Response::Prefs(saved)
        }
        Request::GetPrefs => Response::Prefs(state.prefs.get()),
        Request::RegisterAgent { profile, ensure } => {
            let live = running_sessions(state).await?;
            let state = state.clone();
            let registered = blocking(move || state.agents.upsert(*profile, ensure, &live)).await?;
            Response::Agent(registered)
        }
        Request::Agents { watch: false } => active_agents(state).await?,
        Request::UnregisterAgent {
            id,
            session_id,
            binding_id,
        } => {
            let state = state.clone();
            blocking(move || state.agents.delete_bound(&id, Some(session_id), binding_id)).await?;
            Response::Ack
        }
        Request::DeleteAgent { id } => {
            let state = state.clone();
            blocking(move || state.agents.delete(&id, None)).await?;
            Response::Ack
        }
        Request::Received { id, sha256 } => {
            let state = state.clone();
            blocking(move || state.outbox.received(id, &sha256)).await?;
            Response::Ack
        }
        Request::RelayServer {
            enable,
            listen,
            token,
        } => {
            let state = state.clone();
            let status =
                blocking(move || state.relay.configure_server(enable, listen, token)).await?;
            Response::RelayStatus(status)
        }
        Request::RelayAgent {
            server,
            node,
            token,
            target,
            remove,
        } => {
            let state = state.clone();
            let status = blocking(move || {
                state
                    .relay
                    .configure_agent(server, node, token, target, remove)
            })
            .await?;
            Response::RelayStatus(status)
        }
        Request::RelayStatus => Response::RelayStatus(state.relay.status()),
        Request::RelayPolicy {
            allow_exec,
            allow_send,
        } => {
            let state = state.clone();
            let status =
                blocking(move || state.relay.configure_policy(allow_exec, allow_send)).await?;
            Response::RelayStatus(status)
        }
        Request::MeshPeers => {
            let state = state.clone();
            let peers = blocking(move || state.relay.mesh_peers()).await?;
            Response::MeshPeers(peers)
        }
        Request::MeshExec {
            node,
            command,
            args,
            cwd,
            timeout_secs,
        } => {
            let state = state.clone();
            let result = blocking(move || {
                state
                    .relay
                    .mesh_exec(node, command, args, cwd, timeout_secs)
            })
            .await?;
            Response::MeshExec(result)
        }
        Request::Inspect { id } => Response::Busy(find(state, id)?.busy()),
        Request::List => {
            let all: Vec<_> = state.sessions.lock().unwrap().values().cloned().collect();
            let mut list = blocking(move || {
                Ok(all
                    .iter()
                    .map(|s| {
                        s.refresh_cwd();
                        s.info()
                    })
                    .collect::<Vec<_>>())
            })
            .await?;
            list.sort_by_key(|info| info.pid);
            Response::Sessions(list)
        }
        Request::Palette { id, colors } => {
            find(state, id)?.set_palette(colors);
            Response::Ack
        }
        Request::Create {
            colors,
            cwd,
            size,
            shell,
            args,
            mut env,
        } => {
            // The agent in this PTY can always use "$RETTY_CLI" send …,
            // including with a custom socket path or a nonstandard shell.
            let agent_enabled = crate::skill::env_enables_agent_integration(&env);
            env.push((
                "RETTY_SOCKET".into(),
                state.socket.to_string_lossy().into_owned(),
            ));
            if agent_enabled {
                if let Some(skill) = state.skill_path.as_ref() {
                    env.push(("RETTY_SKILL".into(), skill.to_string_lossy().into_owned()));
                }
                env.push((
                    "RETTY_PREFS".into(),
                    state.prefs.path().to_string_lossy().into_owned(),
                ));
            }
            if let Some(exe) = state.exe.as_ref() {
                env.push(("RETTY_CLI".into(), exe.to_string_lossy().into_owned()));
                if exe.file_name().is_some_and(|name| name == "daemon")
                    && let Some(dir) = exe.parent()
                {
                    let bin = dir.join("bin");
                    if bin.join("retty").is_file() {
                        let path = env
                            .iter()
                            .rev()
                            .find(|(k, _)| k == "PATH")
                            .map(|(_, v)| v.clone())
                            .or_else(|| std::env::var("PATH").ok())
                            .unwrap_or_else(|| "/usr/bin:/bin".into());
                        env.push(("PATH".into(), format!("{}:{path}", bin.display())));
                    }
                }
            }
            let session = blocking(move || {
                Session::spawn_with_colors(
                    CreateSpec {
                        cwd,
                        size,
                        shell,
                        args,
                        env,
                    },
                    colors,
                )
            })
            .await?;
            let info = session.info();
            state.sessions.lock().unwrap().insert(info.id, session);
            Response::Created(info)
        }
        Request::Input { id, bytes } => {
            if bytes.len() > INPUT_LIMIT {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "input chunk over 64 KiB",
                ));
            }
            let session = find(state, id)?;
            blocking(move || session.input(&bytes)).await?;
            Response::Ack
        }
        Request::Resize { id, size } => {
            find(state, id)?.resize(size)?;
            Response::Ack
        }
        Request::History { id, range, logical } => {
            let session = find(state, id)?;
            let lines = blocking(move || Ok(session.history(range, logical))).await?;
            Response::Lines(lines)
        }
        Request::ClearHistory { id } => {
            find(state, id)?.clear_history();
            Response::Ack
        }
        Request::Snapshot { id, offset } => {
            let session = find(state, id)?;
            let frame = if offset == 0 {
                blocking(move || {
                    #[cfg(target_os = "linux")]
                    session.refresh_cwd();
                    Ok(session.frame(0))
                })
                .await?
            } else {
                history_frame(session, offset).await?
            };
            Response::Frame(Box::new(frame))
        }
        Request::Close { id } => {
            let session =
                (state.sessions.lock().unwrap().remove(&id)).ok_or_else(|| not_found(id))?;
            session.close();
            forget_agent(state, id).await;
            Response::Ack
        }
        Request::Signal { id, signal } => {
            find(state, id)?.signal(signal);
            Response::Ack
        }
        Request::Interval { .. } | Request::Credit => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "interval is only valid on an attach connection",
            ));
        }
        Request::Attach { .. }
        | Request::Retire
        | Request::Observe { .. }
        | Request::Shutdown { .. }
        | Request::Offer { .. }
        | Request::Fetch { .. }
        | Request::MeshSend { .. }
        | Request::PostNote { .. }
        | Request::FetchNoteImage { .. }
        | Request::Notes { watch: true }
        | Request::Agents { watch: true }
        | Request::Outbox { watch: true } => {
            unreachable!("handled by the connection loop")
        }
    })
}

async fn read_request(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<io::Result<Request>>> {
    let Some(raw) = read_raw_frame(reader, REQUEST_LIMIT).await? else {
        return Ok(None);
    };
    if raw[0] != 1 {
        return Err(protocol::invalid("unsupported IPC version"));
    }
    Ok(Some(protocol::decode(&raw[5..])))
}

/// Keep a bounded count of outstanding *complete* screens. No deltas
/// depend on an intermediate revision and PTY reads never wait for credit.
async fn read_controls(
    mut reader: OwnedReadHalf,
    interval: watch::Sender<Duration>,
    credits: Option<Arc<tokio::sync::Semaphore>>,
) {
    while let Ok(Some(Ok(request))) = read_request(&mut reader).await {
        match request {
            Request::Interval { ms } => {
                interval.send_replace(clamp_interval(Some(ms)));
            }
            Request::Credit
                if let Some(window) = &credits
                    && window.available_permits() < 2 =>
            {
                window.add_permits(1)
            }
            _ => break,
        }
    }
    if let Some(window) = credits {
        window.close();
    }
}

/// Sends the current screen, then the latest screen after each change, at most once per
/// interval. Nothing queues up behind a slow reader: the watch channel only records that
/// something changed.
async fn stream_frames(
    session: Arc<Session>,
    interval: Duration,
    paced: bool,
    delta: bool,
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
) -> io::Result<()> {
    let (interval_tx, interval_rx) = watch::channel(interval);
    let credits = paced.then(|| Arc::new(tokio::sync::Semaphore::new(2)));
    let controls = tokio::spawn(read_controls(reader, interval_tx, credits.clone()));
    let result = send_frames(session, interval_rx, credits, delta, writer).await;
    controls.abort();
    result
}

async fn history_frame(session: Arc<Session>, offset: usize) -> io::Result<crate::Frame> {
    let mut changes = session.subscribe();
    let cap = std::time::Instant::now() + Duration::from_millis(250);
    loop {
        changes.mark_unchanged();
        let target = Arc::clone(&session);
        let result = blocking(move || {
            #[cfg(target_os = "linux")]
            target.refresh_cwd();
            Ok(target.ready_frame(offset, std::time::Instant::now()))
        })
        .await?;
        let until = match result {
            Ok(frame) => return Ok(frame),
            Err(until) => until,
        };
        // The first update expires normally. A newer update may still be
        // open at the request deadline. Let the client retry instead of
        // returning half a frame or waiting indefinitely under heavy output.
        if std::time::Instant::now() >= cap && until > cap {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "scrollback redraw in progress",
            ));
        }
        tokio::select! {
            _ = sleep_until(until.min(cap).into()) => {},
            _ = changes.changed() => {},
        }
    }
}

/// Keep frame pacing bypassed briefly after keyboard input on default-cadence streams
/// so echoes are not caught behind a 16 ms sleep when background output arrives first.
/// Explicitly throttled attachments (`interval > MIN_FRAME_INTERVAL_MS`) keep honoring
/// their requested cadence, and flow-control credits (`Semaphore::new(2)`) still bound
/// in-flight frames.
const INPUT_WINDOW: Duration = Duration::from_millis(30);

fn interactive_echo(interval: &watch::Receiver<Duration>, session: &Session) -> bool {
    *interval.borrow() <= Duration::from_millis(MIN_FRAME_INTERVAL_MS)
        && session.in_input_window(INPUT_WINDOW)
}

async fn send_frames(
    session: Arc<Session>,
    mut interval: watch::Receiver<Duration>,
    credits: Option<Arc<tokio::sync::Semaphore>>,
    delta: bool,
    mut writer: OwnedWriteHalf,
) -> io::Result<()> {
    let mut visible = Vec::new();
    let mut inc_state = delta.then(retty_vt::IncrementalState::default);
    let mut sent_clipboard_seq = 0u64;
    let mut changes = session.subscribe();
    let mut input_rx = session.subscribe_input();
    // The first frame reports a fresh process cwd; later frames reuse it (lsof is slow).
    let refreshed = Arc::clone(&session);
    blocking(move || {
        refreshed.refresh_cwd();
        Ok(())
    })
    .await?;
    loop {
        if let Some(window) = &credits {
            let Ok(permit) = window.acquire().await else {
                return Ok(());
            };
            permit.forget();
        }
        // A saturated kernel PTY read (>= 1 KiB) is often part of a multi-read TUI
        // redraw without DEC 2026. Briefly coalesce back-to-back burst reads (<= 2 ms)
        // so mid-redraw cursor positions are not shipped as standalone frames; small
        // interactive keystroke echoes and active input windows proceed with zero delay.
        if !interactive_echo(&interval, &session)
            && session.sync_deadline().is_none()
            && session.output_burst_saturated()
        {
            let coalesce_until = Instant::now() + Duration::from_millis(2);
            while !session.is_closed()
                && !interactive_echo(&interval, &session)
                && session.sync_deadline().is_none()
                && session.output_burst_saturated()
                && Instant::now() < coalesce_until
            {
                tokio::select! {
                    changed = changes.changed() => if changed.is_err() { return Ok(()) },
                    input = input_rx.changed() => if input.is_ok() && interactive_echo(&interval, &session) { break },
                    _ = sleep_until(coalesce_until) => break,
                }
            }
        }
        // Linux has a cheap /proc cwd lookup, throttled to 500 ms on active streams.
        // On macOS the initial refresh plus OSC 7 avoids spawning lsof on each update.
        #[cfg(target_os = "linux")]
        session.refresh_cwd_throttled(Duration::from_millis(500));
        // Keep the credit while the cursor is away. A return wakes us
        // immediately. Both wake paths recheck the current update under
        // the parser lock, including updates started as a timer fired.
        let mut frame = loop {
            changes.mark_unchanged();
            if session.is_closed() {
                return Ok(());
            }
            let result = match inc_state.as_mut() {
                Some(state) => session.ready_frame_incremental(0, std::time::Instant::now(), state),
                None => session.ready_frame(0, std::time::Instant::now()),
            };
            let until = match result {
                Ok(frame) => break frame,
                Err(until) => until,
            };
            tokio::select! {
                _ = sleep_until(until.into()) => {},
                changed = changes.changed() => if changed.is_err() { return Ok(()) },
            }
        };
        // Every attachment starts with pixels. Only consecutive frames of
        // this reliable stream may refer to already delivered bitmaps.
        for image in &mut frame.pictures {
            if visible.contains(&image.serial) {
                image.bitmap = None;
            }
        }
        visible.clear();
        visible.extend(frame.pictures.iter().map(|p| p.serial));
        if delta {
            if frame.incremental {
                if let Some((seq, _)) = &frame.clipboard {
                    if *seq == sent_clipboard_seq {
                        frame.clipboard = None;
                    } else {
                        sent_clipboard_seq = *seq;
                    }
                }
            } else {
                sent_clipboard_seq = frame.clipboard.as_ref().map_or(0, |(seq, _)| *seq);
            }
        }
        let exited = frame.session.status != Status::Running;
        let sent = Instant::now();
        write_response(&mut writer, &Response::Frame(Box::new(frame))).await?;
        if exited {
            return writer.shutdown().await;
        }
        // Wait for a change, then for the rest of the interval. Active input windows
        // and interval updates bypass the remaining pacing sleep.
        loop {
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return Ok(()) } else { break },
                control = interval.changed() => if control.is_err() { return Ok(()) },
            }
        }
        if interactive_echo(&interval, &session) {
            continue;
        }
        loop {
            let wait = *interval.borrow_and_update();
            tokio::select! {
                _ = sleep_until(sent + wait) => break,
                input = input_rx.changed() => {
                    if input.is_ok() && interactive_echo(&interval, &session) {
                        break;
                    }
                }
                control = interval.changed() => if control.is_err() { return Ok(()) },
            }
        }
    }
}
