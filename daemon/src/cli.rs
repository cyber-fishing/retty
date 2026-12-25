//! Agent-facing, local Unix socket commands shared by the two executables.
use crate::{Client, MeshSendResult, Transfer, TransferId};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Error, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub const FILE_HELP: &str = "  retty sessions                   list hosted terminals
  retty observe SESSION_ID         follow a read-only screen, Ctrl+C to leave
  retty freeze [--timeout SECS] [--force] [--no-stop] [--json]
                                   snapshot live Agent cwd/env/resume_cmd and gracefully stop sessions before reboot
  retty thaw [--no-resume] [--keep] [--json]
                                   recreate frozen sessions with restored env/PATH and launch saved Agent resume commands
  retty note [--binding-id UUID] [--title TITLE] [--file PATH] [--cwd DIR] [--json]
                                   push Markdown (+ LaTeX math & auto-bundled images) to Scratchpad
  retty capture [--binding-id UUID] [--cwd DIR] [--title TITLE] [--dry-run] [JSON]
                                   turn-end hook sink: zero-token auto-capture into this tab's Scratchpad
  retty hook <start|turn|stop|end> --id ID|--name NAME [--prefs-format FORMAT] [--state STATE] [JSON]
                                   agent-agnostic lifecycle hook runtime (binding, subagent guard, prefs, capture, state)
  retty prefs [--hook] [--format auto|plain|inject-steps|additional-context] [--json]
                                   read live user Reply Preferences synced from Retty Settings
  retty verify [--json] [--hook-cmd CMD] [--prefs-hook-cmd CMD] [--transcript PATH]
                                   run end-to-end bootstrap diagnostics with structured fix hints
  retty register --name NAME [--agent-session-id ID] [--ensure] [--hook-stdin] [--if-unbound] [--hook-mode MODE] [--prefs-mode MODE] [--verify-json PATH|-]
                                   self-register this Agent's profile and verified health status
  retty agents [--json] [--delete ID [--binding-id UUID]]
                                   list or remove self-registered Agent profiles on this daemon
  retty notes [--json]             list stored Scratchpad notes on this daemon
  retty skill [--setup]            print slim runtime SKILL.md (or full --setup bootstrap guide)
  retty context [--json]           inspect Retty session environment and capabilities
  retty peers [--json]             list online daemon peers on connected hubs
  retty exec NODE [--cwd DIR] [--timeout SECS] [--json] [--] CMD [ARGS...]
                                   run a command on a peer daemon without SSH
  retty send [--to NODE] [--json] [--] FILE...
                                   queue files for desktop inbox, or send directly to a peer
  retty inbox [--json]             list files received from the desktop
  retty outbox [--json]            list undelivered files
  retty cancel [--json] TRANSFER_ID  withdraw one queued copy
  retty cache put [--json] [--name NAME]  cache stdin for an agent
  retty relay host|join|leave|policy|status
                                   manage daemon-hosted relay hub, agents, and mesh policy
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

fn open_send_inputs(paths: &[PathBuf]) -> io::Result<Vec<(&PathBuf, &str, std::fs::File)>> {
    if paths.len() > crate::transfer::MAX_ENTRIES {
        return Err(invalid("send up to 256 files at a time"));
    }
    // Check the whole batch before queueing or streaming its first item. Keep
    // these descriptors open so a replacement path cannot change our inputs.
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
    Ok(inputs)
}

fn send(
    paths: &[PathBuf],
    socket: &Path,
    implicit: bool,
    json: bool,
    queued: &mut Vec<Transfer>,
) -> io::Result<()> {
    let inputs = open_send_inputs(paths)?;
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

fn send_to_peer(
    node: &str,
    paths: &[PathBuf],
    socket: &Path,
    implicit: bool,
    json: bool,
    sent: &mut Vec<MeshSendResult>,
) -> io::Result<()> {
    if !retty_net::relay::valid_node_id(node) {
        return Err(invalid(format!("invalid peer node id '{node}'")));
    }
    let inputs = open_send_inputs(paths)?;
    if implicit {
        ensure_installed(socket)?;
    }
    for (path, name, mut file) in inputs {
        let item = Client::mesh_send_file(socket, node.to_owned(), name.into(), &mut file)
            .map_err(|e| {
                Error::new(
                    e.kind(),
                    format!(
                        "send {} to {} via {}: {e}",
                        path.display(),
                        node,
                        socket.display()
                    ),
                )
            })?;
        if !json {
            println!(
                "sent {}  {} bytes  {}",
                item.node,
                item.bytes,
                item.remote_path.display()
            );
        }
        sent.push(item);
    }
    Ok(())
}

fn format_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

fn peers_cli(
    mut args: impl Iterator<Item = OsString>,
    socket: &Path,
    implicit: bool,
) -> io::Result<()> {
    let json = match args.next() {
        None => false,
        Some(flag) if flag == "--json" && args.next().is_none() => true,
        Some(flag) if flag == "--help" || flag == "-h" => {
            println!("usage: retty peers [--json]");
            return Ok(());
        }
        _ => return Err(invalid("usage: retty peers [--json]")),
    };
    if implicit {
        ensure_installed(socket)?;
    }
    let mut client = Client::connect(socket).map_err(|e| {
        Error::new(
            e.kind(),
            format!("cannot reach Retty daemon at {}: {e}", socket.display()),
        )
    })?;
    let peers = client.mesh_peers()?;
    if json {
        println!("{}", serde_json::to_string(&peers)?);
    } else if peers.is_empty() {
        println!("No online peers");
    } else {
        for peer in peers {
            let platform = match (peer.os.is_empty(), peer.arch.is_empty()) {
                (false, false) => format!("{}/{}", peer.os, peer.arch),
                (false, true) => peer.os,
                (true, false) => peer.arch,
                (true, true) => "-".into(),
            };
            let self_tag = if peer.is_self { "  (self)" } else { "" };
            println!(
                "{}  {}  exec={}  send={}  hub={}  up={}{}",
                peer.node,
                platform,
                if peer.allow_exec { "on" } else { "off" },
                if peer.allow_send { "on" } else { "off" },
                peer.hub,
                format_uptime(peer.connected_secs),
                self_tag,
            );
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct ExecArgs {
    node: String,
    command: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    timeout_secs: Option<u64>,
    json: bool,
}

fn parse_exec_args(args: impl IntoIterator<Item = OsString>) -> io::Result<Option<ExecArgs>> {
    let usage = "usage: retty exec NODE [--cwd DIR] [--timeout SECS] [--json] [--] CMD [ARGS...]";
    let mut iter = args.into_iter();
    let mut node: Option<String> = None;
    let mut command: Option<String> = None;
    let mut cmd_args: Vec<String> = Vec::new();
    let mut cwd: Option<PathBuf> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut json = false;
    let mut options = true;

    while let Some(raw) = iter.next() {
        if command.is_some() {
            cmd_args.push(
                raw.into_string()
                    .map_err(|_| invalid("non-UTF-8 command argument"))?,
            );
            continue;
        }
        let s = raw
            .into_string()
            .map_err(|_| invalid("non-UTF-8 exec argument"))?;
        if options && s == "--" {
            options = false;
            continue;
        }
        if options && (s == "-h" || s == "--help") {
            println!("{usage}");
            return Ok(None);
        }
        if options && s == "--json" {
            json = true;
            continue;
        }
        if options && s == "--cwd" {
            let val = iter
                .next()
                .ok_or_else(|| invalid("missing value for --cwd"))?;
            cwd = Some(PathBuf::from(val));
            continue;
        }
        if options && let Some(val) = s.strip_prefix("--cwd=") {
            cwd = Some(PathBuf::from(val));
            continue;
        }
        if options && s == "--timeout" {
            let val = iter
                .next()
                .and_then(|v| v.into_string().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or_else(|| {
                    invalid("--timeout requires a positive integer number of seconds")
                })?;
            timeout_secs = Some(val);
            continue;
        }
        if options && let Some(val) = s.strip_prefix("--timeout=") {
            let parsed = val
                .parse::<u64>()
                .map_err(|_| invalid("--timeout requires a positive integer number of seconds"))?;
            timeout_secs = Some(parsed);
            continue;
        }
        if options && s.starts_with('-') {
            return Err(invalid(format!("unknown option '{s}'\n{usage}")));
        }
        if node.is_none() {
            if !retty_net::relay::valid_node_id(&s) {
                return Err(invalid(format!("invalid peer node id '{s}'")));
            }
            node = Some(s);
        } else {
            command = Some(s);
            options = false;
        }
    }

    let Some(node) = node else {
        return Err(invalid(usage));
    };
    let Some(command) = command else {
        return Err(invalid(usage));
    };
    Ok(Some(ExecArgs {
        node,
        command,
        args: cmd_args,
        cwd,
        timeout_secs,
        json,
    }))
}

fn exec_cli(
    args: impl IntoIterator<Item = OsString>,
    socket: &Path,
    implicit: bool,
) -> io::Result<i32> {
    let Some(parsed) = parse_exec_args(args)? else {
        return Ok(0);
    };
    if implicit {
        ensure_installed(socket)?;
    }
    let mut client = Client::connect(socket).map_err(|e| {
        Error::new(
            e.kind(),
            format!("cannot reach Retty daemon at {}: {e}", socket.display()),
        )
    })?;
    let result = client.mesh_exec(
        parsed.node,
        parsed.command,
        parsed.args,
        parsed.cwd,
        parsed.timeout_secs,
    )?;
    if parsed.json {
        println!("{}", serde_json::to_string(&result)?);
        return Ok(0);
    }
    if !result.stdout.is_empty() {
        let mut out = io::stdout().lock();
        out.write_all(result.stdout.as_bytes())?;
        out.flush()?;
    }
    if !result.stderr.is_empty() {
        let mut err = io::stderr().lock();
        err.write_all(result.stderr.as_bytes())?;
        err.flush()?;
    }
    if result.timed_out {
        eprintln!("retty exec: command timed out on '{}'", result.node);
        return Ok(124);
    }
    if let Some(code) = result.exit_code {
        return Ok(code);
    }
    if let Some(sig) = result.signal {
        eprintln!("retty exec: terminated by {sig} on '{}'", result.node);
        return Ok(128);
    }
    Ok(0)
}

/// Daemon-hosted relay management CLI (`relay host|join|leave|policy|status`).
/// Returns `Ok(false)` when arguments belong to another command (including raw
/// `retty_net::relay` subcommands like `relay serve|agent|connect|token`).
pub fn relay_cli(
    args: impl IntoIterator<Item = OsString>,
    ensure_daemon: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<bool> {
    let mut iter = args.into_iter().peekable();
    let explicit = if iter.peek().is_some_and(|a| a == "--socket") {
        iter.next();
        iter.next().map(PathBuf::from)
    } else {
        None
    };
    let Some(first) = iter.next() else {
        return Ok(false);
    };
    if first != "relay" {
        return Ok(false);
    }
    let Some(sub) = iter.next().and_then(|s| s.into_string().ok()) else {
        return Ok(false);
    };
    if !matches!(
        sub.as_str(),
        "join" | "leave" | "host" | "policy" | "status"
    ) {
        return Ok(false);
    }
    let rest: Vec<String> = iter
        .map(|a| a.into_string().map_err(|_| invalid("non-UTF-8 argument")))
        .collect::<io::Result<_>>()?;
    let take_flag = |flag: &str| -> io::Result<Option<String>> {
        let mut it = rest.iter();
        while let Some(arg) = it.next() {
            if arg == flag {
                let val = it
                    .next()
                    .ok_or_else(|| invalid(format!("missing value for {flag}")))?;
                return Ok(Some(val.clone()));
            }
            if let Some(val) = arg.strip_prefix(&format!("{flag}=")) {
                return Ok(Some(val.to_owned()));
            }
        }
        Ok(None)
    };
    let has_flag = |flag: &str| rest.iter().any(|arg| arg == flag);
    let resolve_token = || -> io::Result<String> {
        if let Some(t) = take_flag("--token")?
            && !t.is_empty()
        {
            return Ok(t);
        }
        std::env::var("RETTY_RELAY_TOKEN")
            .ok()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| invalid("missing relay token: pass --token or set RETTY_RELAY_TOKEN"))
    };
    let socket = match take_flag("--socket")?.map(PathBuf::from).or(explicit) {
        Some(path) => path,
        None => socket()?,
    };
    ensure_daemon(&socket)?;
    let mut client = Client::connect(&socket).map_err(|e| {
        Error::new(
            e.kind(),
            format!("cannot reach Retty daemon at {}: {e}", socket.display()),
        )
    })?;

    match sub.as_str() {
        "join" => {
            let server =
                take_flag("--server")?.ok_or_else(|| invalid("missing --server HOST[:PORT]"))?;
            let node = take_flag("--node")?.ok_or_else(|| invalid("missing --node ID"))?;
            let target = take_flag("--target")?;
            let token = resolve_token()?;
            let allow_exec = if has_flag("--allow-exec") && has_flag("--no-exec") {
                return Err(invalid("cannot pass both --allow-exec and --no-exec"));
            } else if has_flag("--allow-exec") {
                Some(true)
            } else if has_flag("--no-exec") {
                Some(false)
            } else {
                None
            };
            let allow_send = if has_flag("--allow-send") && has_flag("--no-send") {
                return Err(invalid("cannot pass both --allow-send and --no-send"));
            } else if has_flag("--allow-send") {
                Some(true)
            } else if has_flag("--no-send") {
                Some(false)
            } else {
                None
            };
            if allow_exec.is_some() || allow_send.is_some() {
                client.set_relay_policy(allow_exec, allow_send)?;
            }
            client.set_relay_agent(server.clone(), node.clone(), token, target, false)?;
            println!("retty-daemon relay joined: {node} -> {server}");
        }
        "leave" => {
            let server =
                take_flag("--server")?.ok_or_else(|| invalid("missing --server HOST[:PORT]"))?;
            let node = take_flag("--node")?.ok_or_else(|| invalid("missing --node ID"))?;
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
        "policy" => {
            if has_flag("-h") || has_flag("--help") {
                println!(
                    "usage: retty relay policy [--allow-exec | --no-exec] [--allow-send | --no-send] [--json]"
                );
                return Ok(true);
            }
            if has_flag("--allow-exec") && has_flag("--no-exec") {
                return Err(invalid("cannot pass both --allow-exec and --no-exec"));
            }
            if has_flag("--allow-send") && has_flag("--no-send") {
                return Err(invalid("cannot pass both --allow-send and --no-send"));
            }
            let allow_exec = if has_flag("--allow-exec") {
                Some(true)
            } else if has_flag("--no-exec") {
                Some(false)
            } else {
                None
            };
            let allow_send = if has_flag("--allow-send") {
                Some(true)
            } else if has_flag("--no-send") {
                Some(false)
            } else {
                None
            };
            let status = if allow_exec.is_some() || allow_send.is_some() {
                client.set_relay_policy(allow_exec, allow_send)?
            } else {
                client.relay_status()?
            };
            if has_flag("--json") {
                println!("{}", serde_json::to_string(&status.policy)?);
            } else {
                println!(
                    "mesh policy: allow_exec={}  allow_send={}",
                    status.policy.allow_exec, status.policy.allow_send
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
    let implicit =
        explicit.is_none() && std::env::var_os("RETTY_SOCKET").is_none_or(|s| s.is_empty());
    let resolve_socket = || match &explicit {
        Some(path) => Ok(path.clone()),
        None => socket(),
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
            let path = resolve_socket()?;
            for session in Client::connect(&path)?.list()? {
                println!(
                    "{}  {}x{}  {:?}",
                    session.id, session.size.cols, session.size.rows, session.status
                );
            }
            return Ok(true);
        }
        Some("freeze") => {
            let path = resolve_socket()?;
            crate::freeze::freeze_cli(args, &path)?;
            return Ok(true);
        }
        Some("thaw") => {
            let path = resolve_socket()?;
            crate::freeze::thaw_cli(args, &path)?;
            return Ok(true);
        }
        Some("observe") => {
            let id = args
                .next()
                .and_then(|arg| arg.to_str()?.parse().ok())
                .filter(|_| args.next().is_none())
                .ok_or_else(|| invalid("usage: retty observe SESSION_ID"))?;
            let path = resolve_socket()?;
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
        Some("note") => {
            let path = resolve_socket()?;
            note_cli(args, &path, implicit)?;
            return Ok(true);
        }
        Some("capture") => {
            crate::capture::run(args, explicit.as_deref())?;
            return Ok(true);
        }
        Some("hook") => {
            crate::hook::run(args, explicit.as_deref())?;
            return Ok(true);
        }
        Some("prefs") => {
            crate::agents::prefs_cli(args, explicit.as_deref())?;
            return Ok(true);
        }
        Some("verify") => {
            crate::verify::run(args, explicit.as_deref())?;
            return Ok(true);
        }
        Some("register") => {
            crate::agents::register_cli(args, explicit.as_deref())?;
            return Ok(true);
        }
        Some("agents") => {
            crate::agents::agents_cli(args, explicit.as_deref())?;
            return Ok(true);
        }
        Some("notes") => {
            let path = resolve_socket()?;
            notes_cli(args, &path, implicit)?;
            return Ok(true);
        }
        Some("skill") => {
            let mut setup = false;
            let mut json = false;
            for arg in args {
                if arg == "--setup" {
                    setup = true;
                } else if arg == "--json" {
                    json = true;
                } else if arg == "--help" || arg == "-h" {
                    println!("usage: retty skill [--setup] [--json]");
                    return Ok(true);
                } else {
                    return Err(invalid("usage: retty skill [--setup] [--json]"));
                }
            }
            let markdown = if setup {
                crate::skill::SETUP_MD
            } else {
                crate::skill::SKILL_MD
            };
            if json {
                let payload = serde_json::json!({
                    "version": crate::skill::VERSION,
                    "retty_version": format!("={}", crate::skill::VERSION),
                    "protocol": crate::PROTOCOL_VERSION,
                    "repository": crate::skill::REPOSITORY,
                    "sha256": crate::skill::skill_sha256(),
                    "markdown": markdown,
                });
                println!("{payload}");
            } else {
                print!("{markdown}");
            }
            return Ok(true);
        }
        Some("context") => {
            let path = resolve_socket().ok();
            context_cli(args, path.as_deref())?;
            return Ok(true);
        }
        Some("peers") => {
            let path = resolve_socket()?;
            peers_cli(args, &path, implicit)?;
            return Ok(true);
        }
        Some("exec") => {
            let path = resolve_socket()?;
            let code = exec_cli(args, &path, implicit)?;
            if code != 0 {
                std::process::exit(code);
            }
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
    let mut to_node: Option<String> = None;
    let mut paths = Vec::new();
    let mut options = true;
    while let Some(arg) = args.next() {
        if options && arg == "--" {
            options = false
        } else if options && arg == "--json" {
            json = true
        } else if options && command == "send" && arg == "--to" {
            let val = args
                .next()
                .and_then(|v| v.into_string().ok())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("--to requires a peer node id"))?;
            to_node = Some(val);
        } else if options
            && command == "send"
            && let Some(val) = arg.to_str().and_then(|s| s.strip_prefix("--to="))
        {
            if val.is_empty() {
                return Err(invalid("--to requires a peer node id"));
            }
            to_node = Some(val.to_owned());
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
    let socket = resolve_socket()?;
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
            if let Some(node) = to_node {
                let mut sent = Vec::new();
                let result = send_to_peer(&node, &paths, &socket, implicit, json, &mut sent);
                if json {
                    println!("{}", serde_json::to_string(&sent)?);
                }
                result?;
                return Ok(true);
            }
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

fn note_cli(
    mut args: impl Iterator<Item = OsString>,
    socket: &Path,
    implicit: bool,
) -> io::Result<()> {
    use std::io::Read;
    let usage =
        "usage: retty note [--binding-id UUID] [--title TITLE] [--file PATH] [--cwd DIR] [--json]";
    let mut binding_id = None;
    let mut title: Option<String> = None;
    let mut file_path: Option<PathBuf> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        if arg == "--json" {
            json = true;
        } else if arg == "--binding-id" {
            binding_id = Some(
                args.next()
                    .and_then(|v| v.to_str()?.parse().ok())
                    .ok_or_else(|| invalid("invalid binding id"))?,
            );
        } else if arg == "--title" {
            let val = args
                .next()
                .and_then(|v| v.into_string().ok())
                .ok_or_else(|| invalid("--title requires a UTF-8 title"))?;
            title = Some(val);
        } else if let Some(val) = arg.to_str().and_then(|s| s.strip_prefix("--title=")) {
            title = Some(val.to_owned());
        } else if arg == "--file" || arg == "-f" {
            let val = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| invalid("--file requires a path"))?;
            file_path = Some(val);
        } else if let Some(val) = arg.to_str().and_then(|s| s.strip_prefix("--file=")) {
            file_path = Some(PathBuf::from(val));
        } else if arg == "--cwd" {
            let val = args
                .next()
                .map(PathBuf::from)
                .ok_or_else(|| invalid("--cwd requires a directory"))?;
            cwd = Some(val);
        } else if let Some(val) = arg.to_str().and_then(|s| s.strip_prefix("--cwd=")) {
            cwd = Some(PathBuf::from(val));
        } else if arg == "-h" || arg == "--help" {
            println!("{usage}");
            return Ok(());
        } else {
            return Err(invalid(usage));
        }
    }

    let (body, fallback_title, base_dir) = if let Some(path) = file_path {
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let meta = f.metadata()?;
        if !meta.is_file() {
            return Err(invalid("expected a regular Markdown file"));
        }
        if meta.len() as usize > crate::MAX_NOTE_BODY_BYTES {
            return Err(invalid("note file exceeds 256 KiB limit"));
        }
        let mut buf = Vec::with_capacity(meta.len() as usize);
        f.read_to_end(&mut buf)?;
        let body = String::from_utf8(buf).map_err(|_| invalid("note file must be valid UTF-8"))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned);
        let dir = cwd.or_else(|| path.parent().map(Path::to_path_buf));
        (body, name, dir)
    } else {
        let mut buf = Vec::new();
        io::stdin()
            .take((crate::MAX_NOTE_BODY_BYTES + 1) as u64)
            .read_to_end(&mut buf)?;
        if buf.len() > crate::MAX_NOTE_BODY_BYTES {
            return Err(invalid("note stdin exceeds 256 KiB limit"));
        }
        let body = String::from_utf8(buf).map_err(|_| invalid("note input must be valid UTF-8"))?;
        (body, None, cwd)
    };

    if body.trim().is_empty() {
        return Err(invalid("note body is empty"));
    }
    let resolved_title = match title {
        Some(t) if !t.trim().is_empty() => crate::notes::sanitize_title(&t),
        _ => crate::notes::infer_title(&body, fallback_title.as_deref()),
    };
    let session_id = std::env::var("RETTY_SESSION_ID")
        .ok()
        .and_then(|raw| raw.parse().ok());
    let base_dir = base_dir
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let (mut bundled, warnings) = bundle_note_images(&body, &base_dir);

    if implicit {
        ensure_installed(socket)?;
    }
    let note = Client::post_bound_note(
        socket,
        resolved_title,
        session_id,
        binding_id,
        None,
        &body,
        &mut bundled,
    )
    .map_err(|e| Error::new(e.kind(), format!("post note via {}: {e}", socket.display())))?;

    if json {
        let out = serde_json::json!({
            "note": note,
            "warnings": warnings,
        });
        println!("{}", serde_json::to_string(&out)?);
    } else {
        for warn in &warnings {
            eprintln!("retty note warning: {warn}");
        }
        if note.images.is_empty() {
            println!("posted {}  {}", note.id, note.title);
        } else {
            println!(
                "posted {}  {}  ({} image(s))",
                note.id,
                note.title,
                note.images.len()
            );
        }
    }
    Ok(())
}

pub(crate) fn bundle_note_images(
    body: &str,
    base_dir: &Path,
) -> (Vec<(crate::NoteImageOffer, std::fs::File)>, Vec<String>) {
    let mut bundled: Vec<(crate::NoteImageOffer, std::fs::File)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut total_image_bytes = 0u64;
    for src in crate::notes::extract_local_images(body) {
        if bundled.len() >= crate::MAX_NOTE_IMAGES {
            warnings.push(format!("skipped {src}: exceeded max 16 images"));
            continue;
        }
        let raw_path = src.strip_prefix("file://").unwrap_or(&src);
        let candidate = Path::new(raw_path);
        let resolved = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            base_dir.join(candidate)
        };
        let Some(name) = resolved
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
        else {
            warnings.push(format!("skipped {src}: non-UTF-8 file name"));
            continue;
        };
        if crate::Transfer::check_name(&name).is_err() {
            warnings.push(format!("skipped {src}: unsafe file name"));
            continue;
        }
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&resolved)
        {
            Ok(f) => f,
            Err(err) => {
                warnings.push(format!("skipped {src}: {err}"));
                continue;
            }
        };
        let meta = match file.metadata() {
            Ok(m) if m.is_file() => m,
            Ok(_) => {
                warnings.push(format!("skipped {src}: not a regular file"));
                continue;
            }
            Err(err) => {
                warnings.push(format!("skipped {src}: {err}"));
                continue;
            }
        };
        let bytes = meta.len();
        if bytes == 0 || bytes > crate::MAX_NOTE_IMAGE_BYTES {
            warnings.push(format!("skipped {src}: size outside 1 B..=16 MiB"));
            continue;
        }
        if total_image_bytes.saturating_add(bytes) > crate::MAX_NOTE_TOTAL_IMAGE_BYTES {
            warnings.push(format!(
                "skipped {src}: total image budget (32 MiB) exceeded"
            ));
            continue;
        }
        total_image_bytes = total_image_bytes.saturating_add(bytes);
        bundled.push((crate::NoteImageOffer { src, name, bytes }, file));
    }
    (bundled, warnings)
}

fn notes_cli(
    mut args: impl Iterator<Item = OsString>,
    socket: &Path,
    implicit: bool,
) -> io::Result<()> {
    let json = match args.next() {
        None => false,
        Some(flag) if flag == "--json" && args.next().is_none() => true,
        Some(flag) if flag == "-h" || flag == "--help" => {
            println!("usage: retty notes [--json]");
            return Ok(());
        }
        _ => return Err(invalid("usage: retty notes [--json]")),
    };
    if implicit {
        ensure_installed(socket)?;
    }
    let items = Client::connect(socket)?.notes()?;
    if json {
        println!("{}", serde_json::to_string(&items)?);
    } else if items.is_empty() {
        println!("No notes");
    } else {
        for item in &items {
            println!(
                "{}  {}  ({} B, {} image(s))",
                item.id,
                item.title,
                item.body.len(),
                item.images.len()
            );
        }
    }
    Ok(())
}

fn context_cli(mut args: impl Iterator<Item = OsString>, socket: Option<&Path>) -> io::Result<()> {
    let json = match args.next() {
        None => false,
        Some(flag) if flag == "--json" && args.next().is_none() => true,
        Some(flag) if flag == "-h" || flag == "--help" => {
            println!("usage: retty context [--json]");
            return Ok(());
        }
        _ => return Err(invalid("usage: retty context [--json]")),
    };
    let term_program = std::env::var("TERM_PROGRAM").ok();
    let retty_socket = std::env::var("RETTY_SOCKET").ok().filter(|s| !s.is_empty());
    let retty_cli = std::env::var("RETTY_CLI").ok().filter(|s| !s.is_empty());
    let retty_skill = std::env::var("RETTY_SKILL").ok().filter(|s| !s.is_empty());
    let retty_prefs = std::env::var("RETTY_PREFS").ok().filter(|s| !s.is_empty());
    let session_id = std::env::var("RETTY_SESSION_ID")
        .ok()
        .filter(|s| !s.is_empty());
    let in_retty =
        term_program.as_deref() == Some("Retty") || retty_socket.is_some() || retty_cli.is_some();
    let capabilities: Vec<String> = std::env::var("RETTY_CAPABILITIES")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::skill::CAPABILITIES.to_owned())
        .split(',')
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let mut daemon_connected = false;
    let mut daemon_protocol: Option<u32> = None;
    let mut notes_count: Option<usize> = None;
    let mut prefs_bytes: Option<usize> = None;
    let mut registered_agents: Vec<crate::AgentProfile> = Vec::new();
    if let Some(sock) = socket
        && let Ok(mut client) = Client::connect(sock)
        && let Ok(info) = client.hello()
    {
        daemon_connected = true;
        daemon_protocol = Some(info.protocol);
        if info.supports_notes() {
            notes_count = client.notes().ok().map(|n| n.len());
        }
        if info.supports_agents() {
            prefs_bytes = client.prefs().ok().map(|p| p.len());
            registered_agents = client.agents().unwrap_or_default();
        }
    }
    let inbox_files = crate::cache::inbox().unwrap_or_default();
    let net_driver = std::env::var("RETTY_NET_DRIVER")
        .ok()
        .filter(|s| !s.is_empty());
    let net_mode = std::env::var("RETTY_NET_MODE")
        .ok()
        .filter(|s| !s.is_empty());
    let net_reason = std::env::var("RETTY_NET_REASON")
        .ok()
        .filter(|s| !s.is_empty());
    let helper_probe = crate::net_driver::probe_helper();
    if json {
        let pty = session_id.as_deref().and_then(|id| id.parse().ok());
        let current = registered_agents
            .iter()
            .find(|a| pty.is_some() && a.session_id == pty);
        let payload = serde_json::json!({
            "agent_session_id": current.and_then(|a| a.agent_session_id.as_deref()),
            "binding_id": current.and_then(|a| a.binding_id),
            "run_state": current.and_then(|a| a.run_state),
            "in_retty": in_retty,
            "agent_integration": crate::skill::agent_integration_enabled(),
            "term_program": term_program,
            "version": env!("CARGO_PKG_VERSION"),
            "skill_version": crate::skill::VERSION,
            "skill_sha256": crate::skill::skill_sha256(),
            "session_id": session_id,
            "socket": retty_socket.or_else(|| socket.map(|p| p.display().to_string())),
            "cli": retty_cli,
            "skill": retty_skill,
            "prefs": retty_prefs,
            "prefs_bytes": prefs_bytes,
            "capabilities": capabilities,
            "terminal_signals": ["osc-7501", "osc-9-4", "osc-9", "osc-777", "osc-99", "bel"],
            "scratchpad_formats": ["gfm", "latex-math", "embedded-images", "mermaid", "rune-note"],
            "daemon_connected": daemon_connected,
            "daemon_protocol": daemon_protocol,
            "notes_count": notes_count,
            "session_agents": current.map(|a|a.id.as_str()).into_iter().collect::<Vec<_>>(),
            "registered_agents": registered_agents,
            "inbox_count": inbox_files.len(),
            "network": {
                "driver": net_driver,
                "mode": net_mode,
                "reason": net_reason,
                "helper_ready": helper_probe.helper_ready,
                "helper_ipv6_ready": helper_probe.ipv6_ready,
                "helper_build_matches": helper_probe.build_matches,
                "helper_running_build": helper_probe.running_build,
                "helper_expected_build": helper_probe.expected_build,
                "helper_socket": helper_probe.socket_path,
                "helper_reason": helper_probe.reason,
            },
        });
        println!("{}", serde_json::to_string(&payload)?);
    } else {
        println!("in_retty: {in_retty}");
        if let Some(id) = &session_id {
            println!("session_id: {id}");
        }
        if let Some(driver) = &net_driver {
            println!("network_driver: {driver}");
        }
        if let Some(skill) = &retty_skill {
            println!("skill: {skill}");
        }
        println!("capabilities: {}", capabilities.join(", "));
        println!(
            "daemon: {}",
            if daemon_connected {
                format!("connected (protocol {})", daemon_protocol.unwrap_or(0))
            } else {
                "disconnected".into()
            }
        );
        println!("inbox_files: {}", inbox_files.len());
        if let Some(n) = notes_count {
            println!("notes: {n}");
        }
    }
    Ok(())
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
    fn parse_exec_args_stops_option_parsing_at_remote_command() {
        let parsed = parse_exec_args(
            [
                "gpu-box",
                "--cwd",
                "/workspace",
                "--timeout=45",
                "ls",
                "-la",
                "--json",
            ]
            .map(OsString::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(parsed.node, "gpu-box");
        assert_eq!(parsed.cwd, Some(PathBuf::from("/workspace")));
        assert_eq!(parsed.timeout_secs, Some(45));
        assert!(!parsed.json);
        assert_eq!(parsed.command, "ls");
        assert_eq!(parsed.args, vec!["-la", "--json"]);

        let with_separator =
            parse_exec_args(["--json", "node-b", "--", "uname", "-a"].map(OsString::from))
                .unwrap()
                .unwrap();
        assert_eq!(with_separator.node, "node-b");
        assert!(with_separator.json);
        assert_eq!(with_separator.command, "uname");
        assert_eq!(with_separator.args, vec!["-a"]);
    }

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
