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

    fn command(&self, action: &str, input: Option<File>) -> Result<String> {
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
        crate::deploy::run(cmd, input.map_or_else(Stdio::null, Stdio::from), timeout)
    }

    fn publish(&self, args: &str, input: Option<File>, name: &str, inbox: bool) -> Result<String> {
        Transfer::check_name(name).map_err(io_error)?;
        let dest = if inbox { "--inbox" } else { "" };
        let result = self.command(
            &format!("put --json {dest} --name {} {args}", shell_quote(name)),
            input,
        )?;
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
    pub fn paste_image(&self, png: &[u8]) -> Result<String> {
        let mut file = tempfile::tempfile().map_err(io_error)?;
        file.write_all(png).map_err(io_error)?;
        file.rewind().map_err(io_error)?;
        self.publish(
            &format!("--sha256 {:x}", Sha256::digest(png)),
            Some(file),
            "clipboard.png",
            false,
        )
    }

    /// A generated destination avoids interpreting remote user filenames in
    /// rsync's transport string or scp's remote shell.
    fn copy(&self, method: Method, source: &Path, destination: &str) -> Result<()> {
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
        crate::deploy::run(cmd, Stdio::null(), TRANSFER_TIMEOUT).map(|_| ())
    }

    pub fn send_file(&self, path: &Path, inbox: bool) -> Result<(String, Method)> {
        self.send_with(path, inbox, &[Method::Rsync, Method::Scp])
    }

    fn send_with(&self, path: &Path, inbox: bool, methods: &[Method]) -> Result<(String, Method)> {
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
            let n = reader.read(&mut buf).map_err(io_error)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            snapshot.write_all(&buf[..n]).map_err(io_error)?;
            bytes += n as u64;
        }
        if bytes != meta.len() {
            return Err(tr!("upload.changed").into());
        }
        let check = format!("--sha256 {:x}", hash.finalize());
        if !methods.is_empty() {
            let remote = response(&self.command("stage", None)?)?;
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
                    if self.copy(method, snapshot.path(), &remote).is_ok() {
                        let path =
                            self.publish(&format!("--from {id} {check}"), None, name, inbox)?;
                        return Ok((path, method));
                    }
                }
            }
            // Old SSH servers sometimes lack both rsync and the SFTP subsystem.
            let _ = self.command(&format!("discard {id}"), None);
        }
        snapshot.rewind().map_err(io_error)?;
        let path = self.publish(&check, Some(snapshot.into_file()), name, inbox)?;
        Ok((path, Method::Stream))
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
        let cached = target.paste_image(png).unwrap();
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
            let (remote, used) = target.send_with(&file, true, methods).unwrap();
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
            target.paste_image(png).is_err(),
            "closed masters must not reconnect"
        );
    }
}
