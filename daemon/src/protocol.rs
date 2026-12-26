//! Wire format: one version byte, a 4-byte big-endian length, then a UTF-8 JSON body.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};
use std::path::PathBuf;

pub type SessionId = uuid::Uuid;
/// Inclusive (line, column) pairs. Line zero is the oldest retained row.
pub type TextRange = ((usize, u16), (usize, u16));
/// Framing version byte. Message-level compatibility is tracked by [`PROTOCOL_VERSION`].
const VERSION: u8 = 1;
/// Binary framing version byte for raw PTY input: `[0x82, len_be_u32, id(16), raw_bytes...]`.
pub(crate) const BINARY_INPUT_FRAME: u8 = 0x82;

/// Bump on every change to the request/response messages. Daemons that predate `hello` count as 1.
macro_rules! protocol_version {
    () => {
        18
    };
}

/// Message protocol version reported by `hello`. A GUI should restart a daemon that differs.
pub const PROTOCOL_VERSION: u32 = protocol_version!();

/// Version, wire protocol and source fingerprint. The fingerprint distinguishes
/// same-version builds and is identical for every target built from these sources.
pub fn build_id() -> &'static str {
    concat!(
        env!("CARGO_PKG_VERSION"),
        "+protocol.",
        protocol_version!(),
        "+",
        env!("RETTY_BUILD_FINGERPRINT")
    )
}

/// Compact human-readable form of [`build_id`] (e.g. `1.0.0 · p12 · 8f3c2a1b`).
pub fn short_build_id(build: &str) -> String {
    let mut parts = build.split('+');
    let version = parts.next().unwrap_or(build);
    let mut proto = None;
    let mut hash = None;
    for part in parts {
        if let Some(p) = part.strip_prefix("protocol.") {
            proto = Some(p);
        } else if !part.is_empty() {
            hash = Some(&part[..part.len().min(8)]);
        }
    }
    match (proto, hash) {
        (Some(p), Some(h)) => format!("{version} · p{p} · {h}"),
        (Some(p), None) => format!("{version} · p{p}"),
        (None, Some(h)) => format!("{version} · {h}"),
        (None, None) => version.to_owned(),
    }
}

/// Answer to `hello`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonInfo {
    pub protocol: u32,
    pub build: String,
    pub pid: u32,
    /// Sessions in the table, including exited ones that were not closed yet.
    pub sessions: usize,
}

impl DaemonInfo {
    /// Protocol 7 separated the public service from the PTY holder.
    pub fn supports_retire(&self) -> bool {
        (7..=PROTOCOL_VERSION).contains(&self.protocol)
    }

    /// Protocol 4 can still serve an active shell and unpaced file requests.
    pub fn compatible(&self) -> bool {
        (4..=PROTOCOL_VERSION).contains(&self.protocol)
    }

    /// Protocol 13 adds Scratchpad notes and bundled image delivery.
    pub fn supports_notes(&self) -> bool {
        (13..=PROTOCOL_VERSION).contains(&self.protocol)
    }

    /// Protocol 14 adds live Reply Preferences (`PREFS.md`) and Agent Self-Registration.
    pub fn supports_agents(&self) -> bool {
        (14..=PROTOCOL_VERSION).contains(&self.protocol)
    }

    /// Protocol 16 adds portable conversation identities and fenced hook writes.
    pub fn supports_conversations(&self) -> bool {
        (16..=PROTOCOL_VERSION).contains(&self.protocol)
    }

    /// Protocol 17 adds graceful session signals (`SIGTERM`/`SIGHUP`/`SIGINT`) and Agent runtime env capture.
    pub fn supports_freeze(&self) -> bool {
        (17..=PROTOCOL_VERSION).contains(&self.protocol)
    }

    /// Protocol 15 binds each registration and revocation to one live PTY.
    pub fn supports_session_agents(&self) -> bool {
        (15..=PROTOCOL_VERSION).contains(&self.protocol)
    }
}

/// Bounds for an attachment's minimum time between frames.
pub(crate) const MIN_FRAME_INTERVAL_MS: u64 = 16;
pub(crate) const MAX_FRAME_INTERVAL_MS: u64 = 5000;
/// Largest `Input` payload in one request. [`crate::Client::input`] splits longer input.
pub(crate) const INPUT_LIMIT: usize = 64 * 1024;
/// JSON encodes each input byte as up to 4 characters, so a full input chunk still fits.
pub(crate) const REQUEST_LIMIT: usize = 300 * 1024;
pub(crate) const RESPONSE_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

impl Size {
    pub(crate) fn validate(self) -> io::Result<Self> {
        if !(2..=200).contains(&self.rows) || !(10..=400).contains(&self.cols) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "size outside 2..=200 rows or 10..=400 columns",
            ));
        }
        Ok(self)
    }
}

impl Default for Size {
    fn default() -> Self {
        Self {
            rows: 30,
            cols: 100,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionSignal {
    SigTerm,
    SigHup,
    SigInt,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Exited { code: u32, signal: Option<String> },
    Failed(String),
}

/// Features implemented by the process that owns one PTY. During an upgrade,
/// holders of different versions can serve sessions through the same daemon.
/// Missing fields are deliberately conservative: an old holder must not gain
/// features merely because the public daemon is new.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SessionCapabilities {
    pub hyperlinks: bool,
    pub logical_history: bool,
    pub graphics: bool,
    pub palette: bool,
}

impl SessionCapabilities {
    /// Features emitted by this version of the PTY holder.
    pub const CURRENT: Self = Self {
        hyperlinks: true,
        logical_history: true,
        graphics: true,
        palette: true,
    };
}

/// Network sharing policy requested when a PTY session was spawned.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RequestedNetMode {
    #[default]
    Off,
    EnvOnly,
    Auto,
    Tun,
}

/// Actual network driver applied when a PTY session was spawned.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActualNetDriver {
    None,
    Env,
    Ebpf,
    #[default]
    Unknown,
}

/// Health classification of a session's network sharing binding.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionNetHealth {
    NotShared,
    Working,
    Degraded,
    StaleUpstream,
    #[default]
    Unknown,
}

/// Address-family capability actively handled for a session's shared network.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionNetCapability {
    #[default]
    None,
    Ipv4Only,
    DualStack,
}

/// Authoritative per-session network sharing metadata recorded at PTY spawn time.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SessionNetworkInfo {
    pub requested: RequestedNetMode,
    pub actual_driver: ActualNetDriver,
    pub health: SessionNetHealth,
    pub capability: SessionNetCapability,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_port: Option<u16>,
    #[serde(default)]
    pub upstream_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: SessionId,
    pub pid: u32,
    pub shell: PathBuf,
    /// Arguments passed to `shell`.
    pub args: Vec<String>,
    /// Starting directory, not a prediction of the shell's current directory.
    pub initial_cwd: PathBuf,
    pub size: Size,
    pub status: Status,
    /// Bumped on every output batch, resize and status change.
    pub revision: u64,
    /// Last OSC 7 directory if the shell reported one, otherwise the shell process's working
    /// directory as of the last `list`, `snapshot` or attach. `None` if unknown.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Actual holder-side features, not capabilities inferred from the public daemon version.
    #[serde(default)]
    pub capabilities: SessionCapabilities,
    /// Real network sharing driver and upstream binding recorded when this session started.
    /// `None` when served by an older daemon/holder (desktop treats as `Unknown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<SessionNetworkInfo>,
}

/// A self-contained viewport. Replacing an older frame never requires replaying shell input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Frame {
    pub session: SessionInfo,
    /// Scrollback rows above the live screen that this viewport is shifted by.
    pub offset: usize,
    pub history_rows: usize,
    pub alternate_screen: bool,
    /// Last OSC 0/2 window title.
    pub title: String,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    /// VT escape sequences that reproduce the viewport in a fresh parser of `session.size`.
    /// When `incremental` is `true`, sequences update the client's existing live screen in place.
    pub vt: String,
    /// True when `vt` is a row-level incremental diff from the previous frame on this stream.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incremental: bool,
    /// OSC 8 destinations omitted by formatted VT text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<crate::hyperlinks::Hyperlink>,
    /// Images intersecting the viewport. The stream reader resolves cached pixels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<crate::graphics::Picture>,
    /// Last directory reported with OSC 7 (`ESC ] 7 ; file://host/path BEL`), percent-decoded.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Most recent OSC 52 clipboard write as `(sequence, text)`. The sequence starts at 1 and
    /// increases per write, so a viewer copies each request once.
    #[serde(default)]
    pub clipboard: Option<(u64, String)>,
    /// Number of bells (BEL outside escape sequences) since the session started.
    #[serde(default)]
    pub bell: u64,
    /// The highest-priority OSC 7501 signal, if the foreground program sent one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<crate::program::Signal>,
    /// Recent OSC 133 command boundaries. Command text is deliberately not retained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<crate::shell::State>,
}

impl Frame {
    pub fn screen(&self) -> io::Result<retty_vt::Screen> {
        let size = self.session.size.validate()?;
        let (rows, cols) = (size.rows.try_into().unwrap(), size.cols.try_into().unwrap());
        let mut parser = retty_vt::Parser::new(rows, cols, 0);
        if self.alternate_screen {
            parser.process(b"\x1b[?1049h");
        }
        parser.process(self.vt.as_bytes());
        Ok(parser.into_screen())
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    /// Version handshake; answered with `Hello`.
    Hello,
    /// Ends all sessions and stops the daemon. Refused with `busy` while sessions run, unless forced.
    Shutdown {
        #[serde(default)]
        force: bool,
    },
    /// Upgrade the public core, leaving the private PTY holder running.
    Retire,
    Inspect {
        id: SessionId,
    },
    /// Only two full frames may be outstanding. The stream only accepts
    /// credit and interval updates, never keyboard input or size changes.
    Observe {
        id: SessionId,
        /// When true (protocol 18+), the stream emits row-level incremental VT diffs
        /// and elides repeated OSC 52 clipboard payloads on incremental frames.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        delta: bool,
    },
    Credit,
    List,
    /// Only metadata uses JSON. A successful offer or fetch reserves this
    /// socket for exactly the declared number of binary bytes.
    Offer {
        name: String,
        bytes: u64,
    },
    Fetch {
        id: crate::TransferId,
        offset: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        paced: bool,
    },
    Outbox {
        watch: bool,
    },
    Received {
        id: crate::TransferId,
        sha256: String,
    },
    Palette {
        id: SessionId,
        colors: crate::queries::Colors,
    },
    Create {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colors: Option<crate::queries::Colors>,
        cwd: Option<PathBuf>,
        size: Size,
        shell: Option<PathBuf>,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: Vec<(String, String)>,
    },
    /// Turns the connection into a frame stream: `Frame` responses until the session ends.
    Attach {
        id: SessionId,
        /// Minimum milliseconds between frames, clamped to 16..=5000. Omitted means 16.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interval_ms: Option<u64>,
    },
    /// Only valid on an attach connection, after `Attach`: changes the frame interval.
    Interval {
        ms: u64,
    },
    Input {
        id: SessionId,
        bytes: Vec<u8>,
    },
    Resize {
        id: SessionId,
        size: Size,
    },
    /// A single plain-text pass for search and copy, avoiding one round trip per viewport.
    History {
        id: SessionId,
        range: Option<TextRange>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        logical: bool,
    },
    ClearHistory {
        id: SessionId,
    },
    Snapshot {
        id: SessionId,
        offset: usize,
    },
    Close {
        id: SessionId,
    },
    /// Delivers a graceful POSIX signal (`SIGTERM`/`SIGHUP`/`SIGINT`) to a session without forced SIGKILL.
    Signal {
        id: SessionId,
        signal: SessionSignal,
    },
    /// Configures this daemon's built-in jump/relay server listener.
    RelayServer {
        enable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        listen: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    /// Registers or removes a persisted outbound mirror agent on this daemon.
    RelayAgent {
        server: String,
        node: String,
        #[serde(default)]
        token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        remove: bool,
    },
    /// Queries built-in relay server & outbound agent status on this daemon.
    RelayStatus,
    /// Updates this daemon's persisted mesh security policy (`allow_exec`, `allow_send`).
    RelayPolicy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_exec: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allow_send: Option<bool>,
    },
    /// Discovers online daemon peers across connected relay hubs and any local hub server.
    MeshPeers,
    /// Executes a command on a remote daemon via relay hub (`ROLE_DAEMON`), bypassing SSH.
    MeshExec {
        node: String,
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
    },
    /// Streams a file directly to a remote daemon via relay hub (`ROLE_DAEMON`).
    /// After `Response::Ack`, the caller streams exact `bytes` over this socket.
    MeshSend {
        node: String,
        name: String,
        bytes: u64,
    },
    /// Submits a Markdown Scratchpad note with optional bundled local images.
    /// After `Response::Ack`, the caller streams `body_bytes` UTF-8 Markdown
    /// followed by each image's exact raw bytes in `images` order.
    PostNote {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding_id: Option<SessionId>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        body_bytes: u64,
        #[serde(default)]
        images: Vec<crate::NoteImageOffer>,
    },
    /// Lists or live-watches stored Scratchpad notes on this daemon.
    Notes {
        watch: bool,
    },
    /// Fetch the next page outside the live window for this writer (oldest first).
    ConversationHistory {
        session_id: SessionId,
        binding_id: SessionId,
        after: Option<crate::NoteId>,
    },
    /// Streams one bundled image blob belonging to a stored note after `Response::Ack`.
    FetchNoteImage {
        note_id: crate::NoteId,
        sha256: String,
    },
    /// Removes one stored Scratchpad note from this daemon.
    DeleteNote {
        id: crate::NoteId,
    },
    /// Removes all stored Scratchpad notes from this daemon.
    ClearNotes,
    /// Persists the user's live Reply Preferences (`PREFS.md`) synced from Desktop Settings.
    SetPrefs {
        text: String,
    },
    /// Reads the daemon's currently synced Reply Preferences (`PREFS.md`).
    GetPrefs,
    /// Registers or updates an Agent's self-reported profile & verification status.
    RegisterAgent {
        profile: Box<crate::AgentProfile>,
        #[serde(default)]
        ensure: bool,
    },
    /// Lists or live-watches self-registered Agent profiles on this daemon.
    Agents {
        watch: bool,
    },
    /// Protocol 15. A distinct request prevents old daemons from deleting every sibling.
    UnregisterAgent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding_id: Option<SessionId>,
        id: String,
        session_id: SessionId,
    },
    /// Removes all registrations for an Agent ID (administrative operation).
    DeleteAgent {
        id: String,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorCode {
    NotFound,
    InvalidInput,
    InvalidData,
    BrokenPipe,
    Busy,
    PermissionDenied,
    TimedOut,
    NotConnected,
    Unsupported,
    Other,
}

impl From<io::ErrorKind> for ErrorCode {
    fn from(kind: io::ErrorKind) -> Self {
        match kind {
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::InvalidInput => Self::InvalidInput,
            io::ErrorKind::InvalidData => Self::InvalidData,
            io::ErrorKind::BrokenPipe => Self::BrokenPipe,
            io::ErrorKind::ResourceBusy => Self::Busy,
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            io::ErrorKind::TimedOut => Self::TimedOut,
            io::ErrorKind::NotConnected => Self::NotConnected,
            io::ErrorKind::Unsupported => Self::Unsupported,
            _ => Self::Other,
        }
    }
}

impl From<ErrorCode> for io::ErrorKind {
    fn from(code: ErrorCode) -> Self {
        match code {
            ErrorCode::NotFound => Self::NotFound,
            ErrorCode::InvalidInput => Self::InvalidInput,
            ErrorCode::InvalidData => Self::InvalidData,
            ErrorCode::BrokenPipe => Self::BrokenPipe,
            ErrorCode::Busy => Self::ResourceBusy,
            ErrorCode::PermissionDenied => Self::PermissionDenied,
            ErrorCode::TimedOut => Self::TimedOut,
            ErrorCode::NotConnected => Self::NotConnected,
            ErrorCode::Unsupported => Self::Unsupported,
            ErrorCode::Other => Self::Other,
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Response {
    Hello(DaemonInfo),
    Sessions(Vec<SessionInfo>),
    Busy(bool),
    Lines(Vec<String>),
    Queued(crate::Transfer),
    Files(Vec<crate::Transfer>),
    Created(SessionInfo),
    Frame(Box<Frame>),
    RelayStatus(crate::RelayStatus),
    MeshPeers(Vec<crate::MeshPeer>),
    MeshExec(crate::MeshExecResult),
    MeshSent(crate::MeshSendResult),
    Note(crate::Note),
    Notes(Vec<crate::Note>),
    Prefs(String),
    Agent(crate::AgentProfile),
    Agents(Vec<crate::AgentProfile>),
    Ack,
    Error { code: ErrorCode, message: String },
}

impl Response {
    pub(crate) fn error(error: &io::Error) -> Self {
        Self::Error {
            code: error.kind().into(),
            message: error.to_string(),
        }
    }
}

pub(crate) fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(crate) fn encode(message: &impl Serialize, limit: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![VERSION, 0, 0, 0, 0];
    serde_json::to_writer(&mut buf, message)?;
    let len = buf.len() - 5;
    if len > limit {
        return Err(invalid("oversized frame"));
    }
    buf[1..5].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(buf)
}

pub(crate) fn encode_binary_input(id: SessionId, bytes: &[u8]) -> io::Result<Vec<u8>> {
    if bytes.len() > INPUT_LIMIT {
        return Err(invalid("input chunk over 64 KiB"));
    }
    let body_len = 16 + bytes.len();
    let mut buf = Vec::with_capacity(5 + body_len);
    buf.push(BINARY_INPUT_FRAME);
    buf.extend_from_slice(&(body_len as u32).to_be_bytes());
    buf.extend_from_slice(id.as_bytes());
    buf.extend_from_slice(bytes);
    Ok(buf)
}

pub(crate) fn decode_binary_input_body(body: &[u8]) -> io::Result<(SessionId, &[u8])> {
    if body.len() < 16 || body.len() > 16 + INPUT_LIMIT {
        return Err(invalid("invalid binary input frame length"));
    }
    let id_bytes: [u8; 16] = body[..16]
        .try_into()
        .map_err(|_| invalid("invalid session id in binary input"))?;
    Ok((SessionId::from_bytes(id_bytes), &body[16..]))
}

pub(crate) fn raw_frame_length(header: [u8; 5], json_limit: usize) -> io::Result<(u8, usize)> {
    let [version, a, b, c, d] = header;
    let len = u32::from_be_bytes([a, b, c, d]) as usize;
    match version {
        VERSION => {
            if !(1..=json_limit).contains(&len) {
                return Err(invalid("invalid frame length"));
            }
            Ok((version, len))
        }
        BINARY_INPUT_FRAME => {
            if !(16..=16 + INPUT_LIMIT).contains(&len) {
                return Err(invalid("invalid binary input frame length"));
            }
            Ok((version, len))
        }
        _ => Err(invalid("unsupported IPC version")),
    }
}

pub(crate) fn length(header: [u8; 5], limit: usize) -> io::Result<usize> {
    let [version, a, b, c, d] = header;
    if version != VERSION {
        return Err(invalid("unsupported IPC version"));
    }
    let len = u32::from_be_bytes([a, b, c, d]) as usize;
    if !(1..=limit).contains(&len) {
        return Err(invalid("invalid frame length"));
    }
    Ok(len)
}

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    serde_json::from_slice(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Blocking read of one message. A closed stream yields `UnexpectedEof`.
pub(crate) fn read_message<T: DeserializeOwned>(
    reader: &mut impl Read,
    limit: usize,
) -> io::Result<T> {
    let mut header = [0; 5];
    reader.read_exact(&mut header)?;
    let mut body = vec![0; length(header, limit)?];
    reader.read_exact(&mut body)?;
    decode(&body)
}

pub(crate) fn write_message(
    writer: &mut impl Write,
    message: &impl Serialize,
    limit: usize,
) -> io::Result<()> {
    writer.write_all(&encode(message, limit)?)
}

/// Public fuzz/operator entry point decoding arbitrary wire bytes as Protocol 18 frames.
pub fn fuzz_wire_frame(data: &[u8]) {
    if data.first() == Some(&BINARY_INPUT_FRAME) && data.len() >= 5 {
        if let Ok(header) = data[..5].try_into()
            && let Ok((_, len)) = raw_frame_length(header, REQUEST_LIMIT)
            && data.len() >= 5 + len
        {
            let _ = decode_binary_input_body(&data[5..5 + len]);
        }
        return;
    }
    let mut cursor = io::Cursor::new(data);
    let _ = read_message::<Request>(&mut cursor, REQUEST_LIMIT);
    let mut cursor = io::Cursor::new(data);
    let _ = read_message::<Response>(&mut cursor, RESPONSE_LIMIT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let request = Request::Input {
            id: SessionId::new_v4(),
            bytes: b"echo hi\r".to_vec(),
        };
        let bytes = encode(&request, REQUEST_LIMIT).unwrap();
        assert_eq!(bytes[0], VERSION);
        assert_eq!(
            length(bytes[..5].try_into().unwrap(), REQUEST_LIMIT).unwrap(),
            bytes.len() - 5
        );
        let decoded: Request = read_message(&mut &bytes[..], REQUEST_LIMIT).unwrap();
        assert_eq!(decoded, request);
    }

    #[test]
    fn limits_and_versions() {
        let full = Request::Input {
            id: SessionId::nil(),
            bytes: vec![255; INPUT_LIMIT],
        };
        assert!(
            encode(&full, REQUEST_LIMIT).is_ok(),
            "a full input chunk must fit in a request"
        );
        let over = Request::Input {
            id: SessionId::nil(),
            bytes: vec![255; REQUEST_LIMIT],
        };
        assert_eq!(
            encode(&over, REQUEST_LIMIT).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let header = |v: u8, len: u32| {
            let mut h = [v, 0, 0, 0, 0];
            h[1..].copy_from_slice(&len.to_be_bytes());
            h
        };
        assert!(length(header(VERSION, 10), 10).is_ok());
        assert!(length(header(VERSION, 11), 10).is_err());
        assert!(length(header(VERSION, 0), 10).is_err());
        assert!(length(header(2, 5), 10).is_err());
        // An oversized header is rejected before the body is read.
        let mut stream = &header(VERSION, u32::MAX)[..];
        assert!(read_message::<Request>(&mut stream, REQUEST_LIMIT).is_err());
    }

    #[test]
    fn truncated_and_malformed() {
        let bytes = encode(&Request::List, REQUEST_LIMIT).unwrap();
        let err =
            read_message::<Request>(&mut &bytes[..bytes.len() - 1], REQUEST_LIMIT).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        let bad = encode(
            &serde_json::json!({"op": "resize", "id": SessionId::nil()}),
            REQUEST_LIMIT,
        )
        .unwrap();
        let err = read_message::<Request>(&mut &bad[..], REQUEST_LIMIT).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn build_id_tracks_protocol_and_source() {
        let mut parts = build_id().split('+');
        assert_eq!(parts.next(), Some(env!("CARGO_PKG_VERSION")));
        assert_eq!(
            parts.next(),
            Some(format!("protocol.{PROTOCOL_VERSION}").as_str())
        );
        let fingerprint = parts.next().unwrap();
        assert_eq!(fingerprint.len(), 64);
        assert!(fingerprint.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(parts.next(), None);
        const { assert!(PROTOCOL_VERSION >= 2) };
    }

    #[test]
    fn new_requests_stay_compatible() {
        // Default attaches look exactly like protocol 1, so older daemons still accept them.
        let attach = Request::Attach {
            id: SessionId::nil(),
            interval_ms: None,
        };
        assert_eq!(
            serde_json::to_value(&attach).unwrap(),
            serde_json::json!({"op": "attach", "id": SessionId::nil()})
        );
        let old: Request =
            serde_json::from_value(serde_json::json!({"op": "attach", "id": SessionId::nil()}))
                .unwrap();
        assert_eq!(old, attach);
        let shutdown: Request = serde_json::from_str(r#"{"op":"shutdown"}"#).unwrap();
        assert_eq!(shutdown, Request::Shutdown { force: false });
        let interval: Request = serde_json::from_str(r#"{"op":"interval","ms":500}"#).unwrap();
        assert_eq!(interval, Request::Interval { ms: 500 });
        let hello = serde_json::to_value(Response::Hello(DaemonInfo {
            protocol: 2,
            build: "b".into(),
            pid: 7,
            sessions: 1,
        }))
        .unwrap();
        assert_eq!(
            hello,
            serde_json::json!({"hello": {"protocol": 2, "build": "b", "pid": 7, "sessions": 1}})
        );
    }

    #[test]
    fn session_capabilities_default_conservatively_and_ignore_future_fields() {
        let legacy = serde_json::json!({
            "id": SessionId::nil(),
            "pid": 42,
            "shell": "/bin/sh",
            "args": [],
            "initial_cwd": "/",
            "size": {"rows": 30, "cols": 100},
            "status": "running",
            "revision": 7,
            "future_holder_field": {"anything": true}
        });
        let old: SessionInfo = serde_json::from_value(legacy).unwrap();
        assert_eq!(old.capabilities, SessionCapabilities::default());
        assert!(!old.capabilities.hyperlinks);
        assert!(!old.capabilities.logical_history);
        assert!(!old.capabilities.graphics);
        assert!(!old.capabilities.palette);
        assert!(old.network.is_none());

        let mut current = serde_json::to_value(SessionInfo {
            capabilities: SessionCapabilities::CURRENT,
            network: Some(SessionNetworkInfo {
                requested: RequestedNetMode::Auto,
                actual_driver: ActualNetDriver::Ebpf,
                health: SessionNetHealth::Working,
                capability: SessionNetCapability::DualStack,
                reason: None,
                upstream_port: Some(21000),
                upstream_generation: 3,
                cgroup_id: Some(99),
            }),
            ..old
        })
        .unwrap();
        current["capabilities"]["future_feature"] = serde_json::json!(true);
        current["network"]["future_net_field"] = serde_json::json!("ignored");
        let decoded: SessionInfo = serde_json::from_value(current).unwrap();
        assert_eq!(decoded.capabilities, SessionCapabilities::CURRENT);
        assert_eq!(
            decoded.network.as_ref().map(|n| (
                n.requested,
                n.actual_driver,
                n.health,
                n.capability,
                n.upstream_port,
                n.upstream_generation,
                n.cgroup_id
            )),
            Some((
                RequestedNetMode::Auto,
                ActualNetDriver::Ebpf,
                SessionNetHealth::Working,
                SessionNetCapability::DualStack,
                Some(21000),
                3,
                Some(99),
            ))
        );
    }

    #[test]
    fn binary_input_round_trips_and_observe_omits_false_delta() {
        let id = SessionId::new_v4();
        let payload = b"echo binary\x00\xff\r";
        let frame = encode_binary_input(id, payload).unwrap();
        assert_eq!(frame[0], BINARY_INPUT_FRAME);
        let (ver, len) = raw_frame_length(frame[..5].try_into().unwrap(), REQUEST_LIMIT).unwrap();
        assert_eq!(ver, BINARY_INPUT_FRAME);
        assert_eq!(len, frame.len() - 5);
        let (decoded_id, decoded_bytes) = decode_binary_input_body(&frame[5..]).unwrap();
        assert_eq!(decoded_id, id);
        assert_eq!(decoded_bytes, payload);

        // Oversized binary input is rejected cleanly.
        assert!(encode_binary_input(id, &vec![0u8; INPUT_LIMIT + 1]).is_err());
        assert!(decode_binary_input_body(&[0u8; 15]).is_err());

        // Non-delta Observe omits "delta" for Protocol 7..17 compatibility.
        let observe = Request::Observe { id, delta: false };
        assert_eq!(
            serde_json::to_value(&observe).unwrap(),
            serde_json::json!({"op": "observe", "id": id})
        );
        let old: Request =
            serde_json::from_value(serde_json::json!({"op": "observe", "id": id})).unwrap();
        assert_eq!(old, observe);
        let delta = Request::Observe { id, delta: true };
        assert_eq!(
            serde_json::to_value(&delta).unwrap(),
            serde_json::json!({"op": "observe", "id": id, "delta": true})
        );
    }

    #[test]
    fn error_codes_map_to_kinds() {
        let busy = Response::error(&io::Error::new(io::ErrorKind::ResourceBusy, "running"));
        let Response::Error { code, .. } = busy else {
            panic!()
        };
        assert_eq!(code, ErrorCode::Busy);
        assert_eq!(io::ErrorKind::from(code), io::ErrorKind::ResourceBusy);
        let response = Response::error(&io::Error::new(io::ErrorKind::NotFound, "session lost"));
        let Response::Error { code, .. } = response else {
            panic!()
        };
        assert_eq!(io::ErrorKind::from(code), io::ErrorKind::NotFound);
        assert_eq!(
            ErrorCode::from(io::ErrorKind::TimedOut),
            ErrorCode::TimedOut
        );
        assert_eq!(
            ErrorCode::from(io::ErrorKind::PermissionDenied),
            ErrorCode::PermissionDenied
        );
        assert_eq!(
            ErrorCode::from(io::ErrorKind::NotConnected),
            ErrorCode::NotConnected
        );
        assert_eq!(
            ErrorCode::from(io::ErrorKind::Unsupported),
            ErrorCode::Unsupported
        );
        assert_eq!(ErrorCode::from(io::ErrorKind::WouldBlock), ErrorCode::Other);
        assert_eq!(
            Size { rows: 1, cols: 80 }.validate().unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
