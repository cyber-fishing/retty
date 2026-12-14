//! Copy and find use a single plain-text request. Scroll requests use a separate
//! connection so wheel bursts never queue in front of keyboard input.
use crate::app::AppState;
use crate::terminal::{SharedWaker, TerminalSession, wake};
use retty_daemon::{Client, Frame, SessionId, TextRange};
use std::path::PathBuf;
use std::sync::mpsc;

pub struct Viewport {
    requests: mpsc::Sender<usize>,
    ready: mpsc::Receiver<(usize, Option<Frame>)>,
}

impl Viewport {
    pub fn start(socket: PathBuf, id: SessionId, waker: SharedWaker) -> Self {
        let (requests, rx) = mpsc::channel();
        let (tx, ready) = mpsc::channel();
        std::thread::spawn(move || {
            let mut client = Client::connect(&socket).ok();
            while let Ok(offset) = rx.recv() {
                let offset = rx.try_iter().last().unwrap_or(offset);
                let frame = client
                    .as_mut()
                    .and_then(|c| c.snapshot(id, offset).ok())
                    .or_else(|| {
                        // A snapshot is read-only, so replaying it once after
                        // an idle channel disappears cannot repeat user input.
                        client = Client::connect(&socket).ok();
                        client.as_mut()?.snapshot(id, offset).ok()
                    });
                if tx.send((offset, frame)).is_err() {
                    break;
                }
                wake(&waker);
            }
        });
        Self { requests, ready }
    }

    pub fn request(&self, offset: usize) {
        let _ = self.requests.send(offset);
    }
    pub fn receive(&self, offset: usize) -> Option<Option<Frame>> {
        self.ready
            .try_iter()
            .filter(|(o, _)| *o == offset)
            .map(|(_, f)| f)
            .last()
    }
}

pub enum Action {
    Find(String, bool),
    Copy(TextRange),
    Recent(usize),
    /// A marker-validated command block. The snapshot is checked again before copying.
    Block {
        command: crate::shell::Command,
        kind: crate::command_blocks::CopyKind,
        range: TextRange,
    },
}

pub struct Task {
    id: usize,
    action: Action,
    result: mpsc::Receiver<std::io::Result<Vec<String>>>,
}

impl AppState {
    pub fn request_text(&mut self, id: usize, action: Action) -> bool {
        let Some(daemon) = self.session(id).and_then(|s| s.daemon()) else {
            return false;
        };
        let logical = daemon.modern && !matches!(action, Action::Find(..));
        let socket = daemon.socket.clone();
        let session = daemon.id();
        let range = match action {
            Action::Copy(range) | Action::Block { range, .. } => Some(range),
            _ => None,
        };
        let (tx, result) = mpsc::channel();
        let waker = self.wake.clone();
        std::thread::spawn(move || {
            let lines =
                Client::connect(&socket).and_then(|mut c| c.history_text(session, range, logical));
            let _ = tx.send(lines);
            wake(&waker);
        });
        self.history_job = Some(Task { id, action, result });
        true
    }

    pub fn poll_history(&mut self, tx: &mut rune::Tx) -> bool {
        let Some(job) = self.history_job.take() else {
            return false;
        };
        let mut lines = match job.result.try_recv() {
            Ok(Ok(lines)) => lines,
            Ok(Err(e)) => {
                self.warn(tr!("history.read", error = e));
                return true;
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.history_job = Some(job);
                return false;
            }
            Err(_) => return false,
        };
        if self.focused_id() != Some(job.id) {
            return true;
        }
        match job.action {
            Action::Find(query, older) => {
                if let Some(search) = &mut self.search
                    && search.terminal == job.id
                    && search.edit.text.to_lowercase() == query
                {
                    search.matches = lines
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, line)| {
                            line.to_lowercase().contains(&query).then_some(idx)
                        })
                        .collect();
                    search.indexed = Some(query);
                    search.current = None;
                    self.search_step(older);
                }
            }
            Action::Recent(count) => {
                while lines.last().is_some_and(String::is_empty) {
                    lines.pop();
                }
                let first = lines.len().saturating_sub(count);
                if first < lines.len() {
                    tx.copy(lines[first..].join("\n"));
                }
            }
            Action::Copy(_) => {
                if !lines.is_empty() {
                    tx.copy(lines.join("\n"));
                }
            }
            Action::Block {
                command,
                kind,
                range,
            } => {
                // A bounded history can move while this request is in flight. Refuse to copy if
                // this exact lifecycle or its validated coordinates are no longer current.
                let valid = self
                    .session(job.id)
                    .and_then(TerminalSession::command_view)
                    .is_some_and(|view| {
                        view.target(Some(view.id(&command))).is_some_and(|current| {
                            current == command
                                && view.copy_range(&current, kind) == Some(Some(range))
                        })
                    });
                if valid {
                    tx.copy(lines.join("\n"));
                    self.acknowledge(match kind {
                        crate::command_blocks::CopyKind::Command => {
                            tr!("commands.copiedCommand")
                        }
                        crate::command_blocks::CopyKind::Output => tr!("commands.copiedOutput"),
                    });
                }
            }
        }
        true
    }
}
