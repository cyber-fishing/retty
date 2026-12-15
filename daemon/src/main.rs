#![forbid(unsafe_code)]

#[cfg(unix)]
fn main() -> std::io::Result<()> {
    use std::io::Error;
    if retty_daemon::file_cli(std::env::args_os().skip(1))? {
        return Ok(());
    }
    if daemon_relay_cli(std::env::args_os().skip(1))? {
        return Ok(());
    }
    if retty_net::relay::run_cli(std::env::args_os().skip(1))? {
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
            println!("{}", retty_net::relay::RELAY_HELP);
            return Ok(());
        }
        _ => {
            return Err(Error::other(
                "usage: retty-daemon [--socket PATH | --ensure PATH | --version]",
            ));
        }
    };
    retty_daemon::run_service(&path, false)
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
            // Protocol 1 predates hello but still understands list/shutdown.
            // A failed handshake alone must not prevent a safe idle upgrade.
            let info = match client.hello() {
                Ok(info) => Some(info),
                Err(e) if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::InvalidData) => {
                    None
                }
                Err(e) => return Err(e),
            };
            if info
                .as_ref()
                .is_some_and(|info| info.build == build_id() && info.protocol == PROTOCOL_VERSION)
            {
                return Ok(());
            }
            let stop = if info
                .as_ref()
                .is_some_and(|i| i.supports_retire() && i.sessions > 0)
            {
                client.retire()
            } else {
                client.shutdown(false)
            };
            if let Err(e) = stop {
                if e.kind() == ErrorKind::ResourceBusy
                    && info.as_ref().is_some_and(|info| info.compatible())
                {
                    // The new binary is already on disk. Keep this compatible
                    // process and its sessions; a later connection can upgrade it.
                    return Ok(());
                }
                let build = info
                    .map(|info| info.build)
                    .unwrap_or_else(|| "legacy".into());
                return Err(Error::other(format!(
                    "daemon {build} has active sessions or cannot stop: {e}"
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
            if hello.build == build_id() && hello.protocol == PROTOCOL_VERSION {
                return Ok(());
            }
            return Err(Error::other(format!(
                "unexpected daemon build after startup: {}",
                hello.build
            )));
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

/// Daemon-hosted relay CLI (`relay join`, `relay host`, `relay status`):
/// ensures `retty-daemon` is running in the background and persists the config
/// into `relay.json`, returning immediately instead of holding a foreground shell.
#[cfg(unix)]
fn daemon_relay_cli(args: impl IntoIterator<Item = std::ffi::OsString>) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind};

    let mut iter = args.into_iter();
    let Some(first) = iter.next() else {
        return Ok(false);
    };
    if first != "relay" {
        return Ok(false);
    }
    let Some(sub) = iter.next().and_then(|s| s.into_string().ok()) else {
        return Ok(false);
    };
    if !matches!(sub.as_str(), "join" | "leave" | "host" | "status") {
        return Ok(false);
    }
    let rest: Vec<String> = iter
        .map(|a| {
            a.into_string()
                .map_err(|_| Error::new(ErrorKind::InvalidInput, "non-UTF-8 argument"))
        })
        .collect::<std::io::Result<_>>()?;
    let take_flag = |flag: &str| -> std::io::Result<Option<String>> {
        let mut it = rest.iter();
        while let Some(arg) = it.next() {
            if arg == flag {
                let val = it.next().ok_or_else(|| {
                    Error::new(ErrorKind::InvalidInput, format!("missing value for {flag}"))
                })?;
                return Ok(Some(val.clone()));
            }
            if let Some(val) = arg.strip_prefix(&format!("{flag}=")) {
                return Ok(Some(val.to_owned()));
            }
        }
        Ok(None)
    };
    let has_flag = |flag: &str| rest.iter().any(|arg| arg == flag);
    let resolve_token = || -> std::io::Result<String> {
        if let Some(t) = take_flag("--token")?
            && !t.is_empty()
        {
            return Ok(t);
        }
        std::env::var("RETTY_RELAY_TOKEN")
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidInput,
                    "missing relay token: pass --token or set RETTY_RELAY_TOKEN",
                )
            })
    };
    let socket = match take_flag("--socket")? {
        Some(path) => std::path::PathBuf::from(path),
        None => retty_daemon::socket_path()?,
    };
    ensure(&socket)?;
    let mut client = retty_daemon::Client::connect(&socket)?;
    match sub.as_str() {
        "join" => {
            let server = take_flag("--server")?.ok_or_else(|| {
                Error::new(ErrorKind::InvalidInput, "missing --server HOST[:PORT]")
            })?;
            let node = take_flag("--node")?
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing --node ID"))?;
            let target = take_flag("--target")?;
            let token = resolve_token()?;
            client.set_relay_agent(server.clone(), node.clone(), token, target, false)?;
            println!("retty-daemon relay joined: {node} -> {server}");
        }
        "leave" => {
            let server = take_flag("--server")?.ok_or_else(|| {
                Error::new(ErrorKind::InvalidInput, "missing --server HOST[:PORT]")
            })?;
            let node = take_flag("--node")?
                .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "missing --node ID"))?;
            client.set_relay_agent(server.clone(), node.clone(), String::new(), None, true)?;
            println!("retty-daemon relay left: {node} -> {server}");
        }
        "host" => {
            if has_flag("--off") {
                client.set_relay_server(false, None, None)?;
                println!("retty-daemon jump relay server disabled");
            } else {
                let listen = take_flag("--listen")?;
                let token = resolve_token()?;
                let status = client.set_relay_server(true, listen, Some(token))?;
                println!(
                    "retty-daemon jump relay listening on {}",
                    status.server_listen.as_deref().unwrap_or("?")
                );
            }
        }
        "status" => {
            let status = client.relay_status()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&status).map_err(Error::other)?
            );
        }
        _ => unreachable!(),
    }
    Ok(true)
}

#[cfg(not(unix))]
fn main() {
    eprintln!("Retty daemon currently requires Unix sockets and a Unix PTY");
    std::process::exit(1);
}
