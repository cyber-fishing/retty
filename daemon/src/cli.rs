//! Agent-facing, local Unix socket commands shared by the two executables.
use crate::{Client, Transfer, TransferId};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Error, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const FILE_HELP: &str = "  retty send [--json] [--] FILE...   queue files for the desktop inbox
  retty outbox [--json]             list undelivered files
  retty cancel [--json] TRANSFER_ID  withdraw one queued copy
Use RETTY_SOCKET or --socket PATH before the command to select the daemon.
A queued file stays on this server until the desktop has verified receipt.
With send --json, stdout lists accepted files. Check the exit code for failures.";

fn socket() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("RETTY_SOCKET").filter(|s| !s.is_empty()) {
        return Ok(path.into());
    }
    let exe = std::env::current_exe()?;
    if exe.file_name().is_some_and(|name| name == "daemon") {
        return Ok(exe.with_file_name("daemon.sock"));
    }
    crate::socket_path()
}

/// An agent may run before the first desktop login after a server reboot.
/// Only the installed sidecar can start its own sibling service, and only
/// after the caller has successfully checked the command and its inputs.
fn ensure_installed(socket: &Path) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    if !exe.file_name().is_some_and(|n| n == "daemon")
        || exe.with_file_name("daemon.sock") != socket
    {
        return Ok(());
    }
    match Client::connect(socket) {
        Ok(_) => Ok(()),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            let status = std::process::Command::new(exe)
                .arg("--ensure")
                .arg(socket)
                .stdin(std::process::Stdio::null())
                .status()?;
            if !status.success() {
                return Err(Error::other(format!(
                    "could not start Retty daemon ({status})"
                )));
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidInput, message.into())
}

fn send(
    paths: &[PathBuf],
    socket: &Path,
    implicit: bool,
    json: bool,
    queued: &mut Vec<Transfer>,
) -> io::Result<()> {
    if paths.len() > crate::transfer::MAX_ENTRIES {
        return Err(invalid("send up to 256 files at a time"));
    }
    // Check the whole batch before queueing its first item. Keep these
    // descriptors open so a replacement path cannot change our inputs.
    let mut inputs = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("expected a UTF-8 file name"))?;
        Transfer::check_name(name)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        Transfer::input_size(&file)
            .map_err(|e| Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        inputs.push((path, name, file));
    }
    if implicit {
        ensure_installed(socket)?;
    }
    for (path, name, mut file) in inputs {
        let item = Client::send_file(socket, name.into(), &mut file).map_err(|e| {
            Error::new(
                e.kind(),
                format!("send {} via {}: {e}", path.display(), socket.display()),
            )
        })?;
        if !json {
            println!("queued {}  {} bytes  {}", item.id, item.bytes, item.name);
        }
        queued.push(item);
    }
    Ok(())
}

/// Returns false for normal GUI/daemon startup. No shell parses the arguments.
pub fn file_cli(args: impl IntoIterator<Item = OsString>) -> io::Result<bool> {
    let mut args = args.into_iter().peekable();
    let explicit = if args.peek().is_some_and(|a| a == "--socket") {
        args.next();
        args.next().map(PathBuf::from)
    } else {
        None
    };
    let Some(cmd) = args.next() else {
        return Ok(false);
    };
    let Some(command @ ("send" | "outbox" | "cancel")) = cmd.to_str() else {
        return Ok(false);
    };
    let mut json = false;
    let mut paths = Vec::new();
    let mut options = true;
    for arg in args {
        if options && arg == "--" {
            options = false
        } else if options && arg == "--json" {
            json = true
        } else if options && (arg == "-h" || arg == "--help") {
            println!("{FILE_HELP}");
            return Ok(true);
        } else if options && arg.to_string_lossy().starts_with('-') {
            return Err(invalid(
                "unknown option (use -- before a file name starting with '-')",
            ));
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    let implicit =
        explicit.is_none() && std::env::var_os("RETTY_SOCKET").is_none_or(|s| s.is_empty());
    let socket = match explicit {
        Some(path) => path,
        None => socket()?,
    };
    let connect = || {
        if implicit {
            ensure_installed(&socket)?;
        }
        Client::connect(&socket).map_err(|e| {
            Error::new(
                e.kind(),
                format!("cannot reach Retty daemon at {}: {e}", socket.display()),
            )
        })
    };
    let items = match command {
        "send" if !paths.is_empty() => {
            // Even when a failed transfer splits the batch, the caller can
            // identify all successful submissions without parsing stderr.
            let mut queued = Vec::new();
            let result = send(&paths, &socket, implicit, json, &mut queued);
            if json {
                println!("{}", serde_json::to_string(&queued)?);
            }
            result?;
            return Ok(true);
        }
        "outbox" if paths.is_empty() => {
            let items = connect()?.outbox()?;
            if !json {
                if items.is_empty() {
                    println!("Outbox empty");
                }
                for item in &items {
                    println!("{}  {} bytes  {}", item.id, item.bytes, item.name);
                }
            }
            items
        }
        "cancel" if paths.len() == 1 => {
            let id: TransferId = paths[0]
                .to_string_lossy()
                .parse()
                .map_err(|_| invalid("invalid transfer id"))?;
            let mut client = connect()?;
            let item = client
                .outbox()?
                .into_iter()
                .find(|f| f.id == id)
                .ok_or_else(|| Error::new(ErrorKind::NotFound, "transfer not in outbox"))?;
            client.received(&item)?;
            if !json {
                println!("removed queued copy {id}");
            }
            vec![item]
        }
        _ => return Err(invalid(FILE_HELP)),
    };
    if json {
        println!("{}", serde_json::to_string(&items)?);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        REQUEST_LIMIT, RESPONSE_LIMIT, Request, Response, read_message, write_message,
    };
    use std::os::unix::net::UnixListener;

    #[test]
    fn failed_second_submission_preserves_the_first_id() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let paths = [dir.path().join("first"), dir.path().join("second")];
        for path in &paths {
            std::fs::write(path, []).unwrap();
        }
        let id = TransferId::new_v4();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let req: Request = read_message(&mut stream, REQUEST_LIMIT).unwrap();
            let Request::Offer { name, bytes } = req else {
                panic!("expected offer")
            };
            assert_eq!(name, "first");
            write_message(&mut stream, &Response::Ack, RESPONSE_LIMIT).unwrap();
            let saved = Transfer {
                id,
                name,
                bytes,
                sha256: "1".repeat(64),
                created_at: 1,
            };
            write_message(&mut stream, &Response::Queued(saved), RESPONSE_LIMIT).unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            let _: Request = read_message(&mut stream, REQUEST_LIMIT).unwrap();
            let full = io::Error::new(io::ErrorKind::ResourceBusy, "outbox full");
            write_message(&mut stream, &Response::error(&full), RESPONSE_LIMIT).unwrap();
        });
        let mut queued = Vec::new();
        let e = send(&paths, &socket, false, true, &mut queued).unwrap_err();
        assert!(e.to_string().contains("second"));
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].id, id);
        server.join().unwrap();
    }
}
