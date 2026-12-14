//! Talks to the Retty daemon that keeps local terminals alive while no window is open.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use retty_daemon::{
    Client, CreateSpec, DaemonInfo, Frame, SessionId, SessionInfo, ShutdownHandle, Size, Status,
};

use crate::terminal::{LaunchCommand, SessionStatus};

/// Frame rate for terminals nobody is looking at.
const BACKGROUND_INTERVAL: Duration = Duration::from_secs(1);
const FOREGROUND_INTERVAL: Duration = Duration::from_millis(16);

/// A reachable daemon socket.
#[derive(Clone, Debug)]
pub struct DaemonLink {
    pub(crate) socket: PathBuf,
    /// What the daemon said about itself, or why it couldn't.
    pub info: Option<DaemonInfo>,
    /// Set when the running daemon is older or newer than this program.
    pub mismatch: Option<String>,
}

impl DaemonLink {
    /// Connects to an already running daemon.
    pub fn connect(socket: PathBuf) -> Result<Self, String> {
        let mut client =
            Client::connect(&socket).map_err(|error| tr!("daemon.unreachable", error = error))?;
        let (info, mismatch) = match client.hello() {
            Ok(info) if info.build == retty_daemon::build_id() => (Some(info), None),
            Ok(info) => {
                let message = tr!(
                    "daemon.build",
                    server = info.build,
                    client = retty_daemon::build_id()
                );
                (Some(info), Some(message))
            }
            Err(_) => (None, Some(tr!("daemon.old").to_owned())),
        };
        Ok(Self {
            socket,
            info,
            mismatch,
        })
    }

    /// Connects to the user's daemon, starting `retty --daemon` in the background when needed.
    /// Protocol 7 can keep live PTYs in the holder across core upgrades.
    pub fn connect_or_start() -> Result<Self, String> {
        let socket = retty_daemon::socket_path().map_err(|error| error.to_string())?;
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
        let result = if running
            && self
                .info
                .as_ref()
                .is_some_and(|i| i.protocol == retty_daemon::PROTOCOL_VERSION)
        {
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
            (None, None) => "daemon".to_owned(),
        }
    }

    pub(crate) fn client(&self) -> Result<Client, String> {
        Client::connect(&self.socket).map_err(|error| tr!("daemon.connect", error = error))
    }

    pub fn sessions(&self) -> Result<Vec<SessionInfo>, String> {
        self.client()?
            .list()
            .map_err(|error| tr!("daemon.list", error = error))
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
            .map_err(|error| tr!("daemon.create", error = error))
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
        frames: mpsc::SyncSender<Box<Frame>>,
        ended: mpsc::Sender<SessionStatus>,
    ) -> Result<DaemonSession, String> {
        self.open_guarded(info, frames, ended, ())
    }

    /// Keep the master alive until all input preceding a user disconnect has
    /// been acknowledged. The window thread never waits for these writes.
    pub fn open_guarded(
        &self,
        info: &SessionInfo,
        frames: mpsc::SyncSender<Box<Frame>>,
        ended: mpsc::Sender<SessionStatus>,
        lease: impl Send + 'static,
    ) -> Result<DaemonSession, String> {
        let id = info.id;
        let mut attachment = if self.info.as_ref().is_some_and(|i| i.protocol >= 7) {
            Client::observe(&self.socket, id)
        } else {
            Client::attach(&self.socket, id)
        }
        .map_err(|error| tr!("daemon.attach", error = error))?;
        let detach = attachment.shutdown_handle().ok();
        let abort = attachment.shutdown_handle().ok();
        let visibility = attachment.shutdown_handle().ok();
        let (commands, command_rx) = mpsc::channel::<Command>();
        let mut client = self
            .client()?
            .pipeline(abort)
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
                            if let Some(visibility) = &visibility {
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

        // Start reading frames only after the control channel is ready. If this
        // spawn fails, dropping commands also releases the idle control worker.
        std::thread::Builder::new()
            .name(format!("retty-attach-{id}"))
            .spawn(move || {
                let mut last_status = Status::Running;
                let status = loop {
                    match attachment.recv() {
                        Ok(frame) => {
                            last_status = frame.session.status.clone();
                            if frames.send(Box::new(frame)).is_err() {
                                return;
                            }
                        }
                        Err(error) => break ended_status(&last_status, &error),
                    }
                };
                drop(frames);
                let _ = ended.send(status);
            })
            .map_err(|error| tr!("daemon.attachThread", error = error))?;

        Ok(DaemonSession {
            modern: self.modern(),
            palette: None,
            id,
            socket: self.socket.clone(),
            commands,
            detach,
            viewport: None,
            waker: Default::default(),
        })
    }
}

fn ended_status(last: &Status, error: &io::Error) -> SessionStatus {
    match last {
        Status::Exited { code, .. } => SessionStatus::Exited(Some(*code)),
        Status::Failed(reason) => SessionStatus::Lost(reason.clone()),
        Status::Running if error.kind() == io::ErrorKind::NotFound => {
            SessionStatus::Lost(tr!("daemon.sessionMissing").into())
        }
        Status::Running => SessionStatus::Lost(tr!("daemon.disconnected", error = error)),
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
    pub modern: bool,
    palette: Option<Box<crate::queries::Colors>>,
    id: SessionId,
    pub socket: PathBuf,
    pub viewport: Option<crate::history::Viewport>,
    pub waker: crate::terminal::SharedWaker,
    commands: mpsc::Sender<Command>,
    detach: Option<ShutdownHandle>,
}

impl Drop for DaemonSession {
    /// Ends the frame subscription only; the shell keeps running in the daemon.
    fn drop(&mut self) {
        if let Some(handle) = &self.detach {
            let _ = handle.shutdown();
        }
    }
}

impl DaemonSession {
    pub fn set_palette(&mut self, colors: crate::queries::Colors) {
        if self.modern && self.palette.as_deref() != Some(&colors) {
            self.palette = Some(Box::new(colors));
            let _ = self.commands.send(Command::Palette(colors));
        }
    }
    pub fn id(&self) -> SessionId {
        self.id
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

    pub fn clear(&self) {
        let _ = self.commands.send(Command::Clear);
    }
}

fn start_daemon(socket: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe().map_err(|error| tr!("daemon.executable", error = error))?;
    let log = socket.with_file_name("daemon.log");
    if let Some(parent) = socket.parent().filter(|dir| !dir.exists()) {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|error| tr!("daemon.folder", error = error))?;
    }
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut child = Command::new(exe)
        .arg("--daemon")
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        // Its own process group: Ctrl+C in the launching terminal must not reach it.
        .process_group(0)
        .spawn()
        .map_err(|error| tr!("daemon.start", error = error))?;
    // Reap it if it exits while this window is still open.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
