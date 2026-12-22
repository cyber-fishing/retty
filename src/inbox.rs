//! Receive files over the existing machine tunnel, independently of terminal
//! input and the current work page. A host streams at most one file at a time.
mod changes;
mod disk;
mod launch;
mod outgoing;
pub use outgoing::{Delivery, Dispatch};

use changes::{Change, Changes};

use crate::terminal::{SharedWaker, wake};
use retty_daemon::{Client, ShutdownHandle, Transfer, TransferId};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const AUTO_BYTES: u64 = 128 * 1024 * 1024;
pub const PAGE_SIZE: usize = 40;
const AUTO_TOTAL: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub file: Transfer,
    pub host: String,
    pub machine: String,
    pub received_at: Option<u64>,
}

impl Record {
    fn dir(&self, root: &Path) -> PathBuf {
        root.join(self.file.id.to_string())
    }
    pub fn path(&self, root: &Path) -> PathBuf {
        self.dir(root).join("files").join(&self.file.name)
    }
    pub fn age(&self) -> String {
        let Some(t) = self.received_at else {
            return String::new();
        };
        match disk::now().saturating_sub(t) {
            0..60 => tr!("time.now").into(),
            s @ 60..3600 => tr!("time.minutes", count = s / 60),
            s @ 3600..86400 => plural!("time.hours", s / 3600),
            s => plural!("time.days", s / 86400),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Offline,
    Waiting,
    Queued,
    Receiving(u64),
    Paused(u64),
    Failed(String),
    Received,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClearRequest {
    Received(Vec<TransferId>),
    Sent(Vec<TransferId>),
    Pending(Vec<TransferId>),
}

impl ClearRequest {
    pub fn len(&self) -> usize {
        match self {
            Self::Received(ids) | Self::Sent(ids) | Self::Pending(ids) => ids.len(),
        }
    }
}

pub struct Entry {
    pub record: Record,
    pub phase: Phase,
    pub unread: bool,
}

#[derive(Default)]
struct Stop {
    cancelled: AtomicBool,
    stream: Mutex<Option<ShutdownHandle>>,
}

impl Stop {
    fn active(&self) -> bool {
        !self.cancelled.load(Ordering::Acquire)
    }

    fn check(&self) -> io::Result<()> {
        if self.active() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                tr!("inbox.paused"),
            ))
        }
    }

    fn register(&self, handle: ShutdownHandle) -> io::Result<()> {
        let mut stream = self.stream.lock().unwrap();
        self.check()?;
        *stream = Some(handle);
        Ok(())
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(stream) = self.stream.lock().unwrap().take() {
            let _ = stream.shutdown();
        }
    }
}

#[derive(Default)]
struct Speed {
    // Record deltas only. The first report can include gigabytes from a
    // previous download and must not count toward this connection's rate.
    last: Option<(Instant, u64)>,
    bytes_per_second: Option<u64>,
}

impl Speed {
    fn record(&mut self, now: Instant, bytes: u64) {
        let (start, previous) = *self.last.get_or_insert((now, bytes));
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= Duration::from_millis(500) {
            let measured = (bytes.saturating_sub(previous) as f64 / elapsed.as_secs_f64()) as u64;
            self.bytes_per_second = Some(
                self.bytes_per_second
                    .map_or(measured, |old| (old + measured) / 2),
            );
            self.last = Some((now, bytes));
        }
    }
}

struct Download {
    id: TransferId,
    stop: Arc<Stop>,
    speed: Speed,
}

struct Source {
    socket: PathBuf,
    machine: String,
    stop: Arc<Stop>,
    active: Option<Download>,
    listed: HashSet<TransferId>,
    confirming: HashSet<TransferId>,
}

impl Drop for Source {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(download) = &self.active {
            download.stop.cancel();
        }
    }
}

// One queued update per download even if the window has been asleep for hours.
type LatestProgress = Arc<Mutex<Option<u64>>>;

enum Event {
    Sent(TransferId, Result<String, String>),
    SentBatch {
        failed: usize,
    },
    Offers(Vec<Transfer>),
    Offline(String),
    Progress(TransferId, LatestProgress),
    Complete(TransferId, io::Result<Record>),
    Missing(TransferId),
    Unconfirmed(TransferId, String),
    Removed {
        id: TransferId,
        partial: bool,
        result: io::Result<()>,
    },
    RemovedMany {
        removed: Vec<(TransferId, bool)>,
        failed: Vec<(TransferId, String)>,
    },
    Exported(TransferId, PathBuf),
    PathReady(TransferId, rune::PathAction),
    Notice(String),
}

#[derive(Clone)]
struct Sender {
    tx: mpsc::Sender<(String, Arc<Stop>, Event)>,
    host: String,
    stop: Arc<Stop>,
    waker: SharedWaker,
    progress_visible: Arc<AtomicBool>,
}

impl Sender {
    // A lost reply is safe to retry: Received is idempotent. Recheck the
    // receipt before every delayed attempt because the desktop copy may
    // have been edited or moved since the original verified write.
    fn confirm(&self, socket: &Path, root: &Path, record: &Record, fresh: bool) {
        let mut delays = [0, 250, 750].into_iter();
        while let Some(delay) = delays.next() {
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            if !self.stop.active() {
                return;
            }
            if (!fresh || delay > 0)
                && let Err(e) = disk::verify(root, record)
            {
                if e.kind() == io::ErrorKind::NotFound {
                    self.emit(Event::Missing(record.file.id));
                } else {
                    self.emit(Event::Notice(tr!(
                        "inbox.verifyFailed",
                        name = record.file.name,
                        error = e
                    )));
                }
                return;
            }
            match Client::connect(socket).and_then(|mut c| c.received(&record.file)) {
                Ok(()) => return,
                Err(e) if delays.len() == 0 || e.kind() == io::ErrorKind::InvalidData => {
                    self.emit(Event::Unconfirmed(record.file.id, e.to_string()));
                    return;
                }
                Err(_) => {}
            }
        }
    }

    fn progress(&self, id: TransferId, latest: &LatestProgress, bytes: u64) {
        if latest.lock().unwrap().replace(bytes).is_none() {
            self.emit(Event::Progress(id, latest.clone()));
        }
    }

    fn emit(&self, event: Event) {
        let progress = matches!(event, Event::Progress(..));
        if self
            .tx
            .send((self.host.clone(), self.stop.clone(), event))
            .is_ok()
            && (!progress || self.progress_visible.load(Ordering::Relaxed))
        {
            wake(&self.waker);
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Filter {
    All,
    Unread,
    Pending,
    Sent,
    Servers,
}

struct Catalog {
    sent: Vec<Dispatch>,
    sent_blocked: bool,
    entries: Vec<Entry>,
    paused: HashMap<TransferId, u64>,
}

impl Catalog {
    fn read(root: &Path) -> Self {
        let mut paused = HashMap::new();
        let entries = disk::list(root)
            .into_iter()
            .map(|record| {
                let received = record.received_at.is_some();
                let unread = received && !record.dir(root).join("read").exists();
                if !received && let Some(n) = disk::paused(root, &record) {
                    paused.insert(record.file.id, n);
                }
                Entry {
                    record,
                    unread,
                    phase: if received {
                        Phase::Received
                    } else {
                        Phase::Offline
                    },
                }
            })
            .collect();
        let (sent, sent_blocked) = outgoing::load(root);
        Self {
            entries,
            paused,
            sent,
            sent_blocked,
        }
    }
}

pub struct Inbox {
    loading: Option<mpsc::Receiver<Catalog>>,
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    pub sent: Vec<Dispatch>,
    pub(super) sent_blocked: bool,
    pub confirmation: Option<String>,
    pub confirm_remove: Option<TransferId>,
    pub confirm_clear: Option<ClearRequest>,
    removing: HashSet<TransferId>,
    paused: HashMap<TransferId, u64>,
    changes: Option<Changes>,
    pub filter: Filter,
    pub previous: Filter,
    pub search_open: bool,
    pub fetch_open: bool,
    pub fetch_path: rune::TextEdit,
    pub fetch_host: Option<String>,
    pub fetch_error: Option<String>,
    pub actions: Option<TransferId>,
    pub query: rune::TextEdit,
    pub limit: usize,
    sources: HashMap<String, Source>,
    schedule: bool,
    auto: bool,
    tx: mpsc::Sender<(String, Arc<Stop>, Event)>,
    rx: mpsc::Receiver<(String, Arc<Stop>, Event)>,
    waker: SharedWaker,
    progress_visible: Arc<AtomicBool>,
}

impl Inbox {
    pub fn new(root: PathBuf, waker: SharedWaker) -> Self {
        let (tx, rx) = mpsc::channel();
        let loading = (!root.as_os_str().is_empty()).then(|| {
            let (done, result) = mpsc::channel();
            let path = root.clone();
            let waker = waker.clone();
            std::thread::spawn(move || {
                if done.send(Catalog::read(&path)).is_ok() {
                    wake(&waker);
                }
            });
            result
        });
        Self {
            root,
            waker,
            progress_visible: Arc::default(),
            entries: Vec::new(),
            sent: Vec::new(),
            sent_blocked: false,
            confirmation: None,
            loading,
            tx,
            rx,
            sources: HashMap::new(),
            schedule: false,
            auto: false,
            confirm_remove: None,
            confirm_clear: None,
            paused: HashMap::new(),
            removing: HashSet::new(),
            changes: None,
            filter: Filter::All,
            previous: Filter::All,
            search_open: false,
            fetch_open: false,
            fetch_path: rune::TextEdit::new(""),
            fetch_host: None,
            fetch_error: None,
            actions: None,
            query: rune::TextEdit::new(""),
            limit: PAGE_SIZE,
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.progress_visible.store(
            visible && matches!(self.filter, Filter::All | Filter::Pending),
            Ordering::Relaxed,
        );
    }

    pub fn loading(&self) -> bool {
        self.loading.is_some()
    }

    pub fn select(&mut self, filter: Filter) {
        if filter == Filter::Servers && self.filter != Filter::Servers {
            self.previous = self.filter;
        }
        self.filter = filter;
        self.actions = None;
        self.clear_confirmations();
        self.limit = PAGE_SIZE;
    }

    pub fn clear_search(&mut self) {
        self.query = rune::TextEdit::new("");
        self.clear_confirmations();
        self.limit = PAGE_SIZE;
    }

    pub fn confirming(&self) -> bool {
        self.confirm_remove.is_some() || self.confirm_clear.is_some()
    }

    pub fn clear_confirmations(&mut self) {
        self.confirm_remove = None;
        self.confirm_clear = None;
    }

    pub fn matching(&self) -> impl Iterator<Item = &Entry> {
        let query = self.query.text.trim().to_lowercase();
        // Agents return the full UUID. Accept the short prefix displayed
        // beside a receipt too, without matching IDs on one-letter searches.
        let check_id = (4..=36).contains(&query.len())
            && query.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        self.entries.iter().filter(move |entry| {
            (match self.filter {
                Filter::All => true,
                Filter::Unread => entry.unread,
                Filter::Pending => entry.phase != Phase::Received,
                Filter::Sent | Filter::Servers => false,
            }) && (query.is_empty()
                || entry.record.file.name.to_lowercase().contains(&query)
                || entry.record.machine.to_lowercase().contains(&query)
                || (check_id && entry.record.file.id.to_string().starts_with(&query)))
        })
    }

    pub fn unread(&self) -> usize {
        self.entries.iter().filter(|e| e.unread).count()
    }

    pub fn pending(&self) -> usize {
        self.sent
            .iter()
            .filter(|e| matches!(e.status, Delivery::Sending))
            .count()
            + self
                .entries
                .iter()
                .filter(|e| e.phase != Phase::Received)
                .count()
    }

    fn sender(&self, host: &str, stop: Arc<Stop>) -> Sender {
        Sender {
            tx: self.tx.clone(),
            host: host.to_owned(),
            stop,
            waker: self.waker.clone(),
            progress_visible: self.progress_visible.clone(),
        }
    }

    pub fn speed(&self, file: &Record) -> Option<u64> {
        self.sources
            .get(&file.host)?
            .active
            .as_ref()
            .filter(|d| d.id == file.file.id)?
            .speed
            .bytes_per_second
    }

    pub fn watching(&self, host: &str) -> bool {
        self.sources.contains_key(host)
    }

    pub fn watch(&mut self, host: &str, machine: &str, socket: PathBuf, force_restart: bool) {
        if self.root.as_os_str().is_empty()
            || (!force_restart && self.sources.get(host).is_some_and(|s| s.socket == socket))
        {
            return;
        }
        self.disconnect(host);
        let stop = Arc::new(Stop::default());
        let sender = self.sender(host, stop.clone());
        self.sources.insert(
            host.into(),
            Source {
                socket: socket.clone(),
                machine: machine.into(),
                stop: stop.clone(),
                active: None,
                listed: HashSet::new(),
                confirming: HashSet::new(),
            },
        );
        std::thread::spawn(move || {
            // The terminal can stay alive when only its subscription channel
            // drops. Try the existing tunnel again before asking for a login.
            let mut failures = 0;
            while stop.active() {
                let start = Instant::now();
                let result = (|| -> io::Result<()> {
                    let mut files = Client::subscribe_files(&socket)?;
                    stop.register(files.shutdown_handle()?)?;
                    while stop.active() {
                        sender.emit(Event::Offers(files.recv()?));
                    }
                    Ok(())
                })();
                stop.stream.lock().unwrap().take();
                let Err(e) = result else { break };
                if !stop.active() {
                    break;
                }
                if start.elapsed() > Duration::from_secs(30) {
                    failures = 0;
                }
                failures += 1;
                if failures >= 3 || !socket.exists() {
                    sender.emit(Event::Offline(e.to_string()));
                    break;
                }
                std::thread::sleep(Duration::from_millis(250 * failures));
            }
        });
    }

    pub fn disconnect(&mut self, host: &str) {
        self.sources.remove(host);
        self.schedule = true;
        for entry in &mut self.entries {
            if entry.record.host == host && entry.phase != Phase::Received {
                entry.phase = Phase::Offline;
            }
        }
    }

    fn find(&mut self, id: TransferId) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.record.file.id == id)
    }

    fn enqueue(&mut self, change: Change) {
        if self.changes.is_none() {
            self.changes = Some(Changes::new(
                self.root.clone(),
                self.sender("", Arc::default()),
            ));
        }
        self.changes.as_ref().unwrap().enqueue(change);
    }

    fn cleanup(&mut self, records: Vec<Record>) {
        if !records.is_empty() {
            for record in &records {
                self.paused.remove(&record.file.id);
            }
            self.enqueue(Change::Discard(records));
        }
    }

    fn offers(&mut self, host: &str, items: Vec<Transfer>) {
        self.schedule = true;
        let source = self.sources.get_mut(host).unwrap();
        source.listed = items.iter().map(|item| item.id).collect();
        source.confirming.retain(|id| source.listed.contains(id));
        if let Some(download) = &source.active
            && !source.listed.contains(&download.id)
        {
            download.stop.cancel();
        }
        let mut stale = Vec::new();
        self.entries.retain(|e| {
            let keep = e.record.host != host
                || e.phase == Phase::Received
                || source.listed.contains(&e.record.file.id)
                || source
                    .active
                    .as_ref()
                    .is_some_and(|d| d.id == e.record.file.id);
            if !keep {
                if self.confirm_remove == Some(e.record.file.id) {
                    self.confirm_remove = None;
                }
                stale.push(e.record.clone());
            }
            keep
        });
        let mut delivered = Vec::new();
        for item in items {
            if let Some(e) = self
                .entries
                .iter_mut()
                .find(|e| e.record.file.id == item.id)
            {
                if e.record.file != item {
                    continue;
                }
                if e.phase == Phase::Received {
                    // The app may have quit just after writing the local receipt.
                    if source.confirming.insert(item.id) {
                        delivered.push(e.record.clone());
                    }
                } else if e.phase == Phase::Offline {
                    // A deleted and re-imported machine has a new local id.
                    // Only adopt an inactive partial with identical metadata,
                    // including the immutable transfer id and content digest.
                    e.record.host = host.into();
                    e.record.machine.clone_from(&source.machine);
                    if self.confirm_remove == Some(item.id) {
                        self.confirm_remove = None;
                    }
                    e.phase = self
                        .paused
                        .get(&e.record.file.id)
                        .copied()
                        .map(Phase::Paused)
                        .unwrap_or(Phase::Waiting);
                }
                continue;
            }
            let record = Record {
                host: host.into(),
                machine: source.machine.clone(),
                file: item,
                received_at: None,
            };
            self.entries.insert(
                0,
                Entry {
                    record,
                    phase: Phase::Waiting,
                    unread: false,
                },
            );
        }
        if !delivered.is_empty() {
            let socket = source.socket.clone();
            let stop = source.stop.clone();
            let root = self.root.clone();
            let sender = self.sender(host, stop);
            std::thread::spawn(move || {
                for record in delivered {
                    if !sender.stop.active() {
                        break;
                    }
                    sender.confirm(&socket, &root, &record, false);
                }
            });
        }
        self.cleanup(stale);
    }

    pub fn pause(&mut self, id: TransferId) {
        let Some(entry) = self.entries.iter_mut().find(|e| e.record.file.id == id) else {
            return;
        };
        let Phase::Receiving(n) = entry.phase else {
            return;
        };
        let Some(download) = self
            .sources
            .get(&entry.record.host)
            .and_then(|s| s.active.as_ref())
            .filter(|d| d.id == id)
        else {
            return;
        };
        download.stop.cancel();
        entry.phase = Phase::Paused(n);
        self.paused.insert(id, n);
        let record = entry.record.clone();
        self.enqueue(Change::Pause(record, true));
    }

    pub fn accept(&mut self, id: TransferId) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.record.file.id == id)
            && matches!(
                entry.phase,
                Phase::Waiting | Phase::Failed(_) | Phase::Paused(_)
            )
        {
            entry.phase = Phase::Queued;
            self.schedule = true;
            if self.paused.remove(&id).is_some() {
                let record = entry.record.clone();
                self.enqueue(Change::Pause(record, false));
            }
        }
    }

    fn next_index(&self, host: &str, auto: bool) -> Option<usize> {
        // The list displays newest first. Give explicit accepts priority,
        // then receive eligible offers from oldest to newest.
        let queued = self.entries.iter().rposition(|e| {
            e.record.host == host && e.phase == Phase::Queued && !self.removing(e.record.file.id)
        });
        if queued.is_some() || !auto {
            return queued;
        }
        let used = self
            .entries
            .iter()
            .filter(|e| matches!(e.phase, Phase::Received | Phase::Receiving(_)))
            .map(|e| e.record.file.bytes)
            .sum::<u64>();
        self.entries.iter().rposition(|e| {
            e.record.host == host
                && e.phase == Phase::Waiting
                && !self.removing(e.record.file.id)
                && e.record.file.bytes <= AUTO_BYTES
                && used + e.record.file.bytes <= AUTO_TOTAL
        })
    }

    fn start(&mut self, host: &str, auto: bool) -> bool {
        let source = &self.sources[host];
        if source.active.is_some() {
            return false;
        }
        let next = self.next_index(host, auto);
        let Some(index) = next else { return false };
        let entry = &mut self.entries[index];
        entry.phase = Phase::Receiving(0);
        let record = entry.record.clone();
        let id = record.file.id;
        let sender = self.sender(host, source.stop.clone());
        let socket = source.socket.clone();
        let root = self.root.clone();
        let stop = Arc::new(Stop::default());
        self.sources.get_mut(host).unwrap().active = Some(Download {
            id,
            speed: Speed::default(),
            stop: stop.clone(),
        });
        std::thread::spawn(move || {
            let mut last = Instant::now();
            let mut initial = true;
            let latest = LatestProgress::default();
            let result = disk::receive(&stop, &socket, &root, record.clone(), |bytes| {
                stop.check()?;
                let resumed = bytes > 0 && std::mem::take(&mut initial);
                if resumed
                    || bytes == record.file.bytes
                    || last.elapsed() >= Duration::from_millis(100)
                {
                    last = Instant::now();
                    sender.progress(id, &latest, bytes);
                }
                Ok(())
            });
            if !stop.active() && result.is_err() {
                // The on-screen byte count can trail the partial by one progress interval.
                sender.progress(id, &latest, disk::partial_size(&root, &record));
            }
            let received = result.is_ok();
            sender.emit(Event::Complete(id, result));
            if received {
                sender.confirm(&socket, &root, &record, true);
            }
        });
        true
    }

    pub fn poll_window(
        &mut self,
        auto: bool,
        notice: &mut Option<String>,
        tx: &mut rune::Tx,
    ) -> bool {
        let mut changed = false;
        // Apply the existing receipts and pause markers first. While the disk
        // scan runs, the initial snapshot and new offers wait in the channel.
        if let Some(loading) = &self.loading {
            match loading.try_recv() {
                Ok(catalog) => {
                    self.sent.extend(catalog.sent);
                    self.sent_blocked = catalog.sent_blocked;
                    self.entries = catalog.entries;
                    self.paused = catalog.paused;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    *notice = Some(tr!("inbox.readFailed").into());
                }
            }
            self.loading = None;
            changed = true;
        }
        let mut sent_changed = false;
        while let Ok((host, stop, event)) = self.rx.try_recv() {
            if let Event::Sent(id, result) = event {
                self.complete_dispatch(id, result);
                sent_changed = true;
                changed = true;
                continue;
            }
            if let Event::SentBatch { failed } = event {
                if failed == 0 {
                    self.confirmation = Some(tr!("upload.sent").into());
                } else {
                    *notice = Some(plural!("upload.failed", failed));
                }
                changed = true;
                continue;
            }
            if let Event::Removed {
                id,
                partial,
                result,
            } = event
            {
                self.removing.remove(&id);
                self.schedule = true;
                if let Err(e) = result {
                    *notice = Some(tr!("inbox.removeFailed", error = e));
                } else {
                    self.apply_removed(id, partial);
                }
                changed = true;
                continue;
            }
            if let Event::RemovedMany { removed, failed } = event {
                self.schedule = true;
                let removed_count = removed.len();
                for (id, partial) in removed {
                    self.removing.remove(&id);
                    self.apply_removed(id, partial);
                }
                let mut first_error = None;
                for (id, err) in failed {
                    self.removing.remove(&id);
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
                if let Some(error) = first_error {
                    *notice = Some(tr!("inbox.removeFailed", error = error));
                } else if removed_count > 0 {
                    self.confirmation = Some(plural!("inbox.clearedFiles", removed_count));
                }
                changed = true;
                continue;
            }
            if let Event::PathReady(id, action) = event {
                if let Err(error) = self.dispatch_path(id, action, tx) {
                    *notice = Some(error);
                }
                changed = true;
                continue;
            }
            if let Event::Exported(id, target) = event {
                self.mark_read(id);
                self.confirmation = Some(tr!("inbox.saved", path = target.display()));
                changed = true;
                continue;
            }
            if let Event::Notice(message) = event {
                *notice = Some(message);
                changed = true;
                continue;
            }
            let current = self
                .sources
                .get(&host)
                .is_some_and(|s| Arc::ptr_eq(&s.stop, &stop));
            if !current && !matches!(event, Event::Complete(_, Ok(_))) {
                continue;
            }
            changed |= !matches!(event, Event::Progress(..))
                || self.progress_visible.load(Ordering::Relaxed);
            match event {
                Event::Offers(items) => self.offers(&host, items),
                Event::Progress(id, latest) => {
                    let Some(bytes) = latest.lock().unwrap().take() else {
                        continue;
                    };
                    if let Some(download) =
                        self.sources.get_mut(&host).and_then(|s| s.active.as_mut())
                        && download.id == id
                    {
                        download.speed.record(Instant::now(), bytes);
                    }
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.record.file.id == id) {
                        match entry.phase {
                            Phase::Receiving(_) => entry.phase = Phase::Receiving(bytes),
                            Phase::Paused(_) => {
                                entry.phase = Phase::Paused(bytes);
                                self.paused.insert(id, bytes);
                            }
                            _ => {}
                        }
                    }
                }
                Event::Unconfirmed(id, error) => {
                    // A new snapshot, even on this same connection, can
                    // now retry a receipt whose ACK channel went away.
                    let source = self.sources.get_mut(&host).unwrap();
                    if source.confirming.remove(&id) && source.listed.contains(&id) {
                        *notice = Some(tr!("inbox.awaitingAck", error = error));
                    }
                }
                Event::Missing(id) => {
                    let source = &self.sources[&host];
                    if source.listed.contains(&id)
                        && let Some(e) = self.entries.iter_mut().find(|e| e.record.file.id == id)
                        && e.phase == Phase::Received
                    {
                        // A re-imported machine may have a new local ID.
                        e.record.host.clone_from(&host);
                        e.record.machine.clone_from(&source.machine);
                        e.phase = Phase::Failed(tr!("inbox.missingCopy").into());
                        e.unread = false;
                    }
                }
                Event::Complete(id, result) => {
                    self.schedule = true;
                    if current {
                        let source = self.sources.get_mut(&host).unwrap();
                        source.active = None;
                        if result.is_ok() && source.listed.contains(&id) {
                            source.confirming.insert(id);
                        }
                    }
                    match result {
                        Ok(record) => {
                            self.paused.remove(&id);
                            self.entries.retain(|e| e.record.file.id != id);
                            self.entries.insert(
                                0,
                                Entry {
                                    record,
                                    phase: Phase::Received,
                                    unread: true,
                                },
                            );
                        }
                        Err(error) => {
                            if !self.sources[&host].listed.contains(&id) {
                                if let Some(index) = self.entries.iter().position(|e| {
                                    e.record.file.id == id && e.phase != Phase::Received
                                }) {
                                    let stale = self.entries.remove(index);
                                    self.cleanup(vec![stale.record]);
                                }
                            } else if let Some(e) =
                                self.entries.iter_mut().find(|e| e.record.file.id == id)
                            {
                                // A rapid resume may already be queued.
                                if matches!(e.phase, Phase::Receiving(_)) {
                                    e.phase = Phase::Failed(error.to_string());
                                }
                            }
                        }
                    }
                }
                Event::Offline(error) => {
                    let name = &self.sources[&host].machine;
                    *notice = Some(tr!("inbox.offline", name = name, error = error));
                    self.disconnect(&host);
                }
                Event::Notice(_)
                | Event::Sent(..)
                | Event::SentBatch { .. }
                | Event::PathReady(..)
                | Event::Exported(_, _)
                | Event::Removed { .. }
                | Event::RemovedMany { .. } => unreachable!(),
            }
        }
        if sent_changed {
            self.save_dispatches();
        }
        if std::mem::take(&mut self.schedule) || auto != self.auto {
            self.auto = auto;
            for host in self.sources.keys().cloned().collect::<Vec<_>>() {
                changed |= self.start(&host, auto);
            }
        }
        changed
    }

    pub fn mark_read(&mut self, id: TransferId) {
        if let Some(e) = self.find(id)
            && e.unread
        {
            e.unread = false;
            self.enqueue(Change::Read(vec![id]));
        }
    }

    pub fn mark_all_read(&mut self) {
        let mut ids = Vec::new();
        for e in &mut self.entries {
            if std::mem::take(&mut e.unread) {
                ids.push(e.record.file.id);
            }
        }
        if !ids.is_empty() {
            self.enqueue(Change::Read(ids));
        }
    }

    fn apply_removed(&mut self, id: TransferId, partial: bool) {
        self.paused.remove(&id);
        if partial {
            // If a new offer arrived during cleanup, leave it available.
            self.entries.retain_mut(|entry| {
                if entry.record.file.id != id {
                    return true;
                }
                if matches!(entry.phase, Phase::Paused(_)) {
                    entry.phase = Phase::Waiting;
                }
                entry.phase != Phase::Offline
            });
        } else {
            self.entries.retain(|e| e.record.file.id != id);
        }
    }

    pub fn removing(&self, id: TransferId) -> bool {
        self.removing.contains(&id)
    }

    pub fn clearable_received(&self) -> usize {
        self.matching()
            .filter(|e| e.phase == Phase::Received && !self.removing(e.record.file.id))
            .count()
    }

    pub fn clearable_pending(&self) -> usize {
        self.matching()
            .filter(|e| self.is_pending_removable(e) && !self.removing(e.record.file.id))
            .count()
    }

    fn is_pending_removable(&self, e: &Entry) -> bool {
        matches!(
            e.phase,
            Phase::Waiting | Phase::Paused(_) | Phase::Failed(_) | Phase::Queued
        ) || (e.phase == Phase::Offline && e.record.received_at.is_none())
    }

    // Repeating the request (e.g. a double click) must never authorize deletion.
    pub fn request_remove(&mut self, id: TransferId) {
        if self.removable(id).is_some() {
            self.confirm_clear = None;
            self.confirm_remove = Some(id);
        }
    }

    pub fn request_clear_received(&mut self) {
        let ids: Vec<TransferId> = self
            .matching()
            .filter(|e| e.phase == Phase::Received && !self.removing(e.record.file.id))
            .map(|e| e.record.file.id)
            .collect();
        if !ids.is_empty() {
            self.actions = None;
            self.confirm_remove = None;
            self.confirm_clear = Some(ClearRequest::Received(ids));
        }
    }

    pub fn request_clear_sent(&mut self) {
        let ids: Vec<TransferId> = self
            .matching_sent()
            .filter(|e| !matches!(e.status, Delivery::Sending))
            .map(|e| e.id)
            .collect();
        if !ids.is_empty() {
            self.actions = None;
            self.confirm_remove = None;
            self.confirm_clear = Some(ClearRequest::Sent(ids));
        }
    }

    pub fn request_clear_pending(&mut self) {
        let ids: Vec<TransferId> = self
            .matching()
            .filter(|e| self.is_pending_removable(e) && !self.removing(e.record.file.id))
            .map(|e| e.record.file.id)
            .collect();
        if !ids.is_empty() {
            self.actions = None;
            self.confirm_remove = None;
            self.confirm_clear = Some(ClearRequest::Pending(ids));
        }
    }

    fn removable(&self, id: TransferId) -> Option<&Entry> {
        self.entries.iter().find(|e| {
            e.record.file.id == id && (e.phase == Phase::Received || self.is_pending_removable(e))
        })
    }

    fn cancel_offers(&self, jobs: Vec<(Record, Option<PathBuf>)>, batch: bool) {
        let root = self.root.clone();
        let sender = self.sender("", Arc::default());
        std::thread::Builder::new()
            .name("retty-inbox-cancel".into())
            .spawn(move || {
                let mut removed = Vec::with_capacity(jobs.len());
                let mut failed = Vec::new();
                for (record, socket) in jobs {
                    let id = record.file.id;
                    let (partial, result) = if let Some(socket) = socket {
                        let ack =
                            Client::connect(&socket).and_then(|mut c| c.received(&record.file));
                        match ack {
                            Ok(()) => (false, disk::discard_partial(&root, &record)),
                            Err(e) => (false, Err(e)),
                        }
                    } else {
                        (true, disk::discard_partial(&root, &record))
                    };
                    if batch {
                        match result {
                            Ok(()) => removed.push((id, partial)),
                            Err(e) => failed.push((id, e.to_string())),
                        }
                    } else {
                        sender.emit(Event::Removed {
                            id,
                            partial,
                            result,
                        });
                    }
                }
                if batch {
                    sender.emit(Event::RemovedMany { removed, failed });
                }
            })
            .ok();
    }

    pub fn finish_remove(&mut self) {
        if let Some(id) = self.confirm_remove.take() {
            let Some((record, online_pending)) = self.removable(id).map(|e| {
                (
                    e.record.clone(),
                    matches!(
                        e.phase,
                        Phase::Waiting | Phase::Paused(_) | Phase::Failed(_) | Phase::Queued
                    ),
                )
            }) else {
                return;
            };
            if !self.removing.insert(id) {
                return;
            }
            if online_pending {
                let socket = self.sources.get(&record.host).map(|s| s.socket.clone());
                self.cancel_offers(vec![(record, socket)], false);
            } else {
                self.enqueue(Change::Remove(record));
            }
            return;
        }
        let Some(clear) = self.confirm_clear.take() else {
            return;
        };
        match clear {
            ClearRequest::Received(ids) => {
                let mut records = Vec::new();
                for id in ids {
                    if let Some(record) = self
                        .entries
                        .iter()
                        .find(|e| e.record.file.id == id && e.phase == Phase::Received)
                        .map(|e| e.record.clone())
                        && self.removing.insert(id)
                    {
                        records.push(record);
                    }
                }
                if !records.is_empty() {
                    self.enqueue(Change::RemoveMany(records));
                }
            }
            ClearRequest::Sent(ids) => {
                let count = self.remove_sent_ids(&ids);
                if count > 0 {
                    self.confirmation = Some(plural!("inbox.clearedSent", count));
                }
            }
            ClearRequest::Pending(ids) => {
                let mut offline = Vec::new();
                let mut online = Vec::new();
                for id in ids {
                    let Some((record, is_online)) = self
                        .entries
                        .iter()
                        .find(|e| e.record.file.id == id && self.is_pending_removable(e))
                        .map(|e| {
                            (
                                e.record.clone(),
                                matches!(
                                    e.phase,
                                    Phase::Waiting
                                        | Phase::Paused(_)
                                        | Phase::Failed(_)
                                        | Phase::Queued
                                ),
                            )
                        })
                    else {
                        continue;
                    };
                    if !self.removing.insert(id) {
                        continue;
                    }
                    if is_online {
                        let socket = self.sources.get(&record.host).map(|s| s.socket.clone());
                        online.push((record, socket));
                    } else {
                        offline.push(record);
                    }
                }
                if !offline.is_empty() {
                    self.enqueue(Change::RemoveMany(offline));
                }
                if !online.is_empty() {
                    self.cancel_offers(online, true);
                }
            }
        }
    }

    pub fn export(&mut self, id: TransferId, source: PathBuf, target: PathBuf) {
        let sender = self.sender("", Arc::default());
        std::thread::spawn(move || {
            sender.emit(match disk::export(&source, &target) {
                Ok(()) => Event::Exported(id, target),
                Err(e) => Event::Notice(tr!("inbox.exportFailed", error = e)),
            });
        });
    }
}

#[cfg(test)]
mod tests;
