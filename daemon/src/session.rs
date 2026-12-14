//! A PTY-backed shell owned by the daemon. Output is parsed continuously, attached or not.
use crate::events::Events;
use crate::protocol::{Frame, SessionId, SessionInfo, Size, Status};
use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
    parser: vt100::Parser<Events>,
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
    master: Mutex<Box<dyn MasterPty + Send>>,
    #[cfg(target_os = "linux")]
    shell_image: Option<PathBuf>,
    /// Set as soon as the child has been waited for, so its pid is no longer ours to signal.
    reaped: AtomicBool,
    closed: AtomicBool,
    /// Threads waiting for `term` to read it. The output reader yields to them between chunks,
    /// otherwise a flooding program could starve frames (`Mutex` is not fair).
    readers_waiting: AtomicUsize,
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
    pub(crate) fn spawn(spec: CreateSpec) -> io::Result<Arc<Self>> {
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
        let mut command = CommandBuilder::new(&shell);
        command.args(&spec.args);
        command.cwd(&cwd);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (key, value) in &spec.env {
            command.env(key, value);
        }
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
        let (rows, cols) = nonzero(size);
        let info = SessionInfo {
            id: SessionId::new_v4(),
            pid,
            shell,
            args: spec.args,
            initial_cwd: cwd.clone(),
            size,
            status: Status::Running,
            revision: 0,
            cwd: None,
        };
        let session = Arc::new(Self {
            term: Mutex::new(Term {
                parser: vt100::Parser::new_with_callbacks(
                    rows,
                    cols,
                    SCROLLBACK,
                    Events::default(),
                ),
                info,
                process_cwd: Some(cwd),
            }),
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
            #[cfg(target_os = "linux")]
            shell_image: std::fs::read_link(format!("/proc/{pid}/exe")).ok(),
            reaped: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            readers_waiting: AtomicUsize::new(0),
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

    fn read_output(self: &Arc<Self>, mut reader: Box<dyn Read + Send>, done: mpsc::Sender<()>) {
        let mut reply: Option<std::thread::JoinHandle<()>> = None;
        let mut buf = vec![0; 64 * 1024];
        // EOF or EIO once every holder of the slave side is gone.
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            // Short critical sections, so frames and requests get in between during a flood.
            for chunk in buf[..n].chunks(PARSE_CHUNK) {
                let mut query = false;
                self.update(|term| {
                    term.parser.process(chunk);
                    query = term.parser.callbacks_mut().program.take_query();
                });
                // The output reader must keep draining even if the application
                // is temporarily not reading its PTY. Never queue stale replies.
                if query && reply.as_ref().is_none_or(|job| job.is_finished()) {
                    let session = self.clone();
                    reply = std::thread::Builder::new()
                        .name("retty-status".into())
                        .spawn(move || {
                            if let Ok(mut writer) = session.writer.try_lock() {
                                let _ = writer.write_all(crate::program::REPLY);
                                let _ = writer.flush();
                            }
                        })
                        .ok();
                }
            }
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

    fn update(&self, change: impl FnOnce(&mut Term)) {
        let deadline = Instant::now() + Duration::from_millis(5);
        while self.readers_waiting.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::yield_now();
        }
        {
            let mut term = lock(&self.term);
            change(&mut term);
            term.info.revision += 1;
        }
        self.changed.send_replace(());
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
        self.update(|term| term.parser.screen_mut().clear_scrollback());
    }

    pub(crate) fn history(&self, range: Option<crate::TextRange>) -> Vec<String> {
        let mut term = self.term();
        let screen = term.parser.screen_mut();
        let (rows, cols) = screen.size();
        let height = usize::from(rows.get());
        let history = screen.scrollback_len();
        let ((start, first), (end, last)) = range.unwrap_or(((0, 0), (usize::MAX, u16::MAX)));
        let mut result = Vec::new();
        let mut offset = history.saturating_sub(start);
        let mut next = start;
        loop {
            screen.set_scrollback(offset);
            let top = history.saturating_sub(screen.scrollback());
            let skip = next.saturating_sub(top);
            for (row, line) in screen.rows(0, cols.get()).enumerate().skip(skip) {
                let index = top + row;
                if index > end {
                    break;
                }
                let from = if index == start { first } else { 0 };
                let to = if index == end { last } else { u16::MAX };
                let line = if from == 0 && to >= cols.get() - 1 {
                    line
                } else {
                    (from..=to.min(cols.get() - 1))
                        .filter_map(|col| screen.cell(row as u16, col))
                        .filter(|c| !c.is_wide_continuation())
                        .map(|c| if c.has_contents() { c.contents() } else { " " })
                        .collect()
                };
                result.push(line.trim_end().to_owned());
            }
            if offset == 0 || top + height > end {
                break;
            }
            // The last page can overlap the preceding one. Start it after the
            // last emitted row by advancing the absolute lower bound.
            next = top + height;
            offset = offset.saturating_sub(height);
        }
        screen.set_scrollback(0);
        result
    }

    pub(crate) fn frame(&self, offset: usize) -> Frame {
        let mut term = self.term();
        let session = term.info();
        let parser = &mut term.parser;
        let history_rows = parser.screen().scrollback_len();
        parser.screen_mut().set_scrollback(offset);
        let screen = parser.screen();
        let events = parser.callbacks();
        let frame = Frame {
            session,
            offset: screen.scrollback(),
            history_rows,
            alternate_screen: screen.alternate_screen(),
            title: events.title.clone(),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            vt: screen.state_formatted(),
            cwd: events.cwd.clone(),
            clipboard: events.clipboard.clone(),
            bell: events.bell,
            program: events.program.current(),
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
        if self.info().status != Status::Running {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "session has exited",
            ));
        }
        let mut writer = lock(&self.writer);
        writer.write_all(bytes)?;
        writer.flush()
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
            term.parser.screen_mut().set_size(rows, cols);
            term.info.size = size;
        });
        Ok(())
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
        assert!(frame.bracketed_paste && frame.application_cursor && !frame.alternate_screen);
        assert_eq!(frame.session.args, ["-c", script]);
        let screen = frame.screen().unwrap();
        assert!(screen.contents().starts_with("RED plain"));
        assert_eq!(screen.cell(0, 0).unwrap().fgcolor(), vt100::Color::Idx(1));
        assert_eq!(screen.cell(0, 4).unwrap().fgcolor(), vt100::Color::Default);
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
