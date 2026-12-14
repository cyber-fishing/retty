//! Agent-facing, local Unix socket commands shared by the two executables.
use crate::{Client, Transfer, TransferId};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Error, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const FILE_HELP: &str = "  retty sessions                   list hosted terminals
  retty observe SESSION_ID         follow a read-only screen, Ctrl+C to leave
  retty send [--json] [--] FILE...   queue files for the desktop inbox
  retty inbox [--json]              list files received from the desktop
  retty outbox [--json]             list undelivered files
  retty cancel [--json] TRANSFER_ID  withdraw one queued copy
  retty cache put [--json] [--name NAME]  cache stdin for an agent
Use RETTY_SOCKET or --socket PATH before the command to select the daemon.
A queued file stays on this server until the desktop has verified receipt.
Cached pastes are pruned on the next write after 24 hours. Check the exit code for failures.";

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
    let command = match cmd.to_str() {
        Some("--pty-holder") if explicit.is_none() => {
            let path = args.next().ok_or_else(|| invalid("missing service path"))?;
            let slot = match args.next() {
                Some(arg) => arg
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid("invalid holder slot"))?,
                None => 0,
            };
            crate::run_native(Path::new(&path), Some(slot))?;
            return Ok(true);
        }
        Some("sessions") if args.peek().is_none() => {
            let path = explicit.map(Ok).unwrap_or_else(socket)?;
            for session in Client::connect(&path)?.list()? {
                println!(
                    "{}  {}x{}  {:?}",
                    session.id, session.size.cols, session.size.rows, session.status
                );
            }
            return Ok(true);
        }
        Some("observe") => {
            use std::io::Write;
            let id = args
                .next()
                .and_then(|arg| arg.to_str()?.parse().ok())
                .filter(|_| args.next().is_none())
                .ok_or_else(|| invalid("usage: retty observe SESSION_ID"))?;
            let path = explicit.map(Ok).unwrap_or_else(socket)?;
            let mut view = Client::observe(&path, id)?;
            let mut stdout = io::stdout().lock();
            loop {
                let frame = view.recv()?;
                // Do not forward OSCs, terminal queries or keyboard input.
                let text = frame.screen()?.contents();
                write!(stdout, "\x1b[H\x1b[2J{}", text)?;
                stdout.flush()?;
                if frame.session.status != crate::Status::Running {
                    break;
                }
            }
            writeln!(stdout)?;
            return Ok(true);
        }
        Some(command @ ("send" | "outbox" | "cancel")) => command,
        Some("inbox") => {
            let json = match args.next() {
                None => false,
                Some(flag) if flag == "--json" && args.next().is_none() => true,
                Some(flag) if flag == "--help" || flag == "-h" => {
                    println!("{FILE_HELP}");
                    return Ok(true);
                }
                _ => return Err(invalid("usage: retty inbox [--json]")),
            };
            let files = crate::cache::inbox()?;
            if json {
                println!("{}", serde_json::to_string(&files)?)
            } else {
                for file in files {
                    println!("{}  {} bytes", file.path.display(), file.bytes);
                }
            }
            return Ok(true);
        }
        Some("cache") => return cache_cli(args),
        _ => return Ok(false),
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

fn cache_cli(mut args: impl Iterator<Item = OsString>) -> io::Result<bool> {
    let usage = "usage: retty cache put [--json] [--name NAME] < FILE";
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("stage") if args.next().is_none() => {
            println!("{}", serde_json::to_string(&crate::cache::stage()?)?);
            return Ok(true);
        }
        Some("discard") => {
            let id = args
                .next()
                .and_then(|id| id.to_str()?.parse().ok())
                .ok_or_else(|| invalid("expected staging id"))?;
            if args.next().is_some() {
                return Err(invalid("expected one staging id"));
            }
            crate::cache::discard(id)?;
            return Ok(true);
        }
        Some("put") => {}
        Some("--help" | "-h") => {
            println!("{usage}");
            return Ok(true);
        }
        _ => return Err(invalid(usage)),
    }
    let mut inbox = false;
    let mut sha256 = None;
    let mut from = None;
    let mut json = false;
    let mut name = "clipboard.png".to_owned();
    while let Some(arg) = args.next() {
        if arg == "--json" {
            json = true;
        } else if arg == "--inbox" {
            inbox = true;
        } else if arg == "--sha256" {
            sha256 = Some(
                args.next()
                    .and_then(|arg| arg.into_string().ok())
                    .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                    .ok_or_else(|| invalid("expected SHA-256"))?,
            );
        } else if arg == "--from" {
            from = Some(
                args.next()
                    .and_then(|id| id.to_str()?.parse().ok())
                    .ok_or_else(|| invalid("expected staging id"))?,
            );
        } else if arg == "--name" {
            name = args
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or_else(|| invalid("--name requires a UTF-8 file name"))?;
        } else if arg == "-h" || arg == "--help" {
            println!("  retty cache put [--json] [--name NAME] < FILE");
            println!("Up to 4 GiB. Old cache entries are pruned on the next write after 24 hours.");
            return Ok(true);
        } else {
            return Err(invalid("usage: retty cache put [--json] [--name NAME]"));
        }
    }
    let path = crate::cache::receive(&name, inbox, from, sha256.as_deref())?;
    let path = path
        .to_str()
        .ok_or_else(|| Error::other("cache path is not valid UTF-8"))?;
    if json {
        println!("{}", serde_json::to_string(path)?);
    } else {
        println!("{path}");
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
