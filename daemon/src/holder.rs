//! Private PTY service. The public daemon may retire or crash without closing
//! the PTYs, their parsers or history. Only the public daemon owns the outbox.
use crate::{
    Client, PROTOCOL_VERSION,
    protocol::{self, REQUEST_LIMIT, RESPONSE_LIMIT, Request, Response},
};
use std::os::unix::process::CommandExt;
use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

pub(crate) fn path(socket: &Path) -> PathBuf {
    socket.with_added_extension("h")
}

/// Called under the public socket's single-listener lock. A stale connection
/// or a failed handshake is never a reason to kill an unknown process.
pub(crate) fn ensure(socket: &Path) -> io::Result<(PathBuf, u32)> {
    let private = path(socket);
    match Client::connect(&private) {
        Ok(mut peer) => {
            let hello = peer.hello()?;
            if !(7..=PROTOCOL_VERSION).contains(&hello.protocol) {
                return Err(io::Error::other(
                    "incompatible PTY holder, sessions left untouched",
                ));
            }
            if hello.sessions > 0 || hello.build == crate::build_id() {
                return Ok((private, hello.protocol));
            }
            peer.shutdown(false)?;
            let deadline = Instant::now() + Duration::from_secs(3);
            while private.exists() {
                if Instant::now() >= deadline {
                    return Err(io::Error::other("waiting for idle holder to exit"));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {}
        Err(e) => return Err(e),
    }
    let mut cmd = if let Some(runner) = std::env::var_os("RETTY_TEST_RUNNER") {
        let mut cmd = Command::new(runner);
        cmd.arg(std::env::current_exe()?);
        cmd
    } else {
        Command::new(std::env::current_exe()?)
    };
    let mut child = cmd
        .arg("--pty-holder")
        .arg(socket)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "PTY holder startup failed: {status}"
            )));
        }
        if let Ok(mut peer) = Client::connect(&private) {
            peer.hello()?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok((private, PROTOCOL_VERSION));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("PTY holder startup timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn terminal(request: &Request) -> bool {
    matches!(
        request,
        Request::List
            | Request::Create { .. }
            | Request::Palette { .. }
            | Request::Input { .. }
            | Request::Resize { .. }
            | Request::Snapshot { .. }
            | Request::History { .. }
            | Request::ClearHistory { .. }
            | Request::Close { .. }
            | Request::Inspect { .. }
            | Request::Attach { .. }
            | Request::Observe { .. }
    )
}

/// Keep one ordered command pipe per client. Never reconnect and replay a
/// mutating request after a short read, even if its reply was lost.
pub(crate) async fn request(stream: &mut UnixStream, request: &Request) -> io::Result<Response> {
    stream
        .write_all(&protocol::encode(request, REQUEST_LIMIT)?)
        .await?;
    let mut header = [0; 5];
    stream.read_exact(&mut header).await?;
    let mut body = vec![0; protocol::length(header, RESPONSE_LIMIT)?];
    stream.read_exact(&mut body).await?;
    protocol::decode(&body)
}
