use std::{io, path::PathBuf};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub type SessionId = uuid::Uuid;
pub(crate) const INPUT_LIMIT: usize = 64 * 1024;
// One version byte followed by a big-endian length, then UTF-8 JSON.
const VERSION: u8 = 1;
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
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "size outside 2..=200 rows or 10..=400 columns"));
        }
        Ok(self)
    }
}

impl Default for Size {
    fn default() -> Self { Self { rows: 30, cols: 100 } }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Exited { code: u32, signal: Option<String> },
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: SessionId,
    pub pid: u32,
    pub shell: PathBuf,
    /// Starting directory, not a prediction of the shell's current directory.
    pub initial_cwd: PathBuf,
    pub size: Size,
    pub status: Status,
    pub revision: u64,
}

/// A self-contained viewport. Replacing an older frame never requires replaying shell input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Frame {
    pub session: SessionInfo,
    pub offset: usize,
    pub history_rows: usize,
    pub alternate_screen: bool,
    /// VT escape sequences for a fresh viewport of `session.size`.
    pub vt: String,
}

impl Frame {
    pub fn screen(&self) -> io::Result<vt100::Screen> {
        let size = self.session.size.validate()?;
        let mut parser = vt100::Parser::new(size.rows.try_into().unwrap(), size.cols.try_into().unwrap(), 0);
        parser.process(self.vt.as_bytes());
        Ok(parser.screen().clone())
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    List,
    Create { cwd: Option<PathBuf>, size: Size },
    Attach { id: SessionId },
    Input { id: SessionId, bytes: Vec<u8> },
    Resize { id: SessionId, size: Size },
    Snapshot { id: SessionId, offset: usize },
    Close { id: SessionId },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Response {
    Sessions(Vec<SessionInfo>),
    Created(SessionInfo),
    Frame(Frame),
    Ack,
    Error(String),
}

pub(crate) fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(crate) fn encode(message: &impl Serialize, limit: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![VERSION, 0, 0, 0, 0];
    serde_json::to_writer(&mut buf, message)?;
    let len = buf.len() - 5;
    if len > limit { return Err(invalid("oversized frame")); }
    buf[1..5].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(buf)
}

pub(crate) fn length(header: [u8; 5], limit: usize) -> io::Result<usize> {
    let [version, a, b, c, d] = header;
    if version != VERSION { return Err(invalid("unsupported IPC version")); }
    let len = u32::from_be_bytes([a, b, c, d]) as usize;
    if !(1..=limit).contains(&len) { return Err(invalid("invalid frame length")); }
    Ok(len)
}

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    serde_json::from_slice(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
