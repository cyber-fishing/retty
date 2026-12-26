//! Talks to the Retty daemon that keeps local terminals alive while no window is open.

pub(crate) mod pacing;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use retty_daemon::{
    Client, CreateSpec, DaemonInfo, Frame, SessionCapabilities, SessionId, SessionInfo,
    ShutdownHandle, Size, Status,
};

use crate::diagnostics::{ConnectionDiagnostic, ConnectionStage};
use crate::terminal::{LaunchCommand, SessionStatus};
use pacing::{AdaptivePacer, FrameMailbox, FrameSample, PacingSnapshot};

type MailboxItem = (Frame, usize, Duration, Instant);
type DaemonMailbox = FrameMailbox<MailboxItem, SessionStatus>;

/// Frame rate for terminals nobody is looking at.
const BACKGROUND_INTERVAL: Duration = Duration::from_secs(1);
const FOREGROUND_INTERVAL: Duration = Duration::from_millis(16);

/// Shares one scheduler between input ACKs, visibility changes and delivered
/// frames. The attachment handle serializes credit and interval writes.
#[derive(Clone)]
struct SharedPacing {
    state: Arc<Mutex<AdaptivePacer>>,
    stream: Arc<ShutdownHandle>,
    started: Instant,
}

impl SharedPacing {
    fn new(stream: ShutdownHandle, started: Instant) -> Self {
        Self {
            state: Arc::new(Mutex::new(AdaptivePacer::default())),
            stream: Arc::new(stream),
            started,
        }
    }

    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn apply(&self, changed: Option<Duration>) {
        if let Some(interval) = changed {
            // Protocol 1 has no live interval update and retains its old behavior.
            let _ = self.stream.set_interval(interval);
        }
    }

    fn input_started(&self) {
        let changed = self
            .state
            .lock()
            .map(|mut pacer| pacer.input_started(self.now()))
            .unwrap_or(None);
        self.apply(changed);
    }

    fn input_acked(&self, round_trip: Duration) {
        let now = self.now();
        if let Ok(mut pacer) = self.state.lock() {
            pacer.input_acked(now, round_trip);
        }
    }

    fn set_visible(&self, visible: bool) {
        let changed = self
            .state
            .lock()
            .map(|mut pacer| pacer.set_visible(visible, self.now()))
            .unwrap_or(None);
        self.apply(changed);
    }

    fn frame_delivered(&self, mut sample: FrameSample) {
        sample.at = self.now();
        let changed = self
            .state
            .lock()
            .map(|mut pacer| pacer.frame_delivered(sample))
            .unwrap_or(None);
        self.apply(changed);
    }

    fn snapshot(&self) -> Option<PacingSnapshot> {
        Some(self.state.lock().ok()?.snapshot())
    }
}

/// A reachable daemon socket.
#[derive(Clone, Debug)]
pub struct DaemonLink {
    pub(crate) socket: PathBuf,
    /// What the daemon said about itself, or why it couldn't.
    pub info: Option<DaemonInfo>,
    /// Set when the running daemon is older or newer than this program.
    pub mismatch: Option<String>,
    /// Structured version diagnostics, without socket paths or peer details.
    pub(crate) diagnostic: Option<ConnectionDiagnostic>,
}

fn socket_failure(error: &io::Error) -> ConnectionDiagnostic {
    let stage = match error.kind() {
        io::ErrorKind::NotFound => ConnectionStage::ServiceStart,
        io::ErrorKind::ConnectionRefused | io::ErrorKind::TimedOut => {
            ConnectionStage::PortUnreachable
        }
        _ => ConnectionStage::ChannelInterrupted,
    };
    ConnectionDiagnostic::from_io(stage, error)
}

fn channel_failure(error: &io::Error) -> ConnectionDiagnostic {
    ConnectionDiagnostic::from_io(ConnectionStage::ChannelInterrupted, error)
}

impl DaemonLink {
    /// Connects to an already running daemon.
    pub fn connect(socket: PathBuf) -> Result<Self, String> {
        let mut client =
            Client::connect(&socket).map_err(|error| socket_failure(&error).message())?;
        let (info, mismatch, diagnostic) = match client.hello() {
            Ok(info) if info.build == retty_daemon::build_id() => (Some(info), None, None),
            Ok(info) => {
                let message = tr!(
                    "daemon.build",
                    server = info.build,
                    client = retty_daemon::build_id()
                );
                let diagnostic = ConnectionDiagnostic::new(ConnectionStage::VersionMismatch);
                (Some(info), Some(message), Some(diagnostic))
            }
            Err(error) => {
                let stage = match error.kind() {
                    io::ErrorKind::InvalidData | io::ErrorKind::Other => {
                        ConnectionStage::VersionMismatch
                    }
                    _ => ConnectionStage::ChannelInterrupted,
                };
                let diagnostic = ConnectionDiagnostic::from_io(stage, &error);
                let message = diagnostic.message();
                (None, Some(message), Some(diagnostic))
            }
        };
        Ok(Self {
            socket,
            info,
            mismatch,
            diagnostic,
        })
    }

    /// Connects to the user's daemon, starting `retty --daemon` in the background when needed.
    /// Protocol 7 can keep live PTYs in the holder across core upgrades.
    pub fn connect_or_start() -> Result<Self, String> {
        let socket = retty_daemon::socket_path()
            .map_err(|_| ConnectionDiagnostic::new(ConnectionStage::ServiceStart).message())?;
        if let Ok(link) = Self::connect(socket.clone())
            && (link.mismatch.is_none() || !link.prepare_upgrade())
        {
            return Ok(link);
        }
        start_daemon(&socket)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match Self::connect(socket.clone()) {
                Ok(link) => return Ok(link),
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => std::thread::sleep(Duration::from_millis(40)),
            }
        }
    }

    /// Never force-stop a legacy daemon with a running shell.
    fn prepare_upgrade(&self) -> bool {
        let Ok(mut client) = Client::connect(&self.socket) else {
            return true;
        };
        let running = client
            .list()
            .map(|list| list.iter().any(|info| info.status == Status::Running))
            .unwrap_or(true);
        let result = if running && self.info.as_ref().is_some_and(|i| i.supports_retire()) {
            client.retire()
        } else if running {
            return false;
        } else {
            client.shutdown(false)
        };
        if result.is_err() {
            return false;
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Client::connect(&self.socket).is_ok() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(40));
        }
        Client::connect(&self.socket).is_err()
    }

    /// A short description for the UI.
    pub fn describe(&self) -> String {
        match (&self.info, &self.mismatch) {
            (_, Some(mismatch)) => {
                tr!("daemon.upgrade", mismatch = mismatch)
            }
            (Some(info), None) => format!("daemon pid {}", info.pid),
            (None, None) => self
                .diagnostic
                .as_ref()
                .map_or_else(|| "daemon".to_owned(), ConnectionDiagnostic::message),
        }
    }

    pub(crate) fn client(&self) -> Result<Client, String> {
        Client::connect(&self.socket).map_err(|error| {
            let diagnostic = socket_failure(&error);
            tr!("daemon.connect", error = diagnostic.message())
        })
    }

    pub fn sessions(&self) -> Result<Vec<SessionInfo>, String> {
        self.client()?.list().map_err(|error| {
            let diagnostic = channel_failure(&error);
            tr!("daemon.list", error = diagnostic.message())
        })
    }

    pub fn modern(&self) -> bool {
        self.info.as_ref().is_some_and(|info| info.protocol >= 9)
    }

    pub fn create(
        &self,
        launch: &LaunchCommand,
        size: (u16, u16),
        colors: crate::queries::Colors,
    ) -> Result<SessionInfo, String> {
        let mut env = vec![("TERM_PROGRAM".into(), "Retty".into())];
        env.extend(launch.env.iter().cloned());
        let spec = CreateSpec {
            cwd: launch.checked_cwd()?.map(Path::to_owned),
            size: Size {
                rows: size.0.clamp(2, 200),
                cols: size.1.clamp(10, 400),
            },
            shell: Some(PathBuf::from(&launch.program)),
            args: launch.args.clone(),
            env,
        };
        self.client()?
            .create_with_colors(spec, self.modern().then_some(colors))
            .map_err(|error| {
                let diagnostic = channel_failure(&error);
                tr!("daemon.create", error = diagnostic.message())
            })
    }

    pub fn close(&self, id: SessionId) {
        if let Ok(mut client) = self.client() {
            let _ = client.close(id);
        }
    }

    /// Subscribes to a session's screen and opens a command channel for it.
    pub fn open(
        &self,
        info: &SessionInfo,
        waker: crate::terminal::SharedWaker,
    ) -> Result<DaemonSession, String> {
        self.open_guarded(info, waker, ())
    }

    /// Keep the master alive until all input preceding a user disconnect has
    /// been acknowledged. The window thread never waits for these writes.
    pub fn open_guarded(
        &self,
        info: &SessionInfo,
        waker: crate::terminal::SharedWaker,
        lease: impl Send + 'static,
    ) -> Result<DaemonSession, String> {
        let pacing_started = Instant::now();
        let id = info.id;
        let proto = self.info.as_ref().map_or(0, |i| i.protocol);
        let p18 = proto >= 18;
        let mut attachment = if p18 {
            match Client::observe_delta(&self.socket, id) {
                Ok(attachment) => Ok(attachment),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData
                    ) =>
                {
                    Client::observe(&self.socket, id)
                }
                Err(error) => Err(error),
            }
        } else if proto >= 7 {
            Client::observe(&self.socket, id)
        } else {
            Client::attach(&self.socket, id)
        }
        .map_err(|error| {
            let stage = if error.kind() == io::ErrorKind::NotFound {
                ConnectionStage::SessionMissing
            } else {
                ConnectionStage::ChannelInterrupted
            };
            let diagnostic = ConnectionDiagnostic::from_io(stage, &error);
            tr!("daemon.attach", error = diagnostic.message())
        })?;
        let detach = attachment.shutdown_handle().ok();
        let abort = attachment.shutdown_handle().ok();
        let visibility = attachment.shutdown_handle().ok();
        let live_interval = proto >= 2;
        let pacing = if live_interval {
            attachment.shutdown_handle().ok()
        } else {
            None
        }
        .map(|stream| SharedPacing::new(stream, pacing_started));
        let control_pacing = pacing.clone();
        let ack_pacing = pacing.clone();
        let (commands, command_rx) = mpsc::channel::<Command>();
        let mut client = self
            .client()?
            .pipeline_with_options(p18, abort, move |elapsed| {
                if let Some(pacing) = &ack_pacing {
                    pacing.input_acked(elapsed);
                }
            })
            .map_err(|e| tr!("daemon.controlThread", error = e))?;
        std::thread::Builder::new()
            .name(format!("retty-control-{id}"))
            .spawn(move || {
                let _lease = lease;
                let mut next = None;
                while let Some(command) = next.take().or_else(|| command_rx.recv().ok()) {
                    let result = match command {
                        Command::Input(mut bytes) => {
                            // Coalesce queued keystrokes behind a slow SSH acknowledgement,
                            // preserving the ordering of resize and close requests.
                            if let Some(pacing) = &control_pacing {
                                pacing.input_started();
                            }
                            while bytes.len() < 65536
                                && let Ok(following) = command_rx.try_recv()
                            {
                                if let Command::Input(more) = following {
                                    bytes.extend(more);
                                } else {
                                    next = Some(following);
                                    break;
                                }
                            }
                            // Pipeline::input only queues. Do not report its return as RTT;
                            // the integrated real-ACK callback feeds SharedPacing::input_acked.
                            client.input(id, &bytes)
                        }
                        Command::Resize(mut size) => {
                            while let Ok(following) = command_rx.try_recv() {
                                if let Command::Resize(newer) = following {
                                    size = newer;
                                } else {
                                    next = Some(following);
                                    break;
                                }
                            }
                            client.resize(id, size)
                        }
                        Command::Interval(duration) => {
                            if let Some(pacing) = &control_pacing {
                                pacing.set_visible(duration < BACKGROUND_INTERVAL);
                            } else if live_interval && let Some(visibility) = &visibility {
                                let _ = visibility.set_interval(duration);
                            }
                            Ok(())
                        }
                        Command::Palette(colors) => client.set_palette(id, colors),
                        Command::Clear => client.clear_history(id),
                        Command::Close => {
                            let _ = client.close(id);
                            break;
                        }
                    };
                    if result.is_err() {
                        // A broken control path must be visible even for a quiet shell.
                        if let Some(handle) = &visibility {
                            let _ = handle.shutdown();
                        }
                        return;
                    }
                }
                let _ = client.finish();
            })
            .map_err(|error| tr!("daemon.controlThread", error = error))?;

        // Single reader thread feeds the UI mailbox directly and wakes Rune.
        let mailbox = Arc::new(DaemonMailbox::default());
        let reader_mailbox = Arc::clone(&mailbox);
        let reader_wake = Arc::clone(&waker);
        let reader = std::thread::Builder::new()
            .name(format!("retty-attach-{id}"))
            .spawn(move || {
                let mut last_status = Status::Running;
                let status = loop {
                    match attachment.recv() {
                        Ok(frame) => {
                            last_status = frame.session.status.clone();
                            let handling = Instant::now();
                            let incremental = frame.incremental;
                            let payload_bytes = frame_payload_bytes(&frame);
                            let (ok, _) = reader_mailbox.offer(
                                (frame, payload_bytes, handling.elapsed(), handling),
                                incremental,
                            );
                            if !ok {
                                return;
                            }
                            crate::terminal::wake(&reader_wake);
                        }
                        Err(error) => break ended_status(&last_status, &error),
                    }
                };
                reader_mailbox.close_with(Some(status));
                crate::terminal::wake(&reader_wake);
            });
        if let Err(error) = reader {
            mailbox.close_with(None);
            return Err(tr!("daemon.attachThread", error = error));
        }

        Ok(DaemonSession {
            // Kept for the history caller, but now scoped to this holder's session.
            modern: info.capabilities.logical_history,
            capabilities: info.capabilities,
            network: info.network.clone(),
            palette: None,
            id,
            socket: self.socket.clone(),
            commands,
            detach,
            mailbox,
            pacing,
            viewport: None,
            waker,
        })
    }
}

/// Approximate decoded payload for trend comparisons. Exact encrypted wire
/// bytes are measured by scripts/test-ssh-link.py, outside the protocol codec.
fn frame_payload_bytes(frame: &Frame) -> usize {
    let base = frame
        .vt
        .len()
        .saturating_add(frame.title.len())
        .saturating_add(frame.clipboard.as_ref().map_or(0, |(_, text)| text.len()));
    frame.pictures.iter().fold(base, |total, picture| {
        total.saturating_add(
            picture
                .bitmap
                .as_ref()
                .map_or(0, |bitmap| bitmap.rgba.len()),
        )
    })
}

fn ended_status(last: &Status, error: &io::Error) -> SessionStatus {
    match last {
        Status::Exited { code, .. } => SessionStatus::Exited(Some(*code)),
        Status::Failed(_) => {
            SessionStatus::Lost(ConnectionDiagnostic::new(ConnectionStage::ProcessExit).message())
        }
        Status::Running if error.kind() == io::ErrorKind::NotFound => SessionStatus::Lost(
            ConnectionDiagnostic::new(ConnectionStage::SessionMissing).message(),
        ),
        Status::Running => {
            let diagnostic = channel_failure(error);
            SessionStatus::Lost(tr!("daemon.disconnected", error = diagnostic.message()))
        }
    }
}

enum Command {
    Palette(crate::queries::Colors),
    Input(Vec<u8>),
    Resize(Size),
    Interval(Duration),
    Close,
    Clear,
}

/// The GUI's handle on one daemon session.
pub struct DaemonSession {
    /// Per-session logical history support (the field name is retained for `history`).
    pub modern: bool,
    capabilities: SessionCapabilities,
    network: Option<retty_daemon::SessionNetworkInfo>,
    palette: Option<Box<crate::queries::Colors>>,
    id: SessionId,
    pub socket: PathBuf,
    pub viewport: Option<crate::history::Viewport>,
    pub waker: crate::terminal::SharedWaker,
    commands: mpsc::Sender<Command>,
    detach: Option<ShutdownHandle>,
    mailbox: Arc<DaemonMailbox>,
    pacing: Option<SharedPacing>,
}

impl Drop for DaemonSession {
    /// Ends the frame subscription only; the shell keeps running in the daemon.
    fn drop(&mut self) {
        self.mailbox.close_with(None);
        if let Some(handle) = &self.detach {
            let _ = handle.shutdown();
        }
    }
}

impl DaemonSession {
    pub(crate) fn drain_frames(&self, out: &mut Vec<Frame>) -> Option<SessionStatus> {
        let mut raw = Vec::new();
        let (coalesced, ended) = self.mailbox.try_drain(&mut raw);
        let count = raw.len();
        for (idx, (frame, payload_bytes, handling, offered_at)) in raw.into_iter().enumerate() {
            if let Some(pacing) = &self.pacing {
                pacing.frame_delivered(FrameSample {
                    at: Duration::ZERO,
                    payload_bytes,
                    handling,
                    downstream_wait: offered_at.elapsed(),
                    coalesced: if idx + 1 == count { coalesced } else { 0 },
                });
            }
            out.push(frame);
        }
        ended
    }
    pub fn capabilities(&self) -> SessionCapabilities {
        self.capabilities
    }

    pub fn network(&self) -> Option<&retty_daemon::SessionNetworkInfo> {
        self.network.as_ref()
    }

    pub fn set_palette(&mut self, colors: crate::queries::Colors) {
        if self.capabilities.palette && self.palette.as_deref() != Some(&colors) {
            self.palette = Some(Box::new(colors));
            let _ = self.commands.send(Command::Palette(colors));
        }
    }
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Connection point for #13: recent control/echo/frame distributions and
    /// bounded queue costs, without exposing locks to the UI sampler.
    pub(crate) fn pacing_snapshot(&self) -> Option<PacingSnapshot> {
        self.pacing.as_ref()?.snapshot()
    }

    /// Slows the frame stream down while the terminal isn't visible.
    pub fn set_visible(&self, visible: bool) {
        let interval = if visible {
            FOREGROUND_INTERVAL
        } else {
            BACKGROUND_INTERVAL
        };
        let _ = self.commands.send(Command::Interval(interval));
    }

    pub fn input(&self, bytes: Vec<u8>) {
        let _ = self.commands.send(Command::Input(bytes));
    }

    pub fn resize(&self, rows: u16, cols: u16) {
        let _ = self.commands.send(Command::Resize(Size { rows, cols }));
    }

    pub fn close(&self) {
        let _ = self.commands.send(Command::Close);
    }

    pub fn scroll(&mut self, offset: usize) {
        self.viewport
            .get_or_insert_with(|| {
                crate::history::Viewport::start(self.socket.clone(), self.id, self.waker.clone())
            })
            .request(offset);
    }

    pub fn invalidate_viewport(&self) {
        if let Some(viewport) = &self.viewport {
            viewport.invalidate();
        }
    }

    pub fn viewport_pending_offset(&self) -> Option<usize> {
        self.viewport
            .as_ref()
            .and_then(crate::history::Viewport::pending_offset)
    }

    pub fn clear(&self) {
        let _ = self.commands.send(Command::Clear);
    }
}

fn start_daemon(socket: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let service_error = |error: &io::Error| {
        ConnectionDiagnostic::from_io(ConnectionStage::ServiceStart, error).message()
    };
    let exe = std::env::current_exe()
        .map_err(|error| tr!("daemon.executable", error = service_error(&error)))?;
    let log = socket.with_file_name("daemon.log");
    if let Some(parent) = socket.parent().filter(|dir| !dir.exists()) {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|error| tr!("daemon.folder", error = service_error(&error)))?;
    }
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut cmd = Command::new(exe);
    cmd.arg("--daemon")
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        // Its own process group: Ctrl+C in the launching terminal must not reach it.
        .process_group(0);
    let preferred = rune_i18n::system_languages();
    retty_daemon::locale::apply_to_std_command(&mut cmd, &preferred);
    let mut child = cmd
        .spawn()
        .map_err(|error| tr!("daemon.start", error = service_error(&error)))?;
    // Reap it if it exits while this window is still open.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::ConnectionStage;

    #[test]
    fn distinguishes_process_exit_missing_session_and_channel_loss() {
        let exited = ended_status(
            &Status::Exited {
                code: 19,
                signal: Some("SIGTERM".into()),
            },
            &io::Error::new(io::ErrorKind::UnexpectedEof, "closed"),
        );
        assert_eq!(exited, SessionStatus::Exited(Some(19)));

        let missing = ended_status(
            &Status::Running,
            &io::Error::new(io::ErrorKind::NotFound, "session secret-path lost"),
        );
        let SessionStatus::Lost(message) = missing else {
            panic!("missing session must not be reported as a transport failure")
        };
        let diagnostic = ConnectionDiagnostic::from_message(&message);
        assert_eq!(diagnostic.stage(), ConnectionStage::SessionMissing);
        assert!(!message.contains("secret-path"));

        let disconnected = ended_status(
            &Status::Running,
            &io::Error::new(io::ErrorKind::ConnectionReset, "token must not survive"),
        );
        let SessionStatus::Lost(message) = disconnected else {
            panic!("transport loss must remain distinct from process exit")
        };
        assert!(message.contains("channel interrupted"));
        assert!(!message.contains("token"));
    }

    #[test]
    fn open_guarded_falls_back_from_observe_delta_on_invalid_data() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();

        let id = SessionId::new_v4();
        let info = SessionInfo {
            id,
            pid: std::process::id(),
            shell: PathBuf::from("/bin/sh"),
            args: Vec::new(),
            initial_cwd: dir.path().to_path_buf(),
            size: Size { rows: 24, cols: 80 },
            status: Status::Running,
            revision: 1,
            cwd: None,
            capabilities: SessionCapabilities::default(),
            network: None,
        };
        let session_json = serde_json::to_value(&info).unwrap();
        let build = retty_daemon::build_id().to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let delta_attempts = Arc::new(AtomicUsize::new(0));
        let plain_attempts = Arc::new(AtomicUsize::new(0));

        let server_stop = Arc::clone(&stop);
        let server_delta = Arc::clone(&delta_attempts);
        let server_plain = Arc::clone(&plain_attempts);
        let server_thread = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            while !server_stop.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let stop = Arc::clone(&server_stop);
                let delta_attempts = Arc::clone(&server_delta);
                let plain_attempts = Arc::clone(&server_plain);
                let session_json = session_json.clone();
                let build = build.clone();
                handlers.push(std::thread::spawn(move || {
                    let write_json = |s: &mut std::os::unix::net::UnixStream,
                                      val: &serde_json::Value|
                     -> io::Result<()> {
                        let body = serde_json::to_vec(val).unwrap();
                        let mut frame = Vec::with_capacity(5 + body.len());
                        frame.push(1);
                        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
                        frame.extend_from_slice(&body);
                        s.write_all(&frame)
                    };
                    while !stop.load(Ordering::Acquire) {
                        let mut header = [0u8; 5];
                        match stream.read_exact(&mut header) {
                            Ok(()) => {}
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                                ) =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]])
                            as usize;
                        let mut body = vec![0u8; len];
                        if stream.read_exact(&mut body).is_err() {
                            break;
                        }
                        if header[0] != 1 {
                            let _ = write_json(&mut stream, &serde_json::json!("ack"));
                            continue;
                        }
                        let req: serde_json::Value = serde_json::from_slice(&body).unwrap();
                        match req.get("op").and_then(|v| v.as_str()) {
                            Some("hello") => {
                                let _ = write_json(
                                    &mut stream,
                                    &serde_json::json!({
                                        "hello": {
                                            "protocol": retty_daemon::PROTOCOL_VERSION,
                                            "build": build,
                                            "pid": std::process::id(),
                                            "sessions": 1
                                        }
                                    }),
                                );
                            }
                            Some("observe") if req.get("delta").is_some() => {
                                delta_attempts.fetch_add(1, Ordering::AcqRel);
                                let _ = write_json(
                                    &mut stream,
                                    &serde_json::json!({
                                        "error": {
                                            "code": "invalid_data",
                                            "message": "unknown field `delta`, expected `id`"
                                        }
                                    }),
                                );
                                break;
                            }
                            Some("observe") => {
                                plain_attempts.fetch_add(1, Ordering::AcqRel);
                                let _ = write_json(
                                    &mut stream,
                                    &serde_json::json!({
                                        "frame": {
                                            "session": session_json,
                                            "offset": 0,
                                            "history_rows": 0,
                                            "alternate_screen": false,
                                            "title": "",
                                            "application_cursor": false,
                                            "bracketed_paste": false,
                                            "vt": "fallback_ok"
                                        }
                                    }),
                                );
                            }
                            _ => {
                                let _ = write_json(&mut stream, &serde_json::json!("ack"));
                            }
                        }
                    }
                }));
            }
            for h in handlers {
                let _ = h.join();
            }
        });

        let link = DaemonLink::connect(socket).unwrap();
        let waker: crate::terminal::SharedWaker = Arc::new(Mutex::new(None));
        let session = link.open_guarded(&info, waker, ()).unwrap();
        let mut frames = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while frames.is_empty() && Instant::now() < deadline {
            let _ = session.drain_frames(&mut frames);
            if frames.is_empty() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].vt, "fallback_ok");
        assert!(!frames[0].incremental);
        assert_eq!(delta_attempts.load(Ordering::Acquire), 1);
        assert_eq!(plain_attempts.load(Ordering::Acquire), 1);

        drop(session);
        stop.store(true, Ordering::Release);
        server_thread.join().unwrap();
    }
}
