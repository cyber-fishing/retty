//! Right-drawer Markdown Scratchpad: receives structured notes (GFM, LaTeX math,
//! Mermaid, bundled images) from agents on local or remote daemons, lets the user
//! edit natively and drop validated file/image attachments, and injects cleanly
//! into the focused terminal without auto-submitting Enter.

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

/// Above this UTF-8 byte length, injection automatically stages a managed `.md` file
/// and inserts only its validated path so TUI composers do not choke on giant pastes.
pub(crate) const LONG_DRAFT_BYTES: usize = 2048;

const MAX_LOCAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DECODED_IMAGES: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Preview,
    #[default]
    Edit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachmentStatus {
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

#[derive(Clone, Debug)]
pub struct StoredNote {
    pub id: String,
    pub host: String,
    pub machine: String,
    pub title: String,
    pub body: String,
    pub session_id: Option<String>,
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

#[derive(Clone, Debug)]
pub struct ZoomTarget {
    pub src: String,
    pub alt: String,
    pub image: Image,
}

#[derive(Debug)]
pub(crate) struct StagedInjection {
    pub terminal: usize,
    pub session_instance: u64,
    pub result: Result<String, String>,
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
    AttachmentDone {
        id: u64,
        result: Result<String, String>,
    },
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
    pub mode: Mode,
    pub wide: bool,
    pub edit: TextEdit,
    pub draft_title: String,
    pub active_note: Option<String>,
    pub notes: Vec<StoredNote>,
    pub attachments: Vec<Attachment>,
    pub drop_hover: bool,
    pub deliver_as_file: bool,
    pub injecting: bool,
    pub setup_open: bool,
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
    tx: Sender<Event>,
    rx: Receiver<Event>,
    wake: SharedWaker,
    next_attachment_id: u64,
}

impl Scratchpad {
    pub fn new(waker: SharedWaker) -> Self {
        let (tx, rx) = mpsc::channel();
        let wake_clone = waker.clone();
        let image_cache = ImageCache::new(std::sync::Arc::new(move || wake(&wake_clone)));
        Self {
            mode: Mode::Edit,
            wide: false,
            edit: TextEdit::new(""),
            draft_title: String::new(),
            active_note: None,
            notes: Vec::new(),
            attachments: Vec::new(),
            drop_hover: false,
            deliver_as_file: false,
            injecting: false,
            setup_open: false,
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

    pub fn effective_as_file(&self) -> bool {
        self.deliver_as_file || self.edit.text.len() > LONG_DRAFT_BYTES
    }

    pub fn active_note_ref(&self) -> Option<&StoredNote> {
        let id = self.active_note.as_deref()?;
        self.notes.iter().find(|n| n.id == id)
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
                            // Older daemon (< protocol 13): stay quiet without retrying.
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
                        Ok(false) => break,
                        Ok(true) => break,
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

    /// Loads a received note into the Scratchpad in Preview mode and triggers lazy image fetches.
    pub fn select_note(&mut self, id: &str) {
        let Some(idx) = self.notes.iter().position(|n| n.id == id) else {
            return;
        };
        self.notes[idx].read = true;
        let body = self.notes[idx].body.clone();
        let title = self.notes[idx].title.clone();
        self.edit = TextEdit::new(&body);
        self.draft_title = title;
        self.active_note = Some(id.to_owned());
        self.mode = Mode::Preview;
        self.zoom_target = None;
        self.prefetch_active_note_images();
    }

    /// Opens an existing local Markdown file (for example from the desktop Inbox) directly in Preview.
    #[cfg(any(unix, test))]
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
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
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
                body: body.clone(),
                session_id: None,
                created_at,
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

    /// Starts a fresh empty draft in Edit mode without discarding received note history.
    pub fn new_draft(&mut self) {
        self.active_note = None;
        self.draft_title.clear();
        self.edit = TextEdit::new("");
        self.clear_attachments();
        self.deliver_as_file = false;
        self.mode = Mode::Edit;
        self.zoom_target = None;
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
                self.select_note(&next);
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
        if let Some(pos) = self.attachments.iter().position(|a| a.id == id) {
            let removed = self.attachments.remove(pos);
            #[cfg(unix)]
            removed.cancel.cancel();
            let _ = removed;
        }
    }

    pub fn clear_attachments(&mut self) {
        #[cfg(unix)]
        for att in &self.attachments {
            att.cancel.cancel();
        }
        self.attachments.clear();
    }

    pub fn has_uploading_attachments(&self) -> bool {
        self.attachments
            .iter()
            .any(|a| matches!(a.status, AttachmentStatus::Uploading))
    }

    /// Inserts a ready attachment path (or `![name](path)` for images) at the end of the draft.
    pub fn insert_attachment_into_draft(&mut self, id: u64) {
        let Some(att) = self.attachments.iter().find(|a| a.id == id) else {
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
        let mut text = self.edit.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&snippet);
        self.edit = TextEdit::new(&text);
    }

    /// Stages dropped local files for the target machine (local validation or remote upload)
    /// and pre-decodes local images for immediate Scratchpad preview.
    #[cfg(unix)]
    pub fn stage_dropped_files(
        &mut self,
        files: Vec<PathBuf>,
        target_host: String,
        remote_target: Option<crate::upload::Target>,
    ) {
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
                self.attachments.push(Attachment {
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
                self.attachments.push(Attachment {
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
            self.attachments.push(Attachment {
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
                // Local opened Markdown file: decode any local images referenced relative to base_dir.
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

    /// Resolves a Markdown `![alt](src)` target into a decoded `rune::Image` for preview.
    pub fn resolve_image(&self, src: &str) -> Option<Image> {
        #[cfg(unix)]
        if let Some(note) = self.active_note_ref()
            && let Some(meta) = note.images.iter().find(|i| i.src == src)
            && let Some(img) = self.decoded_images.get(&meta.sha256)
        {
            return Some(img.clone());
        }
        if let Some(img) = self.decoded_images.get(src) {
            return Some(img.clone());
        }
        for att in &self.attachments {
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

    /// Composes the clean text injected into the focused terminal: exact user draft plus
    /// any ready attachment paths not already referenced in the draft. Never adds boilerplate
    /// and never appends a trailing Enter.
    pub fn build_injection_text(&self) -> Result<String, String> {
        if self.has_uploading_attachments() {
            return Err(tr!("scratchpad.uploadingBusy").into());
        }
        let body = self.edit.text.trim_end_matches('\0');
        let mut extra_paths = Vec::new();
        for att in &self.attachments {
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
            return Ok(extra_paths.join(" "));
        }
        if extra_paths.is_empty() {
            return Ok(body.to_owned());
        }
        let mut combined = body.to_owned();
        if !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push('\n');
        combined.push_str(&extra_paths.join(" "));
        Ok(combined)
    }

    /// Spawns background staging of a long Scratchpad draft to a remote daemon cache `.md` file.
    #[cfg(unix)]
    pub(crate) fn stage_remote_draft(
        &mut self,
        terminal: usize,
        session_instance: u64,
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
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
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
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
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
    /// Returns `(changed, new_note_arrived, completed_staged_injections)`.
    pub(crate) fn poll(
        &mut self,
        scratchpad_visible: bool,
    ) -> (bool, Option<String>, Vec<StagedInjection>) {
        let mut changed = false;
        let mut arrived: Option<String> = None;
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
                        // Auto-display newly arrived note if Scratchpad is currently empty or viewing an older note.
                        let user_has_custom_draft =
                            self.active_note.is_none() && !self.edit.text.trim().is_empty();
                        if !user_has_custom_draft {
                            self.select_note(&new_id);
                            if !scratchpad_visible
                                && let Some(n) = self.notes.iter_mut().find(|n| n.id == new_id)
                            {
                                n.read = false;
                            }
                        }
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
                    if let Some(att) = self.attachments.iter_mut().find(|a| a.id == id) {
                        att.status = match result {
                            Ok(path) => AttachmentStatus::Ready(path),
                            Err(err) => AttachmentStatus::Failed(err),
                        };
                    }
                }
                Event::StagedDraftDone(done) => {
                    self.injecting = false;
                    staged.push(done);
                }
            }
        }
        (changed, arrived, staged)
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

    /// Injects a synthetic note directly in tests without needing a running daemon.
    #[cfg(test)]
    pub fn push_test_note(&mut self, title: &str, body: &str) -> String {
        let id = format!("test:{}", self.notes.len() + 1);
        self.notes.insert(
            0,
            StoredNote {
                id: id.clone(),
                host: "local".into(),
                machine: "Local".into(),
                title: title.into(),
                body: body.into(),
                session_id: None,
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
        self.select_note(&id);
        id
    }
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

#[cfg(any(unix, test))]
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
        sp.edit = TextEdit::new("Review this patch carefully.");
        assert_eq!(
            sp.build_injection_text().unwrap(),
            "Review this patch carefully."
        );

        sp.attachments.push(Attachment {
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
            sp.build_injection_text().unwrap(),
            "Review this patch carefully.\n\n/tmp/loss.png"
        );
        // Once embedded inside the draft body, do not duplicate it.
        sp.insert_attachment_into_draft(1);
        assert_eq!(
            sp.build_injection_text().unwrap(),
            "Review this patch carefully.\n![loss.png](</tmp/loss.png>)"
        );
    }

    #[test]
    fn injection_blocks_while_attachments_are_uploading() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        sp.edit = TextEdit::new("Hello");
        sp.attachments.push(Attachment {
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
}
