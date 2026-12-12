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

#[derive(Default)]
struct Shared {
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    /// Signalled after a `shutdown` request was acknowledged.
    shutdown: Notify,
}

type State = Arc<Shared>;

/// Serves until SIGTERM, SIGINT or an accepted `shutdown` request, then ends all sessions and
/// removes the socket. SIGHUP is ignored.
pub async fn serve(path: &Path) -> io::Result<()> {
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = bind(path).await?;
    let state = State::default();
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
            _ = hangup.recv() => {}
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = state.shutdown.notified() => break,
        }
    }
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
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// `Ok(None)` when the peer closed the connection between messages.
async fn read_request(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<Option<io::Result<Request>>> {
    let mut header = [0; 5];
    match reader.read_exact(&mut header).await {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        result => result?,
    };
    let mut body = vec![0; protocol::length(header, REQUEST_LIMIT)?];
    reader.read_exact(&mut body).await?;
    Ok(Some(protocol::decode(&body)))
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
    while let Some(request) = read_request(&mut reader).await? {
        let response = match request {
            Ok(Request::Attach { id, interval_ms }) => match find(&state, id) {
                Ok(session) => {
                    let interval = clamp_interval(interval_ms);
                    return stream_frames(session, interval, reader, writer).await;
                }
                Err(error) => Err(error),
            },
            Ok(Request::Shutdown { force }) => match prepare_shutdown(&state, force) {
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
        write_response(
            &mut writer,
            &response.unwrap_or_else(|error| Response::error(&error)),
        )
        .await?;
    }
    Ok(())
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
    Ok(())
}

async fn dispatch(state: &State, request: Request) -> io::Result<Response> {
    Ok(match request {
        Request::Hello => Response::Hello(DaemonInfo {
            protocol: PROTOCOL_VERSION,
            build: protocol::build_id().to_owned(),
            pid: std::process::id(),
            sessions: state.sessions.lock().unwrap().len(),
        }),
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
        Request::Create {
            cwd,
            size,
            shell,
            args,
            env,
        } => {
            let session = blocking(move || {
                Session::spawn(CreateSpec {
                    cwd,
                    size,
                    shell,
                    args,
                    env,
                })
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
        Request::Snapshot { id, offset } => {
            let session = find(state, id)?;
            let frame = blocking(move || {
                session.refresh_cwd();
                Ok(session.frame(offset))
            })
            .await?;
            Response::Frame(Box::new(frame))
        }
        Request::Close { id } => {
            let session =
                (state.sessions.lock().unwrap().remove(&id)).ok_or_else(|| not_found(id))?;
            session.close();
            Response::Ack
        }
        Request::Interval { .. } => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "interval is only valid on an attach connection",
            ));
        }
        Request::Attach { .. } | Request::Shutdown { .. } => {
            unreachable!("handled by the connection loop")
        }
    })
}

/// Reads `interval` messages from an attach connection. The sender is dropped, ending the
/// stream, on EOF or on anything else the client sends.
async fn read_controls(mut reader: OwnedReadHalf, interval: watch::Sender<Duration>) {
    while let Ok(Some(Ok(Request::Interval { ms }))) = read_request(&mut reader).await {
        interval.send_replace(clamp_interval(Some(ms)));
    }
}

/// Sends the current screen, then the latest screen after each change, at most once per
/// interval. Nothing queues up behind a slow reader: the watch channel only records that
/// something changed.
async fn stream_frames(
    session: Arc<Session>,
    interval: Duration,
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
) -> io::Result<()> {
    let (interval_tx, interval_rx) = watch::channel(interval);
    let controls = tokio::spawn(read_controls(reader, interval_tx));
    let result = send_frames(session, interval_rx, writer).await;
    controls.abort();
    result
}

async fn send_frames(
    session: Arc<Session>,
    mut interval: watch::Receiver<Duration>,
    mut writer: OwnedWriteHalf,
) -> io::Result<()> {
    let mut changes = session.subscribe();
    // The first frame reports a fresh process cwd; later frames reuse it (lsof is slow).
    let refreshed = Arc::clone(&session);
    blocking(move || {
        refreshed.refresh_cwd();
        Ok(())
    })
    .await?;
    loop {
        changes.mark_unchanged();
        if session.is_closed() {
            return Ok(());
        }
        let frame = session.frame(0);
        let exited = frame.session.status != Status::Running;
        let sent = Instant::now();
        write_response(&mut writer, &Response::Frame(Box::new(frame))).await?;
        if exited {
            return writer.shutdown().await;
        }
        // Wait for a change, then for the rest of the interval. Interval updates apply at once.
        loop {
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return Ok(()) } else { break },
                control = interval.changed() => if control.is_err() { return Ok(()) },
            }
        }
        loop {
            let wait = *interval.borrow_and_update();
            tokio::select! {
                _ = sleep_until(sent + wait) => break,
                control = interval.changed() => if control.is_err() { return Ok(()) },
            }
        }
    }
}
