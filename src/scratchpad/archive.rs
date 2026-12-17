//! Shell disk adapter for persistent conversation Scratchpads (`scratchpads/<sha256>.json`).
//!
//! All binding/dirty/debounce/blocked decisions live in `crate::core::agent_pad::AgentPadCore`;
//! this module is the single writer for `scratchpads/` and executes `LoadPad`, `SavePad`,
//! `CancelPadUploads`, and `FetchHistory` effects.

use super::{AttachmentStatus, Scratchpad, SessionPad, SharedWaker, StoredNote, wake};
use crate::core::agent_pad::{ConversationId, Event as CoreEvent, LoadOutcome, PadKey};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

pub(super) mod editor {
    use rune::TextEdit;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(edit: &TextEdit, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&edit.text)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(de: D) -> Result<TextEdit, D::Error> {
        Ok(TextEdit::new(&String::deserialize(de)?))
    }
}

fn key_path(key: &ConversationId, dir: &Path) -> PathBuf {
    dir.join(key.archive_filename())
}

fn key_contains(key: &ConversationId, note: &StoredNote) -> bool {
    key.host == note.host && note.conversation_key.as_ref() == Some(&key.conversation)
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    key: ConversationId,
    pad: SessionPad,
    notes: Vec<StoredNote>,
}

// Like the workspace writer, coalesce rapid editor updates and drain on shutdown.
// Each conversation has an independent pending snapshot.
struct Writer {
    dir: PathBuf,
    pending: Arc<Mutex<HashMap<ConversationId, Snapshot>>>,
    signal: Option<mpsc::SyncSender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
    errors: mpsc::Receiver<String>,
}

impl Writer {
    fn start(dir: PathBuf, waker: SharedWaker) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let (report, errors) = mpsc::channel();
        let pending: Arc<Mutex<HashMap<ConversationId, Snapshot>>> = Arc::default();
        let queue = pending.clone();
        let root = dir.clone();
        let worker = std::thread::Builder::new()
            .name("retty-save-draft".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let batch = std::mem::take(&mut *queue.lock().unwrap());
                    for (key, snapshot) in batch {
                        if let Err(error) =
                            crate::config::write_json(&key_path(&key, &root), &snapshot)
                        {
                            let _ = report.send(error.to_string());
                            wake(&waker);
                        }
                    }
                }
            })?;
        Ok(Self {
            dir,
            pending,
            signal: Some(tx),
            worker: Some(worker),
            errors,
        })
    }

    fn load(&self, key: &ConversationId) -> io::Result<Option<Snapshot>> {
        let file = match std::fs::File::open(key_path(key, &self.dir)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let snapshot: Snapshot = serde_json::from_reader(io::BufReader::new(file))?;
        if &snapshot.key != key || snapshot.notes.iter().any(|n| !key_contains(key, n)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "scratchpad identity mismatch",
            ));
        }
        Ok(Some(snapshot))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        drop(self.signal.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Thin Shell archive state: only the single disk writer, error slot, and tombstone set.
#[derive(Default)]
pub(super) struct Archive {
    pub(super) removed: HashSet<String>,
    writer: Option<Writer>,
    error: Option<String>,
}

impl Scratchpad {
    pub fn enable_archive(&mut self, dir: PathBuf) {
        match Writer::start(dir, self.wake.clone()) {
            Ok(writer) => {
                self.archive.writer = Some(writer);
                self.core.set_archive_enabled(true);
            }
            Err(error) => {
                self.archive.error = Some(error.to_string());
                self.core.set_archive_enabled(false);
            }
        }
    }

    pub fn archive_error(&mut self) -> Option<String> {
        self.archive
            .error
            .take()
            .or_else(|| self.archive.writer.as_ref()?.errors.try_iter().last())
    }

    pub(super) fn record_archive_error(&mut self, error: String) {
        self.archive.error = Some(error);
    }

    pub(super) fn checkpoint_conversation(&self, key: &ConversationId) {
        let Some(writer) = &self.archive.writer else {
            return;
        };
        if self.core.is_blocked(key) {
            return;
        }
        let pad = self
            .pads
            .get(&PadKey::Conversation(key.clone()))
            .unwrap_or(&self.default_pad);
        let snapshot = Snapshot {
            key: key.clone(),
            pad: pad.clone(),
            notes: self
                .notes
                .iter()
                .filter(|n| key_contains(key, n))
                .cloned()
                .collect(),
        };
        writer.pending.lock().unwrap().insert(key.clone(), snapshot);
        if let Some(signal) = &writer.signal {
            let _ = signal.try_send(());
        }
    }

    pub(super) fn cancel_pad_uploads(&mut self, key: &ConversationId) {
        if let Some(pad) = self.pads.get_mut(&PadKey::Conversation(key.clone())) {
            for file in &mut pad.composer.attachments {
                if file.status == AttachmentStatus::Uploading {
                    #[cfg(unix)]
                    file.cancel.cancel();
                    file.status = AttachmentStatus::Failed(tr!("scratchpad.targetChanged").into());
                }
            }
        }
    }

    pub(super) fn load_conversation_from_disk(&mut self, key: &ConversationId) -> LoadOutcome {
        let Some(writer) = &self.archive.writer else {
            return LoadOutcome::Missing;
        };
        let mut snapshot = match writer.load(key) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return LoadOutcome::Missing,
            Err(e) => return LoadOutcome::Failed(e.to_string()),
        };
        for note in snapshot.notes {
            if let Some(live) = self
                .notes
                .iter_mut()
                .find(|n| n.id == note.id && key_contains(key, n))
            {
                live.read = note.read;
            } else {
                #[cfg(any(unix, test))]
                self.known_ids.insert(note.id.clone());
                self.notes.push(note);
            }
        }
        for file in &mut snapshot.pad.composer.attachments {
            if file.is_image {
                self.load_local_image_into_cache(&file.source_path);
            }
            file.id = self.next_attachment_id;
            self.next_attachment_id += 1;
            if file.status == AttachmentStatus::Uploading {
                file.status = AttachmentStatus::Failed(tr!("scratchpad.targetChanged").into());
            }
        }
        self.pads
            .insert(PadKey::Conversation(key.clone()), snapshot.pad);
        LoadOutcome::Loaded
    }

    #[cfg(unix)]
    pub(super) fn spawn_history_fetch(
        &self,
        terminal: usize,
        conversation: &ConversationId,
        daemon_session_id: &str,
        binding_id: &str,
        writer: &str,
        machine: &str,
    ) {
        let Ok(sid) = daemon_session_id.parse() else {
            return;
        };
        let Ok(token) = binding_id.parse() else {
            return;
        };
        let Some(source) = self.sources.get(&conversation.host) else {
            return;
        };
        let socket = source.socket.clone();
        let stop = source.stop.clone();
        let writer = writer.to_owned();
        let host = conversation.host.clone();
        let machine = machine.to_owned();
        let tx = self.tx.clone();
        let waker = self.wake.clone();
        let _ = std::thread::Builder::new()
            .name("retty-pad-history".into())
            .spawn(move || {
                let Ok(mut client) = retty_daemon::Client::connect(&socket) else {
                    return;
                };
                let mut after = None;
                while stop.active() {
                    let Ok(page) = client.conversation_history(sid, token, after) else {
                        break;
                    };
                    let Some(last) = page.last() else { break };
                    if after == Some(last.id) {
                        break;
                    }
                    after = Some(last.id);
                    let notes = page
                        .into_iter()
                        .map(|n| StoredNote::from_daemon(&host, &machine, n, true))
                        .collect();
                    if tx
                        .send(super::Event::History {
                            terminal,
                            writer: writer.clone(),
                            notes,
                        })
                        .is_err()
                    {
                        break;
                    }
                    wake(&waker);
                }
            });
    }
}

impl Drop for Scratchpad {
    fn drop(&mut self) {
        for effect in self.core.step(CoreEvent::FlushAll) {
            if let crate::core::agent_pad::Effect::SavePad(key) = effect {
                self.checkpoint_conversation(&key);
            }
        }
        #[cfg(unix)]
        for source in self.sources.values() {
            source.stop.shutdown_all();
        }
    }
}
