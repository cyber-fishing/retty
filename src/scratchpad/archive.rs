//! A stable conversation owns its own pad. PTY-only pads never reach disk.
//! The desktop keeps the draft local even when the daemon runs on an SSH host.
use super::{
    AttachmentStatus, Scratchpad, SessionPad, SessionScope, SharedWaker, StoredNote, wake,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) struct Key {
    host: String,
    conversation: String,
}

impl Key {
    fn path(&self, dir: &Path) -> PathBuf {
        let mut h = Sha256::new();
        h.update(self.host.as_bytes());
        h.update([0]);
        h.update(self.conversation.as_bytes());
        dir.join(format!("{:x}.json", h.finalize()))
    }

    fn contains(&self, note: &StoredNote) -> bool {
        self.host == note.host && note.conversation_key.as_ref() == Some(&self.conversation)
    }
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    key: Key,
    pad: SessionPad,
    notes: Vec<StoredNote>,
}

// Like the workspace writer, coalesce rapid editor updates and drain on shutdown.
// Each conversation has an independent pending snapshot.
struct Writer {
    dir: PathBuf,
    pending: Arc<Mutex<HashMap<Key, Snapshot>>>,
    signal: Option<mpsc::SyncSender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
    errors: mpsc::Receiver<String>,
}

impl Writer {
    fn start(dir: PathBuf, waker: SharedWaker) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let (report, errors) = mpsc::channel();
        let pending: Arc<Mutex<HashMap<Key, Snapshot>>> = Arc::default();
        let queue = pending.clone();
        let root = dir.clone();
        let worker = std::thread::Builder::new()
            .name("retty-save-draft".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let batch = std::mem::take(&mut *queue.lock().unwrap());
                    for (key, snapshot) in batch {
                        if let Err(error) = crate::config::write_json(&key.path(&root), &snapshot) {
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

    fn load(&self, key: &Key) -> io::Result<Option<Snapshot>> {
        let file = match std::fs::File::open(key.path(&self.dir)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let snapshot: Snapshot = serde_json::from_reader(io::BufReader::new(file))?;
        if &snapshot.key != key || snapshot.notes.iter().any(|n| !key.contains(n)) {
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

#[derive(Default)]
pub(super) struct Archive {
    pub(super) bound: HashMap<usize, Key>,
    pub(super) dirty: HashSet<usize>,
    pub(super) removed: HashSet<String>,
    next_save: Option<f64>,
    pub(super) temporary: HashMap<usize, SessionPad>,
    parked: HashMap<Key, SessionPad>,
    blocked: HashSet<Key>,
    writer: Option<Writer>,
    error: Option<String>,
}

impl Scratchpad {
    pub fn enable_archive(&mut self, dir: PathBuf) {
        match Writer::start(dir, self.wake.clone()) {
            Ok(writer) => self.archive.writer = Some(writer),
            Err(error) => self.archive.error = Some(error.to_string()),
        }
    }

    pub fn archive_error(&mut self) -> Option<String> {
        self.archive
            .error
            .take()
            .or_else(|| self.archive.writer.as_ref()?.errors.try_iter().last())
    }

    pub(super) fn current_scope(&self, scope: &SessionScope) -> bool {
        match self.archive.bound.get(&scope.session_id) {
            Some(key) => {
                key.host == scope.host && scope.conversation_key.as_ref() == Some(&key.conversation)
            }
            None => scope.conversation_key.is_none(),
        }
    }

    fn checkpoint(&self, key: &Key, pad: &SessionPad) {
        let Some(writer) = &self.archive.writer else {
            return;
        };
        if self.archive.blocked.contains(key) {
            return;
        }
        let snapshot = Snapshot {
            key: key.clone(),
            pad: pad.clone(),
            notes: self
                .notes
                .iter()
                .filter(|n| key.contains(n))
                .cloned()
                .collect(),
        };
        writer.pending.lock().unwrap().insert(key.clone(), snapshot);
        if let Some(signal) = &writer.signal {
            let _ = signal.try_send(());
        }
    }

    /// Bound write amplification during typing. Closing a tab and dropping
    /// the workspace always bypass this timer.
    pub fn schedule_save(&mut self, clock: f64, tx: &mut rune::Tx) {
        if self.archive.dirty.is_empty() {
            return;
        }
        if self.archive.writer.is_none() || self.archive.bound.is_empty() {
            self.archive.dirty.clear();
            return;
        }
        let deadline = *self.archive.next_save.get_or_insert(clock + 0.35);
        if clock >= deadline {
            self.save_dirty_pads();
            self.archive.next_save = None;
        } else {
            tx.wake_after(std::time::Duration::from_secs_f64(
                (deadline - clock).clamp(0.001, 0.35),
            ));
        }
    }

    fn save_dirty_pads(&mut self) {
        for id in std::mem::take(&mut self.archive.dirty) {
            if let Some(key) = self.archive.bound.get(&id) {
                self.checkpoint(key, self.pad(id));
            }
        }
    }

    pub(super) fn park_conversation(&mut self, id: usize) {
        let Some(key) = self.archive.bound.remove(&id) else {
            return;
        };
        self.close_for(id);
        if let Some(mut pad) = self.pads.remove(&id) {
            for file in &mut pad.composer.attachments {
                if file.status == AttachmentStatus::Uploading {
                    #[cfg(unix)]
                    file.cancel.cancel();
                    file.status = AttachmentStatus::Failed(tr!("scratchpad.targetChanged").into());
                }
            }
            self.checkpoint(&key, &pad);
            self.archive.parked.insert(key, pad);
        }
        if let Some(previous) = self.archive.temporary.remove(&id) {
            self.pads.insert(id, previous);
        }
    }

    fn recover(&mut self, key: &Key) -> SessionPad {
        if let Some(pad) = self.archive.parked.remove(key) {
            return pad;
        }
        let Some(writer) = &self.archive.writer else {
            return SessionPad::new();
        };
        let mut snapshot = match writer.load(key) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return SessionPad::new(),
            Err(e) => {
                // Do not let an empty pad overwrite an unreadable archive.
                self.archive.blocked.insert(key.clone());
                self.archive.error = Some(e.to_string());
                return SessionPad::new();
            }
        };
        for note in snapshot.notes {
            if let Some(live) = self
                .notes
                .iter_mut()
                .find(|n| n.id == note.id && key.contains(n))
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
        snapshot.pad
    }

    #[cfg(unix)]
    fn retrieve_history(&self, terminal: usize, key: &Key) {
        let Some(agent) = self
            .agents
            .iter()
            .find(|a| a.host == key.host && a.conversation_key.as_ref() == Some(&key.conversation))
        else {
            return;
        };
        let Some(sid) = agent.session_id.as_ref().and_then(|s| s.parse().ok()) else {
            return;
        };
        let Some(token) = agent.binding_id.as_ref().and_then(|s| s.parse().ok()) else {
            return;
        };
        let Some(source) = self.sources.get(&key.host) else {
            return;
        };
        let socket = source.socket.clone();
        let stop = source.stop.clone();
        let writer = agent.writer_id().to_owned();
        let host = key.host.clone();
        let machine = agent.machine.clone();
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

    /// Detach all old writers first. A new tab can be enumerated before the old one.
    pub(super) fn reconcile_conversations(&mut self, scopes: &[SessionScope]) -> bool {
        let mut desired = HashMap::new();
        for scope in scopes {
            if let Some(agent) = self.agent_for_scope(scope)
                && agent.binding_id.is_some()
                && let Some(conversation) = &agent.conversation_key
            {
                desired.insert(
                    scope.session_id,
                    Key {
                        host: scope.host.clone(),
                        conversation: conversation.clone(),
                    },
                );
            }
        }
        if desired == self.archive.bound {
            return false;
        }
        let remove: Vec<_> = self
            .archive
            .bound
            .iter()
            .filter(|(id, k)| desired.get(id) != Some(k))
            .map(|(id, _)| *id)
            .collect();
        for id in remove {
            self.park_conversation(id);
        }
        for (id, key) in desired {
            if self.archive.bound.contains_key(&id) {
                continue;
            }
            self.close_for(id);
            if let Some(previous) = self.pads.remove(&id) {
                self.archive.temporary.insert(id, previous);
            }
            let pad = self.recover(&key);
            #[cfg(unix)]
            self.retrieve_history(id, &key);
            self.pads.insert(id, pad);
            self.archive.bound.insert(id, key);
            self.archive.dirty.insert(id);
        }
        true
    }
}

impl Drop for Scratchpad {
    fn drop(&mut self) {
        self.save_dirty_pads();
        #[cfg(unix)]
        for source in self.sources.values() {
            source.stop.shutdown_all();
        }
    }
}
