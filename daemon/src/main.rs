#![forbid(unsafe_code)]

#[cfg(unix)]
fn main() -> std::io::Result<()> {
    use std::io::Error;
    if retty_daemon::file_cli(std::env::args_os().skip(1))? {
        return Ok(());
    }
    let mut args = std::env::args_os().skip(1);
    let path = match (args.next(), args.next(), args.next()) {
        (None, None, None) => retty_daemon::socket_path()?,
        (Some(flag), Some(path), None) if flag == "--socket" => path.into(),
        (Some(flag), Some(path), None) if flag == "--ensure" => return ensure(path.as_ref()),
        (Some(flag), None, None) if flag == "--version" => {
            println!("{}", retty_daemon::build_id());
            return Ok(());
        }
        (Some(flag), None, None) if flag == "--help" => {
            println!("Usage: retty-daemon [--socket PATH | --ensure PATH | --version]");
            println!("{}", retty_daemon::FILE_HELP);
            return Ok(());
        }
        _ => {
            return Err(Error::other(
                "usage: retty-daemon [--socket PATH | --ensure PATH | --version]",
            ));
        }
    };
    retty_daemon::run_blocking(&path)
}

/// Invoked through SSH. Never replace a live or unknown server behind a user's back.
/// Return only after hello succeeds, with no child inheriting the SSH channel's descriptors.
#[cfg(unix)]
fn ensure(socket: &std::path::Path) -> std::io::Result<()> {
    use retty_daemon::{Client, PROTOCOL_VERSION, build_id};
    use std::io::{Error, ErrorKind};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(6);
    let pause = || std::thread::sleep(Duration::from_millis(40));
    match Client::connect(socket) {
        Ok(mut client) => {
            let info = client.hello()?;
            if info.build == build_id() && info.protocol == PROTOCOL_VERSION {
                return Ok(());
            }
            if let Err(e) = client.shutdown(false) {
                if info.compatible() {
                    return Ok(());
                }
                return Err(Error::other(format!(
                    "daemon {} has active sessions or cannot stop: {e}",
                    info.build
                )));
            }
            while socket.exists() && Instant::now() < deadline {
                pause();
            }
            if socket.exists() {
                return Err(Error::other("waiting for previous daemon to stop"));
            }
        }
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {}
        Err(e) => return Err(e),
    }
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    loop {
        if let Ok(mut client) = Client::connect(socket) {
            let hello = client.hello()?;
            if hello.compatible() {
                return Ok(());
            }
            return Err(Error::other("incompatible daemon protocol"));
        }
        if let Some(status) = child.try_wait()? {
            return Err(Error::other(format!("daemon startup failed ({status})")));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::other("daemon startup timed out"));
        }
        pause();
    }
}

#[cfg(not(unix))]
fn main() {
    eprintln!("Retty daemon currently requires Unix sockets and a Unix PTY");
    std::process::exit(1);
}
