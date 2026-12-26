//! Blocking client built on `std` only, so the GUI can call it from plain threads.
use crate::protocol::{
    DaemonInfo, Frame, INPUT_LIMIT, REQUEST_LIMIT, RESPONSE_LIMIT, Request, Response, SessionId,
    SessionInfo, Size, encode_binary_input, read_message, write_message,
};
use crate::session::CreateSpec;
use std::io;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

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
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        Ok(Client { stream })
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

    /// Request a core upgrade, preserving the private holder.
    pub fn retire(&mut self) -> io::Result<()> {
        self.ack(&Request::Retire)
    }

    /// Query the foreground process group at close time (protocol 7).
    pub fn busy(&mut self, id: SessionId) -> io::Result<bool> {
        match self.call(&Request::Inspect { id })? {
            Response::Busy(value) => Ok(value),
            other => Err(unexpected(other)),
        }
    }

    pub fn list(&mut self) -> io::Result<Vec<SessionInfo>> {
        match self.call(&Request::List)? {
            Response::Sessions(list) => {
                for session in &list {
                    session.size.validate()?;
                }
                Ok(list)
            }
            other => Err(unexpected(other)),
        }
    }

    pub fn create(&mut self, spec: CreateSpec) -> io::Result<SessionInfo> {
        self.create_with_colors(spec, None)
    }

    pub fn create_with_colors(
        &mut self,
        spec: CreateSpec,
        colors: Option<crate::queries::Colors>,
    ) -> io::Result<SessionInfo> {
        let CreateSpec {
            cwd,
            size,
            shell,
            args,
            env,
        } = spec;
        match self.call(&Request::Create {
            colors,
            cwd,
            size,
            shell,
            args,
            env,
        })? {
            Response::Created(info) => {
                info.size.validate()?;
                Ok(info)
            }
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

    /// Change the palette used for subsequent color queries.
    pub fn set_palette(&mut self, id: SessionId, colors: crate::queries::Colors) -> io::Result<()> {
        self.ack(&Request::Palette { id, colors })
    }

    pub fn resize(&mut self, id: SessionId, size: Size) -> io::Result<()> {
        self.ack(&Request::Resize { id, size })
    }

    /// `offset` is the number of scrollback rows to scroll the viewport up by.
    pub fn snapshot(&mut self, id: SessionId, offset: usize) -> io::Result<Frame> {
        let mut frame = checked_frame(self.call(&Request::Snapshot { id, offset })?, id)?;
        crate::graphics::hydrate(&mut frame.pictures, &[])?;
        Ok(frame)
    }

    /// Read text in display order, including scrollback, with optional inclusive endpoints.
    pub fn history(
        &mut self,
        id: SessionId,
        range: Option<crate::TextRange>,
    ) -> io::Result<Vec<String>> {
        self.history_text(id, range, false)
    }

    pub fn history_text(
        &mut self,
        id: SessionId,
        range: Option<crate::TextRange>,
        logical: bool,
    ) -> io::Result<Vec<String>> {
        match self.call(&Request::History { id, range, logical })? {
            Response::Lines(lines) => Ok(lines),
            other => Err(unexpected(other)),
        }
    }

    pub fn clear_history(&mut self, id: SessionId) -> io::Result<()> {
        self.ack(&Request::ClearHistory { id })
    }

    /// Ends the shell (SIGHUP, then SIGKILL after a grace period) and forgets the session.
    pub fn close(&mut self, id: SessionId) -> io::Result<()> {
        self.ack(&Request::Close { id })
    }

    /// Sends a graceful POSIX signal (`SIGTERM`/`SIGHUP`/`SIGINT`) without forced SIGKILL.
    pub fn signal(&mut self, id: SessionId, signal: crate::SessionSignal) -> io::Result<()> {
        self.ack(&Request::Signal { id, signal })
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

    /// Configures this daemon's built-in jump/relay server listener (persisted in `relay.json`).
    pub fn set_relay_server(
        &mut self,
        enable: bool,
        listen: Option<String>,
        token: Option<String>,
    ) -> io::Result<crate::RelayStatus> {
        match self.call(&Request::RelayServer {
            enable,
            listen,
            token,
        })? {
            Response::RelayStatus(status) => Ok(status),
            other => Err(unexpected(other)),
        }
    }

    /// Registers or removes an outbound mirror agent hosted inside this daemon.
    pub fn set_relay_agent(
        &mut self,
        server: String,
        node: String,
        token: String,
        target: Option<String>,
        remove: bool,
    ) -> io::Result<crate::RelayStatus> {
        match self.call(&Request::RelayAgent {
            server,
            node,
            token,
            target,
            remove,
        })? {
            Response::RelayStatus(status) => Ok(status),
            other => Err(unexpected(other)),
        }
    }

    /// Queries the daemon's built-in jump/relay server and outbound agent status.
    pub fn relay_status(&mut self) -> io::Result<crate::RelayStatus> {
        match self.call(&Request::RelayStatus)? {
            Response::RelayStatus(status) => Ok(status),
            other => Err(unexpected(other)),
        }
    }

    /// Updates this daemon's persisted mesh security policy (`allow_exec`, `allow_send`).
    pub fn set_relay_policy(
        &mut self,
        allow_exec: Option<bool>,
        allow_send: Option<bool>,
    ) -> io::Result<crate::RelayStatus> {
        match self.call(&Request::RelayPolicy {
            allow_exec,
            allow_send,
        })? {
            Response::RelayStatus(status) => Ok(status),
            other => Err(unexpected(other)),
        }
    }

    /// Lists online daemon peers reachable through connected relay hubs or this daemon's local hub.
    pub fn mesh_peers(&mut self) -> io::Result<Vec<crate::MeshPeer>> {
        match self.call(&Request::MeshPeers)? {
            Response::MeshPeers(peers) => Ok(peers),
            other => Err(unexpected(other)),
        }
    }

    /// Executes a command directly on a remote peer's `retty-daemon` via relay hub (no SSH).
    pub fn mesh_exec(
        &mut self,
        node: String,
        command: String,
        args: Vec<String>,
        cwd: Option<std::path::PathBuf>,
        timeout_secs: Option<u64>,
    ) -> io::Result<crate::MeshExecResult> {
        let clamped = crate::mesh::clamp_timeout_secs(timeout_secs);
        let _ = self
            .stream
            .set_read_timeout(Some(Duration::from_secs(clamped.saturating_add(30))));
        let res = self.call(&Request::MeshExec {
            node,
            command,
            args,
            cwd,
            timeout_secs: Some(clamped),
        });
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(15)));
        match res? {
            Response::MeshExec(out) => Ok(out),
            other => Err(unexpected(other)),
        }
    }

    /// Streams an already-open regular file directly to a peer daemon via relay hub (no SSH).
    pub fn mesh_send_file(
        path: &Path,
        node: String,
        name: String,
        file: &mut std::fs::File,
    ) -> io::Result<crate::MeshSendResult> {
        use std::io::{Read, Seek};
        crate::Transfer::check_name(&name)?;
        let bytes = crate::Transfer::input_size(file)?;
        file.rewind()?;
        let mut client = Self::connect(path)?;
        client
            .stream
            .set_read_timeout(Some(Duration::from_secs(60)))?;
        client
            .stream
            .set_write_timeout(Some(Duration::from_secs(60)))?;
        client.ack(&Request::MeshSend { node, name, bytes })?;
        if io::copy(&mut file.take(bytes), &mut client.stream)? != bytes {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source changed while sending",
            ));
        }
        match check(read_message(&mut client.stream, RESPONSE_LIMIT)?)? {
            Response::MeshSent(result) => Ok(result),
            other => Err(unexpected(other)),
        }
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
        let interval_ms =
            (options != AttachOptions::default()).then(|| interval_ms(options.min_interval));
        Self::subscribe(path, id, Request::Attach { id, interval_ms }, false)
    }

    /// Protocol 7 paced read-only stream. Consuming a viewport returns one
    /// unit of credit. No resize or input is implicit in following a session.
    pub fn observe(path: &Path, id: SessionId) -> io::Result<Attachment> {
        Self::subscribe(path, id, Request::Observe { id, delta: false }, true)
    }

    /// Protocol 18 paced read-only stream emitting row-level incremental VT diffs
    /// and eliding repeated OSC 52 clipboard payloads on incremental frames.
    pub fn observe_delta(path: &Path, id: SessionId) -> io::Result<Attachment> {
        Self::subscribe(path, id, Request::Observe { id, delta: true }, true)
    }

    fn subscribe(
        path: &Path,
        id: SessionId,
        request: Request,
        paced: bool,
    ) -> io::Result<Attachment> {
        let mut stream = Self::connect(path)?.stream;
        write_message(&mut stream, &request, REQUEST_LIMIT)?;
        let first = read_frame(&mut stream, id)?;
        // An idle terminal can legitimately produce no frames for hours.
        stream.set_read_timeout(None)?;
        Ok(Attachment {
            id,
            stream,
            pictures: Vec::new(),
            pending: Some(first),
            paced,
            writes: Default::default(),
        })
    }
}

fn read_frame(stream: &mut UnixStream, id: SessionId) -> io::Result<Frame> {
    checked_frame(check(read_message(stream, RESPONSE_LIMIT)?)?, id)
}

fn checked_frame(response: Response, id: SessionId) -> io::Result<Frame> {
    match response {
        Response::Frame(frame) => {
            frame.session.size.validate()?;
            if frame.session.id != id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "wrong session in frame",
                ));
            }
            if frame.history_rows > 4000 || frame.offset > frame.history_rows {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid history offset",
                ));
            }
            Ok(*frame)
        }
        other => Err(unexpected(other)),
    }
}

/// A frame subscription. Dropping it only ends the subscription, never the session.
#[derive(Debug)]
pub struct Attachment {
    id: SessionId,
    stream: UnixStream,
    pictures: Vec<crate::graphics::Picture>,
    pending: Option<Frame>,
    paced: bool,
    writes: Arc<Mutex<()>>,
}

impl Attachment {
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Blocks for the next frame. The first is a full snapshot; later ones are the latest screen
    /// after a change. After the final `Status::Exited` frame, or a `Close`, this returns
    /// `UnexpectedEof`.
    pub fn recv(&mut self) -> io::Result<Frame> {
        let mut frame = match self.pending.take() {
            Some(frame) => frame,
            None => read_frame(&mut self.stream, self.id)?,
        };
        crate::graphics::hydrate(&mut frame.pictures, &self.pictures)?;
        self.pictures.clone_from(&frame.pictures);
        if self.paced && frame.session.status == crate::Status::Running {
            let _guard = self.writes.lock().unwrap();
            // The last frame can already be in flight after the peer closed.
            let _ = write_message(&mut self.stream, &Request::Credit, REQUEST_LIMIT);
        }
        Ok(frame)
    }

    /// Unblocks a pending or future `recv` on this attachment.
    pub fn shutdown(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Both)
    }

    /// A handle another thread can use to unblock `recv` while this attachment is borrowed.
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle> {
        Ok(ShutdownHandle(
            self.stream.try_clone()?,
            self.writes.clone(),
        ))
    }

    /// Changes the minimum frame interval (clamped by the daemon to 16 ms ..= 5 s) without
    /// re-attaching. Daemons older than protocol 2 end the stream instead.
    pub fn set_interval(&mut self, interval: Duration) -> io::Result<()> {
        let _guard = self.writes.lock().unwrap();
        send_interval(&self.stream, interval)
    }
}

/// Controls an [`Attachment`] from another thread, e.g. while `recv` blocks.
#[derive(Debug)]
pub struct ShutdownHandle(UnixStream, Arc<Mutex<()>>);

impl ShutdownHandle {
    pub fn shutdown(&self) -> io::Result<()> {
        self.0.shutdown(Shutdown::Both)
    }

    /// Same as [`Attachment::set_interval`].
    pub fn set_interval(&self, interval: Duration) -> io::Result<()> {
        let _guard = self.1.lock().unwrap();
        send_interval(&self.0, interval)
    }
}

/// A connection used only for receiving outbox changes, including the initial snapshot.
pub struct FileSubscription(UnixStream);

/// A connection used only for receiving Scratchpad note updates, including the initial snapshot.
pub struct NoteSubscription(UnixStream);

/// A connection used only for receiving registered Agent profile updates, including the initial snapshot.
pub struct AgentSubscription(UnixStream);

fn agent_list(response: Response) -> io::Result<Vec<crate::AgentProfile>> {
    let Response::Agents(items) = response else {
        return Err(unexpected(response));
    };
    if items.len() > crate::agents::MAX_REGISTERED_AGENTS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many registered agents",
        ));
    }
    items
        .into_iter()
        .map(crate::AgentProfile::sanitize_and_validate)
        .collect()
}

impl AgentSubscription {
    pub fn recv(&mut self) -> io::Result<Vec<crate::AgentProfile>> {
        agent_list(check(read_message(&mut self.0, RESPONSE_LIMIT)?)?)
    }
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle> {
        Ok(ShutdownHandle(self.0.try_clone()?, Default::default()))
    }
}

fn note_list(response: Response) -> io::Result<Vec<crate::Note>> {
    let Response::Notes(items) = response else {
        return Err(unexpected(response));
    };
    if items.len() > crate::notes::MAX_STORED_NOTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many stored notes",
        ));
    }
    for item in &items {
        item.validate()?;
    }
    Ok(items)
}

impl NoteSubscription {
    pub fn recv(&mut self) -> io::Result<Vec<crate::Note>> {
        note_list(check(read_message(&mut self.0, RESPONSE_LIMIT)?)?)
    }
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle> {
        Ok(ShutdownHandle(self.0.try_clone()?, Default::default()))
    }
}

fn files(response: Response) -> io::Result<Vec<crate::Transfer>> {
    let Response::Files(items) = response else {
        return Err(unexpected(response));
    };
    if items.len() > crate::transfer::MAX_ENTRIES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "too many queued files",
        ));
    }
    for item in &items {
        item.validate()?;
    }
    Ok(items)
}

impl FileSubscription {
    pub fn recv(&mut self) -> io::Result<Vec<crate::Transfer>> {
        files(check(read_message(&mut self.0, RESPONSE_LIMIT)?)?)
    }
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle> {
        Ok(ShutdownHandle(self.0.try_clone()?, Default::default()))
    }
}

impl Client {
    pub fn subscribe_files(path: &Path) -> io::Result<FileSubscription> {
        let mut client = Self::connect(path)?;
        write_message(
            &mut client.stream,
            &Request::Outbox { watch: true },
            REQUEST_LIMIT,
        )?;
        client.stream.set_read_timeout(None)?;
        Ok(FileSubscription(client.stream))
    }

    pub fn outbox(&mut self) -> io::Result<Vec<crate::Transfer>> {
        files(self.call(&Request::Outbox { watch: false })?)
    }

    /// Submit an already-open regular file. Only the basename crosses the wire.
    pub fn send_file(
        path: &Path,
        name: String,
        file: &mut std::fs::File,
    ) -> io::Result<crate::Transfer> {
        use std::io::{Read, Seek};
        crate::Transfer::check_name(&name)?;
        let bytes = crate::Transfer::input_size(file)?;
        file.rewind()?;
        let mut client = Self::connect(path)?;
        client
            .stream
            .set_read_timeout(Some(Duration::from_secs(60)))?;
        client
            .stream
            .set_write_timeout(Some(Duration::from_secs(60)))?;
        client.ack(&Request::Offer { name, bytes })?;
        if io::copy(&mut file.take(bytes), &mut client.stream)? != bytes {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source changed while sending",
            ));
        }
        match check(read_message(&mut client.stream, RESPONSE_LIMIT)?)? {
            Response::Queued(item) => {
                item.validate()?;
                Ok(item)
            }
            other => Err(unexpected(other)),
        }
    }

    /// Stream a bounded suffix to a caller-supplied sink. An interrupted
    /// receiver can reconnect with the length it wrote so far.
    pub fn fetch_file(
        path: &Path,
        expected: &crate::Transfer,
        offset: u64,
        write: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        Self::connect(path)?.download(expected, offset, write)
    }

    /// Allows a view to interrupt a stalled download, independent of the
    /// terminal or outbox subscription on the same machine.
    pub fn shutdown_handle(&self) -> io::Result<ShutdownHandle> {
        Ok(ShutdownHandle(self.stream.try_clone()?, Default::default()))
    }

    /// A transfer consumes this connection. Other requests remain independent.
    pub fn download(
        mut self,
        expected: &crate::Transfer,
        offset: u64,
        write: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        expected.validate()?;
        if offset > expected.bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resume offset exceeds file length",
            ));
        }
        let remaining = expected.bytes - offset;
        let paced = remaining > crate::flow_control::INITIAL && self.hello()?.protocol >= 5;
        let started = std::time::Instant::now();
        let reply = self.call(&Request::Fetch {
            id: expected.id,
            offset,
            paced,
        })?;
        let rtt = paced.then(|| started.elapsed());
        if !matches!(reply, Response::Queued(ref item) if item == expected) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "queued file identity changed",
            ));
        }
        crate::flow_control::receive(&mut self.stream, remaining, rtt, write)
    }

    pub fn received(&mut self, item: &crate::Transfer) -> io::Result<()> {
        self.ack(&Request::Received {
            id: item.id,
            sha256: item.sha256.clone(),
        })
    }

    pub fn subscribe_notes(path: &Path) -> io::Result<NoteSubscription> {
        let mut client = Self::connect(path)?;
        write_message(
            &mut client.stream,
            &Request::Notes { watch: true },
            REQUEST_LIMIT,
        )?;
        client.stream.set_read_timeout(None)?;
        Ok(NoteSubscription(client.stream))
    }

    pub fn notes(&mut self) -> io::Result<Vec<crate::Note>> {
        note_list(self.call(&Request::Notes { watch: false })?)
    }

    pub fn conversation_history(
        &mut self,
        session_id: SessionId,
        binding_id: SessionId,
        after: Option<crate::NoteId>,
    ) -> io::Result<Vec<crate::Note>> {
        note_list(self.call(&Request::ConversationHistory {
            session_id,
            binding_id,
            after,
        })?)
    }

    pub fn delete_note(&mut self, id: crate::NoteId) -> io::Result<()> {
        self.ack(&Request::DeleteNote { id })
    }

    pub fn clear_notes(&mut self) -> io::Result<()> {
        self.ack(&Request::ClearNotes)
    }

    pub fn prefs(&mut self) -> io::Result<String> {
        match self.call(&Request::GetPrefs)? {
            Response::Prefs(text) => Ok(text),
            other => Err(unexpected(other)),
        }
    }

    pub fn set_prefs(&mut self, text: &str) -> io::Result<String> {
        if text.len() > crate::agents::MAX_PREFS_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reply preferences exceed 32 KiB limit",
            ));
        }
        match self.call(&Request::SetPrefs {
            text: text.to_owned(),
        })? {
            Response::Prefs(saved) => Ok(saved),
            other => Err(unexpected(other)),
        }
    }

    pub fn register_agent(
        &mut self,
        profile: crate::AgentProfile,
    ) -> io::Result<crate::AgentProfile> {
        self.register_session_agent(profile, false)
    }

    pub(crate) fn register_session_agent(
        &mut self,
        profile: crate::AgentProfile,
        ensure: bool,
    ) -> io::Result<crate::AgentProfile> {
        match self.call(&Request::RegisterAgent {
            profile: Box::new(profile),
            ensure,
        })? {
            Response::Agent(saved) => saved.sanitize_and_validate(),
            other => Err(unexpected(other)),
        }
    }

    pub fn agents(&mut self) -> io::Result<Vec<crate::AgentProfile>> {
        agent_list(self.call(&Request::Agents { watch: false })?)
    }

    pub fn subscribe_agents(path: &Path) -> io::Result<AgentSubscription> {
        let mut client = Self::connect(path)?;
        write_message(
            &mut client.stream,
            &Request::Agents { watch: true },
            REQUEST_LIMIT,
        )?;
        client.stream.set_read_timeout(None)?;
        Ok(AgentSubscription(client.stream))
    }

    pub fn unregister_agent(&mut self, id: &str, session_id: SessionId) -> io::Result<()> {
        self.unregister_binding(id, session_id, None)
    }

    pub fn unregister_binding(
        &mut self,
        id: &str,
        session_id: SessionId,
        binding_id: Option<SessionId>,
    ) -> io::Result<()> {
        if binding_id.is_some() && !self.hello()?.supports_conversations() {
            return Err(io::Error::other(
                "daemon does not support conversation bindings",
            ));
        }
        self.ack(&Request::UnregisterAgent {
            binding_id,
            id: id.to_owned(),
            session_id,
        })
    }

    pub fn delete_agent(&mut self, id: &str) -> io::Result<()> {
        self.ack(&Request::DeleteAgent { id: id.to_owned() })
    }

    /// Submits a Markdown note and streams any already-open bundled images.
    pub fn post_note(
        path: &Path,
        title: String,
        session_id: Option<SessionId>,
        body: &str,
        images: &mut [(crate::NoteImageOffer, std::fs::File)],
    ) -> io::Result<crate::Note> {
        Self::post_note_with_prompt(path, title, session_id, None, body, images)
    }

    /// Submits a Markdown note paired with the triggering user prompt (for timeline pairing).
    pub fn post_note_with_prompt(
        path: &Path,
        title: String,
        session_id: Option<SessionId>,
        prompt: Option<String>,
        body: &str,
        images: &mut [(crate::NoteImageOffer, std::fs::File)],
    ) -> io::Result<crate::Note> {
        Self::post_bound_note(path, title, session_id, None, prompt, body, images)
    }

    pub fn post_bound_note(
        path: &Path,
        title: String,
        session_id: Option<SessionId>,
        binding_id: Option<SessionId>,
        prompt: Option<String>,
        body: &str,
        images: &mut [(crate::NoteImageOffer, std::fs::File)],
    ) -> io::Result<crate::Note> {
        use std::io::{Read, Seek, Write};
        if body.len() > crate::MAX_NOTE_BODY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "note body exceeds 256 KiB limit",
            ));
        }
        if prompt
            .as_deref()
            .is_some_and(|p| p.len() > crate::notes::MAX_NOTE_PROMPT_BYTES)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "note prompt exceeds 16 KiB limit",
            ));
        }
        if images.len() > crate::MAX_NOTE_IMAGES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many note images (max 16)",
            ));
        }
        let mut total = 0u64;
        let mut offers = Vec::with_capacity(images.len());
        for (offer, file) in images.iter_mut() {
            offer.validate()?;
            file.rewind()?;
            total = total.saturating_add(offer.bytes);
            offers.push(offer.clone());
        }
        if total > crate::MAX_NOTE_TOTAL_IMAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "total note images exceed 32 MiB limit",
            ));
        }
        let mut client = Self::connect(path)?;
        client
            .stream
            .set_read_timeout(Some(Duration::from_secs(60)))?;
        client
            .stream
            .set_write_timeout(Some(Duration::from_secs(60)))?;
        if binding_id.is_some() && !client.hello()?.supports_conversations() {
            return Err(io::Error::other(
                "daemon does not support conversation bindings",
            ));
        }
        client.ack(&Request::PostNote {
            binding_id,
            title,
            session_id,
            prompt,
            body_bytes: body.len() as u64,
            images: offers,
        })?;
        client.stream.write_all(body.as_bytes())?;
        for (offer, file) in images.iter_mut() {
            if io::copy(&mut file.take(offer.bytes), &mut client.stream)? != offer.bytes {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "note image changed while sending",
                ));
            }
        }
        client.stream.flush()?;
        match check(read_message(&mut client.stream, RESPONSE_LIMIT)?)? {
            Response::Note(note) => {
                note.validate()?;
                Ok(note)
            }
            other => Err(unexpected(other)),
        }
    }

    /// Fetches one bundled note image and verifies exact length and SHA-256.
    pub fn fetch_note_image(
        path: &Path,
        note_id: crate::NoteId,
        sha256: &str,
        expected_bytes: u64,
    ) -> io::Result<Vec<u8>> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        crate::notes::check_sha256(sha256)?;
        if expected_bytes == 0 || expected_bytes > crate::MAX_NOTE_IMAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid expected note image size",
            ));
        }
        let mut client = Self::connect(path)?;
        client
            .stream
            .set_read_timeout(Some(Duration::from_secs(60)))?;
        client
            .stream
            .set_write_timeout(Some(Duration::from_secs(30)))?;
        client.ack(&Request::FetchNoteImage {
            note_id,
            sha256: sha256.to_owned(),
        })?;
        let mut bytes = vec![0u8; expected_bytes as usize];
        client.stream.read_exact(&mut bytes)?;
        let digest = Sha256::digest(&bytes);
        let mut actual = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut actual, "{b:02x}");
        }
        if actual != sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "note image digest mismatch",
            ));
        }
        Ok(bytes)
    }
}

/// One ordered control stream, up to four requests awaiting ACK. The writer
/// runs off the window thread and the reader never replays failed input.
pub struct Pipeline {
    stream: UnixStream,
    pending: mpsc::SyncSender<Option<Instant>>,
    reader: std::thread::JoinHandle<io::Result<()>>,
    binary_input: bool,
}

impl Client {
    pub fn pipeline(self, abort: Option<ShutdownHandle>) -> io::Result<Pipeline> {
        self.pipeline_with_options(false, abort, |_| {})
    }

    /// Sample the delay from submitting an input chunk to its ordered ACK.
    /// Includes time queued behind earlier commands. Runs on the ACK reader,
    /// so the callback must not block or call back into the same pipeline.
    pub fn pipeline_with_input_ack(
        self,
        abort: Option<ShutdownHandle>,
        on_ack: impl FnMut(Duration) + Send + 'static,
    ) -> io::Result<Pipeline> {
        self.pipeline_with_options(false, abort, on_ack)
    }

    /// Like [`Self::pipeline_with_input_ack`], optionally framing `input()` as
    /// raw Protocol 18 binary packets (`0x82`) without JSON byte-array encoding.
    pub fn pipeline_with_options(
        self,
        binary_input: bool,
        abort: Option<ShutdownHandle>,
        mut on_ack: impl FnMut(Duration) + Send + 'static,
    ) -> io::Result<Pipeline> {
        let mut rx = self.stream.try_clone()?;
        let (pending, tasks) = mpsc::sync_channel::<Option<Instant>>(3);
        let reader = std::thread::Builder::new()
            .name("retty-control-acks".into())
            .spawn(move || {
                for submitted in tasks {
                    let ack = read_message(&mut rx, RESPONSE_LIMIT).and_then(check);
                    if !matches!(ack, Ok(Response::Ack)) {
                        let _ = rx.shutdown(Shutdown::Both);
                        if let Some(handle) = abort {
                            let _ = handle.shutdown();
                        }
                        return Err(match ack {
                            Ok(other) => unexpected(other),
                            Err(error) => error,
                        });
                    }
                    if let Some(started) = submitted {
                        on_ack(started.elapsed());
                    }
                }
                Ok(())
            })?;
        Ok(Pipeline {
            stream: self.stream,
            pending,
            reader,
            binary_input,
        })
    }
}

impl Pipeline {
    fn submit(&mut self, request: Request) -> io::Result<()> {
        self.pending
            .send(matches!(&request, Request::Input { .. }).then(Instant::now))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        if let Err(error) = write_message(&mut self.stream, &request, REQUEST_LIMIT) {
            let _ = self.stream.shutdown(Shutdown::Both);
            return Err(error);
        }
        Ok(())
    }
    pub fn input(&mut self, id: SessionId, bytes: &[u8]) -> io::Result<()> {
        if !self.binary_input {
            return bytes.chunks(INPUT_LIMIT).try_for_each(|chunk| {
                self.submit(Request::Input {
                    id,
                    bytes: chunk.to_vec(),
                })
            });
        }
        use std::io::Write;
        bytes.chunks(INPUT_LIMIT).try_for_each(|chunk| {
            self.pending
                .send(Some(Instant::now()))
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            let frame = encode_binary_input(id, chunk)?;
            if let Err(error) = self.stream.write_all(&frame) {
                let _ = self.stream.shutdown(Shutdown::Both);
                return Err(error);
            }
            Ok(())
        })
    }
    pub fn resize(&mut self, id: SessionId, size: Size) -> io::Result<()> {
        self.submit(Request::Resize { id, size })
    }
    pub fn close(&mut self, id: SessionId) -> io::Result<()> {
        self.submit(Request::Close { id })
    }
    pub fn clear_history(&mut self, id: SessionId) -> io::Result<()> {
        self.submit(Request::ClearHistory { id })
    }
    pub fn set_palette(&mut self, id: SessionId, colors: crate::queries::Colors) -> io::Result<()> {
        self.submit(Request::Palette { id, colors })
    }
    pub fn finish(self) -> io::Result<()> {
        drop(self.pending);
        self.reader
            .join()
            .map_err(|_| io::Error::other("control reader failed"))?
    }
}
