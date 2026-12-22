//! Passive OS shutdown/logout fallback watcher (`PrepareForShutdown`).
//!
//! Only started by `AppState::init()` (never in headless or unit tests) so a user who
//! shuts down without manually clicking Freeze still gets a last-second emergency
//! `freeze.json` snapshot of live Agent contexts. Fails open silently when `systemd` /
//! D-Bus tools are absent.

use crate::terminal::SharedWaker;
#[cfg(target_os = "linux")]
use crate::terminal::wake;
use std::sync::mpsc;

pub(crate) struct ShutdownWatcher {
    rx: mpsc::Receiver<()>,
    #[cfg(target_os = "linux")]
    child: Option<std::process::Child>,
}

impl ShutdownWatcher {
    pub(crate) fn start(waker: SharedWaker) -> Self {
        let (tx, rx) = mpsc::channel();
        #[cfg(target_os = "linux")]
        let child = spawn_linux_monitor(tx, waker);
        #[cfg(not(target_os = "linux"))]
        let _ = (tx, waker);
        Self {
            rx,
            #[cfg(target_os = "linux")]
            child,
        }
    }

    pub(crate) fn try_recv(&self) -> bool {
        self.rx.try_recv().is_ok()
    }
}

#[cfg(target_os = "linux")]
impl Drop for ShutdownWatcher {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_linux_monitor(tx: mpsc::Sender<()>, waker: SharedWaker) -> Option<std::process::Child> {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let mut child = Command::new("gdbus")
        .args([
            "monitor",
            "--system",
            "--dest",
            "org.freedesktop.login1",
            "--object-path",
            "/org/freedesktop/login1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .or_else(|_| {
            Command::new("busctl")
                .args([
                    "--system",
                    "monitor",
                    "--match",
                    "type='signal',interface='org.freedesktop.login1.Manager',member='PrepareForShutdown'",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
        })
        .ok()?;

    let stdout = child.stdout.take()?;
    let _ = std::thread::Builder::new()
        .name("retty-shutdown-watch".into())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if is_prepare_for_shutdown_line(&line) {
                    let _ = tx.send(());
                    wake(&waker);
                }
            }
        });
    Some(child)
}

/// Parses `gdbus monitor` / `busctl monitor` output for `PrepareForShutdown(true)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_prepare_for_shutdown_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("prepareforshutdown") && lower.contains("true")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prepare_for_shutdown_lines_strictly() {
        assert!(is_prepare_for_shutdown_line(
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForShutdown (true,)"
        ));
        assert!(!is_prepare_for_shutdown_line(
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForShutdown (false,)"
        ));
        assert!(!is_prepare_for_shutdown_line(
            "/org/freedesktop/login1: org.freedesktop.login1.Manager.PrepareForSleep (true,)"
        ));
    }
}
