//! Copy and find use a single plain-text request. Scroll requests use a separate
//! connection so wheel bursts never queue in front of keyboard input.
use crate::app::AppState;
use crate::terminal::{SharedWaker, TerminalSession, wake};
use retty_daemon::{Client, Frame, SessionId, TextRange};
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::mpsc;

pub struct ViewportUpdate {
    pub frame: Option<Frame>,
    pub offset: usize,
    /// True when this response matches the latest request sent to the daemon.
    pub latest: bool,
}

pub struct Viewport {
    requests: mpsc::Sender<(u64, usize)>,
    ready: mpsc::Receiver<(u64, Option<Frame>)>,
    next_seq: Cell<u64>,
    latest_seq: Cell<u64>,
    min_seq: Cell<u64>,
    pending_offset: Cell<Option<usize>>,
}

fn effective_offset(frame: &Frame, history: usize, history_revision: u64) -> usize {
    if frame.offset > 0 && history > frame.history_rows && frame.session.revision < history_revision
    {
        frame
            .offset
            .saturating_add(history - frame.history_rows)
            .min(history)
    } else {
        frame.offset
    }
}

impl Viewport {
    pub fn start(socket: PathBuf, id: SessionId, waker: SharedWaker) -> Self {
        let (requests, rx) = mpsc::channel::<(u64, usize)>();
        let (tx, ready) = mpsc::channel();
        std::thread::spawn(move || {
            let mut client = Client::connect(&socket).ok();
            while let Ok(item) = rx.recv() {
                let (seq, offset) = rx.try_iter().last().unwrap_or(item);
                let frame = client
                    .as_mut()
                    .and_then(|c| c.snapshot(id, offset).ok())
                    .or_else(|| {
                        // A snapshot is read-only, so replaying it once after
                        // an idle channel disappears cannot repeat user input.
                        client = Client::connect(&socket).ok();
                        client.as_mut()?.snapshot(id, offset).ok()
                    });
                if tx.send((seq, frame)).is_err() {
                    break;
                }
                wake(&waker);
            }
        });
        Self::from_channels(requests, ready)
    }

    pub(crate) fn from_channels(
        requests: mpsc::Sender<(u64, usize)>,
        ready: mpsc::Receiver<(u64, Option<Frame>)>,
    ) -> Self {
        Self {
            requests,
            ready,
            next_seq: Cell::new(0),
            latest_seq: Cell::new(0),
            min_seq: Cell::new(1),
            pending_offset: Cell::new(None),
        }
    }

    pub fn request(&self, offset: usize) {
        let seq = self.next_seq.get().wrapping_add(1);
        self.next_seq.set(seq);
        self.latest_seq.set(seq);
        self.pending_offset.set(Some(offset));
        if offset == 0 {
            // Never paint an older scrollback snapshot after returning to live output.
            self.min_seq.set(seq);
        }
        let _ = self.requests.send((seq, offset));
    }

    pub fn invalidate(&self) {
        let next = self.next_seq.get().wrapping_add(1);
        self.next_seq.set(next);
        self.latest_seq.set(next);
        self.min_seq.set(next);
        self.pending_offset.set(None);
    }

    pub fn pending_offset(&self) -> Option<usize> {
        self.pending_offset.get()
    }

    pub fn receive(
        &self,
        displayed: usize,
        target: usize,
        history: usize,
        history_revision: u64,
    ) -> Option<ViewportUpdate> {
        let latest_seq = self.latest_seq.get();
        let min_seq = self.min_seq.get();
        let mut chosen: Option<(u64, ViewportUpdate)> = None;
        for (seq, frame) in self.ready.try_iter() {
            if seq < min_seq {
                continue;
            }
            if seq == latest_seq {
                let offset = frame
                    .as_ref()
                    .map_or(0, |f| effective_offset(f, history, history_revision));
                chosen = Some((
                    seq,
                    ViewportUpdate {
                        frame,
                        offset,
                        latest: true,
                    },
                ));
                continue;
            }
            // Intermediate snapshot while a newer scroll request is still in flight:
            // render it only when it moves monotonically toward `target` without
            // reversing or overshooting.
            let Some(frame) = frame else {
                continue;
            };
            let offset = effective_offset(&frame, history, history_revision);
            let monotonic = (target > displayed && offset > displayed && offset <= target)
                || (target < displayed && offset < displayed && offset >= target);
            if monotonic {
                chosen = Some((
                    seq,
                    ViewportUpdate {
                        frame: Some(frame),
                        offset,
                        latest: false,
                    },
                ));
            }
        }
        let (seq, update) = chosen?;
        self.min_seq.set(min_seq.max(seq.saturating_add(1)));
        if update.latest {
            self.pending_offset.set(None);
        }
        Some(update)
    }
}

pub enum Action {
    Find(String, bool),
    Copy(TextRange),
    SendToCanvas(TextRange),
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
            Action::Copy(range) | Action::SendToCanvas(range) | Action::Block { range, .. } => {
                Some(range)
            }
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
                    self.acknowledge(tr!("terminal.copied"));
                }
            }
            Action::Copy(_) => {
                if !lines.is_empty() {
                    tx.copy(lines.join("\n"));
                    self.acknowledge(tr!("terminal.copied"));
                }
            }
            Action::SendToCanvas(_) => {
                if !lines.is_empty() {
                    self.open_text_in_canvas(job.id, lines.join("\n"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use retty_daemon::{SessionCapabilities, SessionInfo, Size, Status};

    fn snapshot_frame(offset: usize, history_rows: usize, revision: u64) -> Frame {
        Frame {
            session: SessionInfo {
                id: SessionId::new_v4(),
                pid: 1,
                shell: "sh".into(),
                args: vec![],
                initial_cwd: "/".into(),
                size: Size::default(),
                status: Status::Running,
                revision,
                cwd: None,
                capabilities: SessionCapabilities::CURRENT,
                network: None,
            },
            offset,
            history_rows,
            alternate_screen: false,
            title: String::new(),
            application_cursor: false,
            bracketed_paste: false,
            vt: format!("offset-{offset}"),
            incremental: false,
            links: vec![],
            pictures: vec![],
            cwd: None,
            clipboard: None,
            bell: 0,
            program: None,
            shell: None,
        }
    }

    #[test]
    fn intermediate_snapshots_advance_monotonically_without_overshoot_bounce() {
        let (req_tx, req_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let viewport = Viewport::from_channels(req_tx, ready_rx);

        // Continuous upward scroll: 0 -> 3 -> 9 -> 15.
        viewport.request(3);
        viewport.request(9);
        viewport.request(15);
        let (seq1, _) = req_rx.recv().unwrap();
        let (seq2, _) = req_rx.recv().unwrap();
        let (seq3, _) = req_rx.recv().unwrap();

        // Intermediate snapshot (seq1 -> offset 3) arrives while target is 15.
        ready_tx
            .send((seq1, Some(snapshot_frame(3, 100, 10))))
            .unwrap();
        let update = viewport.receive(0, 15, 100, 10).unwrap();
        assert_eq!(update.offset, 3);
        assert!(!update.latest);
        assert_eq!(viewport.pending_offset(), Some(15));

        // User reverses direction before seq2 (9) and seq3 (15) finish: target is now 7.
        viewport.request(7);
        let (seq4, _) = req_rx.recv().unwrap();
        ready_tx
            .send((seq2, Some(snapshot_frame(9, 100, 10))))
            .unwrap();
        ready_tx
            .send((seq3, Some(snapshot_frame(15, 100, 10))))
            .unwrap();
        // Both 9 and 15 overshoot target 7 from displayed 3, so neither may bounce the viewport.
        assert!(viewport.receive(3, 7, 100, 10).is_none());

        // Final requested offset arrives and settles cleanly.
        ready_tx
            .send((seq4, Some(snapshot_frame(7, 100, 10))))
            .unwrap();
        let update = viewport.receive(3, 7, 100, 10).unwrap();
        assert_eq!(update.offset, 7);
        assert!(update.latest);
        assert_eq!(viewport.pending_offset(), None);
    }

    #[test]
    fn stale_scrollback_snapshot_dropped_after_returning_to_live_bottom() {
        let (req_tx, req_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let viewport = Viewport::from_channels(req_tx, ready_rx);

        viewport.request(20);
        let (seq_up, _) = req_rx.recv().unwrap();
        viewport.request(0);
        let (seq_live, _) = req_rx.recv().unwrap();

        // Late history snapshot from seq_up must never pull the viewport back up.
        ready_tx
            .send((seq_up, Some(snapshot_frame(20, 100, 10))))
            .unwrap();
        assert!(viewport.receive(0, 0, 100, 10).is_none());

        // Returning to live via live frame invalidates the in-flight snapshot(0) too.
        viewport.invalidate();
        ready_tx
            .send((seq_live, Some(snapshot_frame(0, 100, 10))))
            .unwrap();
        assert!(viewport.receive(0, 0, 100, 10).is_none());
    }

    #[test]
    fn older_snapshot_compensates_offset_when_live_history_grew() {
        let (req_tx, req_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let viewport = Viewport::from_channels(req_tx, ready_rx);

        viewport.request(50);
        let (seq, _) = req_rx.recv().unwrap();
        // Snapshot was captured at rev 10 (history 100), while live stream advanced to rev 12 (history 106).
        ready_tx
            .send((seq, Some(snapshot_frame(50, 100, 10))))
            .unwrap();
        let update = viewport.receive(6, 56, 106, 12).unwrap();
        assert_eq!(update.offset, 56);
        assert!(update.latest);
    }
}
