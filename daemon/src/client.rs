//! Blocking client built on `std` only, so the GUI can call it from plain threads.
use crate::protocol::{
    DaemonInfo, Frame, INPUT_LIMIT, REQUEST_LIMIT, RESPONSE_LIMIT, Request, Response, SessionId,
    SessionInfo, Size, read_message, write_message,
};
use crate::session::CreateSpec;
use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// Options for [`Client::attach_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachOptions {
    /// Minimum time between frames. The daemon clamps it to 16 ms ..= 5 s. Use a long interval
    /// for terminals that are not visible.
    pub min_interval: Duration,
}

impl Default for AttachOptions {
    fn default() -> Self {
        Self {
            min_interval: Duration::from_millis(16),
        }
    }
}

fn interval_ms(interval: Duration) -> u64 {
    interval.as_millis().try_into().unwrap_or(u64::MAX)
}

fn send_interval(mut stream: &UnixStream, interval: Duration) -> io::Result<()> {
    let request = Request::Interval {
        ms: interval_ms(interval),
    };
    write_message(&mut stream, &request, REQUEST_LIMIT)
}

/// A control connection. Calls are sequential request/response pairs.
#[derive(Debug)]
pub struct Client {
    stream: UnixStream,
}

fn unexpected(response: Response) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unexpected response: {response:?}"),
    )
}

fn check(response: Response) -> io::Result<Response> {
    match response {
        Response::Error { code, message } => Err(io::Error::new(code.into(), message)),
        response => Ok(response),
    }
}

impl Client {
    pub fn connect(path: &Path) -> io::Result<Client> {
        Ok(Client {
            stream: UnixStream::connect(path)?,
        })
    }

    fn call(&mut self, request: &Request) -> io::Result<Response> {
        write_message(&mut self.stream, request, REQUEST_LIMIT)?;
        check(read_message(&mut self.stream, RESPONSE_LIMIT)?)
    }

    fn ack(&mut self, request: &Request) -> io::Result<()> {
        match self.call(request)? {
            Response::Ack => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    pub fn list(&mut self) -> io::Result<Vec<SessionInfo>> {
        match self.call(&Request::List)? {
            Response::Sessions(list) => Ok(list),
            other => Err(unexpected(other)),
        }
    }

    pub fn create(&mut self, spec: CreateSpec) -> io::Result<SessionInfo> {
        let CreateSpec {
            cwd,
            size,
            shell,
            args,
            env,
        } = spec;
        match self.call(&Request::Create {
            cwd,
            size,
            shell,
            args,
            env,
        })? {
            Response::Created(info) => Ok(info),
            other => Err(unexpected(other)),
        }
    }

    /// Sends input in chunks of at most 64 KiB. Nothing is resent after an error.
    pub fn input(&mut self, id: SessionId, bytes: &[u8]) -> io::Result<()> {
        bytes.chunks(INPUT_LIMIT).try_for_each(|chunk| {
            self.ack(&Request::Input {
                id,
                bytes: chunk.to_vec(),
            })
        })
    }

    pub fn resize(&mut self, id: SessionId, size: Size) -> io::Result<()> {
        self.ack(&Request::Resize { id, size })
    }

    /// `offset` is the number of scrollback rows to scroll the viewport up by.
    pub fn snapshot(&mut self, id: SessionId, offset: usize) -> io::Result<Frame> {
        match self.call(&Request::Snapshot { id, offset })? {
            Response::Frame(frame) => Ok(*frame),
            other => Err(unexpected(other)),
        }
    }

    /// Ends the shell (SIGHUP, then SIGKILL after a grace period) and forgets the session.
    pub fn close(&mut self, id: SessionId) -> io::Result<()> {
        self.ack(&Request::Close { id })
    }

    /// Version handshake. Daemons older than protocol 2 answer with an error (unknown request):
    /// treat any error as incompatible.
    pub fn hello(&mut self) -> io::Result<DaemonInfo> {
        match self.call(&Request::Hello)? {
            Response::Hello(info) => Ok(info),
            other => Err(unexpected(other)),
        }
    }

    /// Stops the daemon after ending all sessions and removing its socket. While any shell is
    /// still running this fails with `ResourceBusy` unless `force` is set.
    pub fn shutdown(&mut self, force: bool) -> io::Result<()> {
        self.ack(&Request::Shutdown { force })
    }

    /// Opens a dedicated connection that streams frames. Unknown ids fail with `NotFound`.
    pub fn attach(path: &Path, id: SessionId) -> io::Result<Attachment> {
        Self::attach_with(path, id, AttachOptions::default())
    }

    /// Like [`Client::attach`] with a custom minimum frame interval.
    pub fn attach_with(
        path: &Path,
        id: SessionId,
        options: AttachOptions,
    ) -> io::Result<Attachment> {
        let mut stream = UnixStream::connect(path)?;
        // The default is left implicit so that the request also works with older daemons.
        let interval_ms =
            (options != AttachOptions::default()).then(|| interval_ms(options.min_interval));
        write_message(
            &mut stream,
            &Request::Attach { id, interval_ms },
            REQUEST_LIMIT,
        )?;
        let first = read_frame(&mut stream)?;
        Ok(Attachment {
            id,
            stream,
            pending: Some(first),
        })
    }
}

fn read_frame(stream: &mut UnixStream) -> io::Result<Frame> {
    match check(read_message(stream, RESPONSE_LIMIT)?)? {
        Response::Frame(frame) => Ok(*frame),
        other => Err(unexpected(other)),
    }
}

/// A frame subscription. Dropping it only ends the subscription, never the session.
#[derive(Debug)]
pub struct Attachment {
    id: SessionId,
    stream: UnixStream,
    pending: Option<Frame>,
}

impl Attachment {
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Blocks for the next frame. The first is a full snapshot; later ones are the latest screen
    /// after a change. After the final `Status::Exited` frame, or a `Close`, this returns
    /// `UnexpectedEof`.
    pub fn recv(&mut self) -> io::Result<Frame> {
        match self.pending.take() {
            Some(frame) => Ok(frame),
            None => read_frame(&mut self.stream),
        }
    }

    /// Unblocks a pending or future `recv` on this attachment.
    pub fn shutdown(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Both)
    }

    /// A handle another thread can use to unblock `recv` while this attachment is borrowed.
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle> {
        Ok(ShutdownHandle(self.stream.try_clone()?))
    }

    /// Changes the minimum frame interval (clamped by the daemon to 16 ms ..= 5 s) without
    /// re-attaching. Daemons older than protocol 2 end the stream instead.
    pub fn set_interval(&mut self, interval: Duration) -> io::Result<()> {
        send_interval(&self.stream, interval)
    }
}

/// Controls an [`Attachment`] from another thread, e.g. while `recv` blocks.
#[derive(Debug)]
pub struct ShutdownHandle(UnixStream);

impl ShutdownHandle {
    pub fn shutdown(&self) -> io::Result<()> {
        self.0.shutdown(Shutdown::Both)
    }

    /// Same as [`Attachment::set_interval`].
    pub fn set_interval(&self, interval: Duration) -> io::Result<()> {
        send_interval(&self.0, interval)
    }
}
