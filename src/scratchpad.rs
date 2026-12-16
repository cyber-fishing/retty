//! Right-drawer Markdown Scratchpad: keeps Agent incoming notes (`notes`) and
//! user-composed Markdown Notepads (`drafts`) as two completely independent
//! histories. Supports GFM, LaTeX math, Mermaid, cross-machine bundled images,
//! drag-and-drop attachments, and clean injection into the focused terminal
//! without auto-submitting Enter.

use crate::terminal::{SharedWaker, wake};
use rune::{Image, ImageCache, TextEdit};
use rune_kit_core::ImageZoom;
use std::collections::HashMap;
#[cfg(any(unix, test))]
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
#[cfg(unix)]
use std::sync::{Arc, Mutex, atomic::AtomicBool, atomic::Ordering};
#[cfg(unix)]
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

/// Above this UTF-8 byte length, injection automatically stages a managed `.md` file
/// and inserts only its validated path so TUI composers do not choke on giant pastes.
pub(crate) const LONG_DRAFT_BYTES: usize = 2048;

const MAX_LOCAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DECODED_IMAGES: usize = 64;
const DEFAULT_SPLIT_RATIO: f32 = 0.46;
const MIN_SPLIT_RATIO: f32 = 0.24;
const MAX_SPLIT_RATIO: f32 = 0.76;

#[cfg(unix)]
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Active view mode inside a user Notepad draft.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Preview,
    #[default]
    Edit,
}

/// Active pane when the Scratchpad is in narrow single-column mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    Messages,
    #[default]
    Drafts,
}

/// Active layout when the Scratchpad is expanded to full-window workspace mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WideLayout {
    MessagesOnly,
    #[default]
    Split,
    DraftsOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachmentStatus {
    #[cfg_attr(not(unix), allow(dead_code))]
    Uploading,
    Ready(String),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub id: u64,
    pub name: String,
    pub source_path: PathBuf,
    pub target_host: String,
    pub is_image: bool,
    pub status: AttachmentStatus,
    #[cfg(unix)]
    cancel: crate::upload::Cancellation,
}

/// Read-only incoming message pushed by an Agent (`retty note`) or opened from Inbox.
#[derive(Clone, Debug)]
pub struct StoredNote {
    pub id: String,
    #[cfg(unix)]
    pub host: String,
    pub machine: String,
    pub title: String,
    pub body: String,
    pub session_id: Option<String>,
    #[cfg(unix)]
    pub created_at: u64,
    pub read: bool,
    /// Optional base directory for resolving relative images when opened from a local `.md` file.
    #[cfg(unix)]
    pub base_dir: Option<PathBuf>,
    #[cfg(unix)]
    pub daemon_note_id: Option<retty_daemon::NoteId>,
    #[cfg(unix)]
    pub images: Vec<retty_daemon::NoteImage>,
}

/// User-authored Notepad tab with its own text, preview mode, attachments, and send history.
#[derive(Clone, Debug)]
pub struct Draft {
    pub id: u64,
    pub title: String,
    pub edit: TextEdit,
    pub mode: Mode,
    pub attachments: Vec<Attachment>,
    pub deliver_as_file: bool,
    pub injected_count: u32,
}

impl Draft {
    fn blank(id: u64) -> Self {
        Self {
            id,
            title: String::new(),
            edit: TextEdit::new(""),
            mode: Mode::Edit,
            attachments: Vec::new(),
            deliver_as_file: false,
            injected_count: 0,
        }
    }

    pub fn effective_as_file(&self) -> bool {
        self.deliver_as_file || self.edit.text.len() > LONG_DRAFT_BYTES
    }

    pub fn is_empty(&self) -> bool {
        self.edit.text.trim().is_empty() && self.attachments.is_empty()
    }

    pub fn has_uploading_attachments(&self) -> bool {
        self.attachments
            .iter()
            .any(|a| matches!(a.status, AttachmentStatus::Uploading))
    }

    /// Derives a concise tab label from the first non-empty line, explicit title, or fallback.
    pub fn display_title(&self, fallback_prefix: &str) -> String {
        if let Some(first) = self
            .edit
            .text
            .lines()
            .map(clean_heading_line)
            .find(|line| !line.is_empty())
        {
            return truncate_chars(&first, 24);
        }
        let explicit = self.title.trim();
        if !explicit.is_empty() {
            return truncate_chars(explicit, 24);
        }
        format!("{fallback_prefix} {}", self.id)
    }
}

fn clean_heading_line(line: &str) -> String {
    let mut s = line.trim();
    loop {
        if let Some(rest) = s.strip_prefix('#') {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix('>') {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- [ ] ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- [x] ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- [X] ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("* ") {
            s = rest.trim_start();
        } else {
            break;
        }
    }
    s.trim().to_owned()
}

fn truncate_chars(s: &str, limit: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[derive(Clone, Debug)]
pub struct ZoomTarget {
    pub src: String,
    pub alt: String,
    pub image: Image,
}

#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct StagedInjection {
    pub terminal: usize,
    pub session_instance: u64,
    pub draft_id: u64,
    pub result: Result<String, String>,
}

pub(crate) struct PollResult {
    pub changed: bool,
    pub arrived: Option<String>,
    #[cfg(unix)]
    pub staged: Vec<StagedInjection>,
}

enum Event {
    #[cfg(unix)]
    Notes {
        host: String,
        machine: String,
        notes: Vec<retty_daemon::Note>,
    },
    #[cfg(unix)]
    ImageLoaded {
        key: String,
        bytes: Result<Vec<u8>, String>,
    },
    #[cfg_attr(not(unix), allow(dead_code))]
    AttachmentDone {
        id: u64,
        result: Result<String, String>,
    },
    #[cfg(unix)]
    StagedDraftDone(StagedInjection),
}

#[cfg(unix)]
#[derive(Default)]
struct Stop {
    stopped: AtomicBool,
    stream: Mutex<Option<retty_daemon::ShutdownHandle>>,
}

#[cfg(unix)]
impl Stop {
    fn active(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }
    fn register(&self, handle: retty_daemon::ShutdownHandle) -> std::io::Result<()> {
        if !self.active() {
            let _ = handle.shutdown();
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        *self.stream.lock().unwrap() = Some(handle);
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for Stop {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(handle) = self.stream.lock().unwrap().take() {
            let _ = handle.shutdown();
        }
    }
}

#[cfg(unix)]
struct NoteSource {
    socket: PathBuf,
    stop: Arc<Stop>,
}

pub struct Scratchpad {
    pub pane: Pane,
    pub wide: bool,
    pub wide_layout: WideLayout,
    pub split_ratio: f32,
    pub split_width: f32,
    split_drag_start: Option<f32>,
    pub notes: Vec<StoredNote>,
    pub active_note: Option<String>,
    pub drafts: Vec<Draft>,
    pub active_draft: u64,
    pub drop_hover: bool,
    pub injecting: bool,
    pub zoom: ImageZoom,
    pub zoom_target: Option<ZoomTarget>,
    image_cache: ImageCache,
    decoded_images: HashMap<String, Image>,
    #[cfg(unix)]
    fetching_images: HashSet<String>,
    #[cfg(any(unix, test))]
    known_ids: HashSet<String>,
    #[cfg(unix)]
    sources: HashMap<String, NoteSource>,
    #[cfg_attr(not(unix), allow(dead_code))]
    tx: Sender<Event>,
    rx: Receiver<Event>,
    wake: SharedWaker,
    next_attachment_id: u64,
    next_draft_id: u64,
}

impl Scratchpad {
    pub fn new(waker: SharedWaker) -> Self {
        let (tx, rx) = mpsc::channel();
        let wake_clone = waker.clone();
        let image_cache = ImageCache::new(std::sync::Arc::new(move || wake(&wake_clone)));
        Self {
            pane: Pane::Drafts,
            wide: false,
            wide_layout: WideLayout::Split,
            split_ratio: DEFAULT_SPLIT_RATIO,
            split_width: 0.0,
            split_drag_start: None,
            notes: Vec::new(),
            active_note: None,
            drafts: vec![Draft::blank(1)],
            active_draft: 1,
            drop_hover: false,
            injecting: false,
            zoom: ImageZoom::new(),
            zoom_target: None,
            image_cache,
            decoded_images: HashMap::new(),
            #[cfg(unix)]
            fetching_images: HashSet::new(),
            #[cfg(any(unix, test))]
            known_ids: HashSet::new(),
            #[cfg(unix)]
            sources: HashMap::new(),
            tx,
            rx,
            wake: waker,
            next_attachment_id: 1,
            next_draft_id: 2,
        }
    }

    pub fn set_waker(&mut self, waker: SharedWaker) {
        self.wake = waker.clone();
        self.image_cache = ImageCache::new(std::sync::Arc::new(move || wake(&waker)));
        self.decoded_images.clear();
        #[cfg(unix)]
        self.fetching_images.clear();
    }

    pub fn unread(&self) -> usize {
        self.notes.iter().filter(|n| !n.read).count()
    }

    pub fn active_note_ref(&self) -> Option<&StoredNote> {
        let id = self.active_note.as_deref()?;
        self.notes.iter().find(|n| n.id == id)
    }

    pub fn active_draft(&self) -> &Draft {
        self.drafts
            .iter()
            .find(|d| d.id == self.active_draft)
            .unwrap_or(&self.drafts[0])
    }

    pub fn active_draft_mut(&mut self) -> &mut Draft {
        let id = self.active_draft;
        let idx = self.drafts.iter().position(|d| d.id == id).unwrap_or(0);
        &mut self.drafts[idx]
    }

    pub fn effective_as_file(&self) -> bool {
        self.active_draft().effective_as_file()
    }

    pub fn can_shortcut_inject(&self) -> bool {
        if self.wide {
            self.wide_layout != WideLayout::MessagesOnly
        } else {
            self.pane == Pane::Drafts
        }
    }

    pub fn messages_visible(&self) -> bool {
        if self.wide {
            self.wide_layout != WideLayout::DraftsOnly
        } else {
            self.pane == Pane::Messages
        }
    }

    /// Called when the Scratchpad drawer opens. If unread AI notes exist, focuses the
    /// AI Messages view (while leaving all user drafts untouched) and marks the active note read.
    pub fn on_open(&mut self) {
        if self.unread() > 0 {
            if self.active_note.is_none()
                && let Some(first) = self.notes.first()
            {
                self.active_note = Some(first.id.clone());
            }
            self.pane = Pane::Messages;
            if self.wide && self.wide_layout == WideLayout::DraftsOnly {
                self.wide_layout = WideLayout::Split;
            }
        } else if self.notes.is_empty() {
            self.pane = Pane::Drafts;
        }
        if self.messages_visible() {
            self.mark_active_read();
            self.prefetch_active_note_images();
        }
    }

    pub fn select_pane(&mut self, pane: Pane) {
        self.pane = pane;
        self.zoom_target = None;
        if pane == Pane::Messages {
            if self.active_note.is_none()
                && let Some(first) = self.notes.first()
            {
                self.active_note = Some(first.id.clone());
            }
            self.mark_active_read();
            self.prefetch_active_note_images();
        }
    }

    pub fn set_wide_layout(&mut self, layout: WideLayout) {
        self.wide_layout = layout;
        self.zoom_target = None;
        if layout != WideLayout::DraftsOnly {
            if self.active_note.is_none()
                && let Some(first) = self.notes.first()
            {
                self.active_note = Some(first.id.clone());
            }
            self.mark_active_read();
            self.prefetch_active_note_images();
        }
    }

    pub fn toggle_wide(&mut self) {
        self.wide = !self.wide;
        self.split_drag_start = None;
        if self.wide && self.wide_layout != WideLayout::DraftsOnly {
            if self.active_note.is_none()
                && let Some(first) = self.notes.first()
            {
                self.active_note = Some(first.id.clone());
            }
            self.mark_active_read();
            self.prefetch_active_note_images();
        }
    }

    pub fn resize_split(&mut self, drag: &rune::Drag) {
        let width = self.split_width.max(320.0);
        match drag.phase {
            rune::Phase::Down => self.split_drag_start = Some(self.split_ratio),
            rune::Phase::Move => {
                if let Some(start) = self.split_drag_start {
                    self.split_ratio =
                        (start + drag.dx / width).clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
                }
            }
            rune::Phase::Up => {
                if let Some(start) = self.split_drag_start.take() {
                    if drag.cancelled() {
                        self.split_ratio = start;
                    } else if drag.clicks >= 2 && drag.dx.abs() < 4.0 {
                        self.split_ratio = DEFAULT_SPLIT_RATIO;
                    }
                }
            }
        }
    }

    fn ensure_drafts_visible(&mut self) {
        self.pane = Pane::Drafts;
        if self.wide && self.wide_layout == WideLayout::MessagesOnly {
            self.wide_layout = WideLayout::Split;
        }
    }

    /// Starts watching notes pushed by a local or remote Retty daemon.
    #[cfg(unix)]
    pub fn watch(&mut self, host: &str, machine: &str, socket: PathBuf) {
        if self.sources.get(host).is_some_and(|s| s.socket == socket) {
            return;
        }
        self.disconnect(host);
        let stop = Arc::new(Stop::default());
        self.sources.insert(
            host.into(),
            NoteSource {
                socket: socket.clone(),
                stop: stop.clone(),
            },
        );
        let host_id = host.to_owned();
        let machine_name = machine.to_owned();
        let tx = self.tx.clone();
        let waker = self.wake.clone();
        std::thread::Builder::new()
            .name(format!("retty-notes-{host_id}"))
            .spawn(move || {
                let mut failures = 0u64;
                while stop.active() {
                    let start = Instant::now();
                    let result = (|| -> std::io::Result<bool> {
                        let mut client = retty_daemon::Client::connect(&socket)?;
                        let info = client.hello()?;
                        if !info.supports_notes() {
                            return Ok(false);
                        }
                        drop(client);
                        let mut sub = retty_daemon::Client::subscribe_notes(&socket)?;
                        stop.register(sub.shutdown_handle()?)?;
                        while stop.active() {
                            let notes = sub.recv()?;
                            let _ = tx.send(Event::Notes {
                                host: host_id.clone(),
                                machine: machine_name.clone(),
                                notes,
                            });
                            wake(&waker);
                        }
                        Ok(true)
                    })();
                    stop.stream.lock().unwrap().take();
                    match result {
                        Ok(false) | Ok(true) => break,
                        Err(_) => {
                            if !stop.active() {
                                break;
                            }
                            if start.elapsed() > Duration::from_secs(30) {
                                failures = 0;
                            }
                            failures += 1;
                            if failures >= 3 || !socket.exists() {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(250 * failures));
                        }
                    }
                }
            })
            .ok();
    }

    #[cfg(unix)]
    pub fn disconnect(&mut self, host: &str) {
        if let Some(source) = self.sources.remove(host) {
            source.stop.stopped.store(true, Ordering::Release);
            if let Some(handle) = source.stop.stream.lock().unwrap().take() {
                let _ = handle.shutdown();
            }
        }
    }

    #[cfg(unix)]
    pub fn watching(&self, host: &str) -> bool {
        self.sources.contains_key(host)
    }

    /// Selects an Agent incoming note for read-only viewing. NEVER overwrites user drafts.
    pub fn select_note(&mut self, id: &str) {
        let Some(idx) = self.notes.iter().position(|n| n.id == id) else {
            return;
        };
        self.notes[idx].read = true;
        self.active_note = Some(id.to_owned());
        self.pane = Pane::Messages;
        self.zoom_target = None;
        self.prefetch_active_note_images();
    }

    /// Opens an existing local Markdown file (for example from the desktop Inbox) in the
    /// read-only Messages stream without overwriting any user draft.
    #[cfg(unix)]
    pub fn open_markdown_file(
        &mut self,
        path: &Path,
        title: &str,
        host: &str,
        machine: &str,
    ) -> Result<(), String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
            return Err(tr!("scratchpad.fileTooLarge").into());
        }
        let body = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let id = format!("file:{}", path.display());
        #[cfg(unix)]
        let base_dir = path.parent().map(Path::to_path_buf);
        self.notes.retain(|n| n.id != id);
        self.notes.insert(
            0,
            StoredNote {
                id: id.clone(),
                host: host.to_owned(),
                machine: machine.to_owned(),
                title: title.to_owned(),
                body,
                session_id: None,
                created_at: now_secs(),
                read: true,
                #[cfg(unix)]
                base_dir,
                #[cfg(unix)]
                daemon_note_id: None,
                #[cfg(unix)]
                images: Vec::new(),
            },
        );
        self.known_ids.insert(id.clone());
        self.select_note(&id);
        Ok(())
    }

    /// Creates a brand-new blank Notepad tab in Drafts history and selects it.
    pub fn new_draft(&mut self) -> u64 {
        let id = self.next_draft_id;
        self.next_draft_id += 1;
        self.drafts.push(Draft::blank(id));
        self.active_draft = id;
        self.ensure_drafts_visible();
        self.zoom_target = None;
        id
    }

    /// Opens a fresh blank Notepad for replying after reading an Agent message. Reuses
    /// the current draft only if it is already untouched (empty, untitled, unsent).
    pub fn reply_in_new_draft(&mut self) -> u64 {
        let current = self.active_draft();
        if current.is_empty() && current.injected_count == 0 && current.title.trim().is_empty() {
            let id = current.id;
            self.active_draft_mut().mode = Mode::Edit;
            self.ensure_drafts_visible();
            self.zoom_target = None;
            id
        } else {
            self.new_draft()
        }
    }

    /// Clones an Agent message into a new editable Notepad tab without modifying the
    /// original read-only AI message.
    pub fn fork_note_to_draft(&mut self, note_id: &str) -> Option<u64> {
        let note = self.notes.iter().find(|n| n.id == note_id)?.clone();
        let id = self.next_draft_id;
        self.next_draft_id += 1;
        self.drafts.push(Draft {
            id,
            title: note.title,
            edit: TextEdit::new(&note.body),
            mode: Mode::Edit,
            attachments: Vec::new(),
            deliver_as_file: false,
            injected_count: 0,
        });
        self.active_draft = id;
        self.ensure_drafts_visible();
        self.zoom_target = None;
        Some(id)
    }

    pub fn select_draft(&mut self, id: u64) {
        if self.drafts.iter().any(|d| d.id == id) {
            self.active_draft = id;
            self.ensure_drafts_visible();
            self.zoom_target = None;
        }
    }

    pub fn close_draft(&mut self, id: u64) {
        let Some(pos) = self.drafts.iter().position(|d| d.id == id) else {
            return;
        };
        let removed = self.drafts.remove(pos);
        #[cfg(unix)]
        for att in &removed.attachments {
            att.cancel.cancel();
        }
        let _ = removed;
        if self.drafts.is_empty() {
            let fresh = self.next_draft_id;
            self.next_draft_id += 1;
            self.drafts.push(Draft::blank(fresh));
            self.active_draft = fresh;
        } else if self.active_draft == id {
            let next_idx = pos.min(self.drafts.len() - 1);
            self.active_draft = self.drafts[next_idx].id;
        }
        self.zoom_target = None;
    }

    pub fn clear_drafts(&mut self) {
        #[cfg(unix)]
        for draft in &self.drafts {
            for att in &draft.attachments {
                att.cancel.cancel();
            }
        }
        self.drafts.clear();
        let fresh = self.next_draft_id;
        self.next_draft_id += 1;
        self.drafts.push(Draft::blank(fresh));
        self.active_draft = fresh;
        self.zoom_target = None;
    }

    pub fn mark_draft_injected(&mut self, id: u64) {
        if let Some(draft) = self.drafts.iter_mut().find(|d| d.id == id) {
            draft.injected_count = draft.injected_count.saturating_add(1);
        }
    }

    /// Appends a lightweight Markdown template snippet into the active draft in Edit mode.
    pub fn append_markdown_snippet(&mut self, snippet: &str) {
        let draft = self.active_draft_mut();
        let mut text = draft.edit.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(snippet);
        draft.edit = TextEdit::new(&text);
        draft.mode = Mode::Edit;
    }

    pub fn toggle_active_note_task(&mut self, offset: usize, checked: bool) {
        let Some(id) = self.active_note.as_deref() else {
            return;
        };
        if let Some(note) = self.notes.iter_mut().find(|n| n.id == id)
            && let Some(updated) = toggle_task_checkbox(&note.body, offset, checked)
        {
            note.body = updated;
        }
    }

    pub fn toggle_active_draft_task(&mut self, offset: usize, checked: bool) {
        let draft = self.active_draft_mut();
        if let Some(updated) = toggle_task_checkbox(&draft.edit.text, offset, checked) {
            draft.edit = TextEdit::new(&updated);
        }
    }

    pub fn delete_note(&mut self, id: &str) {
        #[cfg(unix)]
        let daemon_target = self.notes.iter().find(|n| n.id == id).and_then(|n| {
            let note_id = n.daemon_note_id?;
            let socket = self.sources.get(&n.host)?.socket.clone();
            Some((socket, note_id))
        });
        self.notes.retain(|n| n.id != id);
        if self.active_note.as_deref() == Some(id) {
            if let Some(next) = self.notes.first().map(|n| n.id.clone()) {
                self.active_note = Some(next);
                self.mark_active_read();
                self.prefetch_active_note_images();
            } else {
                self.active_note = None;
            }
        }
        #[cfg(unix)]
        if let Some((socket, note_id)) = daemon_target {
            std::thread::spawn(move || {
                if let Ok(mut client) = retty_daemon::Client::connect(&socket) {
                    let _ = client.delete_note(note_id);
                }
            });
        }
    }

    pub fn clear_notes(&mut self) {
        #[cfg(unix)]
        let sockets: Vec<PathBuf> = self.sources.values().map(|s| s.socket.clone()).collect();
        self.notes.clear();
        self.active_note = None;
        self.zoom_target = None;
        #[cfg(unix)]
        for socket in sockets {
            std::thread::spawn(move || {
                if let Ok(mut client) = retty_daemon::Client::connect(&socket) {
                    let _ = client.clear_notes();
                }
            });
        }
    }

    pub fn mark_active_read(&mut self) {
        if let Some(id) = self.active_note.as_deref()
            && let Some(note) = self.notes.iter_mut().find(|n| n.id == id)
        {
            note.read = true;
        }
    }

    pub fn remove_attachment(&mut self, id: u64) {
        for draft in &mut self.drafts {
            if let Some(pos) = draft.attachments.iter().position(|a| a.id == id) {
                let removed = draft.attachments.remove(pos);
                #[cfg(unix)]
                removed.cancel.cancel();
                let _ = removed;
                return;
            }
        }
    }

    #[cfg(all(test, unix))]
    pub fn clear_active_attachments(&mut self) {
        let draft = self.active_draft_mut();
        #[cfg(unix)]
        for att in &draft.attachments {
            att.cancel.cancel();
        }
        draft.attachments.clear();
    }

    /// Inserts a ready attachment path (or `![name](path)` for images) at the end of the active draft.
    pub fn insert_attachment_into_draft(&mut self, id: u64) {
        let draft = self.active_draft_mut();
        let Some(att) = draft.attachments.iter().find(|a| a.id == id) else {
            return;
        };
        let AttachmentStatus::Ready(path) = &att.status else {
            return;
        };
        let snippet = if att.is_image {
            format!("![{}](<{}>)", att.name, path)
        } else {
            path.clone()
        };
        let mut text = draft.edit.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&snippet);
        draft.edit = TextEdit::new(&text);
    }

    /// Stages dropped local files onto the currently active draft (local validation or
    /// remote upload) and pre-decodes local images for immediate preview.
    #[cfg(unix)]
    pub fn stage_dropped_files(
        &mut self,
        files: Vec<PathBuf>,
        target_host: String,
        remote_target: Option<crate::upload::Target>,
    ) {
        self.ensure_drafts_visible();
        for file in files {
            let name = file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_owned();
            let is_image = is_image_path(&file);
            let id = self.next_attachment_id;
            self.next_attachment_id += 1;

            if is_image {
                self.load_local_image_into_cache(&file);
            }

            let cancel = crate::upload::Cancellation::default();
            if let Some(target) = remote_target.clone() {
                self.active_draft_mut().attachments.push(Attachment {
                    id,
                    name,
                    source_path: file.clone(),
                    target_host: target_host.clone(),
                    is_image,
                    status: AttachmentStatus::Uploading,
                    cancel: cancel.clone(),
                });
                let tx = self.tx.clone();
                let waker = self.wake.clone();
                std::thread::Builder::new()
                    .name(format!("retty-scratch-upload-{id}"))
                    .spawn(move || {
                        let result = (|| -> Result<String, String> {
                            crate::upload::check_file(&file)?;
                            let (remote_path, _) =
                                target.send_file_cancellable(&file, false, &cancel)?;
                            Ok(remote_path)
                        })();
                        let _ = tx.send(Event::AttachmentDone { id, result });
                        wake(&waker);
                    })
                    .ok();
            } else {
                let status = match (|| -> Result<String, String> {
                    crate::upload::check_file(&file)?;
                    let path_str = file
                        .to_str()
                        .filter(|s| !s.chars().any(char::is_control))
                        .ok_or_else(|| tr!("upload.invalidFile").to_owned())?;
                    Ok(path_str.to_owned())
                })() {
                    Ok(path) => AttachmentStatus::Ready(path),
                    Err(err) => AttachmentStatus::Failed(err),
                };
                self.active_draft_mut().attachments.push(Attachment {
                    id,
                    name,
                    source_path: file,
                    target_host: target_host.clone(),
                    is_image,
                    status,
                    cancel,
                });
            }
        }
    }

    #[cfg(not(unix))]
    pub fn stage_dropped_files(&mut self, files: Vec<PathBuf>, target_host: String) {
        self.ensure_drafts_visible();
        for file in files {
            let name = file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_owned();
            let is_image = is_image_path(&file);
            let id = self.next_attachment_id;
            self.next_attachment_id += 1;
            if is_image {
                self.load_local_image_into_cache(&file);
            }
            let status = match std::fs::metadata(&file) {
                Ok(m) if m.is_file() => match file.to_str() {
                    Some(s) if !s.chars().any(char::is_control) => {
                        AttachmentStatus::Ready(s.to_owned())
                    }
                    _ => AttachmentStatus::Failed(tr!("upload.invalidFile").into()),
                },
                _ => AttachmentStatus::Failed(tr!("upload.invalidFile").into()),
            };
            self.active_draft_mut().attachments.push(Attachment {
                id,
                name,
                source_path: file,
                target_host: target_host.clone(),
                is_image,
                status,
            });
        }
    }

    fn load_local_image_into_cache(&mut self, path: &Path) {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOCAL_IMAGE_BYTES {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let key = path.to_string_lossy().into_owned();
        let img = self.image_cache.load(bytes);
        self.insert_decoded_image(key, img);
    }

    fn insert_decoded_image(&mut self, key: String, image: Image) {
        if self.decoded_images.len() >= MAX_DECODED_IMAGES
            && !self.decoded_images.contains_key(&key)
        {
            self.decoded_images.clear();
        }
        self.decoded_images.insert(key, image);
    }

    /// Triggers background fetches for any bundled images on the currently active daemon note.
    pub fn prefetch_active_note_images(&mut self) {
        #[cfg(unix)]
        {
            let Some(note) = self.active_note_ref().cloned() else {
                return;
            };
            let Some(daemon_note_id) = note.daemon_note_id else {
                if let Some(base) = note.base_dir.as_deref() {
                    for src in retty_daemon::notes::extract_local_images(&note.body) {
                        let raw = src.strip_prefix("file://").unwrap_or(&src);
                        let candidate = Path::new(raw);
                        let resolved = if candidate.is_absolute() {
                            candidate.to_path_buf()
                        } else {
                            base.join(candidate)
                        };
                        if !self.decoded_images.contains_key(&src)
                            && let Ok(meta) = std::fs::metadata(&resolved)
                            && meta.is_file()
                            && meta.len() > 0
                            && meta.len() <= MAX_LOCAL_IMAGE_BYTES
                            && let Ok(bytes) = std::fs::read(&resolved)
                        {
                            let img = self.image_cache.load(bytes);
                            self.insert_decoded_image(src, img);
                        }
                    }
                }
                return;
            };
            let Some(socket) = self.sources.get(&note.host).map(|s| s.socket.clone()) else {
                return;
            };
            for img in &note.images {
                let key = img.sha256.clone();
                if self.decoded_images.contains_key(&key) || self.fetching_images.contains(&key) {
                    continue;
                }
                self.fetching_images.insert(key.clone());
                let socket = socket.clone();
                let sha256 = img.sha256.clone();
                let bytes = img.bytes;
                let tx = self.tx.clone();
                let waker = self.wake.clone();
                std::thread::Builder::new()
                    .name("retty-note-image".into())
                    .spawn(move || {
                        let res = retty_daemon::Client::fetch_note_image(
                            &socket,
                            daemon_note_id,
                            &sha256,
                            bytes,
                        )
                        .map_err(|e| e.to_string());
                        let _ = tx.send(Event::ImageLoaded { key, bytes: res });
                        wake(&waker);
                    })
                    .ok();
            }
        }
    }

    /// Resolves an image referenced by a specific Agent incoming note.
    #[cfg(unix)]
    pub fn resolve_note_image(&self, note: &StoredNote, src: &str) -> Option<Image> {
        if let Some(meta) = note.images.iter().find(|i| i.src == src)
            && let Some(img) = self.decoded_images.get(&meta.sha256)
        {
            return Some(img.clone());
        }
        self.decoded_images.get(src).cloned()
    }

    /// Resolves an image referenced by a specific user Draft (including its dropped attachments).
    pub fn resolve_draft_image(&self, draft: &Draft, src: &str) -> Option<Image> {
        if let Some(img) = self.decoded_images.get(src) {
            return Some(img.clone());
        }
        for att in &draft.attachments {
            if !att.is_image {
                continue;
            }
            let matches_ready = matches!(&att.status, AttachmentStatus::Ready(p) if p == src);
            let matches_source = att.source_path.to_str() == Some(src);
            if matches_ready || matches_source || att.name == src {
                let key = att.source_path.to_string_lossy();
                if let Some(img) = self.decoded_images.get(key.as_ref()) {
                    return Some(img.clone());
                }
            }
        }
        None
    }

    /// Convenience resolver checking the active note, decoded cache, and active draft attachments.
    #[cfg(all(test, unix))]
    pub fn resolve_image(&self, src: &str) -> Option<Image> {
        if let Some(note) = self.active_note_ref()
            && let Some(img) = self.resolve_note_image(note, src)
        {
            return Some(img);
        }
        self.resolve_draft_image(self.active_draft(), src)
    }

    /// Composes the clean text injected into the focused terminal from the active Draft:
    /// exact user draft plus any ready attachment paths not already referenced in the draft.
    /// Never adds boilerplate and never appends a trailing Enter.
    pub fn build_injection_text(&self) -> Result<(u64, String), String> {
        let draft = self.active_draft();
        if draft.has_uploading_attachments() {
            return Err(tr!("scratchpad.uploadingBusy").into());
        }
        let body = draft.edit.text.trim_end_matches('\0');
        let mut extra_paths = Vec::new();
        for att in &draft.attachments {
            if let AttachmentStatus::Ready(path) = &att.status
                && !body.contains(path.as_str())
            {
                extra_paths.push(quote_path_for_shell(path));
            }
        }
        let trimmed = body.trim();
        if trimmed.is_empty() && extra_paths.is_empty() {
            return Err(tr!("scratchpad.empty").into());
        }
        if trimmed.is_empty() {
            return Ok((draft.id, extra_paths.join(" ")));
        }
        if extra_paths.is_empty() {
            return Ok((draft.id, body.to_owned()));
        }
        let mut combined = body.to_owned();
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push('\n');
        combined.push_str(&extra_paths.join(" "));
        Ok((draft.id, combined))
    }

    /// Spawns background staging of a long Scratchpad draft to a remote daemon cache `.md` file.
    #[cfg(unix)]
    pub(crate) fn stage_remote_draft(
        &mut self,
        terminal: usize,
        session_instance: u64,
        draft_id: u64,
        content: String,
        target: crate::upload::Target,
    ) {
        self.injecting = true;
        let tx = self.tx.clone();
        let waker = self.wake.clone();
        std::thread::Builder::new()
            .name("retty-scratch-stage".into())
            .spawn(move || {
                let cancel = crate::upload::Cancellation::default();
                let result = target
                    .stage_bytes_cancellable(content.as_bytes(), "scratchpad.md", &cancel)
                    .map(|p| quote_path_for_shell(&p));
                let _ = tx.send(Event::StagedDraftDone(StagedInjection {
                    terminal,
                    session_instance,
                    draft_id,
                    result,
                }));
                wake(&waker);
            })
            .ok();
    }

    /// Writes a long Scratchpad draft into a private local cache `.md` file and returns
    /// its safely quoted path.
    pub(crate) fn stage_local_draft(content: &str) -> Result<String, String> {
        #[cfg(unix)]
        {
            if let Ok(path) = retty_daemon::cache::put("scratchpad.md", content.as_bytes())
                && let Some(path_str) = path.to_str()
            {
                return Ok(quote_path_for_shell(path_str));
            }
            use std::io::Write as _;
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            let uid = nix::unistd::Uid::effective().as_raw();
            let dir = std::env::temp_dir().join(format!("retty-scratch-{uid}"));
            if !dir.exists() {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)
                    .map_err(|e| e.to_string())?;
            }
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let entry_dir = dir.join(stamp.to_string());
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&entry_dir)
                .map_err(|e| e.to_string())?;
            let path = entry_dir.join("scratchpad.md");
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|e| e.to_string())?;
            file.write_all(content.as_bytes())
                .map_err(|e| e.to_string())?;
            let path_str = path
                .to_str()
                .ok_or_else(|| tr!("upload.invalidFile").to_owned())?;
            Ok(quote_path_for_shell(path_str))
        }
        #[cfg(not(unix))]
        {
            let dir = std::env::temp_dir().join("retty-scratchpad");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let path = dir.join(format!("scratchpad-{stamp}.md"));
            std::fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
            let path_str = path
                .to_str()
                .ok_or_else(|| tr!("upload.invalidFile").to_owned())?;
            Ok(quote_path_for_shell(path_str))
        }
    }

    /// Polls background note streams, image downloads, attachment uploads, and staged injections.
    pub(crate) fn poll(&mut self, scratchpad_visible: bool) -> PollResult {
        #[cfg(not(unix))]
        let _ = scratchpad_visible;
        let mut changed = false;
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut arrived: Option<String> = None;
        #[cfg(unix)]
        let mut staged = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            changed = true;
            match event {
                #[cfg(unix)]
                Event::Notes {
                    host,
                    machine,
                    notes,
                } => {
                    let prev_read: HashMap<String, bool> = self
                        .notes
                        .iter()
                        .filter(|n| n.host == host)
                        .map(|n| (n.id.clone(), n.read))
                        .collect();
                    let mut newest_unseen: Option<(String, String)> = None;
                    let mut merged: Vec<StoredNote> = self
                        .notes
                        .iter()
                        .filter(|n| n.host != host || n.daemon_note_id.is_none())
                        .cloned()
                        .collect();
                    for note in notes {
                        let key = format!("{host}:{}", note.id);
                        let is_new = self.known_ids.insert(key.clone());
                        let was_read = prev_read.get(&key).copied().unwrap_or(false);
                        if is_new && newest_unseen.is_none() {
                            newest_unseen = Some((key.clone(), note.title.clone()));
                        }
                        merged.push(StoredNote {
                            id: key,
                            host: host.clone(),
                            machine: machine.clone(),
                            title: note.title,
                            body: note.body,
                            session_id: note.session_id.map(|s| s.to_string()),
                            created_at: note.created_at,
                            read: was_read,
                            base_dir: None,
                            daemon_note_id: Some(note.id),
                            images: note.images,
                        });
                    }
                    merged.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
                    self.notes = merged;

                    if let Some((new_id, new_title)) = newest_unseen {
                        arrived = Some(new_title);
                        // Select newest AI note in the Messages stream only — NEVER interrupt
                        // or overwrite any user Notepad draft!
                        self.active_note = Some(new_id.clone());
                        let viewing_messages = scratchpad_visible && self.messages_visible();
                        if let Some(n) = self.notes.iter_mut().find(|n| n.id == new_id) {
                            n.read = viewing_messages;
                        }
                        self.prefetch_active_note_images();
                    } else if self.active_note.is_some() {
                        self.prefetch_active_note_images();
                    }
                }
                #[cfg(unix)]
                Event::ImageLoaded { key, bytes } => {
                    self.fetching_images.remove(&key);
                    if let Ok(raw) = bytes {
                        let img = self.image_cache.load(raw);
                        self.insert_decoded_image(key, img);
                    }
                }
                Event::AttachmentDone { id, result } => {
                    for draft in &mut self.drafts {
                        if let Some(att) = draft.attachments.iter_mut().find(|a| a.id == id) {
                            att.status = match result {
                                Ok(path) => AttachmentStatus::Ready(path),
                                Err(err) => AttachmentStatus::Failed(err),
                            };
                            break;
                        }
                    }
                }
                #[cfg(unix)]
                Event::StagedDraftDone(done) => {
                    self.injecting = false;
                    staged.push(done);
                }
            }
        }
        PollResult {
            changed,
            arrived,
            #[cfg(unix)]
            staged,
        }
    }

    pub fn open_zoom(&mut self, src: &str, alt: &str, image: Image) {
        self.zoom = ImageZoom::new();
        self.zoom_target = Some(ZoomTarget {
            src: src.to_owned(),
            alt: alt.to_owned(),
            image,
        });
    }

    pub fn close_zoom(&mut self) {
        self.zoom_target = None;
    }

    /// Injects a synthetic Agent note directly in tests without touching user drafts.
    #[cfg(test)]
    pub fn push_test_note(&mut self, title: &str, body: &str) -> String {
        let id = format!("test:{}", self.notes.len() + 1);
        self.notes.insert(
            0,
            StoredNote {
                id: id.clone(),
                #[cfg(unix)]
                host: "local".into(),
                machine: "Local".into(),
                title: title.into(),
                body: body.into(),
                session_id: None,
                #[cfg(unix)]
                created_at: self.notes.len() as u64 + 1,
                read: false,
                #[cfg(unix)]
                base_dir: None,
                #[cfg(unix)]
                daemon_note_id: None,
                #[cfg(unix)]
                images: Vec::new(),
            },
        );
        self.known_ids.insert(id.clone());
        self.active_note = Some(id.clone());
        id
    }
}

fn toggle_task_checkbox(source: &str, offset: usize, checked: bool) -> Option<String> {
    let bytes = source.as_bytes();
    if bytes.get(offset) != Some(&b'[') || bytes.get(offset + 2) != Some(&b']') {
        return None;
    }
    let mark = if checked { "x" } else { " " };
    let mut updated = String::with_capacity(source.len());
    updated.push_str(&source[..offset + 1]);
    updated.push_str(mark);
    updated.push_str(&source[offset + 2..]);
    Some(updated)
}

pub(crate) fn is_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "avif" | "ico" | "svg"
    )
}

#[cfg(unix)]
pub(crate) fn is_markdown_path(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx")
}

fn quote_path_for_shell(path: &str) -> String {
    if path
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-:@~".contains(&b))
    {
        path.to_owned()
    } else {
        retty_net::share::shell_quote(path)
    }
}

/// One-time self-onboarding prompt that lets any running Agent configure the Retty Skill
/// according to its own current conventions and verify delivery via `retty note`.
pub(crate) fn agent_onboarding_prompt(messages: &rune_i18n::I18n) -> String {
    const KEY: rune_i18n::Key = rune_i18n::Key::named(crate::i18n::KEYS, "scratchpad.setupPrompt");
    messages.text(KEY).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_injection_never_adds_boilerplate_and_dedups_embedded_paths() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        sp.active_draft_mut().edit = TextEdit::new("Review this patch carefully.");
        assert_eq!(
            sp.build_injection_text().unwrap().1,
            "Review this patch carefully."
        );

        sp.active_draft_mut().attachments.push(Attachment {
            id: 1,
            name: "loss.png".into(),
            source_path: PathBuf::from("/tmp/loss.png"),
            target_host: "local".into(),
            is_image: true,
            status: AttachmentStatus::Ready("/tmp/loss.png".into()),
            #[cfg(unix)]
            cancel: crate::upload::Cancellation::default(),
        });
        assert_eq!(
            sp.build_injection_text().unwrap().1,
            "Review this patch carefully.\n\n/tmp/loss.png"
        );
        // Once embedded inside the draft body, do not duplicate it.
        sp.insert_attachment_into_draft(1);
        assert_eq!(
            sp.build_injection_text().unwrap().1,
            "Review this patch carefully.\n![loss.png](</tmp/loss.png>)"
        );
    }

    #[test]
    fn injection_blocks_while_attachments_are_uploading() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        sp.active_draft_mut().edit = TextEdit::new("Hello");
        sp.active_draft_mut().attachments.push(Attachment {
            id: 1,
            name: "big.bin".into(),
            source_path: PathBuf::from("/tmp/big.bin"),
            target_host: "gpu".into(),
            is_image: false,
            status: AttachmentStatus::Uploading,
            #[cfg(unix)]
            cancel: crate::upload::Cancellation::default(),
        });
        assert!(sp.build_injection_text().is_err());
    }

    #[test]
    fn agent_messages_and_user_drafts_remain_strictly_independent() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        let first_draft = sp.active_draft;
        sp.active_draft_mut().edit = TextEdit::new("# My Plan\n\nKeep this intact.");

        let note_id = sp.push_test_note("Agent Summary", "# Agent Summary\n\nMetrics look good.");
        sp.select_note(&note_id);
        assert_eq!(sp.pane, Pane::Messages);
        assert_eq!(sp.active_draft, first_draft);
        assert_eq!(
            sp.active_draft().edit.text,
            "# My Plan\n\nKeep this intact."
        );

        // Replying opens a fresh blank Notepad without losing Draft #1.
        let reply_id = sp.reply_in_new_draft();
        assert_ne!(reply_id, first_draft);
        assert_eq!(sp.pane, Pane::Drafts);
        assert_eq!(sp.drafts.len(), 2);
        assert!(sp.active_draft().is_empty());

        // Forking copies the AI note into a third Notepad while leaving the AI note intact.
        let forked_id = sp.fork_note_to_draft(&note_id).unwrap();
        assert_eq!(sp.drafts.len(), 3);
        assert_eq!(sp.active_draft, forked_id);
        assert_eq!(
            sp.active_draft().edit.text,
            "# Agent Summary\n\nMetrics look good."
        );
        sp.active_draft_mut().edit = TextEdit::new("Edited copy");
        assert_eq!(
            sp.active_note_ref().unwrap().body,
            "# Agent Summary\n\nMetrics look good."
        );
    }
}
