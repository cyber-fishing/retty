use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rune::Waker;

use crate::render::{self, Overlay, Palette, Rendered};

pub const INITIAL_ROWS: u16 = 30;
pub const INITIAL_COLS: u16 = 100;
const SCROLLBACK: usize = 4_000;
/// Cap per-frame PTY parsing so heavy output yields back to input and rendering.
const DRAIN_BYTE_BUDGET: usize = 128 * 1024;
const EVENT_CHANNEL_CAP: usize = 64;

pub type SharedWaker = Arc<Mutex<Option<Waker>>>;

pub(crate) fn wake(waker: &SharedWaker) {
    if let Ok(waker) = waker.lock()
        && let Some(waker) = waker.as_ref()
    {
        waker();
    }
}

/// Where a terminal's program runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalTarget {
    Local {
        shell: String,
    },
    Ssh {
        destination: String,
        port: Option<u16>,
        identity_file: Option<PathBuf>,
        control_path: PathBuf,
        /// Extra OpenSSH options. Network shares use the authenticated master separately.
        extra_args: Vec<String>,
        /// Variables exported in the remote shell.
        remote_env: Vec<(String, String)>,
    },
}

/// A program, its arguments and the local directory it starts in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Local working directory. Remote directories are handled inside `args`.
    pub cwd: Option<PathBuf>,
    /// Variables for the local process. Remote variables are exported inside `args`.
    pub env: Vec<(String, String)>,
}

impl LaunchCommand {
    /// Never execute a work page's initialization commands in an unintended
    /// default directory just because the saved directory was moved.
    pub fn checked_cwd(&self) -> Result<Option<&Path>, String> {
        if let Some(dir) = self.cwd.as_deref()
            && !dir.is_dir()
        {
            return Err(tr!("terminal.cwd", path = dir.display()));
        }
        Ok(self.cwd.as_deref())
    }
}

impl TerminalTarget {
    /// The command that starts this target in `cwd` with the page's variables `env`.
    pub fn launch(&self, cwd: &Path, env: &[(String, String)], init: &[String]) -> LaunchCommand {
        match self {
            Self::Local { shell } => LaunchCommand {
                program: shell.clone(),
                args: Vec::new(),
                cwd: Some(cwd.to_path_buf()),
                env: env.to_vec(),
            },
            Self::Ssh {
                destination,
                port,
                identity_file,
                control_path,
                extra_args,
                remote_env,
            } => {
                let mut args = vec![
                    "-tt".to_owned(),
                    retty_net::compression_option().to_owned(),
                    "-o".to_owned(),
                    "ControlMaster=auto".to_owned(),
                    "-o".to_owned(),
                    "ControlPersist=10m".to_owned(),
                    "-o".to_owned(),
                    format!("ControlPath={}", control_path.display()),
                    "-o".to_owned(),
                    "ServerAliveInterval=30".to_owned(),
                ];
                if let Some(port) = port {
                    args.push("-p".into());
                    args.push(port.to_string());
                }
                if let Some(identity_file) = identity_file {
                    args.push("-i".into());
                    args.push(identity_file.display().to_string());
                }
                args.extend(extra_args.iter().cloned());
                args.push("--".into());
                args.push(destination.clone());
                let exports: String = remote_env
                    .iter()
                    .chain(env)
                    .filter(|(key, _)| is_env_name(key))
                    .map(|(key, value)| format!("export {key}={}; ", shell_quote(value)))
                    .collect();
                let remote = cwd.to_string_lossy();
                let enter = if let Some(rest) = remote.strip_prefix("~/") {
                    format!("cd \"$HOME\"/{} && ", shell_quote(rest))
                } else if !remote.is_empty() && remote != "." && remote != "~" {
                    format!("cd {} && ", shell_quote(&remote))
                } else {
                    String::new()
                };
                // Initialization is part of the authenticated remote command, never
                // keystrokes that might accidentally answer an authentication prompt.
                let setup = if init.is_empty() {
                    String::new()
                } else {
                    format!("{{\n{}\n}}; ", init.join("\n"))
                };
                if !exports.is_empty() || !enter.is_empty() || !setup.is_empty() {
                    args.push(format!(
                        "{exports}{enter}{setup}exec \"${{SHELL:-/bin/sh}}\" -l"
                    ));
                }
                LaunchCommand {
                    program: "ssh".into(),
                    args,
                    cwd: None,
                    env: Vec::new(),
                }
            }
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::Local { shell } => Path::new(shell)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("shell")
                .to_owned(),
            Self::Ssh {
                destination,
                port: Some(port),
                ..
            } => format!("ssh -p {port} {destination}"),
            Self::Ssh { destination, .. } => format!("ssh {destination}"),
        }
    }

    /// Creates the private directory OpenSSH needs for its control socket.
    pub fn prepare(&self) -> Result<(), String> {
        if let Self::Ssh {
            control_path,
            destination,
            ..
        } = self
            && let Some(parent) = control_path.parent()
        {
            let (user, host) = destination
                .split_once('@')
                .map_or((None, destination.as_str()), |(u, h)| (Some(u), h));
            if !crate::import::valid_host(host)
                || user.is_some_and(|u| !crate::import::valid_user(u))
            {
                return Err(tr!("ssh.invalid").into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{DirBuilderExt, MetadataExt};
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .map_err(|e| tr!("ssh.controlDirectory", error = e))?;
                let meta = parent.symlink_metadata().map_err(|e| e.to_string())?;
                if !meta.is_dir()
                    || meta.uid() != nix::unistd::Uid::effective().as_raw()
                    || meta.mode() & 0o077 != 0
                {
                    return Err(tr!("ssh.privateDirectory").into());
                }
            }
        }
        Ok(())
    }
}

pub fn default_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// Lifecycle of the program in a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Running,
    Connecting(String),
    Dormant,
    Exited(Option<u32>),
    Lost(String),
    #[cfg(unix)]
    Missing,
}

/// Collects terminal-to-host notifications from the VT stream.
#[derive(Default)]
pub struct Tracker {
    #[cfg(unix)]
    pub(crate) graphics: crate::graphics::Graphics,
    pub(crate) links: crate::hyperlinks::Links,
    pub(crate) replies: crate::queries::Replies,
    title: Option<String>,
    /// Directory reported by the shell with OSC 7.
    cwd: Option<PathBuf>,
    /// Most recent OSC 52 clipboard write and its sequence number.
    clipboard: Option<(u64, String)>,
    bell: u64,
    shell: crate::shell::Commands,
    #[cfg(unix)]
    reports: retty_daemon::program::Reports,
    #[cfg(unix)]
    program: Option<retty_daemon::program::Signal>,
}

impl vt100::Callbacks for Tracker {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let title = String::from_utf8_lossy(title).trim().to_owned();
        self.title = (!title.is_empty()).then_some(title);
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        a: Option<u8>,
        b: Option<u8>,
        params: &[&[u16]],
        op: char,
    ) {
        self.replies.csi(screen, a, b, params, op);
    }

    fn unhandled_dcs(&mut self, screen: &mut vt100::Screen, kind: u8, data: &[u8]) {
        self.replies.dcs(screen, kind, data);
    }

    fn on_scroll(&mut self, _: vt100::capture::RowContents<'_>, alternate_screen: bool) {
        self.shell.scroll(alternate_screen);
        #[cfg(unix)]
        self.graphics.scroll(alternate_screen, 1);
    }

    #[cfg(unix)]
    fn clear_display(&mut self, alternate: bool) {
        self.graphics.clear(alternate);
    }

    #[cfg(unix)]
    fn kitty_graphics(&mut self, screen: &mut vt100::Screen, data: &[u8]) {
        self.graphics.kitty(screen, data, &mut self.replies);
    }

    #[cfg(unix)]
    fn sixel(&mut self, screen: &mut vt100::Screen, params: &[u16], data: &[u8]) {
        self.graphics.sixel(screen, params, data);
    }

    fn osc_cancelled(&mut self, screen: &mut vt100::Screen) {
        self.links.cancel(screen);
    }

    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        #[cfg(unix)]
        self.graphics.osc(screen, params);
        self.links.osc(screen, params);
        self.replies.osc(params);
        self.shell.osc(screen, params);
        #[cfg(unix)]
        {
            self.reports.osc(params);
            self.program = self.reports.current();
        }
        if let [b"7", url, ..] = params
            && let Some(path) = osc7_path(&String::from_utf8_lossy(url))
        {
            self.cwd = Some(path);
        }
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, _ty: &[u8], data: &[u8]) {
        if let Some(text) = base64_decode(data).and_then(|bytes| String::from_utf8(bytes).ok()) {
            let seq = self.clipboard.as_ref().map_or(1, |(seq, _)| seq + 1);
            self.clipboard = Some((seq, text));
        }
    }

    fn paste_from_clipboard(&mut self, _: &mut vt100::Screen, _ty: &[u8]) {
        // Clipboard reads are deliberately never answered.
    }

    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell += 1;
    }
}

/// The path of an OSC 7 `file://host/path` URL, percent-decoded.
pub fn osc7_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(byte) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

fn base64_decode(data: &[u8]) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let data: Vec<u8> = data
        .iter()
        .copied()
        .filter(|c| *c != b'=' && !c.is_ascii_whitespace())
        .collect();
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    for chunk in data.chunks(4) {
        let mut acc = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            acc |= value(*c)? << (18 - 6 * i);
        }
        let bytes = [(acc >> 16) as u8, (acc >> 8) as u8, acc as u8];
        out.extend_from_slice(&bytes[..chunk.len().saturating_sub(1)]);
    }
    Some(out)
}

fn parser(rows: u16, cols: u16, scrollback: usize) -> vt100::Parser<Tracker> {
    vt100::Parser::new_with_callbacks(
        NonZeroU16::new(rows.max(1)).expect("rows are positive"),
        NonZeroU16::new(cols.max(1)).expect("cols are positive"),
        scrollback,
        Tracker::default(),
    )
}

enum Event {
    Output(Vec<u8>),
    #[cfg(unix)]
    Frame(Box<retty_daemon::Frame>),
    Ended(SessionStatus),
}

struct DirectPty {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    input: mpsc::Sender<(Vec<u8>, Option<Arc<()>>)>,
    reply_slots: Arc<()>,
}

enum Backend {
    Direct(DirectPty),
    #[cfg(unix)]
    Daemon(crate::remote::DaemonSession),
    #[cfg(unix)]
    Pending(Option<retty_daemon::SessionId>),
}

fn next_input_version() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// One terminal: a PTY-backed program plus the parsed screen the UI draws.
pub struct TerminalSession {
    pub id: usize,
    pub page_id: String,
    pub cwd: PathBuf,
    pub shell_name: String,
    parser: vt100::Parser<Tracker>,
    backend: Backend,
    events: mpsc::Receiver<Event>,
    input_version: std::cell::Cell<u64>,
    status: SessionStatus,
    last_size: (u16, u16),
    scroll: usize,
    pid: Option<u32>,
    remote: bool,
    pub hosted_remote: bool,
    /// Rows of history above the screen (daemon sessions learn it from frames).
    history: usize,
    /// Live frames and history snapshots travel on separate sockets. An
    /// older response must never repaint over more recent live output.
    #[cfg(unix)]
    live_revision: u64,
    clipboard_seen: u64,
    /// The first daemon frame establishes a baseline instead of replaying an old OSC 52 write.
    #[cfg(unix)]
    clipboard_baseline_pending: bool,
    visible: Option<bool>,
    #[cfg(unix)]
    pictures: crate::pictures::Cache,
    last_focus: Option<bool>,
}

/// One cell of text with its column, wide characters taking a single entry.
pub type CellText = (u16, String);

/// The cells of a screen row, without trailing blanks.
pub fn row_cells(screen: &vt100::Screen, row: u16) -> Vec<CellText> {
    let (_, cols) = screen.size();
    let mut cells: Vec<CellText> = (0..cols.get())
        .filter_map(|col| screen.cell(row, col).map(|cell| (col, cell)))
        .filter(|(_, cell)| !cell.is_wide_continuation())
        .map(|(col, cell)| {
            let text = if cell.has_contents() {
                cell.contents().to_owned()
            } else {
                " ".into()
            };
            (col, text)
        })
        .collect();
    while cells.last().is_some_and(|(_, text)| text == " ") {
        cells.pop();
    }
    cells
}

/// Text of the cells whose columns fall in `from..=to`.
pub fn cells_text(cells: &[CellText], from: u16, to: u16) -> String {
    cells
        .iter()
        .filter(|(col, _)| (from..=to).contains(col))
        .map(|(_, text)| text.as_str())
        .collect()
}

impl TerminalSession {
    /// Starts `target` in a PTY owned by this process.
    pub fn spawn(
        id: usize,
        page_id: String,
        cwd: PathBuf,
        target: TerminalTarget,
        env: &[(String, String)],
        init: &[String],
        wake_slot: SharedWaker,
    ) -> Result<Self, String> {
        target.prepare()?;
        let launch = target.launch(&cwd, env, init);
        let system = native_pty_system();
        let pair = system
            .openpty(PtySize {
                rows: INITIAL_ROWS,
                cols: INITIAL_COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| tr!("terminal.open", error = error))?;

        let mut command = CommandBuilder::new(&launch.program);
        command.args(&launch.args);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "Retty");
        for (key, value) in &launch.env {
            command.env(key, value);
        }
        if let Some(dir) = launch.checked_cwd()? {
            command.cwd(dir);
        }

        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| tr!("terminal.launch", program = launch.program, error = error))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| tr!("terminal.read", error = error))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|error| tr!("terminal.write", error = error))?;
        let (event_tx, events) = mpsc::sync_channel::<Event>(EVENT_CHANNEL_CAP);
        let (input, input_rx) = mpsc::channel::<(Vec<u8>, Option<Arc<()>>)>();

        let output_wake = Arc::clone(&wake_slot);
        std::thread::Builder::new()
            .name(format!("retty-pty-read-{id}"))
            .spawn(move || {
                let mut buffer = [0_u8; 16 * 1024];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            if event_tx
                                .send(Event::Output(buffer[..count].to_vec()))
                                .is_err()
                            {
                                return;
                            }
                            wake(&output_wake);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                // The exit code is collected from the child handle on the UI side.
                let _ = event_tx.send(Event::Ended(SessionStatus::Exited(None)));
                wake(&output_wake);
            })
            .map_err(|error| tr!("terminal.readThread", error = error))?;
        std::thread::Builder::new()
            .name(format!("retty-pty-write-{id}"))
            .spawn(move || {
                while let Ok((bytes, _slot)) = input_rx.recv() {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                    let _ = writer.flush();
                }
            })
            .map_err(|error| tr!("terminal.writeThread", error = error))?;

        let pid = child.process_id();
        Ok(Self {
            id,
            page_id,
            cwd,
            shell_name: target.display_name(),
            parser: parser(INITIAL_ROWS, INITIAL_COLS, SCROLLBACK),
            backend: Backend::Direct(DirectPty {
                master: pair.master,
                child,
                input,
                reply_slots: Arc::new(()),
            }),
            events,
            input_version: std::cell::Cell::new(next_input_version()),
            status: SessionStatus::Running,
            last_size: (INITIAL_ROWS, INITIAL_COLS),
            scroll: 0,
            pid,
            remote: matches!(target, TerminalTarget::Ssh { .. }),
            hosted_remote: false,
            history: 0,
            #[cfg(unix)]
            live_revision: 0,
            clipboard_seen: 0,
            #[cfg(unix)]
            clipboard_baseline_pending: false,
            visible: None,
            #[cfg(unix)]
            pictures: Default::default(),
            last_focus: None,
        })
    }

    /// Wraps a session hosted by the Retty daemon.
    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_daemon(
        id: usize,
        page_id: String,
        cwd: PathBuf,
        shell_name: String,
        size: (u16, u16),
        pid: u32,
        remote: bool,
        connect: impl FnOnce(
            mpsc::SyncSender<Box<retty_daemon::Frame>>,
            mpsc::Sender<SessionStatus>,
        ) -> Result<crate::remote::DaemonSession, String>,
        wake_slot: SharedWaker,
    ) -> Result<Self, String> {
        let (event_tx, events) = mpsc::sync_channel::<Event>(2);
        let (frame_tx, frame_rx) = mpsc::sync_channel::<Box<retty_daemon::Frame>>(2);
        let (end_tx, end_rx) = mpsc::channel::<SessionStatus>();
        let mut session = connect(frame_tx, end_tx)?;
        session.waker = wake_slot.clone();
        // Funnel both channels into the session's single event queue.
        let frames_events = event_tx.clone();
        let frame_wake = Arc::clone(&wake_slot);
        std::thread::Builder::new()
            .name(format!("retty-daemon-frames-{id}"))
            .spawn(move || {
                while let Ok(frame) = frame_rx.recv() {
                    if frames_events.send(Event::Frame(frame)).is_err() {
                        return;
                    }
                    wake(&frame_wake);
                }
                if let Ok(status) = end_rx.recv() {
                    let _ = frames_events.send(Event::Ended(status));
                    wake(&frame_wake);
                }
            })
            .map_err(|error| tr!("terminal.daemonThread", error = error))?;
        drop(event_tx);
        Ok(Self {
            id,
            page_id,
            cwd,
            shell_name,
            parser: parser(size.0, size.1, 0),
            backend: Backend::Daemon(session),
            events,
            input_version: std::cell::Cell::new(next_input_version()),
            status: SessionStatus::Running,
            last_size: size,
            scroll: 0,
            pid: Some(pid),
            remote,
            hosted_remote: false,
            history: 0,
            #[cfg(unix)]
            live_revision: 0,
            clipboard_seen: 0,
            #[cfg(unix)]
            clipboard_baseline_pending: true,
            visible: None,
            #[cfg(unix)]
            pictures: Default::default(),
            last_focus: None,
        })
    }

    #[cfg(unix)]
    pub fn pending(
        id: usize,
        page_id: String,
        cwd: PathBuf,
        shell_name: String,
        previous: Option<retty_daemon::SessionId>,
    ) -> Self {
        Self {
            id,
            page_id,
            cwd,
            shell_name,
            backend: Backend::Pending(previous),
            events: mpsc::channel().1,
            input_version: std::cell::Cell::new(next_input_version()),
            status: SessionStatus::Dormant,
            remote: true,
            hosted_remote: true,
            pid: None,
            parser: parser(INITIAL_ROWS, INITIAL_COLS, 0),
            last_size: (INITIAL_ROWS, INITIAL_COLS),
            scroll: 0,
            history: 0,
            #[cfg(unix)]
            live_revision: 0,
            clipboard_seen: 0,
            #[cfg(unix)]
            clipboard_baseline_pending: true,
            visible: None,
            #[cfg(unix)]
            pictures: Default::default(),
            last_focus: None,
        }
    }

    #[cfg(unix)]
    pub(crate) fn reattach(&mut self, mut fresh: Self) {
        if self.daemon_id() == fresh.daemon_id() {
            fresh.clipboard_seen = self.clipboard_seen;
        }
        *self = fresh;
    }

    #[cfg(unix)]
    pub fn disconnect(&mut self, status: SessionStatus) {
        self.backend = Backend::Pending(self.daemon_id());
        self.events = mpsc::channel().1;
        self.status = status;
    }

    #[cfg(unix)]
    pub fn daemon(&self) -> Option<&crate::remote::DaemonSession> {
        if let Backend::Daemon(session) = &self.backend {
            Some(session)
        } else {
            None
        }
    }

    /// The daemon's identifier for this session, when it lives there.
    #[cfg(unix)]
    pub fn daemon_id(&self) -> Option<retty_daemon::SessionId> {
        match &self.backend {
            Backend::Daemon(session) => Some(session.id()),
            Backend::Pending(id) => *id,
            Backend::Direct(_) => None,
        }
    }

    #[cfg(not(unix))]
    pub fn daemon_id(&self) -> Option<String> {
        None
    }

    pub(crate) fn input_version(&self) -> u64 {
        self.input_version.get()
    }

    pub(crate) fn needs_confirmation(&self) -> bool {
        if !self.alive() {
            return false;
        }
        if self.remote || self.screen().alternate_screen() {
            return true;
        }
        #[cfg(unix)]
        if let Backend::Direct(pty) = &self.backend {
            return pty
                .master
                .process_group_leader()
                .is_none_or(|pid| pid <= 0 || Some(pid as u32) != self.pid);
        }
        true
    }

    pub fn send(&self, bytes: impl Into<Vec<u8>>) {
        let bytes = bytes.into();
        if bytes.is_empty() || !matches!(self.status, SessionStatus::Running) {
            return;
        }
        self.input_version.set(next_input_version());
        self.write_input(bytes);
    }

    pub fn report_focus(&mut self, focused: bool) {
        let old = self.last_focus.replace(focused);
        if old.is_some_and(|previous| previous != focused)
            && self.alive()
            && self.parser.screen().report_focus()
        {
            self.write_input(if focused {
                b"\x1b[I".to_vec()
            } else {
                b"\x1b[O".to_vec()
            });
        }
    }

    pub fn sync_delay(&self) -> Option<std::time::Duration> {
        self.parser
            .callbacks()
            .replies
            .deadline()
            .map(|d| d.saturating_duration_since(std::time::Instant::now()))
    }

    fn write_input(&self, bytes: Vec<u8>) {
        match &self.backend {
            Backend::Direct(pty) => {
                let _ = pty.input.send((bytes, None));
            }
            #[cfg(unix)]
            Backend::Daemon(session) => session.input(bytes),
            #[cfg(unix)]
            Backend::Pending(_) => {}
        }
    }

    /// Sends pasted text, bracketed when the program asked for it.
    pub fn paste(&self, text: &str) {
        self.send(paste_bytes(text, self.screen().bracketed_paste()));
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.clamp(2, 200);
        let cols = cols.clamp(10, 400);
        if self.last_size == (rows, cols) {
            return;
        }
        let resized = match &mut self.backend {
            Backend::Direct(pty) => pty
                .master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .is_ok(),
            #[cfg(unix)]
            Backend::Pending(_) => true,
            #[cfg(unix)]
            Backend::Daemon(session) => {
                session.resize(rows, cols);
                true
            }
        };
        if resized
            && let (Some(nz_rows), Some(nz_cols)) = (NonZeroU16::new(rows), NonZeroU16::new(cols))
        {
            self.parser.callbacks_mut().replies.release();
            self.parser.set_size(nz_rows, nz_cols);
            if matches!(self.backend, Backend::Direct(_)) {
                self.scroll = self.parser.screen().scrollback();
            }
            self.last_size = (rows, cols);
        }
    }

    pub fn size(&self) -> (u16, u16) {
        self.last_size
    }

    /// Applies queued output up to [`DRAIN_BYTE_BUDGET`]. Returns `(changed, more_pending)`.
    pub fn drain_output(&mut self) -> (bool, bool) {
        let mut changed = self.parser.callbacks_mut().replies.expire();
        let mut more = false;
        let mut bytes_processed = 0usize;
        #[cfg(unix)]
        let mut latest_frame: Option<Box<retty_daemon::Frame>> = None;

        while let Ok(event) = self.events.try_recv() {
            changed = true;
            match event {
                Event::Output(bytes) => {
                    bytes_processed += bytes.len();
                    self.parser.callbacks_mut().replies.begin_batch();
                    self.parser.process(&bytes);
                    let tracker = self.parser.callbacks_mut();
                    tracker.replies.end_batch();
                    #[cfg(unix)]
                    if tracker.reports.take_query() {
                        tracker.replies.status(retty_daemon::program::REPLY);
                    }
                    let replies = tracker.replies.take();
                    if !replies.is_empty()
                        && let Backend::Direct(pty) = &self.backend
                        && Arc::strong_count(&pty.reply_slots) <= 16
                    {
                        // Preserve ordering with keystrokes without invalidating a pending paste.
                        let _ = pty.input.send((replies, Some(pty.reply_slots.clone())));
                    }
                    if bytes_processed >= DRAIN_BYTE_BUDGET {
                        more = true;
                        break;
                    }
                }
                #[cfg(unix)]
                Event::Frame(frame) => {
                    latest_frame = Some(frame);
                }
                Event::Ended(status) => {
                    if matches!(self.status, SessionStatus::Running) {
                        self.status = status;
                    }
                }
            }
        }
        #[cfg(unix)]
        if let Some(frame) = latest_frame
            && frame.session.revision >= self.live_revision
        {
            if self.scroll == 0 || frame.history_rows == 0 || frame.alternate_screen {
                self.scroll = 0;
                self.apply_frame(&frame);
            } else {
                // Do not jump back to the live viewport while reading history.
                self.history = frame.history_rows;
                self.note_frame_clipboard(&frame.clipboard);
                let tracker = self.parser.callbacks_mut();
                tracker.bell = frame.bell;
                tracker.program = frame.program;
                tracker.clipboard = frame.clipboard.clone();
                tracker.shell = crate::shell::Commands::restore(frame.shell.clone());
            }
        }
        #[cfg(unix)]
        if let Some(snapshot) = self
            .daemon()
            .and_then(|d| d.viewport.as_ref())
            .and_then(|v| v.receive(self.scroll))
        {
            if let Some(frame) = snapshot {
                self.scroll = frame.offset;
                self.apply_frame(&frame);
            } else {
                self.scroll = 0;
            }
            changed = true;
        }
        if let Backend::Direct(pty) = &mut self.backend
            && let Ok(Some(exit)) = pty.child.try_wait()
            && !matches!(self.status, SessionStatus::Exited(Some(_)))
        {
            self.status = SessionStatus::Exited(Some(exit.exit_code()));
            changed = true;
        }
        // A long drain can itself cross the deadline; do not leave expired state behind
        // merely because the timeout elapsed after the initial expiry check.
        changed |= self.parser.callbacks_mut().replies.expire();
        (changed, more)
    }

    #[cfg(unix)]
    fn note_frame_clipboard(&mut self, clipboard: &Option<(u64, String)>) {
        if !self.clipboard_baseline_pending {
            return;
        }
        self.clipboard_baseline_pending = false;
        if let Some((seq, _)) = clipboard {
            self.clipboard_seen = self.clipboard_seen.max(*seq);
        }
    }

    #[cfg(unix)]
    fn apply_frame(&mut self, frame: &retty_daemon::Frame) {
        if frame.offset == 0 {
            if frame.session.revision < self.live_revision {
                return;
            }
            self.live_revision = frame.session.revision;
        }
        self.note_frame_clipboard(&frame.clipboard);
        let size = frame.session.size;
        let mut next = parser(size.rows, size.cols, 0);
        if frame.alternate_screen {
            next.process(b"\x1b[?1049h");
        }
        next.process(frame.vt.as_bytes());
        let (screen, tracker) = next.screen_and_callbacks_mut();
        tracker.links.restore_on(screen, &frame.links);
        self.pictures.remote.clone_from(&frame.pictures);
        tracker.title = (!frame.title.is_empty()).then(|| frame.title.clone());
        tracker.cwd = if self.remote && !self.hosted_remote {
            frame.cwd.clone()
        } else {
            frame.cwd.clone().or_else(|| frame.session.cwd.clone())
        };
        tracker.clipboard = frame.clipboard.clone();
        tracker.bell = frame.bell;
        tracker.program = frame.program;
        tracker.shell = crate::shell::Commands::restore(frame.shell.clone());
        self.parser = next;
        self.history = frame.history_rows;
        if let retty_daemon::Status::Exited { code, .. } = &frame.session.status {
            self.status = SessionStatus::Exited(Some(*code));
        }
    }

    /// Whether the program runs on another machine (an SSH session).
    pub fn is_remote(&self) -> bool {
        self.remote
    }

    /// Zero-syscall directory for the status bar: OSC 7 or daemon-cached cwd, else initial cwd.
    pub fn display_cwd(&self) -> &Path {
        self.parser.callbacks().cwd.as_deref().unwrap_or(&self.cwd)
    }

    /// The directory the program is in now: what the shell reported with OSC 7, else (for
    /// local sessions) the working directory of the shell process.
    pub fn current_cwd(&self) -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        if !self.remote
            && self.alive()
            && let Some(cwd) = self.pid.and_then(retty_daemon::process_cwd)
        {
            return Some(cwd);
        }
        if let Some(cwd) = &self.parser.callbacks().cwd {
            return Some(cwd.clone());
        }
        #[cfg(unix)]
        if !self.remote
            && let Some(pid) = self.pid
        {
            return retty_daemon::process_cwd(pid);
        }
        None
    }

    /// A clipboard write the program requested (OSC 52) that hasn't been taken yet.
    pub fn take_clipboard(&mut self) -> Option<String> {
        let (seq, text) = self.parser.callbacks().clipboard.as_ref()?;
        if *seq <= self.clipboard_seen {
            return None;
        }
        self.clipboard_seen = *seq;
        Some(text.clone())
    }

    #[cfg(unix)]
    pub fn program_signal(&self) -> Option<retty_daemon::program::Signal> {
        self.parser.callbacks().program.filter(|_| self.alive())
    }

    /// Recent OSC 133 command boundaries, without any captured command text.
    #[cfg(test)]
    pub fn shell_state(&self) -> Option<crate::shell::State> {
        self.parser.callbacks().shell.state()
    }

    pub fn bell_count(&self) -> u64 {
        self.parser.callbacks().bell
    }

    /// Rows of history above the screen.
    pub fn history_len(&self) -> usize {
        match &self.backend {
            Backend::Direct(_) => self.parser.screen().scrollback_len(),
            #[cfg(unix)]
            Backend::Daemon(_) | Backend::Pending(_) => self.history,
        }
    }

    /// Every line of history and screen, oldest first, as cells. Restores the viewport after.
    pub fn all_lines(&mut self) -> Vec<Vec<CellText>> {
        #[cfg(unix)]
        if !matches!(self.backend, Backend::Direct(_)) {
            return Vec::new();
        }
        let rows = usize::from(self.last_size.0);
        let saved = self.scroll;
        let history = self.history_len();
        let mut lines = vec![Vec::new(); history + rows];
        let mut offset = history;
        while let Some((actual, screen_rows)) = self.rows_at(offset) {
            let top = history.saturating_sub(actual);
            for (row, cells) in screen_rows.into_iter().enumerate() {
                if let Some(line) = lines.get_mut(top + row) {
                    *line = cells;
                }
            }
            if offset == 0 {
                break;
            }
            offset = offset.saturating_sub(rows.max(1));
        }
        self.scroll_to(saved);
        lines
    }

    /// The rows of the viewport scrolled `offset` rows back, and the offset actually reached.
    fn rows_at(&mut self, offset: usize) -> Option<(usize, Vec<Vec<CellText>>)> {
        let collect = |screen: &vt100::Screen| {
            let rows = screen.size().0.get();
            (0..rows)
                .map(|row| row_cells(screen, row))
                .collect::<Vec<_>>()
        };
        match &self.backend {
            Backend::Direct(_) => {
                self.parser.screen_mut().set_scrollback(offset);
                let actual = self.parser.screen().scrollback();
                Some((actual, collect(self.parser.screen())))
            }
            #[cfg(unix)]
            Backend::Pending(_) | Backend::Daemon(_) => None,
        }
    }

    /// Scrolls so that line `index` of [`Self::all_lines`] is near the middle of the viewport.
    pub fn reveal_line(&mut self, index: usize) {
        let rows = usize::from(self.last_size.0);
        let history = self.history_len();
        let offset = (history + rows / 2).saturating_sub(index).min(history);
        self.scroll_to(offset);
    }

    /// Index in [`Self::all_lines`] of the viewport's first row.
    pub fn top_line(&self) -> usize {
        self.history_len().saturating_sub(self.scroll)
    }

    pub fn status(&self) -> &SessionStatus {
        &self.status
    }

    pub fn alive(&self) -> bool {
        matches!(self.status, SessionStatus::Running)
    }

    /// The title the program set (OSC 0/2), if any.
    pub fn program_title(&self) -> Option<&str> {
        self.parser.callbacks().title.as_deref()
    }

    /// Prefer the program title or project directory. The home directory is
    /// deliberately quiet, so opening a fresh shell just shows its name.
    pub fn short_title(&self, home: &Path) -> &str {
        if let Some(title) = self.program_title().filter(|t| !t.trim().is_empty()) {
            return title;
        }
        let cwd = self.display_cwd();
        if cwd == home {
            return &self.shell_name;
        }
        cwd.file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && *s != "~")
            .unwrap_or(&self.shell_name)
    }

    #[cfg(unix)]
    pub fn display_pictures(&self, body: rune::El, cell: f32, height: f32) -> rune::El {
        if matches!(self.backend, Backend::Direct(_)) {
            let images = self.parser.callbacks().graphics.visible(self.screen());
            self.pictures.draw(body, &images, cell, height)
        } else {
            self.pictures
                .draw(body, &self.pictures.remote, cell, height)
        }
    }

    pub fn hyperlink(&self, row: u16, col: u16) -> Option<&str> {
        if self.parser.callbacks().replies.frozen().is_some() {
            return None;
        }
        self.parser.callbacks().links.at(self.screen(), row, col)
    }

    pub fn set_palette(&mut self, colors: crate::queries::Colors) {
        match &mut self.backend {
            Backend::Direct(pty) => {
                let (screen, tracker) = self.parser.screen_and_callbacks_mut();
                tracker.replies.set_colors(screen, colors);
                let replies = tracker.replies.take();
                if !replies.is_empty() && Arc::strong_count(&pty.reply_slots) <= 16 {
                    let _ = pty.input.send((replies, Some(pty.reply_slots.clone())));
                }
            }
            #[cfg(unix)]
            Backend::Daemon(d) => d.set_palette(colors),
            #[cfg(unix)]
            Backend::Pending(_) => {}
        }
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser
            .callbacks()
            .replies
            .frozen()
            .unwrap_or_else(|| self.parser.screen())
    }

    /// Plain text of the visible screen, mainly for tests and copying.
    pub fn contents(&self) -> String {
        self.screen().contents()
    }

    pub fn render(&self, palette: &Palette, overlay: Overlay<'_>) -> Rendered {
        let screen = self.screen();
        let overlay = Overlay {
            cursor: overlay.cursor && self.alive() && self.scroll == 0,
            cursor_style: screen.cursor_style(),
            ..overlay
        };
        render::render(screen, palette, overlay)
    }

    pub fn scroll_offset(&self) -> usize {
        self.scroll
    }

    /// Moves the viewport into history by `delta` rows (positive scrolls back).
    pub fn scroll_by(&mut self, delta: isize) {
        let target = self.scroll.saturating_add_signed(delta);
        self.scroll_to(target);
    }

    pub fn scroll_to(&mut self, rows: usize) {
        match &mut self.backend {
            Backend::Direct(_) => {
                self.parser.screen_mut().set_scrollback(rows);
                self.scroll = self.parser.screen().scrollback();
            }
            #[cfg(unix)]
            Backend::Pending(_) => {}
            #[cfg(unix)]
            Backend::Daemon(session) => {
                self.scroll = rows.min(self.history);
                session.scroll(self.scroll);
            }
        }
    }

    /// Tells the backend whether the terminal is on screen, so hidden ones sync less often.
    pub fn set_visible(&mut self, visible: bool) {
        if self.visible == Some(visible) {
            return;
        }
        self.visible = Some(visible);
        #[cfg(unix)]
        if let Backend::Daemon(session) = &self.backend {
            session.set_visible(visible);
        }
    }

    /// Clears the owning PTY's history and returns to the live viewport.
    pub fn clear_history(&mut self) {
        #[cfg(unix)]
        if let Some(daemon) = self.daemon() {
            daemon.clear();
        }
        if let Backend::Direct(_) = &self.backend {
            let (screen, tracker) = self.parser.screen_and_callbacks_mut();
            tracker.shell.clear_history(screen);
            #[cfg(unix)]
            tracker
                .graphics
                .scroll(false, screen.scrollback_len() as i32);
            screen.clear_scrollback();
            tracker.links.clear(screen);
        }
        self.scroll = 0;
    }

    /// Ends the program. For daemon sessions this asks the daemon to close it.
    pub fn terminate(&mut self) {
        match &mut self.backend {
            Backend::Direct(pty) => {
                let _ = pty.child.kill();
            }
            #[cfg(unix)]
            Backend::Daemon(session) => session.close(),
            #[cfg(unix)]
            Backend::Pending(_) => {}
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // Direct PTYs die with their window. Daemon sessions outlive it on purpose.
        if let Backend::Direct(pty) = &mut self.backend {
            let _ = pty.child.kill();
        }
    }
}

/// Preserve line breaks for editors that explicitly requested a bracketed
/// paste. Otherwise match the Enter key. Control bytes can never end the
/// bracket early or be interpreted as shortcuts by the receiving PTY.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let mut out = String::with_capacity(text.len() + 12);
    if bracketed {
        out.push_str("\x1b[200~");
    }
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' | '\n' => {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(if bracketed { '\n' } else { '\r' });
            }
            '\t' => out.push(ch),
            _ if ch.is_control() => {}
            _ => out.push(ch),
        }
    }
    if bracketed {
        out.push_str("\x1b[201~");
    }
    out.into_bytes()
}

/// Whether `name` is a valid shell variable name.
pub fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn ssh_control_path(machine_id: &str) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    machine_id.hash(&mut hasher);
    #[cfg(unix)]
    let user = nix::unistd::Uid::effective();
    #[cfg(not(unix))]
    let user = "user";
    // Unix socket paths are limited to ~104 bytes, so stay under /tmp with a short name.
    PathBuf::from("/tmp")
        .join(format!("retty-{user}"))
        .join(format!("{:012x}", hasher.finish() & 0xffff_ffff_ffff))
}

/// Terminal modes that change how keys are encoded.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyModes {
    pub application_cursor: bool,
    pub disambiguate: bool,
    pub report_all_keys: bool,
    pub report_associated_text: bool,
    pub modify_other_keys: u16,
}

impl KeyModes {
    pub fn of(screen: &vt100::Screen) -> Self {
        let flags = screen.keyboard_flags();
        Self {
            application_cursor: screen.application_cursor(),
            disambiguate: flags & 1 != 0,
            report_all_keys: flags & 8 != 0,
            report_associated_text: flags & 16 != 0,
            modify_other_keys: screen.modify_other_keys(),
        }
    }
}

/// Rune can report a C0 character instead of the logical key on some platforms.
/// CSI-u uses the printable key's codepoint, not the resulting control byte.
fn kitty_key_code(ch: char, ctrl: bool) -> u32 {
    if ctrl {
        let base = match ch {
            '\0' => Some(' '),
            '\x01'..='\x1a' => char::from_u32(ch as u32 + 96),
            '\x1b' => Some('['),
            '\x1c' => Some('\\'),
            '\x1d' => Some(']'),
            '\x1e' => Some('^'),
            '\x1f' => Some('_'),
            '\x7f' => Some('?'),
            _ => None,
        };
        if let Some(base) = base {
            return u32::from(base);
        }
    }
    // Rune supplies the shifted character for ordinary text. Lowercasing
    // recovers the key code for letters without inventing layout-specific
    // mappings for shifted punctuation.
    let mut lowercase = ch.to_lowercase();
    let first = lowercase.next().unwrap_or(ch);
    if lowercase.next().is_none() {
        u32::from(first)
    } else {
        u32::from(ch)
    }
}

fn encode_kitty_unicode(code: u32, modifier: u8, text: Option<&str>) -> Vec<u8> {
    let mut out = format!("\x1b[{code}");
    if modifier != 1 || text.is_some() {
        out.push(';');
        out.push_str(&modifier.to_string());
    }
    if let Some(text) = text {
        out.push(';');
        for (index, ch) in text.chars().enumerate() {
            if index != 0 {
                out.push(':');
            }
            out.push_str(&u32::from(ch).to_string());
        }
    }
    out.push('u');
    out.into_bytes()
}

fn kitty_associated_text(key: &rune::Key, mods: rune::Mods) -> Option<&str> {
    let rune::Key::Text(text) = key else {
        return None;
    };
    // Ctrl chords (apart from Ctrl+Alt/AltGr text), Super chords and control
    // characters are key events, not associated text. IME commits bypass key
    // encoding entirely and remain plain UTF-8.
    if text.is_empty()
        || text.chars().any(char::is_control)
        || mods.logo
        || (mods.ctrl && !mods.alt)
    {
        None
    } else {
        Some(text)
    }
}

pub fn encode_key(key: &rune::KeyEvent, modes: KeyModes) -> Option<Vec<u8>> {
    use rune::Key;

    let mods = key.mods;
    // ⌘ shortcuts belong to the app (copy, paste, new tab); Ctrl is the terminal's on macOS.
    if mods.cmd && !mods.ctrl {
        return None;
    }

    let modifier = 1
        + u8::from(mods.shift)
        + 2 * u8::from(mods.alt)
        + 4 * u8::from(mods.ctrl)
        + 8 * u8::from(mods.logo);

    // Kitty takes precedence when both enhanced keyboard protocols are on.
    // Flag 16 only adds a field to sequences enabled by flags 1 or 8.
    if modes.disambiguate || modes.report_all_keys {
        let modified_text = mods.ctrl || mods.alt || mods.logo;
        let code = match &key.key {
            Key::Enter if modes.report_all_keys || modifier > 1 => Some(13),
            Key::Backspace if modes.report_all_keys || modifier > 1 => Some(127),
            Key::Tab if modes.report_all_keys || modifier > 1 => Some(9),
            Key::Escape => Some(27),
            Key::Command(_) | Key::Text(_)
                if modes.report_all_keys || (modes.disambiguate && modified_text) =>
            {
                let ch = match &key.key {
                    Key::Command(ch) => Some(*ch),
                    Key::Text(text) => text.chars().next(),
                    _ => None,
                };
                ch.map(|ch| kitty_key_code(ch, mods.ctrl))
            }
            _ => None,
        };
        if let Some(code) = code {
            let text = modes
                .report_associated_text
                .then(|| kitty_associated_text(&key.key, mods))
                .flatten();
            return Some(encode_kitty_unicode(code, modifier, text));
        }
    }

    // Preserve xterm modifyOtherKeys behavior when Kitty disambiguation did
    // not claim the event. In particular, level 1 keeps legacy Ctrl chords.
    if modes.modify_other_keys != 0 {
        let code = match &key.key {
            Key::Enter if modifier > 1 => Some(13),
            Key::Backspace if modifier > 1 => Some(127),
            Key::Tab if modifier > 1 => Some(9),
            Key::Escape if modifier > 1 => Some(27),
            Key::Command(_) | Key::Text(_)
                if (mods.ctrl || mods.alt) && modes.modify_other_keys == 2 =>
            {
                let ch = match &key.key {
                    Key::Command(ch) => Some(*ch),
                    Key::Text(text) if text.len() == 1 => text.chars().next(),
                    _ => None,
                };
                ch.filter(char::is_ascii).map(|c| match c {
                    '\0' => 32,
                    '\x01'..='\x1a' => c as u32 + 96,
                    _ => c.to_ascii_lowercase() as u32,
                })
            }
            _ => None,
        };
        if let Some(code) = code {
            return Some(format!("\x1b[27;{modifier};{code}~").into_bytes());
        }
    }

    if mods.ctrl {
        let ch = match &key.key {
            Key::Text(text) if text.chars().count() == 1 => text.chars().next(),
            Key::Command(ch) => Some(*ch),
            _ => None,
        };
        if let Some(ch) = ch {
            let byte = match ch {
                // Some platforms already deliver the C0 control character.
                '\u{1}'..='\u{1f}' => Some(ch as u8),
                'a'..='z' => Some(ch as u8 - b'a' + 1),
                'A'..='Z' => Some(ch as u8 - b'A' + 1),
                ' ' | '@' | '2' => Some(0),
                '[' | '3' => Some(0x1b),
                '\\' | '4' => Some(0x1c),
                ']' | '5' => Some(0x1d),
                '^' | '6' => Some(0x1e),
                '_' | '-' | '7' => Some(0x1f),
                '?' | '8' => Some(0x7f),
                _ => None,
            };
            if let Some(byte) = byte {
                return Some(with_alt(mods.alt, vec![byte]));
            }
        }
    }

    let cursor = |letter: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{}", letter as char).into_bytes()
        } else if modes.application_cursor && !modes.report_all_keys {
            vec![0x1b, b'O', letter]
        } else {
            vec![0x1b, b'[', letter]
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[{code};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };

    let bytes = match &key.key {
        Key::Text(text) if !mods.ctrl => return Some(with_alt(mods.alt, text.as_bytes().to_vec())),
        Key::Enter => with_alt(mods.alt, b"\r".to_vec()),
        Key::Backspace => with_alt(mods.alt, vec![0x7f]),
        Key::Tab if mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => b"\t".to_vec(),
        Key::Escape => vec![0x1b],
        Key::Up => cursor(b'A'),
        Key::Down => cursor(b'B'),
        Key::Right => cursor(b'C'),
        Key::Left => cursor(b'D'),
        Key::Home => cursor(b'H'),
        Key::End => cursor(b'F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::Function(n @ 1..=4) => {
            let letter = b"PQRS"[usize::from(n - 1)];
            if modifier > 1 {
                format!("\x1b[1;{modifier}{}", letter as char).into_bytes()
            } else {
                vec![0x1b, b'O', letter]
            }
        }
        Key::Function(n @ 5..=12) => tilde([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)]),
        _ => return None,
    };
    Some(bytes)
}

/// A pointer event to report to a program that enabled mouse tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press(u8),
    Release(u8),
    Drag(u8),
    /// Motion with no button held, reported only in DECSET 1003 mode.
    Motion,
    WheelUp,
    WheelDown,
}

/// Encodes a mouse event for the program's requested protocol, or `None` when it doesn't want it.
/// `row` and `col` are zero-based cells.
pub fn encode_mouse(
    screen: &vt100::Screen,
    kind: MouseKind,
    row: u16,
    col: u16,
    mods: rune::Mods,
) -> Option<Vec<u8>> {
    use vt100::{MouseProtocolEncoding as Enc, MouseProtocolMode as Mode};
    let mode = screen.mouse_protocol_mode();
    let wanted = match kind {
        MouseKind::Press(_) | MouseKind::WheelUp | MouseKind::WheelDown => mode != Mode::None,
        MouseKind::Release(_) => matches!(
            mode,
            Mode::PressRelease | Mode::ButtonMotion | Mode::AnyMotion
        ),
        MouseKind::Drag(_) => matches!(mode, Mode::ButtonMotion | Mode::AnyMotion),
        MouseKind::Motion => mode == Mode::AnyMotion,
    };
    if !wanted {
        return None;
    }
    let mut code: u32 = match kind {
        MouseKind::Press(button) | MouseKind::Release(button) => u32::from(button.min(2)),
        MouseKind::Drag(button) => 32 + u32::from(button.min(2)),
        MouseKind::Motion => 35,
        MouseKind::WheelUp => 64,
        MouseKind::WheelDown => 65,
    };
    code += 4 * u32::from(mods.shift) + 8 * u32::from(mods.alt) + 16 * u32::from(mods.ctrl);
    let (x, y) = (u32::from(col) + 1, u32::from(row) + 1);
    match screen.mouse_protocol_encoding() {
        Enc::Sgr => {
            let end = if matches!(kind, MouseKind::Release(_)) {
                'm'
            } else {
                'M'
            };
            Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes())
        }
        encoding => {
            if matches!(kind, MouseKind::Release(_)) {
                code = (code & !3) | 3;
            }
            let mut out = b"\x1b[M".to_vec();
            for value in [code, x, y] {
                let value = value + 32;
                if encoding == Enc::Utf8 {
                    let ch = char::from_u32(value)?;
                    let mut buf = [0; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                } else {
                    out.push(u8::try_from(value).ok()?);
                }
            }
            Some(out)
        }
    }
}

fn with_alt(alt: bool, mut bytes: Vec<u8>) -> Vec<u8> {
    if alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Key, KeyEvent, Mods};

    fn event(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    fn encode(key: Key, mods: Mods) -> Option<Vec<u8>> {
        encode_key(&event(key, mods), KeyModes::default())
    }

    fn kitty(flags: u16) -> KeyModes {
        KeyModes {
            disambiguate: flags & 1 != 0,
            report_all_keys: flags & 8 != 0,
            report_associated_text: flags & 16 != 0,
            ..Default::default()
        }
    }

    fn assert_keys(modes: KeyModes, cases: Vec<(Key, Mods, &[u8])>) {
        for (key, mods, expected) in cases {
            assert_eq!(
                encode_key(&event(key.clone(), mods), modes),
                Some(expected.to_vec()),
                "unexpected encoding for {key:?} with {mods:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn unclosed_synchronized_output_expires_without_more_events() {
        let mut term = TerminalSession::pending(1, "test".into(), "/".into(), "sh".into(), None);
        term.status = SessionStatus::Running;
        let (output, events) = mpsc::sync_channel(1);
        term.events = events;
        output
            .send(Event::Output(
                b"before\x1b[?2026h\x1b[H\x1b[Kafter".to_vec(),
            ))
            .unwrap();

        assert!(term.drain_output().0);
        assert_eq!(term.contents(), "before");
        assert!(term.sync_delay().is_some());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(term.drain_output().0);
        assert_eq!(term.contents(), "after");
        assert!(term.sync_delay().is_none());
    }

    #[cfg(unix)]
    fn daemon_frame(id: retty_daemon::SessionId, revision: u64) -> retty_daemon::Frame {
        use retty_daemon::{SessionInfo, Size, Status};
        retty_daemon::Frame {
            session: SessionInfo {
                id,
                pid: 1,
                shell: "sh".into(),
                args: vec![],
                initial_cwd: "/".into(),
                size: Size::default(),
                status: Status::Running,
                revision,
                cwd: None,
            },
            offset: 0,
            history_rows: 2,
            alternate_screen: false,
            title: "new".into(),
            application_cursor: false,
            bracketed_paste: false,
            vt: String::new(),
            links: vec![],
            pictures: vec![],
            cwd: None,
            clipboard: None,
            bell: 2,
            program: None,
            shell: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_delayed_snapshot_cannot_replace_more_recent_live_output() {
        let id = retty_daemon::SessionId::new_v4();
        let mut term =
            TerminalSession::pending(1, "test".into(), "/".into(), "sh".into(), Some(id));
        let mut frame = daemon_frame(id, 42);
        frame.vt = "baseline".into();
        frame.clipboard = Some((1, "before attachment".into()));
        term.apply_frame(&frame);
        assert!(term.take_clipboard().is_none());

        frame.session.revision = 43;
        frame.vt = "latest output".into();
        frame.clipboard = Some((2, "recent".into()));
        term.apply_frame(&frame);
        assert_eq!(term.take_clipboard().as_deref(), Some("recent"));
        frame.session.revision = 42;
        frame.vt = "stale".into();
        frame.clipboard = Some((1, "old".into()));
        term.apply_frame(&frame);
        assert!(term.contents().contains("latest output"));
        assert!(term.take_clipboard().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn attachment_and_reconnect_do_not_replay_clipboard_writes() {
        use crate::shell::{Command, Position, State};
        let id = retty_daemon::SessionId::new_v4();
        let mut term =
            TerminalSession::pending(1, "test".into(), "/".into(), "sh".into(), Some(id));
        let state = State {
            first_line: 4,
            commands: vec![Command {
                prompt: Position { line: 4, column: 0 },
                input: Some(Position { line: 4, column: 2 }),
                output: Some(Position { line: 5, column: 0 }),
                end: Some(Position { line: 6, column: 0 }),
                exit_code: Some(9),
            }],
        };
        let mut frame = daemon_frame(id, 1);
        frame.clipboard = Some((8, "before attachment".into()));
        frame.shell = Some(state.clone());
        term.apply_frame(&frame);
        assert!(term.take_clipboard().is_none());
        assert_eq!(term.shell_state(), Some(state));

        // Frames from an older daemon omit the optional shell field entirely.
        let mut json = serde_json::to_value(&frame).unwrap();
        json.as_object_mut().unwrap().remove("shell");
        let old: retty_daemon::Frame = serde_json::from_value(json).unwrap();
        assert!(old.shell.is_none());

        frame.session.revision = 2;
        frame.clipboard = Some((9, "new write".into()));
        term.apply_frame(&frame);
        assert_eq!(term.take_clipboard().as_deref(), Some("new write"));

        let fresh = TerminalSession::pending(2, "test".into(), "/".into(), "sh".into(), Some(id));
        term.reattach(fresh);
        frame.session.revision = 3;
        frame.clipboard = Some((10, "while disconnected".into()));
        term.apply_frame(&frame);
        assert!(term.take_clipboard().is_none());
        frame.session.revision = 4;
        frame.clipboard = Some((11, "after reconnect".into()));
        term.apply_frame(&frame);
        assert_eq!(term.take_clipboard().as_deref(), Some("after reconnect"));
    }

    #[cfg(unix)]
    #[test]
    fn managed_frame_restores_decscusr_for_rendering() {
        use retty_daemon::SessionId;
        let id = SessionId::new_v4();
        let mut source = parser(10, 40, 0);
        source.process(b"\x1b[3 q");
        let mut frame = daemon_frame(id, 1);
        frame.vt = source.screen().state_formatted();
        assert!(frame.vt.contains("\x1b[3 q"));

        let mut term =
            TerminalSession::pending(1, "test".into(), "/".into(), "sh".into(), Some(id));
        term.apply_frame(&frame);
        term.status = SessionStatus::Running;
        assert_eq!(
            term.screen().cursor_style(),
            vt100::CursorStyle::BlinkUnderline
        );
        let rendered = term.render(
            &Palette::default(),
            Overlay {
                cursor: true,
                ..Overlay::default()
            },
        );
        assert_eq!(
            rendered.cursor.unwrap().style,
            vt100::CursorStyle::BlinkUnderline
        );
    }

    #[test]
    fn paste_preserves_unicode_and_cannot_break_out_of_brackets() {
        assert_eq!(
            paste_bytes("写入\r\ntext\tend\n", false),
            "写入\rtext\tend\r".as_bytes()
        );
        let data = paste_bytes("ab\x1b[201~\r\ncd\x00\x03", true);
        assert_eq!(data, b"\x1b[200~ab[201~\ncd\x1b[201~");
    }

    #[test]
    fn osc_sequences_report_directory_clipboard_and_bell() {
        let mut parser = parser(4, 20, 0);
        parser.process(b"\x1b]7;file://host/tmp/a%20b\x07\x1b]52;c;aGVsbG8=\x07\x07");
        let tracker = parser.callbacks();
        assert_eq!(tracker.cwd.as_deref(), Some(Path::new("/tmp/a b")));
        assert_eq!(tracker.clipboard, Some((1, "hello".to_owned())));
        assert_eq!(tracker.bell, 1);
        assert_eq!(base64_decode(b"5Lit5paH"), Some("中文".as_bytes().to_vec()));
    }

    #[test]
    fn direct_parser_records_shell_commands_and_ignores_clipboard_reads() {
        let mut parser = parser(4, 20, 10);
        parser.process(b"\x1b]52;c;?\x07");
        assert!(parser.callbacks_mut().replies.take().is_empty());
        parser.process(
            b"\x1b]133;A\x07prompt$ \x1b]133;B\x07secret\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;17\x07",
        );
        let state = parser.callbacks().shell.state().unwrap();
        assert_eq!(state.commands.len(), 1);
        let command = state.commands[0];
        assert_eq!(
            command.prompt,
            crate::shell::Position { line: 0, column: 0 }
        );
        assert_eq!(
            command.input,
            Some(crate::shell::Position { line: 0, column: 8 })
        );
        assert_eq!(command.exit_code, Some(17));
        assert_eq!(
            command.end,
            Some(crate::shell::Position { line: 2, column: 0 })
        );
        assert!(!serde_json::to_string(&state).unwrap().contains("secret"));
    }

    #[test]
    fn row_cells_keep_columns_of_wide_characters() {
        let mut parser = parser(2, 20, 0);
        parser.process("a你b  ".as_bytes());
        let cells = row_cells(parser.screen(), 0);
        assert_eq!(
            cells,
            vec![(0, "a".into()), (1, "你".into()), (3, "b".into())]
        );
        assert_eq!(cells_text(&cells, 1, 3), "你b");
    }

    #[test]
    fn shell_quote_preserves_path_with_spaces_and_quotes() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn control_socket_paths_are_short_and_machine_specific() {
        let first = ssh_control_path("machine-a");
        let second = ssh_control_path("machine-b");
        assert_ne!(first, second);
        assert!(first.to_string_lossy().len() < 80);
    }

    #[test]
    fn ssh_target_reuses_the_machine_connection_and_enters_the_directory() {
        let target = TerminalTarget::Ssh {
            destination: "dev@example.test".into(),
            port: Some(2222),
            identity_file: None,
            control_path: PathBuf::from("/tmp/retty-x/abc"),
            extra_args: vec!["-R".into(), "127.0.0.1:20001".into()],
            remote_env: vec![("ALL_PROXY".into(), "socks5h://127.0.0.1:20001".into())],
        };
        let env = vec![("APP_ENV".to_owned(), "dev's".to_owned())];
        let launch = target.launch(Path::new("/srv/my app"), &env, &[]);
        assert_eq!(launch.program, "ssh");
        assert!(
            launch
                .args
                .contains(&retty_net::compression_option().to_string())
        );
        assert!(launch.args.contains(&"ControlMaster=auto".to_owned()));
        assert!(
            launch
                .args
                .contains(&"ControlPath=/tmp/retty-x/abc".to_owned())
        );
        assert!(launch.args.windows(2).any(|pair| pair == ["-p", "2222"]));
        assert!(
            launch
                .args
                .windows(2)
                .any(|pair| pair == ["-R", "127.0.0.1:20001"])
        );
        assert_eq!(
            launch.args.last().unwrap(),
            "export ALL_PROXY='socks5h://127.0.0.1:20001'; export APP_ENV='dev'\\''s'; \
             cd '/srv/my app' && exec \"${SHELL:-/bin/sh}\" -l"
        );
        assert!(is_env_name("_A1") && !is_env_name("1A") && !is_env_name("A-B"));
        assert_eq!(launch.cwd, None);
    }

    #[test]
    fn maps_text_and_terminal_navigation_keys() {
        assert_eq!(
            encode(Key::Text("λ".into()), Mods::NONE),
            Some("λ".as_bytes().to_vec())
        );
        assert_eq!(encode(Key::Up, Mods::NONE), Some(b"\x1b[A".to_vec()));
        assert_eq!(encode(Key::Enter, Mods::NONE), Some(b"\r".to_vec()));
        assert_eq!(encode(Key::Tab, Mods::SHIFT), Some(b"\x1b[Z".to_vec()));
        assert_eq!(
            encode(Key::Function(5), Mods::NONE),
            Some(b"\x1b[15~".to_vec())
        );
    }

    #[test]
    fn application_cursor_mode_changes_arrow_keys() {
        let modes = KeyModes {
            application_cursor: true,
            ..Default::default()
        };
        assert_eq!(
            encode_key(&event(Key::Up, Mods::NONE), modes),
            Some(b"\x1bOA".to_vec())
        );
    }

    #[test]
    fn maps_control_c_to_etx_in_either_form() {
        assert_eq!(encode(Key::Text("c".into()), Mods::CTRL), Some(vec![3]));
        assert_eq!(encode(Key::Text("\u{3}".into()), Mods::CTRL), Some(vec![3]));
        assert_eq!(encode(Key::Command('c'), Mods::CTRL), Some(vec![3]));
        assert_eq!(encode(Key::Text("[".into()), Mods::CTRL), Some(vec![0x1b]));
    }

    #[test]
    fn kitty_disambiguation_separates_modified_special_keys_and_ctrl_j() {
        assert_keys(
            kitty(1),
            vec![
                (Key::Enter, Mods::NONE, b"\r"),
                (Key::Enter, Mods::SHIFT, b"\x1b[13;2u"),
                (Key::Enter, Mods::ALT, b"\x1b[13;3u"),
                (Key::Enter, Mods::CTRL, b"\x1b[13;5u"),
                (Key::Tab, Mods::NONE, b"\t"),
                (Key::Tab, Mods::SHIFT, b"\x1b[9;2u"),
                (Key::Backspace, Mods::NONE, b"\x7f"),
                (Key::Backspace, Mods::ALT, b"\x1b[127;3u"),
                (Key::Escape, Mods::NONE, b"\x1b[27u"),
                (Key::Text("a".into()), Mods::NONE, b"a"),
                (Key::Text("A".into()), Mods::SHIFT, b"A"),
                (Key::Text("j".into()), Mods::CTRL, b"\x1b[106;5u"),
                (Key::Text("\n".into()), Mods::CTRL, b"\x1b[106;5u"),
                (Key::Text("[".into()), Mods::CTRL, b"\x1b[91;5u"),
                (Key::Text("\u{1b}".into()), Mods::CTRL, b"\x1b[91;5u"),
                (Key::Text("λ".into()), Mods::ALT, b"\x1b[955;3u"),
                (Key::Text("a".into()), Mods::LOGO, b"\x1b[97;9u"),
            ],
        );
    }

    #[test]
    fn kitty_report_all_covers_plain_text_and_legacy_special_keys() {
        assert_keys(
            kitty(8),
            vec![
                (Key::Text("a".into()), Mods::NONE, b"\x1b[97u"),
                (Key::Text("λ".into()), Mods::NONE, b"\x1b[955u"),
                (Key::Enter, Mods::NONE, b"\x1b[13u"),
                (Key::Enter, Mods::SHIFT, b"\x1b[13;2u"),
                (Key::Tab, Mods::NONE, b"\x1b[9u"),
                (Key::Tab, Mods::SHIFT, b"\x1b[9;2u"),
                (Key::Backspace, Mods::NONE, b"\x1b[127u"),
                (Key::Escape, Mods::NONE, b"\x1b[27u"),
                (Key::Text("j".into()), Mods::CTRL, b"\x1b[106;5u"),
                (Key::Up, Mods::SHIFT, b"\x1b[1;2A"),
                (Key::Function(5), Mods::NONE, b"\x1b[15~"),
            ],
        );
        let modes = KeyModes {
            application_cursor: true,
            ..kitty(8)
        };
        assert_eq!(
            encode_key(&event(Key::Up, Mods::NONE), modes),
            Some(b"\x1b[A".to_vec())
        );
    }

    #[test]
    fn kitty_associated_text_contains_codepoints_not_control_chord_text() {
        assert_keys(
            kitty(25),
            vec![
                (Key::Text("a".into()), Mods::NONE, b"\x1b[97;1;97u"),
                (Key::Text("A".into()), Mods::SHIFT, b"\x1b[97;2;65u"),
                (Key::Text("Λ".into()), Mods::SHIFT, b"\x1b[955;2;923u"),
                (
                    Key::Text("a\u{301}".into()),
                    Mods::NONE,
                    b"\x1b[97;1;97:769u",
                ),
                (Key::Text("j".into()), Mods::CTRL, b"\x1b[106;5u"),
                (Key::Text("\n".into()), Mods::CTRL, b"\x1b[106;5u"),
                (
                    Key::Text("A".into()),
                    Mods::CTRL | Mods::SHIFT,
                    b"\x1b[97;6u",
                ),
                (Key::Enter, Mods::NONE, b"\x1b[13u"),
                (Key::Backspace, Mods::NONE, b"\x1b[127u"),
            ],
        );
    }

    #[test]
    fn legacy_ctrl_and_modify_other_keys_survive_kitty_negotiation() {
        assert_eq!(encode(Key::Text("j".into()), Mods::CTRL), Some(vec![10]));
        assert_eq!(encode(Key::Text("\n".into()), Mods::CTRL), Some(vec![10]));
        assert_eq!(
            encode(
                Key::Command('c'),
                Mods {
                    cmd: true,
                    ctrl: true,
                    ..Mods::NONE
                },
            ),
            Some(vec![3])
        );

        let modify = KeyModes {
            modify_other_keys: 2,
            ..Default::default()
        };
        assert_keys(
            modify,
            vec![
                (Key::Text("c".into()), Mods::CTRL, b"\x1b[27;5;99~"),
                (Key::Enter, Mods::NONE, b"\r"),
                (Key::Enter, Mods::SHIFT, b"\x1b[27;2;13~"),
                (Key::Text("λ".into()), Mods::ALT, b"\x1b\xce\xbb"),
            ],
        );
        let both = KeyModes {
            modify_other_keys: 2,
            ..kitty(1)
        };
        assert_eq!(
            encode_key(&event(Key::Text("c".into()), Mods::CTRL), both),
            Some(b"\x1b[99;5u".to_vec())
        );
    }

    #[test]
    fn report_all_does_not_invent_modifier_key_events() {
        for pressed in [false, true] {
            assert_eq!(
                encode_key(
                    &event(
                        Key::Modifier {
                            modifier: rune::Modifier::ShiftLeft,
                            pressed
                        },
                        Mods::NONE,
                    ),
                    kitty(8),
                ),
                None
            );
        }
    }

    #[test]
    fn mouse_reports_follow_the_requested_mode_and_encoding() {
        let mut parser = parser(10, 40, 0);
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Press(0), 0, 0, Mods::NONE),
            None
        );
        parser.process(b"\x1b[?1000h");
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Press(0), 2, 4, Mods::NONE),
            Some(b"\x1b[M %#".to_vec())
        );
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Drag(0), 2, 4, Mods::NONE),
            None
        );
        parser.process(b"\x1b[?1002h\x1b[?1006h");
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Drag(0), 2, 4, Mods::NONE),
            Some(b"\x1b[<32;5;3M".to_vec())
        );
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Release(0), 2, 4, Mods::NONE),
            Some(b"\x1b[<0;5;3m".to_vec())
        );
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::WheelUp, 0, 0, Mods::SHIFT),
            Some(b"\x1b[<68;1;1M".to_vec())
        );
    }

    #[test]
    fn no_button_motion_requires_any_motion_and_keeps_modifiers() {
        let mut parser = parser(10, 40, 0);
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Motion, 2, 4, Mods::NONE),
            None
        );
        parser.process(b"\x1b[?1000h");
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Motion, 2, 4, Mods::NONE),
            None
        );
        parser.process(b"\x1b[?1002h");
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Motion, 2, 4, Mods::NONE),
            None
        );
        parser.process(b"\x1b[?1003h");
        assert_eq!(
            encode_mouse(parser.screen(), MouseKind::Motion, 2, 4, Mods::NONE),
            Some(b"\x1b[MC%#".to_vec())
        );
        parser.process(b"\x1b[?1006h");
        assert_eq!(
            encode_mouse(
                parser.screen(),
                MouseKind::Motion,
                2,
                4,
                Mods::ALT | Mods::CTRL,
            ),
            Some(b"\x1b[<59;5;3M".to_vec())
        );
    }

    #[test]
    fn option_acts_as_meta() {
        assert_eq!(
            encode(Key::Text("b".into()), Mods::ALT),
            Some(b"\x1bb".to_vec())
        );
    }

    #[test]
    fn does_not_send_command_shortcuts_to_the_shell() {
        assert_eq!(encode(Key::Command('c'), Mods::CMD), None);
        assert_eq!(encode(Key::Text("v".into()), Mods::CMD), None);
    }
}
