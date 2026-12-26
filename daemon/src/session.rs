//! A PTY-backed shell owned by the daemon. Output is parsed continuously, attached or not.
use crate::events::Events;
use crate::protocol::{Frame, SessionId, SessionInfo, SessionSignal, Size, Status};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};
use tokio::sync::watch;

const SCROLLBACK: usize = 4000;
/// Output is parsed in pieces of at most this size, each its own revision.
const PARSE_CHUNK: usize = 8 * 1024;

/// What to start. `shell` defaults to `$SHELL`, then `/bin/sh`; `cwd` defaults to `$HOME`.
#[derive(Debug, Clone, Default)]
pub struct CreateSpec {
    pub cwd: Option<PathBuf>,
    pub size: Size,
    pub shell: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Linux can expose the holder's executable briefly while the child is
/// completing exec. Recording that path makes an idle shell look replaced
/// for its entire lifetime. Retry only that transient state on the spawn
/// worker, with a bound even if the requested executable is the holder.
#[cfg(target_os = "linux")]
fn initial_shell_image(pid: u32) -> Option<PathBuf> {
    let path = format!("/proc/{pid}/exe");
    let holder = std::fs::read_link("/proc/self/exe").ok();
    let mut image = std::fs::read_link(&path).ok()?;
    for _ in 0..10 {
        if holder.as_ref() != Some(&image) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
        image = std::fs::read_link(&path).ok()?;
    }
    Some(image)
}

/// The live working directory of a process, or `None` if it cannot be determined. On macOS this
/// runs `lsof`, which takes tens of milliseconds; call it off latency-sensitive paths.
pub fn process_cwd(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }
    #[cfg(target_os = "macos")]
    {
        // A GUI-launched daemon may have a minimal PATH.
        use std::path::Path;
        let lsof = Path::new("/usr/sbin/lsof");
        let program = if lsof.exists() {
            lsof
        } else {
            Path::new("lsof")
        };
        let output = std::process::Command::new(program)
            .args(["-w", "-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        parse_lsof_cwd(&output.stdout)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// The first `n` field of `lsof -F` output.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_lsof_cwd(stdout: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    stdout
        .split(|&b| b == b'\n')
        .find_map(|line| line.strip_prefix(b"n"))
        .filter(|path| path.starts_with(b"/"))
        .map(|path| PathBuf::from(std::ffi::OsStr::from_bytes(path)))
}

struct Term {
    parser: retty_vt::Parser<Events>,
    info: SessionInfo,
    /// Last value of [`process_cwd`], refreshed only on demand.
    process_cwd: Option<PathBuf>,
}

impl Term {
    fn info(&self) -> SessionInfo {
        let mut info = self.info.clone();
        info.cwd = (self.parser.callbacks().cwd.clone()).or_else(|| self.process_cwd.clone());
        info
    }
}

pub(crate) struct Session {
    term: Mutex<Term>,
    writer: Mutex<Box<dyn Write + Send>>,
    reply: Mutex<Option<mpsc::SyncSender<Vec<u8>>>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    #[cfg(target_os = "linux")]
    shell_image: Option<PathBuf>,
    /// Set as soon as the child has been waited for, so its pid is no longer ours to signal.
    reaped: AtomicBool,
    closed: AtomicBool,
    /// Threads waiting for `term` to read it. The output reader yields to them between chunks,
    /// otherwise a flooding program could starve frames (`Mutex` is not fair).
    readers_waiting: AtomicUsize,
    /// Size of the most recent PTY read, used to coalesce multi-read TUI redraw bursts.
    last_read_bytes: AtomicUsize,
    /// Monotonic timestamp (ms + 1; 0 = never) of the most recent `input()` write, so
    /// `send_frames` skips pacing sleep during a brief interactive echo window.
    last_input_ms: AtomicU64,
    input_epoch: watch::Sender<u64>,
    /// Monotonic baseline shared by interactive echo windows and Linux `/proc` cwd polling.
    spawn_epoch: Instant,
    #[cfg(target_os = "linux")]
    last_cwd_refresh_ms: AtomicU64,
    network: Mutex<Option<crate::net_driver::ActiveSessionNetwork>>,
    changed: watch::Sender<()>,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn nonzero(size: Size) -> (std::num::NonZeroU16, std::num::NonZeroU16) {
    (size.rows.try_into().unwrap(), size.cols.try_into().unwrap())
}

impl Session {
    #[cfg(test)]
    fn spawn(spec: CreateSpec) -> io::Result<Arc<Self>> {
        Self::spawn_with_colors(spec, None)
    }

    pub(crate) fn spawn_with_colors(
        spec: CreateSpec,
        colors: Option<crate::queries::Colors>,
    ) -> io::Result<Arc<Self>> {
        let mut events = Events::default();
        events.replies.colors = colors;
        let size = spec.size.validate()?;
        let shell = spec
            .shell
            .or_else(|| {
                std::env::var_os("SHELL")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| "/bin/sh".into());
        let cwd = match spec.cwd {
            Some(cwd) => cwd,
            None => std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| "/".into()),
        };
        if !cwd.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no such directory: {}", cwd.display()),
            ));
        }
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(io::Error::other)?;
        crate::locale::enable_pty_utf8(&*pair.master);
        let id = SessionId::new_v4();
        let net_prep = crate::net_driver::PreparedSessionNetwork::prepare(id, &spec.env);
        let mut command = CommandBuilder::new(&shell);
        command.args(&spec.args);
        command.cwd(&cwd);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "Retty");
        command.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        let agent_enabled = crate::skill::env_enables_agent_integration(&spec.env);
        let caps = if agent_enabled {
            crate::skill::CAPABILITIES
        } else {
            command.env_remove("RETTY_SKILL");
            command.env_remove("RETTY_PREFS");
            crate::skill::BASE_CAPABILITIES
        };
        command.env("RETTY_CAPABILITIES", caps);
        crate::locale::apply_to_pty_command(&mut command, &spec.env, &[]);
        for (key, value) in &spec.env {
            if net_prep.strip_proxy_env && crate::net_driver::is_proxy_env_key(key) {
                continue;
            }
            command.env(key, value);
        }
        if net_prep.driver != "disabled" {
            command.env("RETTY_NET_DRIVER", net_prep.driver);
        }
        if let Some(reason) = &net_prep.reason {
            command.env("RETTY_NET_REASON", reason);
        }
        // Ignore any inherited or forwarded identity from the launching shell.
        command.env("RETTY_SESSION_ID", id.to_string());
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(io::Error::other)?;
        drop(pair.slave);
        let reader = pair.master.try_clone_reader().map_err(io::Error::other)?;
        let writer = pair.master.take_writer().map_err(io::Error::other)?;
        let Some(pid) = child.process_id() else {
            let _ = child.kill();
            return Err(io::Error::other("shell has no pid"));
        };
        let (active_network, network_info) = net_prep.activate_for_pid(pid);
        let (rows, cols) = nonzero(size);
        let info = SessionInfo {
            id,
            pid,
            shell,
            args: spec.args,
            initial_cwd: cwd.clone(),
            size,
            status: Status::Running,
            revision: 0,
            cwd: None,
            capabilities: crate::protocol::SessionCapabilities::CURRENT,
            network: Some(network_info),
        };
        let session = Arc::new(Self {
            term: Mutex::new(Term {
                parser: retty_vt::Parser::new_with_callbacks(rows, cols, SCROLLBACK, events),
                info,
                process_cwd: Some(cwd),
            }),
            writer: Mutex::new(writer),
            reply: Mutex::new(None),
            master: Mutex::new(pair.master),
            #[cfg(target_os = "linux")]
            shell_image: initial_shell_image(pid),
            reaped: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            readers_waiting: AtomicUsize::new(0),
            last_read_bytes: AtomicUsize::new(0),
            last_input_ms: AtomicU64::new(0),
            input_epoch: watch::Sender::new(0),
            spawn_epoch: Instant::now(),
            #[cfg(target_os = "linux")]
            last_cwd_refresh_ms: AtomicU64::new(0),
            network: Mutex::new(active_network),
            changed: watch::Sender::new(()),
        });
        let (done_tx, done_rx) = mpsc::channel();
        let output = Arc::clone(&session);
        std::thread::Builder::new()
            .name(format!("retty-pty-read-{pid}"))
            .spawn(move || output.read_output(reader, done_tx))?;
        let waiter = Arc::clone(&session);
        std::thread::Builder::new()
            .name(format!("retty-pty-wait-{pid}"))
            .spawn(move || waiter.wait_child(child, done_rx))?;
        Ok(session)
    }

    fn queue_replies(self: &Arc<Self>, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        // Only allocate a worker for a shell that actually queries us or asks
        // for theme notifications. Slow consumers fill a bounded queue, never
        // block the reader or a daemon request.
        let mut reply = lock(&self.reply);
        let sender = reply.get_or_insert_with(|| {
            let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(16);
            let session = Arc::downgrade(self);
            let _ = std::thread::Builder::new()
                .name("retty-tty-replies".into())
                .spawn(move || {
                    while let Ok(data) = rx.recv() {
                        let Some(pty) = session.upgrade() else { break };
                        if pty.input(&data).is_err() {
                            break;
                        }
                    }
                });
            tx
        });
        let _ = sender.try_send(bytes);
    }

    fn read_output(self: &Arc<Self>, mut reader: Box<dyn Read + Send>, done: mpsc::Sender<()>) {
        let mut buf = vec![0; 64 * 1024];
        // EOF or EIO once every holder of the slave side is gone.
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            // Short critical sections, so frames and requests get in between during a flood.
            // Notify frame subscribers once the whole read buffer has been parsed so an 8 KiB
            // internal chunk boundary never splits a single TUI redraw in half.
            for chunk in buf[..n].chunks(PARSE_CHUNK) {
                let mut bytes = Vec::new();
                self.update_quiet(|term| {
                    crate::queries::Replies::process(&mut term.parser, chunk, |e| &mut e.replies);
                    let events = term.parser.callbacks_mut();
                    if events.program.take_query() {
                        events.replies.status(crate::program::REPLY);
                    }
                    bytes = events.replies.take();
                });
                self.queue_replies(bytes);
            }
            self.last_read_bytes.store(n, Ordering::Release);
            self.changed.send_replace(());
        }
        let _ = done.send(());
    }

    fn wait_child(&self, mut child: Box<dyn Child + Send + Sync>, output_done: mpsc::Receiver<()>) {
        let status = match child.wait() {
            Ok(status) => Status::Exited {
                code: status.exit_code(),
                signal: status.signal().map(str::to_owned),
            },
            Err(error) => Status::Failed(error.to_string()),
        };
        self.reaped.store(true, Ordering::SeqCst);
        let _ = lock(&self.network).take();
        // Let the reader drain what the shell wrote last, unless a background job keeps the PTY open.
        let _ = output_done.recv_timeout(Duration::from_millis(500));
        self.update(|term| term.info.status = status);
    }

    /// Locks the terminal for reading; [`Session::update`] lets such callers go first.
    fn term(&self) -> MutexGuard<'_, Term> {
        self.readers_waiting.fetch_add(1, Ordering::SeqCst);
        let term = lock(&self.term);
        self.readers_waiting.fetch_sub(1, Ordering::SeqCst);
        term
    }

    fn update_quiet(&self, change: impl FnOnce(&mut Term)) {
        let deadline = Instant::now() + Duration::from_millis(5);
        while self.readers_waiting.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let mut term = lock(&self.term);
        change(&mut term);
        term.info.revision += 1;
    }

    fn update(&self, change: impl FnOnce(&mut Term)) {
        self.update_quiet(change);
        self.last_read_bytes.store(0, Ordering::Release);
        self.changed.send_replace(());
    }

    /// True when the latest PTY read filled a typical kernel TTY buffer chunk
    /// (>= 1 KiB on macOS / 4 KiB on Linux), indicating a multi-read redraw burst.
    pub(crate) fn output_burst_saturated(&self) -> bool {
        self.last_read_bytes.load(Ordering::Acquire) >= 1024
    }

    fn monotonic_ms(&self) -> u64 {
        self.spawn_epoch
            .elapsed()
            .as_millis()
            .min((u64::MAX - 1) as u128) as u64
    }

    pub(crate) fn subscribe_input(&self) -> watch::Receiver<u64> {
        self.input_epoch.subscribe()
    }

    pub(crate) fn in_input_window(&self, window: Duration) -> bool {
        let last = self.last_input_ms.load(Ordering::Acquire);
        if last == 0 {
            return false;
        }
        self.monotonic_ms().saturating_sub(last - 1) < window.as_millis() as u64
    }

    fn is_running(&self) -> bool {
        self.term().info.status == Status::Running
    }

    pub(crate) fn info(&self) -> SessionInfo {
        self.term().info()
    }

    /// Re-reads the shell's working directory unless OSC 7 already reported one or the shell
    /// has exited. Blocking (may run `lsof`); the terminal stays unlocked meanwhile.
    pub(crate) fn refresh_cwd(&self) {
        let pid = {
            let term = self.term();
            if term.parser.callbacks().cwd.is_some() || term.info.status != Status::Running {
                return;
            }
            term.info.pid
        };
        if let Some(cwd) = process_cwd(pid) {
            self.term().process_cwd = Some(cwd);
        }
        #[cfg(target_os = "linux")]
        {
            let ms = self.monotonic_ms();
            self.last_cwd_refresh_ms
                .store(ms.saturating_add(1), Ordering::Release);
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn refresh_cwd_throttled(&self, min_interval: Duration) {
        let last = self.last_cwd_refresh_ms.load(Ordering::Acquire);
        if last != 0
            && self.monotonic_ms().saturating_sub(last - 1) < min_interval.as_millis() as u64
        {
            return;
        }
        self.refresh_cwd();
    }

    pub(crate) fn is_reaped(&self) -> bool {
        self.reaped.load(Ordering::SeqCst)
    }

    /// SIGKILL for a shell that ignored the hangup from [`Session::close`].
    pub(crate) fn kill_now(&self) {
        if !self.is_reaped() {
            let _ = kill(Pid::from_raw(self.info().pid as i32), Signal::SIGKILL);
        }
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn clear_history(&self) {
        self.update(|term| {
            let (screen, events) = term.parser.screen_and_callbacks_mut();
            events.shell.clear_history(screen);
            events
                .graphics
                .scroll(false, screen.scrollback_len() as i32);
            screen.clear_scrollback();
            events.links.clear(screen);
        });
    }

    pub(crate) fn history(&self, range: Option<crate::TextRange>, logical: bool) -> Vec<String> {
        self.term().parser.screen().history_text(range, logical)
    }

    pub(crate) fn set_palette(self: &Arc<Self>, colors: crate::queries::Colors) {
        let replies = {
            let mut term = self.term();
            let (screen, events) = term.parser.screen_and_callbacks_mut();
            events.replies.set_colors(screen, colors);
            events.replies.take()
        };
        self.queue_replies(replies);
    }

    pub(crate) fn sync_deadline(&self) -> Option<Instant> {
        self.term().parser.callbacks().replies.deadline()
    }

    pub(crate) fn frame(&self, offset: usize) -> Frame {
        let mut term = self.term();
        term.parser.callbacks_mut().replies.expire();
        Self::build_frame(&mut term, offset, None)
    }

    /// Only the live viewport has a frozen copy. Streams and scrolled snapshots
    /// must check and serialize under the same lock, even after a timer wakes.
    pub(crate) fn ready_frame(&self, offset: usize, now: Instant) -> Result<Frame, Instant> {
        let mut term = self.term();
        let replies = &mut term.parser.callbacks_mut().replies;
        replies.expire_at(now);
        if let Some(until) = replies.deadline()
            && term.info.status == Status::Running
        {
            return Err(until);
        }
        Ok(Self::build_frame(&mut term, offset, None))
    }

    pub(crate) fn ready_frame_incremental(
        &self,
        offset: usize,
        now: Instant,
        inc: &mut retty_vt::IncrementalState,
    ) -> Result<Frame, Instant> {
        let mut term = self.term();
        let replies = &mut term.parser.callbacks_mut().replies;
        replies.expire_at(now);
        if let Some(until) = replies.deadline()
            && term.info.status == Status::Running
        {
            return Err(until);
        }
        Ok(Self::build_frame(&mut term, offset, Some(inc)))
    }

    fn build_frame(
        term: &mut Term,
        offset: usize,
        inc: Option<&mut retty_vt::IncrementalState>,
    ) -> Frame {
        let session = term.info();
        let parser = &mut term.parser;
        let history_rows = parser.screen().scrollback_len();
        parser.screen_mut().set_scrollback(offset);
        let events = parser.callbacks();
        let frozen = events
            .replies
            .frozen()
            .filter(|_| offset == 0 && session.status == Status::Running);
        let screen = frozen.unwrap_or_else(|| parser.screen());
        let (vt, incremental) = match inc {
            Some(state) if offset == 0 && frozen.is_none() => {
                screen.state_formatted_incremental(state)
            }
            Some(state) => {
                state.reset();
                (screen.state_formatted(), false)
            }
            None => (screen.state_formatted(), false),
        };
        let frame = Frame {
            session,
            offset: screen.scrollback(),
            history_rows,
            alternate_screen: screen.alternate_screen(),
            title: events.title.clone(),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            vt,
            incremental,
            pictures: if frozen.is_some() {
                Vec::new()
            } else {
                events.graphics.visible(screen)
            },
            links: if frozen.is_some() {
                Vec::new()
            } else {
                events.links.visible(screen)
            },
            cwd: events.cwd.clone(),
            clipboard: events.clipboard.clone(),
            bell: events.bell,
            program: events.program.current(),
            shell: events.shell.state(),
        };
        parser.screen_mut().set_scrollback(0);
        frame
    }

    pub(crate) fn busy(&self) -> bool {
        let info = self.info();
        if info.status != Status::Running {
            return false;
        }
        // A shell replaced via exec keeps its pid and foreground group.
        #[cfg(target_os = "linux")]
        if let Some(image) = &self.shell_image
            && std::fs::read_link(format!("/proc/{}/exe", info.pid))
                .as_ref()
                .ok()
                != Some(image)
        {
            return true;
        }
        let leader = lock(&self.master).process_group_leader();
        leader.is_none_or(|p| p <= 0 || p as u32 != info.pid)
            || self.term().parser.screen().alternate_screen()
    }

    pub(crate) fn input(&self, bytes: &[u8]) -> io::Result<()> {
        if !self.is_running() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "session has exited",
            ));
        }
        let mut writer = lock(&self.writer);
        writer.write_all(bytes)?;
        writer.flush()?;
        let stamp = self.monotonic_ms().saturating_add(1);
        self.last_input_ms.store(stamp, Ordering::Release);
        self.input_epoch.send_modify(|v| *v = v.wrapping_add(1));
        Ok(())
    }

    pub(crate) fn resize(&self, size: Size) -> io::Result<()> {
        let size = size.validate()?;
        lock(&self.master)
            .resize(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(io::Error::other)?;
        self.update(|term| {
            let (rows, cols) = nonzero(size);
            term.parser.callbacks_mut().replies.release();
            if term.info.size.cols != size.cols {
                // Reflow invalidates the physical coordinates in old OSC 133 markers.
                term.parser.callbacks_mut().shell = Default::default();
            }
            term.parser.set_size(rows, cols);
            term.info.size = size;
        });
        Ok(())
    }

    /// Delivers a graceful POSIX signal to the session without ever scheduling a forced `SIGKILL`.
    pub(crate) fn signal(&self, sig: SessionSignal) {
        if self.reaped.load(Ordering::SeqCst) || self.info().status != Status::Running {
            return;
        }
        let posix = match sig {
            SessionSignal::SigTerm => Signal::SIGTERM,
            SessionSignal::SigHup => Signal::SIGHUP,
            SessionSignal::SigInt => Signal::SIGINT,
        };
        let shell_pid = Pid::from_raw(self.info().pid as i32);
        if matches!(sig, SessionSignal::SigTerm | SessionSignal::SigInt)
            && let Some(pgid) = lock(&self.master).process_group_leader().filter(|&p| p > 0)
        {
            let target = Pid::from_raw(pgid);
            if target != shell_pid {
                let _ = killpg(target, posix);
                let _ = kill(shell_pid, Signal::SIGHUP);
                return;
            }
            // Interactive shells ignore SIGTERM per POSIX; deliver SIGHUP so an idle shell
            // flushes history and exits cleanly when no foreground child is running.
            if sig == SessionSignal::SigTerm {
                let _ = killpg(shell_pid, Signal::SIGHUP);
                let _ = kill(shell_pid, Signal::SIGHUP);
                return;
            }
        }
        let _ = killpg(shell_pid, posix);
        let _ = kill(shell_pid, posix);
    }

    /// Hangs up the shell's process group, then kills the shell if it is still alive after a grace period.
    pub(crate) fn close(self: &Arc<Self>) {
        self.closed.store(true, Ordering::SeqCst);
        self.changed.send_replace(());
        if self.reaped.load(Ordering::SeqCst) {
            return;
        }
        let pid = Pid::from_raw(self.info().pid as i32);
        let _ = killpg(pid, Signal::SIGHUP);
        let _ = kill(pid, Signal::SIGHUP);
        let session = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("retty-pty-kill".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(2));
                if !session.reaped.load(Ordering::SeqCst) {
                    let _ = kill(pid, Signal::SIGKILL);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    #[test]
    fn frame_reproduces_screen_and_modes() {
        let script = r"printf '\033]2;Build log\007\033[31mRED\033[0m plain\033[?2004h\033[?1h\033[?25l'; sleep 30";
        let session = Session::spawn(CreateSpec {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), script.into()],
            size: Size { rows: 10, cols: 40 },
            ..CreateSpec::default()
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let frame = loop {
            let frame = session.frame(0);
            if frame.screen().unwrap().hide_cursor() {
                break frame;
            }
            assert!(Instant::now() < deadline, "no output: {:?}", frame.vt);
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(frame.title, "Build log");
        assert_eq!(
            frame.session.capabilities,
            crate::protocol::SessionCapabilities::CURRENT
        );
        assert!(frame.bracketed_paste && frame.application_cursor && !frame.alternate_screen);
        assert_eq!(frame.session.args, ["-c", script]);
        let screen = frame.screen().unwrap();
        assert!(screen.contents().starts_with("RED plain"));
        assert_eq!(
            screen.cell(0, 0).unwrap().fgcolor(),
            retty_vt::Color::Idx(1)
        );
        assert_eq!(
            screen.cell(0, 4).unwrap().fgcolor(),
            retty_vt::Color::Default
        );
        assert_eq!(screen.cursor_position(), (0, 9));

        session.close();
        while !matches!(session.info().status, Status::Exited { .. }) {
            assert!(Instant::now() < deadline, "close did not end the shell");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(session.input(b"x").is_err());
    }

    fn wait(session: &Session, what: &str, done: impl Fn(&Frame) -> bool) -> Frame {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let frame = session.frame(0);
            if done(&frame) {
                return frame;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn stream_waits_for_the_column_restore_across_a_five_ms_gap() {
        let session = Session::spawn(CreateSpec {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "sleep 30".into()],
            size: Size { rows: 8, cols: 48 },
            ..CreateSpec::default()
        })
        .unwrap();
        let write = |bytes: &[u8]| {
            session.update(|term| {
                crate::queries::Replies::process(&mut term.parser, bytes, |e| &mut e.replies);
            });
        };
        write(b"\x1b[?5W\x1b[?2027h\x1b[6;1H> /usage");
        let status = "\r\x1b[3A⣾  3/4 steps · \x1b[90mRunning command...\x1b[m\n\n\n";
        // Use the same time source for the two probes, without depending
        // on a sub-frame sleep actually waking on time on the CI host.
        let start = Instant::now();
        write(status.as_bytes());
        assert_eq!(session.term().parser.screen().cursor_position(), (5, 33));
        let gap = start + Duration::from_millis(5);
        let until = session.ready_frame(0, gap).unwrap_err();
        assert!(until > gap);
        write(b"\x1b[4Z");
        let screen = session.ready_frame(0, gap).unwrap().screen().unwrap();
        assert!(screen.contents().contains("3/4 steps"));
        assert_eq!(screen.cursor_position(), (5, 8));
        assert!(!screen.hide_cursor());

        // An incomplete redraw must publish even with no further PTY wake.
        write(status.as_bytes());
        let until = session.ready_frame(0, start).unwrap_err();
        let frame = session.ready_frame(0, until).unwrap();
        assert_eq!(frame.screen().unwrap().cursor_position(), (5, 33));
        session.close();
    }

    #[test]
    fn scrolled_frame_rechecks_a_redraw_started_after_the_request() {
        let session = Session::spawn(CreateSpec {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "sleep 30".into()],
            size: Size { rows: 4, cols: 24 },
            ..CreateSpec::default()
        })
        .unwrap();
        let write = |bytes: &[u8]| {
            session.update(|term| {
                crate::queries::Replies::process(&mut term.parser, bytes, |e| &mut e.replies);
            })
        };
        write(b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
        let request = Instant::now();
        assert!(session.sync_deadline().is_none());
        write(b"\x1b[?2026h\x1b[A\rpartial");
        assert!(session.ready_frame(1, request).unwrap_err() > request);
        write(b"\rcomplete\x1b[?2026l");
        let frame = session.ready_frame(1, request).unwrap();
        assert_eq!(frame.offset, 1);
        assert!(frame.screen().unwrap().contents().contains("complete"));
        session.close();
    }

    #[test]
    fn snapshot_reveals_unclosed_synchronized_update_after_idle_timeout() {
        let session = Session::spawn(CreateSpec {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "sleep 30".into()],
            size: Size { rows: 5, cols: 20 },
            ..CreateSpec::default()
        })
        .unwrap();
        session.update(|term| {
            crate::queries::Replies::process(
                &mut term.parser,
                b"before\x1b[?2026h\x1b[H\x1b[Kafter",
                |e| &mut e.replies,
            );
        });
        let frozen = session.frame(0);
        assert_eq!(frozen.screen().unwrap().contents(), "before");
        assert!(session.sync_deadline().is_some());

        // No more PTY output arrives: the snapshot itself must observe the deadline.
        std::thread::sleep(Duration::from_millis(300));
        let frame = session.frame(0);
        assert_eq!(frame.screen().unwrap().contents(), "after");
        assert!(session.sync_deadline().is_none());
        session.close();
    }

    #[test]
    fn frames_carry_cwd_clipboard_and_bell() {
        let dir = tempfile::tempdir().unwrap();
        let script = r"printf '\033]52;c;Zmlyc3Q=\007\033]52;c;c2Vjb25k\007\a\a'; sleep 1; printf '\033]7;file://host/tmp/a%%20b\007'; sleep 30";
        let session = Session::spawn(CreateSpec {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), script.into()],
            cwd: Some(dir.path().to_owned()),
            ..CreateSpec::default()
        })
        .unwrap();
        // Before any OSC 7 the session reports the process directory.
        let frame = wait(&session, "bell", |f| f.bell == 2);
        assert_eq!(frame.clipboard, Some((2, "second".into())));
        assert_eq!(frame.cwd, None);
        session.refresh_cwd();
        let canonical = |p: &Path| p.canonicalize().unwrap();
        assert_eq!(
            canonical(session.info().cwd.as_deref().unwrap()),
            canonical(dir.path())
        );
        let frame = wait(&session, "OSC 7", |f| f.cwd.is_some());
        assert_eq!(frame.cwd.as_deref(), Some(Path::new("/tmp/a b")));
        assert_eq!(frame.session.cwd, frame.cwd);
        assert_eq!(frame.clipboard, Some((2, "second".into())));
        session.close();
    }

    #[test]
    fn status_capability_reply_and_reports_survive_snapshotting() {
        use crate::program::{REPLY, State};
        // Simulate a TUI that enables reporting only after the terminal
        // confirms support. Read the fixed reply in raw mode without echo.
        let script = format!(
            r#"stty raw -echo
printf '\033]7501;?\033\\'
reply=$(dd bs=1 count={} 2>/dev/null)
case "$reply" in
  *'7501;?:states=idle,working,done,blocked,error'*) printf '\033]7501;state=blocked:app=test\033\\';;
esac
dd bs=1 count=1 >/dev/null 2>&1
printf '\033]7501;state=done\007'
sleep 30"#,
            REPLY.len()
        );
        let session = Session::spawn(CreateSpec {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), script],
            ..Default::default()
        })
        .unwrap();
        let frame = wait(&session, "waiting for input", |f| {
            f.program == Some((1, State::Blocked))
        });
        assert!(!frame.vt.contains("7501"));
        session.input(b"x").unwrap();
        let done = wait(&session, "done", |f| f.program == Some((2, State::Done)));
        assert_eq!(done.bell, 0);
        assert_eq!(session.frame(0).program, done.program);
        session.close();
    }

    #[test]
    fn frames_carry_shell_commands_without_changing_process_status() {
        let script = r"printf '\033]133;A\007prompt$ \033]133;B\007secret\r\n\033]133;C\007ok\r\n\033]133;D;23\007'; exit 7";
        let session = Session::spawn(CreateSpec {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), script.into()],
            ..CreateSpec::default()
        })
        .unwrap();
        let frame = wait(&session, "OSC 133", |f| {
            f.shell.as_ref().is_some_and(|state| {
                state
                    .commands
                    .last()
                    .is_some_and(|c| c.exit_code == Some(23))
            })
        });
        let state = frame.shell.unwrap();
        assert_eq!(state.commands.len(), 1);
        assert_eq!(state.commands[0].exit_code, Some(23));
        assert!(!serde_json::to_string(&state).unwrap().contains("secret"));

        let exited = wait(&session, "process exit", |f| {
            matches!(f.session.status, Status::Exited { .. })
        });
        assert_eq!(
            exited.session.status,
            Status::Exited {
                code: 7,
                signal: None
            }
        );
        assert_eq!(
            exited.shell.unwrap().commands[0].exit_code,
            Some(23),
            "shell integration must not replace the child exit status"
        );
    }

    #[test]
    fn lsof_output_parsing() {
        let out = b"p123\nfcwd\nn/private/tmp/a b\n";
        assert_eq!(
            parse_lsof_cwd(out).unwrap(),
            PathBuf::from("/private/tmp/a b")
        );
        assert_eq!(parse_lsof_cwd(b"p1\n"), None);
        assert_eq!(process_cwd(u32::MAX >> 2), None);
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        let me = process_cwd(std::process::id()).map(|p| p.canonicalize().unwrap());
        assert_eq!(me, Some(here));
    }
}
