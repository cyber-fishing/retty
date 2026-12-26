//! Lightweight, zero-hook, per-session Retty Canvas (Artifact viewer/editor + anytime Composer).
//!
//! Each terminal session owns an independent in-memory [`SessionCanvas`] supporting:
//! - Reading rendered Markdown / tables / LaTeX math / Mermaid / bundled images
//! - Hover-quoting any Markdown block directly into the bottom Composer
//! - Editing raw Markdown source with one-click unified diff / full-text return
//! - Composing multi-line prompts + pasted/dropped images/files and injecting cleanly

pub mod diff;
pub(crate) mod dock;
pub mod editor;
pub mod lightbox;
mod shell;
mod svg;

use crate::terminal::{SharedWaker, wake};
use dock::{summarize_text, truncate_chars};
use rune::{Image, ImageCache, TextEdit};
#[cfg(unix)]
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
#[cfg(unix)]
use std::time::{Duration, Instant};
use std::time::{SystemTime, UNIX_EPOCH};

/// Above this UTF-8 byte length, injection automatically stages a managed `.md` file
/// and inserts only its validated path so TUI composers do not choke on giant pastes.
pub(crate) const LONG_DRAFT_BYTES: usize = 2048;

/// Minimum main workspace width required for side-by-side Docked Canvas.
pub(crate) const DOCK_MIN_WIDTH: f32 = 560.0;

const MAX_ARTIFACTS: usize = 16;
const MAX_LOCAL_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LOCAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DECODED_IMAGES: usize = 64;
const SUBMIT_DELAY_SECS: f64 = 0.06;

fn now_millis_monotonic() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut prev = LAST.load(Ordering::Relaxed);
    loop {
        let next = wall.max(prev.saturating_add(1));
        match LAST.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CanvasLayout {
    #[default]
    Closed,
    Docked,
    Full,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArtifactViewMode {
    #[default]
    Read,
    Source,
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
    pub is_image: bool,
    pub status: AttachmentStatus,
    #[cfg(unix)]
    cancel: crate::upload::Cancellation,
}

/// One in-memory artifact pushed by `retty view`, opened from Inbox/drop, or captured from selection.
#[derive(Clone, Debug)]
pub struct CanvasArtifact {
    pub id: u64,
    pub title: String,
    /// Immutable baseline snapshot used for unified diff and Reset.
    pub original: String,
    /// Editable raw Markdown shown in Source mode.
    pub source: TextEdit,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub host: Option<String>,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub base_dir: Option<PathBuf>,
    #[cfg(unix)]
    pub daemon_note_id: Option<retty_daemon::NoteId>,
    #[cfg(unix)]
    pub images: Vec<retty_daemon::NoteImage>,
}

impl CanvasArtifact {
    pub fn is_modified(&self) -> bool {
        self.source.text != self.original
    }

    pub fn reset(&mut self) {
        let focused = self.source.focused;
        self.source = TextEdit::new(&self.original);
        self.source.focused = focused;
    }

    pub fn unified_diff(&self) -> Option<String> {
        let title = if self.title.trim().is_empty() {
            "canvas.md"
        } else {
            self.title.trim()
        };
        diff::unified_diff(title, &self.original, &self.source.text)
    }
}

/// Persistent-in-session bottom composer for injecting prompts and attachments into the terminal.
#[derive(Clone, Debug)]
pub struct Composer {
    pub edit: TextEdit,
    pub attachments: Vec<Attachment>,
    pub as_file: bool,
    pub height: f32,
    height_drag_start: Option<f32>,
}

impl Default for Composer {
    fn default() -> Self {
        Self::new()
    }
}

impl Composer {
    pub fn new() -> Self {
        Self {
            edit: TextEdit::new(""),
            attachments: Vec::new(),
            as_file: false,
            height: editor::DEFAULT_COMPOSER_HEIGHT,
            height_drag_start: None,
        }
    }

    pub fn effective_as_file(&self) -> bool {
        self.as_file || self.edit.text.len() > LONG_DRAFT_BYTES
    }

    pub fn is_empty(&self) -> bool {
        self.edit.text.trim().is_empty() && self.attachments.is_empty()
    }

    pub fn has_uploading_attachments(&self) -> bool {
        self.attachments
            .iter()
            .any(|a| matches!(a.status, AttachmentStatus::Uploading))
    }

    pub(crate) fn replace_text(&mut self, text: &str) {
        let focused = self.edit.focused;
        self.edit = TextEdit::new(text);
        self.edit.focused = focused;
    }

    pub fn clear(&mut self) {
        #[cfg(unix)]
        for att in &self.attachments {
            att.cancel.cancel();
        }
        self.replace_text("");
        self.attachments.clear();
        self.as_file = false;
    }

    pub fn resize_height(&mut self, drag: &rune::Drag) {
        match drag.phase {
            rune::Phase::Down => {
                self.height_drag_start = Some(self.height);
            }
            rune::Phase::Move => {
                if let Some(start) = self.height_drag_start {
                    // Dragging divider UP (negative dy) grows the bottom Composer taller.
                    self.height = (start - drag.dy)
                        .clamp(editor::MIN_COMPOSER_HEIGHT, editor::MAX_COMPOSER_HEIGHT);
                }
            }
            rune::Phase::Up => {
                if let Some(start) = self.height_drag_start.take() {
                    if drag.cancelled() {
                        self.height = start;
                    } else if drag.clicks >= 2 && drag.dy.abs() < 4.0 {
                        self.height = editor::DEFAULT_COMPOSER_HEIGHT;
                    }
                }
            }
        }
    }
}

/// Independent Canvas state owned by one desktop terminal session (`session_id: usize`).
#[derive(Clone, Debug, Default)]
pub struct SessionCanvas {
    pub layout: CanvasLayout,
    pub artifacts: Vec<CanvasArtifact>,
    /// `None` means blank compose mode.
    pub active_artifact: Option<u64>,
    pub view_mode: ArtifactViewMode,
    pub composer: Composer,
    pub unread: usize,
}

impl SessionCanvas {
    pub fn active(&self) -> Option<&CanvasArtifact> {
        let id = self.active_artifact?;
        self.artifacts.iter().find(|a| a.id == id)
    }

    pub fn active_mut(&mut self) -> Option<&mut CanvasArtifact> {
        let id = self.active_artifact?;
        self.artifacts.iter_mut().find(|a| a.id == id)
    }

    pub fn can_shortcut_inject(&self) -> bool {
        self.view_mode != ArtifactViewMode::Source
            && self.composer.edit.preedit().is_none()
            && !self.composer.is_empty()
    }
}

#[derive(Clone, Debug)]
pub enum ZoomContent {
    Image(Image),
    Mermaid { source: String },
}

#[derive(Clone, Debug)]
pub struct ZoomTarget {
    pub src: String,
    pub alt: String,
    pub content: ZoomContent,
}

#[derive(Clone, Debug)]
pub struct InjectionPayload {
    pub wire_text: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingSubmit {
    pub terminal: usize,
    pub session_instance: u64,
    pub input_version: u64,
    pub due_at: f64,
}

#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct StageRequest {
    pub terminal: usize,
    pub session_instance: u64,
    pub input_version: u64,
    pub wire_text: String,
    pub auto_submit: bool,
    pub clear_composer: bool,
}

#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct StagedInjection {
    pub terminal: usize,
    pub session_instance: u64,
    pub input_version: u64,
    pub auto_submit: bool,
    pub clear_composer: bool,
    pub result: Result<String, String>,
}

pub(crate) struct DrainedCanvas {
    pub changed: bool,
    #[cfg(unix)]
    pub staged: Vec<StagedInjection>,
    #[cfg(unix)]
    pub notes: Vec<(String, Vec<retty_daemon::Note>)>,
}

#[cfg(unix)]
enum FetchedImage {
    Raw(Vec<u8>),
    Rgba {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
}

#[cfg(unix)]
fn prepare_fetched_image(raw: Vec<u8>) -> FetchedImage {
    if svg::is_svg_bytes(&raw)
        && let Ok((width, height, bytes)) = svg::rasterize_svg(&raw)
    {
        return FetchedImage::Rgba {
            width,
            height,
            bytes,
        };
    }
    FetchedImage::Raw(raw)
}

enum Event {
    #[cfg(unix)]
    Notes {
        host: String,
        notes: Vec<retty_daemon::Note>,
    },
    #[cfg(unix)]
    NoteImageLoaded {
        key: String,
        image: Result<FetchedImage, String>,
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
struct NoteWatcher {
    socket: PathBuf,
    stopped: Arc<AtomicBool>,
    handle: Arc<std::sync::Mutex<Option<retty_daemon::ShutdownHandle>>>,
}

#[cfg(unix)]
impl NoteWatcher {
    fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(handle) = self.handle.lock().unwrap().take() {
            let _ = handle.shutdown();
        }
    }
}

#[cfg(unix)]
impl Drop for NoteWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct Scratchpad {
    canvases: HashMap<usize, SessionCanvas>,
    default_canvas: SessionCanvas,
    pub(crate) dock: dock::DockState,
    pub drop_hover: bool,
    pub zoom_target: Option<ZoomTarget>,
    pub lightbox: lightbox::LightboxState,
    next_artifact_id: u64,
    next_attachment_id: u64,
    pending_submits: Vec<PendingSubmit>,
    #[cfg(unix)]
    watchers: HashMap<String, NoteWatcher>,
    #[cfg(unix)]
    seen_notes: HashSet<(String, retty_daemon::NoteId)>,
    #[cfg(unix)]
    image_fetching: HashSet<String>,
    decoded_images: HashMap<String, Image>,
    decoded_order: VecDeque<String>,
    image_cache: ImageCache,
    image_ready: Arc<AtomicBool>,
    #[cfg_attr(not(unix), allow(dead_code))]
    tx: Sender<Event>,
    rx: Receiver<Event>,
    wake: SharedWaker,
}

impl Scratchpad {
    fn make_image_cache(waker: SharedWaker, ready: Arc<AtomicBool>) -> ImageCache {
        ImageCache::new(Arc::new(move || {
            ready.store(true, Ordering::Release);
            wake(&waker);
        }))
    }

    pub fn new(waker: SharedWaker) -> Self {
        let (tx, rx) = mpsc::channel();
        let image_ready = Arc::new(AtomicBool::new(false));
        let image_cache = Self::make_image_cache(waker.clone(), Arc::clone(&image_ready));
        Self {
            canvases: HashMap::new(),
            default_canvas: SessionCanvas::default(),
            dock: dock::DockState::default(),
            drop_hover: false,
            zoom_target: None,
            lightbox: lightbox::LightboxState::new(),
            next_artifact_id: 1,
            next_attachment_id: 1,
            pending_submits: Vec::new(),
            #[cfg(unix)]
            watchers: HashMap::new(),
            #[cfg(unix)]
            seen_notes: HashSet::new(),
            #[cfg(unix)]
            image_fetching: HashSet::new(),
            decoded_images: HashMap::new(),
            decoded_order: VecDeque::new(),
            image_cache,
            image_ready,
            tx,
            rx,
            wake: waker,
        }
    }

    pub fn set_waker(&mut self, waker: SharedWaker) {
        self.wake = waker.clone();
        self.image_ready.store(false, Ordering::Release);
        self.image_cache = Self::make_image_cache(waker, Arc::clone(&self.image_ready));
        self.decoded_images.clear();
        self.decoded_order.clear();
        #[cfg(unix)]
        self.image_fetching.clear();
    }

    pub fn canvas(&self, session_id: usize) -> &SessionCanvas {
        self.canvases
            .get(&session_id)
            .unwrap_or(&self.default_canvas)
    }

    pub fn canvas_mut(&mut self, session_id: usize) -> &mut SessionCanvas {
        self.canvases.entry(session_id).or_default()
    }

    pub fn active_source_mut(&mut self, session_id: usize) -> Option<&mut TextEdit> {
        self.canvas_mut(session_id)
            .active_mut()
            .map(|a| &mut a.source)
    }

    pub fn layout(&self, session_id: usize) -> CanvasLayout {
        self.canvas(session_id).layout
    }

    pub fn set_layout(&mut self, session_id: usize, layout: CanvasLayout) {
        let canvas = self.canvas_mut(session_id);
        canvas.layout = layout;
        if layout != CanvasLayout::Closed {
            canvas.unread = 0;
        }
        self.dock
            .set_open(session_id, layout == CanvasLayout::Docked);
        if layout == CanvasLayout::Closed {
            self.zoom_target = None;
            self.drop_hover = false;
        }
    }

    pub fn is_open_full(&self, session_id: usize) -> bool {
        self.layout(session_id) == CanvasLayout::Full
    }

    pub fn is_docked(&self, session_id: usize) -> bool {
        self.layout(session_id) == CanvasLayout::Docked
    }

    pub fn unread(&self, session_id: usize) -> usize {
        self.canvas(session_id).unread
    }

    pub fn mark_read(&mut self, session_id: usize) {
        if let Some(canvas) = self.canvases.get_mut(&session_id) {
            canvas.unread = 0;
        }
    }

    pub(crate) fn clear_ui_transient(&mut self) {
        self.zoom_target = None;
        self.drop_hover = false;
    }

    pub fn remove_session(&mut self, session_id: usize) {
        self.dock.remove_session(session_id);
        self.pending_submits.retain(|p| p.terminal != session_id);
        if let Some(mut canvas) = self.canvases.remove(&session_id) {
            canvas.composer.clear();
        }
    }

    pub fn can_shortcut_inject(&self, session_id: usize) -> bool {
        self.canvas(session_id).can_shortcut_inject()
    }

    pub fn effective_as_file(&self, session_id: usize) -> bool {
        self.canvas(session_id).composer.effective_as_file()
    }

    #[cfg(all(test, unix))]
    pub fn has_pending_submits(&self) -> bool {
        !self.pending_submits.is_empty()
    }

    pub fn next_submit_due(&self) -> Option<f64> {
        self.pending_submits
            .iter()
            .map(|p| p.due_at)
            .min_by(f64::total_cmp)
    }

    pub(crate) fn schedule_submit(&mut self, submit: PendingSubmit) {
        self.pending_submits.push(submit);
    }

    pub(crate) fn take_due_submits(&mut self, now: f64) -> Vec<PendingSubmit> {
        let mut due = Vec::new();
        let mut keep = Vec::new();
        for p in self.pending_submits.drain(..) {
            if now >= p.due_at {
                due.push(p);
            } else {
                keep.push(p);
            }
        }
        self.pending_submits = keep;
        due
    }

    /// Pushes an artifact onto `session_id`'s Canvas ring buffer and selects it in `Read` mode.
    pub fn push_artifact(
        &mut self,
        session_id: usize,
        title: String,
        body: String,
        base_dir: Option<PathBuf>,
        open_dock: bool,
    ) -> u64 {
        let id = self.next_artifact_id;
        self.next_artifact_id += 1;
        let display_title = if title.trim().is_empty() {
            let s = summarize_text(&body, 32);
            if s.is_empty() {
                format!("Canvas {id}")
            } else {
                s
            }
        } else {
            truncate_chars(title.trim(), 48)
        };
        let artifact = CanvasArtifact {
            id,
            title: display_title,
            original: body.clone(),
            source: TextEdit::new(&body),
            host: None,
            base_dir,
            #[cfg(unix)]
            daemon_note_id: None,
            #[cfg(unix)]
            images: Vec::new(),
        };
        let canvas = self.canvas_mut(session_id);
        canvas.artifacts.push(artifact);
        if canvas.artifacts.len() > MAX_ARTIFACTS {
            let overflow = canvas.artifacts.len() - MAX_ARTIFACTS;
            canvas.artifacts.drain(..overflow);
        }
        canvas.active_artifact = Some(id);
        canvas.view_mode = ArtifactViewMode::Read;
        self.prefetch_artifact_images(session_id, id);
        if open_dock {
            let next = if self.layout(session_id) == CanvasLayout::Full {
                CanvasLayout::Full
            } else {
                CanvasLayout::Docked
            };
            self.set_layout(session_id, next);
        }
        id
    }

    pub fn select_artifact(&mut self, session_id: usize, artifact_id: Option<u64>) {
        let exists = artifact_id
            .is_none_or(|id| self.canvas(session_id).artifacts.iter().any(|a| a.id == id));
        if !exists {
            return;
        }
        let canvas = self.canvas_mut(session_id);
        canvas.active_artifact = artifact_id;
        canvas.view_mode = ArtifactViewMode::Read;
        self.zoom_target = None;
        if let Some(id) = artifact_id {
            self.prefetch_artifact_images(session_id, id);
        }
    }

    pub fn close_artifact(&mut self, session_id: usize, artifact_id: u64) {
        let canvas = self.canvas_mut(session_id);
        let Some(pos) = canvas.artifacts.iter().position(|a| a.id == artifact_id) else {
            return;
        };
        canvas.artifacts.remove(pos);
        if canvas.active_artifact == Some(artifact_id) {
            canvas.active_artifact = if canvas.artifacts.is_empty() {
                None
            } else {
                let next_idx = pos.min(canvas.artifacts.len() - 1);
                Some(canvas.artifacts[next_idx].id)
            };
            canvas.view_mode = ArtifactViewMode::Read;
        }
        self.zoom_target = None;
    }

    pub fn set_view_mode(&mut self, session_id: usize, mode: ArtifactViewMode) {
        self.canvas_mut(session_id).view_mode = mode;
        self.zoom_target = None;
    }

    pub fn reset_active_artifact(&mut self, session_id: usize) {
        if let Some(artifact) = self.canvas_mut(session_id).active_mut() {
            artifact.reset();
        }
    }

    pub fn quote_block(&mut self, session_id: usize, block_md: &str) {
        let mut quoted = String::new();
        for line in block_md.trim_end().lines() {
            quoted.push_str("> ");
            quoted.push_str(line);
            quoted.push('\n');
        }
        if quoted.is_empty() {
            return;
        }
        quoted.push('\n');
        let canvas = self.canvas_mut(session_id);
        canvas.view_mode = ArtifactViewMode::Read;
        editor::insert_text_at_cursor(&mut canvas.composer.edit, &quoted, true);
    }

    pub fn toggle_artifact_task(&mut self, session_id: usize, offset: usize, checked: bool) {
        if let Some(artifact) = self.canvas_mut(session_id).active_mut()
            && let Some(updated) = toggle_task_checkbox(&artifact.source.text, offset, checked)
        {
            let focused = artifact.source.focused;
            artifact.source = TextEdit::new(&updated);
            artifact.source.focused = focused;
        }
    }

    pub fn open_markdown_file(
        &mut self,
        session_id: usize,
        path: &Path,
        title: &str,
        open_dock: bool,
    ) -> Result<u64, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > MAX_LOCAL_FILE_BYTES {
            return Err(tr!("scratchpad.fileTooLarge").into());
        }
        let body = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let base_dir = path.parent().map(Path::to_path_buf);
        Ok(self.push_artifact(session_id, title.to_owned(), body, base_dir, open_dock))
    }

    /// Starts watching stateless `retty view` notes on a local or remote daemon.
    #[cfg(unix)]
    pub fn watch(&mut self, host: &str, _machine: &str, socket: PathBuf, force_restart: bool) {
        if !force_restart && self.watchers.get(host).is_some_and(|w| w.socket == socket) {
            return;
        }
        self.disconnect(host);
        let stopped = Arc::new(AtomicBool::new(false));
        let handle = Arc::new(std::sync::Mutex::new(None));
        self.watchers.insert(
            host.into(),
            NoteWatcher {
                socket: socket.clone(),
                stopped: Arc::clone(&stopped),
                handle: Arc::clone(&handle),
            },
        );
        let host_id = host.to_owned();
        let tx = self.tx.clone();
        let waker = self.wake.clone();
        std::thread::Builder::new()
            .name(format!("retty-notes-{host_id}"))
            .spawn(move || {
                let mut failures = 0u64;
                while !stopped.load(Ordering::Acquire) {
                    let start = Instant::now();
                    let result = (|| -> std::io::Result<bool> {
                        let mut client = retty_daemon::Client::connect(&socket)?;
                        let info = client.hello()?;
                        if !info.supports_notes() {
                            return Ok(false);
                        }
                        drop(client);
                        let mut sub = retty_daemon::Client::subscribe_notes(&socket)?;
                        let sh = sub.shutdown_handle()?;
                        {
                            let mut slot = handle.lock().unwrap();
                            if stopped.load(Ordering::Acquire) {
                                let _ = sh.shutdown();
                                return Ok(true);
                            }
                            *slot = Some(sh);
                        }
                        while !stopped.load(Ordering::Acquire) {
                            let notes = sub.recv()?;
                            let _ = tx.send(Event::Notes {
                                host: host_id.clone(),
                                notes,
                            });
                            wake(&waker);
                        }
                        Ok(true)
                    })();
                    match result {
                        Ok(false) | Ok(true) => break,
                        Err(_) => {
                            if stopped.load(Ordering::Acquire) {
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
        if let Some(watcher) = self.watchers.remove(host) {
            watcher.shutdown();
        }
    }

    pub(crate) fn drain_events(&mut self) -> DrainedCanvas {
        let mut changed = self.image_ready.swap(false, Ordering::AcqRel);
        #[cfg(unix)]
        let mut staged = Vec::new();
        #[cfg(unix)]
        let mut notes = Vec::new();

        while let Ok(event) = self.rx.try_recv() {
            changed = true;
            match event {
                #[cfg(unix)]
                Event::Notes { host, notes: batch } => notes.push((host, batch)),
                #[cfg(unix)]
                Event::NoteImageLoaded { key, image } => {
                    self.image_fetching.remove(&key);
                    if let Ok(fetched) = image {
                        let img = match fetched {
                            FetchedImage::Raw(raw) => self.image_cache.load(raw),
                            FetchedImage::Rgba {
                                width,
                                height,
                                bytes,
                            } => self.image_cache.rgba(width, height, bytes),
                        };
                        self.insert_decoded_image(key, img);
                    }
                }
                Event::AttachmentDone { id, result } => self.finish_attachment(id, result),
                #[cfg(unix)]
                Event::StagedDraftDone(done) => staged.push(done),
            }
        }
        DrainedCanvas {
            changed,
            #[cfg(unix)]
            staged,
            #[cfg(unix)]
            notes,
        }
    }

    /// Routes newly arrived daemon notes (`retty view`) to live desktop sessions.
    /// Returns the newest background artifact title for toast notification.
    #[cfg(unix)]
    pub(crate) fn apply_daemon_notes(
        &mut self,
        batches: Vec<(String, Vec<retty_daemon::Note>)>,
        sessions: &[(usize, String, Option<String>)],
        focused: Option<usize>,
    ) -> Option<String> {
        let mut background_title = None;
        for (host, notes) in batches {
            for note in notes.into_iter().rev() {
                if !self.seen_notes.insert((host.clone(), note.id)) {
                    continue;
                }
                let target = if let Some(sid) = note.session_id.map(|s| s.to_string()) {
                    sessions
                        .iter()
                        .find(|(_, h, daemon_id)| h == &host && daemon_id.as_deref() == Some(&sid))
                        .map(|(id, _, _)| *id)
                } else {
                    focused.filter(|fid| sessions.iter().any(|(id, h, _)| id == fid && h == &host))
                };
                let Some(session_id) = target else {
                    continue;
                };
                let is_focused = focused == Some(session_id);
                let title = if note.title.trim().is_empty() {
                    let s = summarize_text(&note.body, 32);
                    if s.is_empty() {
                        format!("Canvas {}", self.next_artifact_id)
                    } else {
                        s
                    }
                } else {
                    truncate_chars(note.title.trim(), 48)
                };
                let art_id = self.next_artifact_id;
                self.next_artifact_id += 1;
                let artifact = CanvasArtifact {
                    id: art_id,
                    title: title.clone(),
                    original: note.body.clone(),
                    source: TextEdit::new(&note.body),
                    host: Some(host.clone()),
                    base_dir: None,
                    daemon_note_id: Some(note.id),
                    images: note.images,
                };
                let canvas = self.canvas_mut(session_id);
                canvas.artifacts.push(artifact);
                if canvas.artifacts.len() > MAX_ARTIFACTS {
                    let overflow = canvas.artifacts.len() - MAX_ARTIFACTS;
                    canvas.artifacts.drain(..overflow);
                }
                canvas.active_artifact = Some(art_id);
                canvas.view_mode = ArtifactViewMode::Read;
                if is_focused {
                    let next = if self.layout(session_id) == CanvasLayout::Full {
                        CanvasLayout::Full
                    } else {
                        CanvasLayout::Docked
                    };
                    self.set_layout(session_id, next);
                } else {
                    canvas.unread += 1;
                    background_title = Some(title);
                }
                self.prefetch_artifact_images(session_id, art_id);
            }
        }
        background_title
    }

    fn finish_attachment(&mut self, id: u64, result: Result<String, String>) {
        for canvas in self.canvases.values_mut() {
            if let Some(att) = canvas.composer.attachments.iter_mut().find(|a| a.id == id) {
                if att.status == AttachmentStatus::Uploading {
                    att.status = match result {
                        Ok(path) => AttachmentStatus::Ready(path),
                        Err(err) => AttachmentStatus::Failed(err),
                    };
                }
                break;
            }
        }
    }

    pub fn remove_attachment(&mut self, id: u64) {
        for canvas in self.canvases.values_mut() {
            if let Some(pos) = canvas.composer.attachments.iter().position(|a| a.id == id) {
                let removed = canvas.composer.attachments.remove(pos);
                #[cfg(unix)]
                removed.cancel.cancel();
                let _ = removed;
                return;
            }
        }
    }

    pub fn insert_attachment_into_composer(&mut self, session_id: usize, id: u64) {
        let composer = &mut self.canvas_mut(session_id).composer;
        let Some(att) = composer.attachments.iter().find(|a| a.id == id) else {
            return;
        };
        let AttachmentStatus::Ready(path) = &att.status else {
            return;
        };
        let is_image = att.is_image;
        let snippet = if is_image {
            format!("![{}](<{}>)", att.name, path)
        } else {
            let (start, _) = composer.edit.range();
            let needs_space = start > 0
                && !composer.edit.text[..start]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            if needs_space {
                format!(" {path}")
            } else {
                path.clone()
            }
        };
        editor::insert_text_at_cursor(&mut composer.edit, &snippet, is_image);
    }

    #[cfg(unix)]
    pub fn stage_dropped_files(
        &mut self,
        session_id: usize,
        files: Vec<PathBuf>,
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
                self.canvas_mut(session_id)
                    .composer
                    .attachments
                    .push(Attachment {
                        id,
                        name,
                        source_path: file.clone(),
                        is_image,
                        status: AttachmentStatus::Uploading,
                        cancel: cancel.clone(),
                    });
                let tx = self.tx.clone();
                let waker = self.wake.clone();
                if let Err(err) = std::thread::Builder::new()
                    .name(format!("retty-canvas-upload-{id}"))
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
                {
                    self.finish_attachment(id, Err(err.to_string()));
                }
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
                self.canvas_mut(session_id)
                    .composer
                    .attachments
                    .push(Attachment {
                        id,
                        name,
                        source_path: file,
                        is_image,
                        status,
                        cancel,
                    });
            }
        }
    }

    #[cfg(not(unix))]
    pub fn stage_dropped_files(&mut self, session_id: usize, files: Vec<PathBuf>) {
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
            self.canvas_mut(session_id)
                .composer
                .attachments
                .push(Attachment {
                    id,
                    name,
                    source_path: file,
                    is_image,
                    status,
                });
        }
    }

    fn load_image_bytes(&self, bytes: Vec<u8>) -> Image {
        if svg::is_svg_bytes(&bytes)
            && let Ok((width, height, rgba)) = svg::rasterize_svg(&bytes)
        {
            return self.image_cache.rgba(width, height, rgba);
        }
        self.image_cache.load(bytes)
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
        let img = self.load_image_bytes(bytes);
        self.insert_decoded_image(key, img);
    }

    fn insert_decoded_image(&mut self, key: String, image: Image) {
        if let Some(pos) = self.decoded_order.iter().position(|k| k == &key) {
            self.decoded_order.remove(pos);
        } else if self.decoded_images.len() >= MAX_DECODED_IMAGES
            && let Some(evicted) = self.decoded_order.pop_front()
        {
            self.decoded_images.remove(&evicted);
        }
        self.decoded_order.push_back(key.clone());
        self.decoded_images.insert(key, image);
    }

    pub fn prefetch_artifact_images(&mut self, session_id: usize, artifact_id: u64) {
        #[cfg(unix)]
        {
            let Some(artifact) = self
                .canvas(session_id)
                .artifacts
                .iter()
                .find(|a| a.id == artifact_id)
                .cloned()
            else {
                return;
            };
            if let Some(daemon_note_id) = artifact.daemon_note_id
                && let Some(host) = artifact.host.as_deref()
                && let Some(socket) = self.watchers.get(host).map(|w| w.socket.clone())
            {
                for img in &artifact.images {
                    let key = img.sha256.clone();
                    if self.decoded_images.contains_key(&key) || self.image_fetching.contains(&key)
                    {
                        continue;
                    }
                    self.image_fetching.insert(key.clone());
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
                            .map(prepare_fetched_image)
                            .map_err(|e| e.to_string());
                            let _ = tx.send(Event::NoteImageLoaded { key, image: res });
                            wake(&waker);
                        })
                        .ok();
                }
                return;
            }
            if let Some(base) = artifact.base_dir.as_deref() {
                for src in retty_daemon::notes::extract_local_images(&artifact.source.text) {
                    if self.decoded_images.contains_key(&src) {
                        continue;
                    }
                    let raw = src.strip_prefix("file://").unwrap_or(&src);
                    let candidate = Path::new(raw);
                    let resolved = if candidate.is_absolute() {
                        candidate.to_path_buf()
                    } else {
                        base.join(candidate)
                    };
                    if let Ok(meta) = std::fs::metadata(&resolved)
                        && meta.is_file()
                        && meta.len() > 0
                        && meta.len() <= MAX_LOCAL_IMAGE_BYTES
                        && let Ok(bytes) = std::fs::read(&resolved)
                    {
                        let img = self.load_image_bytes(bytes);
                        self.insert_decoded_image(src, img);
                    }
                }
            }
        }
        #[cfg(not(unix))]
        let _ = (session_id, artifact_id);
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn resolve_artifact_image(&self, artifact: &CanvasArtifact, src: &str) -> Option<Image> {
        #[cfg(unix)]
        if let Some(meta) = artifact.images.iter().find(|i| i.src == src)
            && let Some(img) = self.decoded_images.get(&meta.sha256)
        {
            return Some(img.clone());
        }
        #[cfg(not(unix))]
        let _ = artifact;
        self.decoded_images.get(src).cloned()
    }

    pub fn resolve_composer_image(&self, composer: &Composer, src: &str) -> Option<Image> {
        if let Some(img) = self.decoded_images.get(src) {
            return Some(img.clone());
        }
        for att in &composer.attachments {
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

    pub fn build_injection_payload(&self, session_id: usize) -> Result<InjectionPayload, String> {
        let composer = &self.canvas(session_id).composer;
        if composer.edit.preedit().is_some() {
            return Err(tr!("scratchpad.composing").into());
        }
        if composer.has_uploading_attachments() {
            return Err(tr!("scratchpad.uploadingBusy").into());
        }
        let body = composer.edit.text.trim_end_matches('\0');
        let mut extra_paths = Vec::new();
        for att in &composer.attachments {
            if let AttachmentStatus::Failed(_) = &att.status {
                return Err(tr!("scratchpad.attachmentFailed", name = att.name));
            }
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
        let wire_text = if trimmed.is_empty() {
            extra_paths.join(" ")
        } else if extra_paths.is_empty() {
            body.to_owned()
        } else {
            let mut combined = body.to_owned();
            if !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push('\n');
            combined.push_str(&extra_paths.join(" "));
            combined
        };
        Ok(InjectionPayload { wire_text })
    }

    #[cfg(unix)]
    pub(crate) fn spawn_remote_stage(
        &self,
        req: StageRequest,
        target: crate::upload::Target,
    ) -> std::io::Result<()> {
        let tx = self.tx.clone();
        let waker = self.wake.clone();
        std::thread::Builder::new()
            .name("retty-canvas-stage".into())
            .spawn(move || {
                let cancel = crate::upload::Cancellation::default();
                let result = target
                    .stage_bytes_cancellable(req.wire_text.as_bytes(), "canvas.md", &cancel)
                    .map(|p| quote_path_for_shell(&p));
                let _ = tx.send(Event::StagedDraftDone(StagedInjection {
                    terminal: req.terminal,
                    session_instance: req.session_instance,
                    input_version: req.input_version,
                    auto_submit: req.auto_submit,
                    clear_composer: req.clear_composer,
                    result,
                }));
                wake(&waker);
            })?;
        Ok(())
    }

    pub(crate) fn stage_local_draft(content: &str) -> Result<String, String> {
        #[cfg(unix)]
        {
            if let Ok(path) = retty_daemon::cache::put("canvas.md", content.as_bytes())
                && let Some(path_str) = path.to_str()
            {
                return Ok(quote_path_for_shell(path_str));
            }
            use std::io::Write as _;
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            let uid = nix::unistd::Uid::effective().as_raw();
            let dir = std::env::temp_dir().join(format!("retty-canvas-{uid}"));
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
            let path = entry_dir.join("canvas.md");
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
            let dir = std::env::temp_dir().join("retty-canvas");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let path = dir.join(format!("canvas-{stamp}.md"));
            std::fs::write(&path, content.as_bytes()).map_err(|e| e.to_string())?;
            let path_str = path
                .to_str()
                .ok_or_else(|| tr!("upload.invalidFile").to_owned())?;
            Ok(quote_path_for_shell(path_str))
        }
    }

    pub fn open_zoom(&mut self, src: &str, alt: &str, image: Image) {
        self.lightbox.reset();
        self.zoom_target = Some(ZoomTarget {
            src: src.to_owned(),
            alt: alt.to_owned(),
            content: ZoomContent::Image(image),
        });
    }

    pub fn close_zoom(&mut self) {
        self.zoom_target = None;
    }

    #[cfg(all(test, unix))]
    pub fn test_rgba_image(&mut self, w: u32, h: u32, rgba: Vec<u8>) -> Image {
        self.image_cache.rgba(w, h, rgba)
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
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "avif"
            | "ico"
            | "svg"
            | "svgz"
    )
}

#[cfg(unix)]
pub(crate) fn is_markdown_path(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(ext.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx")
}

pub(crate) fn is_text_like_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "markdown" | "mdx" | "txt" | "log"
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_injection_never_adds_boilerplate_and_dedups_embedded_paths() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        sp.canvas_mut(1).composer.edit = TextEdit::new("Review this patch carefully.");
        assert_eq!(
            sp.build_injection_payload(1).unwrap().wire_text,
            "Review this patch carefully."
        );

        sp.canvas_mut(1).composer.attachments.push(Attachment {
            id: 1,
            name: "loss.png".into(),
            source_path: PathBuf::from("/tmp/loss.png"),
            is_image: true,
            status: AttachmentStatus::Ready("/tmp/loss.png".into()),
            #[cfg(unix)]
            cancel: crate::upload::Cancellation::default(),
        });
        assert_eq!(
            sp.build_injection_payload(1).unwrap().wire_text,
            "Review this patch carefully.\n\n/tmp/loss.png"
        );
        sp.insert_attachment_into_composer(1, 1);
        assert_eq!(
            sp.build_injection_payload(1).unwrap().wire_text,
            "Review this patch carefully.\n![loss.png](</tmp/loss.png>)"
        );
    }

    #[test]
    fn injection_blocks_while_attachments_are_uploading() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        sp.canvas_mut(1).composer.edit = TextEdit::new("Hello");
        sp.canvas_mut(1).composer.attachments.push(Attachment {
            id: 1,
            name: "big.bin".into(),
            source_path: PathBuf::from("/tmp/big.bin"),
            is_image: false,
            status: AttachmentStatus::Uploading,
            #[cfg(unix)]
            cancel: crate::upload::Cancellation::default(),
        });
        assert!(sp.build_injection_payload(1).is_err());
    }

    #[test]
    fn artifact_ring_caps_and_isolates_sessions() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        for i in 1..=20 {
            sp.push_artifact(1, format!("doc-{i}"), format!("# {i}"), None, false);
        }
        assert_eq!(sp.canvas(1).artifacts.len(), MAX_ARTIFACTS);
        assert_eq!(sp.canvas(1).artifacts[0].title, "doc-5");
        assert_eq!(sp.canvas(1).active().unwrap().title, "doc-20");
        assert!(sp.canvas(2).artifacts.is_empty());

        let active_id = sp.canvas(1).active_artifact.unwrap();
        sp.quote_block(1, "line one\nline two");
        assert_eq!(
            sp.canvas(1).composer.edit.text,
            "> line one\n> line two\n\n"
        );
        sp.close_artifact(1, active_id);
        assert_eq!(sp.canvas(1).active().unwrap().title, "doc-19");
    }
}
