//! Desktop → machine file transport. A job is pinned to the existing master:
//! if the user disconnects, no helper can silently log into another machine.
use crate::config::Machine;
use retty_daemon::{MAX_FILE_SIZE, Transfer, TransferId};
use retty_net::share::shell_quote;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

type Result<T> = std::result::Result<T, String>;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(3600);
const SSH_OPTIONS: &[&str] = &[
    "-F",
    "/dev/null",
    "-oBatchMode=yes",
    "-oControlMaster=no",
    "-oProxyCommand=false",
    "-oForwardAgent=no",
    "-oForwardX11=no",
    "-oClearAllForwardings=yes",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Rsync,
    Scp,
    Stream,
}

/// Cooperative cancellation is shared with the UI. An aborted transfer never
/// retries implicitly and never publishes its result to a terminal.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn check(&self) -> Result<()> {
        if self.0.load(Ordering::Acquire) {
            Err(tr!("upload.cancelled").into())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone)]
pub struct Target {
    control: PathBuf,
    cli: String,
}

fn io_error(error: io::Error) -> String {
    error.to_string()
}

fn safe_tool_path(path: &str) -> bool {
    path.starts_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
}

/// Validate a dropped source without following a final symlink or opening a
/// device/FIFO. The uploader opens and snapshots it again before transport.
pub(crate) fn check_file(path: &Path) -> Result<u64> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(io_error)?;
    let meta = file.metadata().map_err(io_error)?;
    if !meta.is_file() || meta.len() > MAX_FILE_SIZE {
        return Err(tr!("upload.invalidFile").into());
    }
    Ok(meta.len())
}

fn response(raw: &str) -> Result<String> {
    let path: String =
        serde_json::from_str(raw).map_err(|_| tr!("upload.badResponse").to_owned())?;
    if !Path::new(&path).is_absolute()
        || path.chars().any(char::is_control)
        || path.split('/').any(|s| matches!(s, "." | ".."))
    {
        return Err(tr!("upload.badResponse").into());
    }
    Ok(path)
}

impl Target {
    pub fn new(machine: &Machine, control: Option<PathBuf>) -> Result<Self> {
        if machine.is_local() || !machine.remote_daemon {
            return Err(tr!("paste.cacheNeedsDaemon").into());
        }
        let control = control.ok_or(tr!("upload.disconnected"))?;
        let cli = "~/.retty/remote/bin/retty".to_owned();
        #[cfg(test)]
        let cli = crate::deploy::test_install_dir(machine).map_or(cli, |path| {
            shell_quote(&path.join("bin/retty").to_string_lossy())
        });
        Ok(Self { control, cli })
    }

    fn command_cancellable(
        &self,
        action: &str,
        input: Option<File>,
        cancel: &Cancellation,
    ) -> Result<String> {
        cancel.check()?;
        let mut cmd = Command::new("ssh");
        cmd.args(SSH_OPTIONS)
            .arg("-S")
            .arg(&self.control)
            .args(["-T", "--", "localhost"])
            .arg(format!("{} cache {action}", self.cli));
        let timeout = if input.is_some() {
            TRANSFER_TIMEOUT
        } else {
            Duration::from_secs(90)
        };
        crate::deploy::run_cancellable(
            cmd,
            input.map_or_else(Stdio::null, Stdio::from),
            timeout,
            &cancel.0,
        )
    }

    fn publish_cancellable(
        &self,
        args: &str,
        input: Option<File>,
        name: &str,
        inbox: bool,
        cancel: &Cancellation,
    ) -> Result<String> {
        cancel.check()?;
        Transfer::check_name(name).map_err(io_error)?;
        let dest = if inbox { "--inbox" } else { "" };
        let result = self.command_cancellable(
            &format!("put --json {dest} --name {} {args}", shell_quote(name)),
            input,
            cancel,
        )?;
        cancel.check()?;
        let path = response(&result)?;
        let kind = if inbox { "inbox" } else { "cache" };
        let parent = Path::new(&path).parent().ok_or(tr!("upload.badResponse"))?;
        let id = parent
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<TransferId>().ok());
        if !path.ends_with(&format!("/{name}"))
            || id.is_none()
            || !parent
                .parent()
                .is_some_and(|dir| dir.ends_with(format!(".retty/{kind}")))
        {
            return Err(tr!("upload.badResponse").into());
        }
        Ok(path)
    }

    /// PNG data already lives in memory. Give ssh a bounded, anonymous file as
    /// stdin so it can stream without a second writer thread or a pipe deadlock.
    pub(crate) fn paste_image_cancellable(
        &self,
        png: &[u8],
        cancel: &Cancellation,
    ) -> Result<String> {
        self.stage_bytes_cancellable(png, "clipboard.png", cancel)
    }

    /// Streams bounded in-memory bytes (for example a long Scratchpad Markdown draft
    /// or clipboard PNG) into the remote daemon's private cache directory.
    pub(crate) fn stage_bytes_cancellable(
        &self,
        bytes: &[u8],
        name: &str,
        cancel: &Cancellation,
    ) -> Result<String> {
        cancel.check()?;
        let mut file = tempfile::tempfile().map_err(io_error)?;
        file.write_all(bytes).map_err(io_error)?;
        file.rewind().map_err(io_error)?;
        self.publish_cancellable(
            &format!("--sha256 {:x}", Sha256::digest(bytes)),
            Some(file),
            name,
            false,
            cancel,
        )
    }

    /// A generated destination avoids interpreting remote user filenames in
    /// rsync's transport string or scp's remote shell.
    fn copy_cancellable(
        &self,
        method: Method,
        source: &Path,
        destination: &str,
        cancel: &Cancellation,
    ) -> Result<()> {
        cancel.check()?;
        let control = self
            .control
            .to_str()
            .filter(|s| safe_tool_path(s))
            .ok_or(tr!("upload.badResponse"))?;
        let option = format!("-oControlPath={control}");
        let mut cmd = match method {
            Method::Rsync => {
                let mut command = Command::new("rsync");
                command.args([
                    "--quiet",
                    "-e",
                    &format!("ssh {} {option}", SSH_OPTIONS.join(" ")),
                    "--",
                ]);
                command
            }
            Method::Scp => {
                let mut command = Command::new("scp");
                command
                    .args(["-q", "-B"])
                    .args(SSH_OPTIONS)
                    .arg(&option)
                    .arg("--");
                command
            }
            Method::Stream => unreachable!(),
        };
        cmd.arg(source).arg(format!("localhost:{destination}"));
        crate::deploy::run_cancellable(cmd, Stdio::null(), TRANSFER_TIMEOUT, &cancel.0).map(|_| ())
    }

    /// Queue an existing regular file on the remote host into its Retty outbox
    /// via the pinned SSH ControlMaster. The desktop inbox receives it automatically.
    pub fn queue_remote_file(&self, path: &str) -> Result<Transfer> {
        let arg = if let Some(rest) = path.strip_prefix("~/") {
            format!("\"$HOME\"/{}", shell_quote(rest))
        } else if path.starts_with('/') {
            shell_quote(path)
        } else {
            return Err(tr!("links.fileBadPath").into());
        };
        let mut cmd = Command::new("ssh");
        cmd.args(SSH_OPTIONS)
            .arg("-S")
            .arg(&self.control)
            .args(["-T", "--", "localhost"])
            .arg(format!("{} send --json -- {arg}", self.cli));
        let raw = crate::deploy::run_cancellable(
            cmd,
            Stdio::null(),
            TRANSFER_TIMEOUT,
            &AtomicBool::new(false),
        )?;
        let items: Vec<Transfer> =
            serde_json::from_str(&raw).map_err(|_| tr!("upload.badResponse").to_owned())?;
        let [item]: [Transfer; 1] = items
            .try_into()
            .map_err(|_| tr!("upload.badResponse").to_owned())?;
        item.validate().map_err(io_error)?;
        Ok(item)
    }

    pub fn send_file(&self, path: &Path, inbox: bool) -> Result<(String, Method)> {
        self.send_file_cancellable(path, inbox, &Cancellation::default())
    }

    pub(crate) fn send_file_cancellable(
        &self,
        path: &Path,
        inbox: bool,
        cancel: &Cancellation,
    ) -> Result<(String, Method)> {
        self.send_with_cancellable(path, inbox, &[Method::Rsync, Method::Scp], cancel)
    }

    fn send_with_cancellable(
        &self,
        path: &Path,
        inbox: bool,
        methods: &[Method],
        cancel: &Cancellation,
    ) -> Result<(String, Method)> {
        cancel.check()?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(tr!("upload.invalidFile"))?;
        Transfer::check_name(name).map_err(io_error)?;
        // Pin and hash exactly the bytes handed to external tools. A replacement
        // symlink or edits to the original cannot change this private snapshot.
        let source = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)
            .map_err(io_error)?;
        let meta = source.metadata().map_err(io_error)?;
        if !meta.is_file() || meta.len() > MAX_FILE_SIZE {
            return Err(tr!("upload.invalidFile").into());
        }
        let mut snapshot = tempfile::NamedTempFile::new().map_err(io_error)?;
        let mut hash = Sha256::new();
        let mut reader = source.take(meta.len() + 1);
        let mut buf = vec![0; 128 * 1024];
        let mut bytes = 0;
        loop {
            cancel.check()?;
            let n = reader.read(&mut buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            snapshot.write_all(&buf[..n]).map_err(io_error)?;
            bytes += n as u64;
        }
        cancel.check()?;
        if bytes != meta.len() {
            return Err(tr!("upload.changed").into());
        }
        let check = format!("--sha256 {:x}", hash.finalize());
        if !methods.is_empty() {
            let remote = response(&self.command_cancellable("stage", None, cancel)?)?;
            let id = Path::new(&remote)
                .parent()
                .and_then(Path::file_name)
                .and_then(|id| id.to_str()?.parse::<TransferId>().ok())
                .ok_or(tr!("upload.badResponse"))?;
            if !remote.ends_with(&format!("/.retty/staging/{id}/upload")) {
                return Err(tr!("upload.badResponse").into());
            }
            if safe_tool_path(&remote) {
                for &method in methods {
                    match self.copy_cancellable(method, snapshot.path(), &remote, cancel) {
                        Ok(()) => {
                            let published = self.publish_cancellable(
                                &format!("--from {id} {check}"),
                                None,
                                name,
                                inbox,
                                cancel,
                            );
                            return match published {
                                Ok(path) => Ok((path, method)),
                                Err(error) => {
                                    self.discard(id);
                                    Err(error)
                                }
                            };
                        }
                        Err(error) => {
                            if cancel.check().is_err() {
                                self.discard(id);
                                return Err(error);
                            }
                        }
                    }
                }
            }
            cancel.check().inspect_err(|_| self.discard(id))?;
            // Old SSH servers sometimes lack both rsync and the SFTP subsystem.
            self.discard(id);
        }
        cancel.check()?;
        snapshot.rewind().map_err(io_error)?;
        let path =
            self.publish_cancellable(&check, Some(snapshot.into_file()), name, inbox, cancel)?;
        Ok((path, Method::Stream))
    }

    /// Staging is disposable. Cleanup uses the pinned master but not the
    /// cancelled flag, and is bounded so cancellation still finishes promptly.
    fn discard(&self, id: TransferId) {
        let mut cmd = Command::new("ssh");
        cmd.args(SSH_OPTIONS)
            .arg("-S")
            .arg(&self.control)
            .args(["-T", "--", "localhost"])
            .arg(format!("{} cache discard {id}", self.cli));
        let _ = crate::deploy::run(cmd, Stdio::null(), Duration::from_secs(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_responses_cannot_inject_input_or_escape_the_upload_area() {
        for path in [
            "./relative",
            "/tmp/bad\rprompt",
            "/tmp/bad\u{1b}A",
            "/tmp/../etc",
            "/test\n",
        ] {
            assert!(response(&serde_json::to_string(path).unwrap()).is_err());
        }
        for path in [
            "/tmp/a;ls",
            "/tmp/a b",
            "/test\n",
            "relative",
            "/tmp/$(test)",
        ] {
            assert!(!safe_tool_path(path));
        }
        assert!(safe_tool_path("/tmp/retty-AaZ/cm"));
    }

    #[test]
    #[ignore = "isolated OpenSSH server via scripts/test-ssh.sh"]
    fn loopback_ssh_cache_and_agent_inbox_use_the_existing_master() {
        let machine = Machine::ssh("构建", "retty-test");
        let connection = crate::deploy::Connection::connect(&machine, |_| {}).unwrap();
        let mut client = connection.link.client().unwrap();
        let target = Target::new(&machine, Some(connection.control())).unwrap();
        let png = include_bytes!("../assets/tray-18.png");
        let cancel = Cancellation::default();
        let cached = target.paste_image_cancellable(png, &cancel).unwrap();
        assert!(cached.contains("/.retty/cache/"));
        assert_eq!(std::fs::read(&cached).unwrap(), png);
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a 1 '$(pwd) 中文.txt");
        let content = b"unchanged\0payload\n";
        std::fs::write(&file, content).unwrap();
        let mut delivered = Vec::new();
        for (methods, expected) in [
            (&[Method::Rsync, Method::Scp][..], Method::Rsync),
            (&[Method::Scp][..], Method::Scp),
            (&[][..], Method::Stream),
        ] {
            let (remote, used) = target
                .send_with_cancellable(&file, true, methods, &cancel)
                .unwrap();
            assert_eq!(used, expected);
            assert!(remote.contains("/.retty/inbox/"));
            assert_eq!(Path::new(&remote).file_name(), file.file_name());
            assert_eq!(std::fs::read(&remote).unwrap(), content);
            assert!(!delivered.contains(&remote));
            delivered.push(remote);
        }
        let output = Command::new("ssh")
            .args(SSH_OPTIONS)
            .arg("-S")
            .arg(&target.control)
            .args(["--", "localhost"])
            .arg(format!("{} inbox --json", target.cli))
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let receipts: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        for file in delivered {
            assert!(receipts.iter().any(|item| item["path"] == file));
        }
        assert!(receipts.iter().all(|item| item["path"] != cached));
        assert!(client.list().unwrap().is_empty());
        client.shutdown(false).unwrap();
        drop(connection);
        assert!(
            target.paste_image_cancellable(png, &cancel).is_err(),
            "closed masters must not reconnect"
        );
    }
}
