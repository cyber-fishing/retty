//! Tab-owned Markdown Scratchpad: each terminal session owns an independent
//! `SessionPad` with its own open/closed view state, `AI 消息` read-only history
//! (routed automatically via `RETTY_SESSION` process-tree inheritance), multi-tab
//! `我的草稿` Notepads, attachments, and 3-mode workspace layout (`仅 AI` / `左右双栏`
//! / `仅草稿`).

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

/// Minimum tab content width required to render AI messages and drafts side by side.
pub(crate) const SPLIT_MIN_WIDTH: f32 = 720.0;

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

/// Identifies a specific Retty terminal session for routing AI notes and isolating pads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionScope {
    pub session_id: usize,
    pub host: String,
    pub daemon_id: Option<String>,
}

/// Active view mode inside a user Notepad draft.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Preview,
    #[default]
    Edit,
}

/// Active pane when the tab viewport is too narrow for side-by-side layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pane {
    Messages,
    #[default]
    Drafts,
}

/// Active layout when the Tab Scratchpad has room for side-by-side viewing.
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
    pub host: String,
    pub machine: String,
    pub title: String,
    pub body: String,
    pub session_id: Option<String>,
    /// Explicit local Retty session binding (for Inbox-opened `.md` files and tests).
    pub target_session: Option<usize>,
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

impl StoredNote {
    /// Returns true if this note belongs to the given Retty terminal session:
    /// 1. Explicit local binding (`target_session`) matches `scope.session_id`.
    /// 2. Daemon `RETTY_SESSION` matches `(scope.host, scope.daemon_id)` (100% generic across
    ///    any Agent and isolated even when running two instances of the same Agent).
    /// 3. Orphan notes (external scripts without `RETTY_SESSION`) fall back to same host.
    pub fn belongs_to(&self, scope: &SessionScope) -> bool {
        if let Some(target) = self.target_session {
            return target == scope.session_id;
        }
        if let Some(sid) = self.session_id.as_deref() {
            return self.host == scope.host && scope.daemon_id.as_deref() == Some(sid);
        }
        self.host == scope.host
    }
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

/// Independent Scratchpad state owned by a single terminal session / tab.
#[derive(Clone, Debug)]
pub struct SessionPad {
    pub open: bool,
    pub layout: WideLayout,
    pub pane: Pane,
    pub split_ratio: f32,
    pub active_note: Option<String>,
    pub drafts: Vec<Draft>,
    pub active_draft: u64,
    next_draft_id: u64,
}

impl Default for SessionPad {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionPad {
    pub fn new() -> Self {
        Self {
            open: false,
            layout: WideLayout::Split,
            pane: Pane::Drafts,
            split_ratio: DEFAULT_SPLIT_RATIO,
            active_note: None,
            drafts: vec![Draft::blank(1)],
            active_draft: 1,
            next_draft_id: 2,
        }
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

    pub fn can_shortcut_inject(&self, split_capable: bool) -> bool {
        if split_capable {
            self.layout != WideLayout::MessagesOnly
        } else {
            self.pane == Pane::Drafts
        }
    }

    pub fn messages_visible(&self, split_capable: bool) -> bool {
        if split_capable {
            self.layout != WideLayout::DraftsOnly
        } else {
            self.pane == Pane::Messages
        }
    }

    fn ensure_drafts_visible(&mut self) {
        self.pane = Pane::Drafts;
        if self.layout == WideLayout::MessagesOnly {
            self.layout = WideLayout::Split;
        }
    }

    fn new_draft(&mut self) -> u64 {
        let id = self.next_draft_id;
        self.next_draft_id += 1;
        self.drafts.push(Draft::blank(id));
        self.active_draft = id;
        self.ensure_drafts_visible();
        id
    }

    fn reply_in_new_draft(&mut self) -> u64 {
        let current = self.active_draft();
        if current.is_empty() && current.injected_count == 0 && current.title.trim().is_empty() {
            let id = current.id;
            self.active_draft_mut().mode = Mode::Edit;
            self.ensure_drafts_visible();
            id
        } else {
            self.new_draft()
        }
    }

    fn fork_body_to_draft(&mut self, title: String, body: &str) -> u64 {
        let id = self.next_draft_id;
        self.next_draft_id += 1;
        self.drafts.push(Draft {
            id,
            title,
            edit: TextEdit::new(body),
            mode: Mode::Edit,
            attachments: Vec::new(),
            deliver_as_file: false,
            injected_count: 0,
        });
        self.active_draft = id;
        self.ensure_drafts_visible();
        id
    }

    fn close_draft(&mut self, id: u64) {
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
    }

    fn clear_drafts(&mut self) {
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

/// Verification status of one diagnostic check self-reported by an Agent.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentCheckStatus {
    Pass,
    Warn,
    Fail,
    Skip,
}

/// One diagnostic check item from `retty verify` stored on a registered Agent profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentCheck {
    pub name: String,
    pub status: AgentCheckStatus,
    pub detail: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fix_hint: Option<String>,
}

/// Self-registered Agent profile pushed from a local or remote Retty daemon.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegisteredAgent {
    pub host: String,
    pub machine: String,
    pub id: String,
    pub name: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub version: Option<String>,
    pub session_id: Option<String>,
    pub hook_mode: String,
    pub prefs_mode: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub skill_path: Option<String>,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub hook_path: Option<String>,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub capabilities: Vec<String>,
    pub checks: Vec<AgentCheck>,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub updated_at: u64,
}

impl RegisteredAgent {
    pub fn pass_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == AgentCheckStatus::Pass)
            .count()
    }

    pub fn warn_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == AgentCheckStatus::Warn)
            .count()
    }

    pub fn fail_count(&self) -> usize {
        self.checks
            .iter()
            .filter(|c| c.status == AgentCheckStatus::Fail)
            .count()
    }

    pub fn first_issue(&self) -> Option<&AgentCheck> {
        self.checks
            .iter()
            .find(|c| c.status == AgentCheckStatus::Fail)
            .or_else(|| {
                self.checks
                    .iter()
                    .find(|c| c.status == AgentCheckStatus::Warn)
            })
    }
}

#[cfg(unix)]
fn convert_agent(
    host: &str,
    machine: &str,
    profile: retty_daemon::AgentProfile,
) -> RegisteredAgent {
    RegisteredAgent {
        host: host.to_owned(),
        machine: machine.to_owned(),
        id: profile.id,
        name: profile.name,
        version: profile.version,
        session_id: profile.session_id.map(|s| s.to_string()),
        hook_mode: profile.hook_mode,
        prefs_mode: profile.prefs_mode,
        skill_path: profile.skill_path,
        hook_path: profile.hook_path,
        capabilities: profile.capabilities,
        checks: profile
            .checks
            .into_iter()
            .map(|c| AgentCheck {
                name: c.name,
                status: match c.status {
                    retty_daemon::CheckStatus::Pass => AgentCheckStatus::Pass,
                    retty_daemon::CheckStatus::Warn => AgentCheckStatus::Warn,
                    retty_daemon::CheckStatus::Fail => AgentCheckStatus::Fail,
                    retty_daemon::CheckStatus::Skip => AgentCheckStatus::Skip,
                },
                detail: c.detail,
                fix_hint: c.fix_hint,
            })
            .collect(),
        updated_at: profile.updated_at,
    }
}

enum Event {
    #[cfg(unix)]
    Notes {
        host: String,
        machine: String,
        notes: Vec<retty_daemon::Note>,
    },
    #[cfg(unix)]
    Agents {
        host: String,
        machine: String,
        agents: Vec<retty_daemon::AgentProfile>,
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
    streams: Mutex<Vec<retty_daemon::ShutdownHandle>>,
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
        self.streams.lock().unwrap().push(handle);
        Ok(())
    }
    fn shutdown_all(&self) {
        self.stopped.store(true, Ordering::Release);
        let handles: Vec<_> = self.streams.lock().unwrap().drain(..).collect();
        for handle in handles {
            let _ = handle.shutdown();
        }
    }
}

#[cfg(unix)]
impl Drop for Stop {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[cfg(unix)]
struct NoteSource {
    socket: PathBuf,
    stop: Arc<Stop>,
}

pub struct Scratchpad {
    pads: HashMap<usize, SessionPad>,
    default_pad: SessionPad,
    pub notes: Vec<StoredNote>,
    pub agents: Vec<RegisteredAgent>,
    #[cfg_attr(not(unix), allow(dead_code))]
    reply_prefs: String,
    pub split_width: f32,
    split_drag_start: Option<(usize, f32)>,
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
}

impl Scratchpad {
    pub fn new(waker: SharedWaker) -> Self {
        let (tx, rx) = mpsc::channel();
        let wake_clone = waker.clone();
        let image_cache = ImageCache::new(std::sync::Arc::new(move || wake(&wake_clone)));
        Self {
            pads: HashMap::new(),
            default_pad: SessionPad::new(),
            notes: Vec::new(),
            agents: Vec::new(),
            reply_prefs: String::new(),
            split_width: 0.0,
            split_drag_start: None,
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
        }
    }

    pub fn set_waker(&mut self, waker: SharedWaker) {
        self.wake = waker.clone();
        self.image_cache = ImageCache::new(std::sync::Arc::new(move || wake(&waker)));
        self.decoded_images.clear();
        #[cfg(unix)]
        self.fetching_images.clear();
    }

    pub fn pad(&self, session_id: usize) -> &SessionPad {
        self.pads.get(&session_id).unwrap_or(&self.default_pad)
    }

    pub fn pad_mut(&mut self, session_id: usize) -> &mut SessionPad {
        self.pads.entry(session_id).or_default()
    }

    pub fn is_open(&self, session_id: usize) -> bool {
        self.pads.get(&session_id).is_some_and(|p| p.open)
    }

    pub fn remove_session(&mut self, session_id: usize) {
        if let Some(pad) = self.pads.remove(&session_id) {
            #[cfg(unix)]
            for draft in &pad.drafts {
                for att in &draft.attachments {
                    att.cancel.cancel();
                }
            }
            let _ = pad;
        }
        self.notes.retain(|n| n.target_session != Some(session_id));
        if self
            .split_drag_start
            .is_some_and(|(id, _)| id == session_id)
        {
            self.split_drag_start = None;
        }
    }

    pub fn notes_for<'a>(&'a self, scope: &'a SessionScope) -> Vec<&'a StoredNote> {
        self.notes.iter().filter(|n| n.belongs_to(scope)).collect()
    }

    pub fn unread_for(&self, scope: &SessionScope) -> usize {
        self.notes
            .iter()
            .filter(|n| !n.read && n.belongs_to(scope))
            .count()
    }

    pub fn active_note_for<'a>(&'a self, scope: &'a SessionScope) -> Option<&'a StoredNote> {
        if let Some(id) = self.pad(scope.session_id).active_note.as_deref()
            && let Some(note) = self
                .notes
                .iter()
                .find(|n| n.id == id && n.belongs_to(scope))
        {
            return Some(note);
        }
        self.notes.iter().find(|n| n.belongs_to(scope))
    }

    pub fn effective_as_file(&self, session_id: usize) -> bool {
        self.pad(session_id).active_draft().effective_as_file()
    }

    pub fn can_shortcut_inject(&self, session_id: usize, split_capable: bool) -> bool {
        self.pad(session_id).can_shortcut_inject(split_capable)
    }

    /// Opens the Scratchpad workspace for `scope`, surfacing unread AI notes for this
    /// session while preserving all user drafts untouched.
    pub fn open_for(&mut self, scope: &SessionScope, split_capable: bool) {
        let unread = self.unread_for(scope);
        let newest_id = self
            .notes
            .iter()
            .find(|n| n.belongs_to(scope))
            .map(|n| n.id.clone());
        let newest_unread_id = self
            .notes
            .iter()
            .find(|n| !n.read && n.belongs_to(scope))
            .map(|n| n.id.clone());
        let has_notes = newest_id.is_some();

        let pad = self.pad_mut(scope.session_id);
        pad.open = true;
        if unread > 0 {
            if let Some(id) = newest_unread_id {
                pad.active_note = Some(id);
            }
            pad.pane = Pane::Messages;
            if pad.layout == WideLayout::DraftsOnly {
                pad.layout = WideLayout::Split;
            }
        } else {
            if pad.active_note.is_none() {
                pad.active_note = newest_id;
            }
            if !has_notes {
                pad.pane = Pane::Drafts;
            }
        }
        if pad.messages_visible(split_capable) {
            self.mark_active_read_for(scope);
            self.prefetch_note_images_for(scope);
        }
    }

    pub fn sync_visible_for(&mut self, scope: &SessionScope, split_capable: bool) {
        if !self.is_open(scope.session_id) {
            return;
        }
        if self.pad(scope.session_id).messages_visible(split_capable) {
            self.mark_active_read_for(scope);
            self.prefetch_note_images_for(scope);
        }
    }

    pub fn close_for(&mut self, session_id: usize) {
        if let Some(pad) = self.pads.get_mut(&session_id) {
            pad.open = false;
        }
        self.zoom_target = None;
        self.drop_hover = false;
        self.split_drag_start = None;
    }

    pub fn select_pane(&mut self, scope: &SessionScope, pane: Pane) {
        let newest = self
            .notes
            .iter()
            .find(|n| n.belongs_to(scope))
            .map(|n| n.id.clone());
        let pad = self.pad_mut(scope.session_id);
        pad.pane = pane;
        if pane == Pane::Messages && pad.active_note.is_none() {
            pad.active_note = newest;
        }
        self.zoom_target = None;
        if pane == Pane::Messages {
            self.mark_active_read_for(scope);
            self.prefetch_note_images_for(scope);
        }
    }

    pub fn set_layout(&mut self, scope: &SessionScope, layout: WideLayout) {
        let newest = self
            .notes
            .iter()
            .find(|n| n.belongs_to(scope))
            .map(|n| n.id.clone());
        let pad = self.pad_mut(scope.session_id);
        pad.layout = layout;
        if layout != WideLayout::DraftsOnly && pad.active_note.is_none() {
            pad.active_note = newest;
        }
        self.zoom_target = None;
        if layout != WideLayout::DraftsOnly {
            self.mark_active_read_for(scope);
            self.prefetch_note_images_for(scope);
        }
    }

    pub fn resize_split(&mut self, session_id: usize, drag: &rune::Drag) {
        let width = self.split_width.max(320.0);
        match drag.phase {
            rune::Phase::Down => {
                let current = self.pad(session_id).split_ratio;
                self.split_drag_start = Some((session_id, current));
            }
            rune::Phase::Move => {
                if let Some((owner, start)) = self.split_drag_start
                    && owner == session_id
                {
                    self.pad_mut(session_id).split_ratio =
                        (start + drag.dx / width).clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO);
                }
            }
            rune::Phase::Up => {
                if let Some((owner, start)) = self.split_drag_start.take()
                    && owner == session_id
                {
                    if drag.cancelled() {
                        self.pad_mut(session_id).split_ratio = start;
                    } else if drag.clicks >= 2 && drag.dx.abs() < 4.0 {
                        self.pad_mut(session_id).split_ratio = DEFAULT_SPLIT_RATIO;
                    }
                }
            }
        }
    }

    /// Updates live Reply Preferences and pushes them immediately to every watched daemon.
    pub fn set_reply_prefs(&mut self, prefs: String) {
        self.reply_prefs = prefs.clone();
        #[cfg(unix)]
        {
            let sockets: Vec<PathBuf> = self.sources.values().map(|s| s.socket.clone()).collect();
            if !sockets.is_empty() {
                std::thread::Builder::new()
                    .name("retty-prefs-sync".into())
                    .spawn(move || {
                        for socket in sockets {
                            if let Ok(mut client) = retty_daemon::Client::connect(&socket)
                                && client.hello().is_ok_and(|info| info.supports_agents())
                            {
                                let _ = client.set_prefs(&prefs);
                            }
                        }
                    })
                    .ok();
            }
        }
    }

    /// Removes one self-registered Agent profile locally and from its daemon.
    pub fn delete_agent(&mut self, host: &str, id: &str) {
        self.agents.retain(|a| !(a.host == host && a.id == id));
        #[cfg(unix)]
        if let Some(source) = self.sources.get(host) {
            let socket = source.socket.clone();
            let agent_id = id.to_owned();
            std::thread::Builder::new()
                .name("retty-agent-del".into())
                .spawn(move || {
                    if let Ok(mut client) = retty_daemon::Client::connect(&socket)
                        && client.hello().is_ok_and(|info| info.supports_agents())
                    {
                        let _ = client.delete_agent(&agent_id);
                    }
                })
                .ok();
        }
    }

    /// Returns the registered Agent best matching `scope`: exact `session_id` match first,
    /// otherwise the sole registered Agent on that host (never mislabeling multi-agent hosts).
    pub fn agent_for_scope(&self, scope: &SessionScope) -> Option<&RegisteredAgent> {
        if let Some(sid) = scope.daemon_id.as_deref()
            && let Some(exact) = self
                .agents
                .iter()
                .find(|a| a.host == scope.host && a.session_id.as_deref() == Some(sid))
        {
            return Some(exact);
        }
        let mut on_host = self.agents.iter().filter(|a| a.host == scope.host);
        let first = on_host.next()?;
        if on_host.next().is_none() {
            Some(first)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub fn push_test_agent(&mut self, agent: RegisteredAgent) {
        self.agents
            .retain(|a| !(a.host == agent.host && a.id == agent.id));
        self.agents.insert(0, agent);
    }

    /// Starts watching notes, reply prefs sync, and registered agents on a local or remote daemon.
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
        let prefs_snapshot = self.reply_prefs.clone();

        // Spawn live Agent Registry watcher + initial live Reply Preferences push.
        {
            let host_id = host_id.clone();
            let machine_name = machine_name.clone();
            let socket = socket.clone();
            let stop = stop.clone();
            let tx = tx.clone();
            let waker = waker.clone();
            std::thread::Builder::new()
                .name(format!("retty-agents-{host_id}"))
                .spawn(move || {
                    let mut failures = 0u64;
                    let mut synced_prefs = false;
                    while stop.active() {
                        let start = Instant::now();
                        let result = (|| -> std::io::Result<bool> {
                            let mut client = retty_daemon::Client::connect(&socket)?;
                            let info = client.hello()?;
                            if !info.supports_agents() {
                                return Ok(false);
                            }
                            if !synced_prefs {
                                let _ = client.set_prefs(&prefs_snapshot);
                                synced_prefs = true;
                            }
                            drop(client);
                            let mut sub = retty_daemon::Client::subscribe_agents(&socket)?;
                            stop.register(sub.shutdown_handle()?)?;
                            while stop.active() {
                                let agents = sub.recv()?;
                                let _ = tx.send(Event::Agents {
                                    host: host_id.clone(),
                                    machine: machine_name.clone(),
                                    agents,
                                });
                                wake(&waker);
                            }
                            Ok(true)
                        })();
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
            source.stop.shutdown_all();
        }
    }

    #[cfg(unix)]
    pub fn watching(&self, host: &str) -> bool {
        self.sources.contains_key(host)
    }

    /// Selects an Agent incoming note in `scope` for read-only viewing. NEVER overwrites drafts.
    pub fn select_note(&mut self, scope: &SessionScope, id: &str) {
        let Some(idx) = self
            .notes
            .iter()
            .position(|n| n.id == id && n.belongs_to(scope))
        else {
            return;
        };
        self.notes[idx].read = true;
        let pad = self.pad_mut(scope.session_id);
        pad.active_note = Some(id.to_owned());
        pad.pane = Pane::Messages;
        self.zoom_target = None;
        self.prefetch_note_images_for(scope);
    }

    /// Opens an existing local Markdown file (for example from the desktop Inbox) into
    /// `scope`'s read-only AI Messages stream without overwriting user drafts.
    #[cfg(unix)]
    pub fn open_markdown_file(
        &mut self,
        scope: &SessionScope,
        path: &Path,
        title: &str,
        machine: &str,
    ) -> Result<(), String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
            return Err(tr!("scratchpad.fileTooLarge").into());
        }
        let body = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let id = format!("file:{}:{}", scope.session_id, path.display());
        let base_dir = path.parent().map(Path::to_path_buf);
        self.notes.retain(|n| n.id != id);
        self.notes.insert(
            0,
            StoredNote {
                id: id.clone(),
                host: scope.host.clone(),
                machine: machine.to_owned(),
                title: title.to_owned(),
                body,
                session_id: None,
                target_session: Some(scope.session_id),
                created_at: now_secs(),
                read: true,
                base_dir,
                daemon_note_id: None,
                images: Vec::new(),
            },
        );
        self.known_ids.insert(id.clone());
        self.select_note(scope, &id);
        Ok(())
    }

    pub fn new_draft(&mut self, session_id: usize) -> u64 {
        self.zoom_target = None;
        self.pad_mut(session_id).new_draft()
    }

    pub fn reply_in_new_draft(&mut self, session_id: usize) -> u64 {
        self.zoom_target = None;
        self.pad_mut(session_id).reply_in_new_draft()
    }

    pub fn fork_note_to_draft(&mut self, session_id: usize, note_id: &str) -> Option<u64> {
        let note = self.notes.iter().find(|n| n.id == note_id)?.clone();
        self.zoom_target = None;
        Some(
            self.pad_mut(session_id)
                .fork_body_to_draft(note.title, &note.body),
        )
    }

    pub fn select_draft(&mut self, session_id: usize, draft_id: u64) {
        let pad = self.pad_mut(session_id);
        if pad.drafts.iter().any(|d| d.id == draft_id) {
            pad.active_draft = draft_id;
            pad.ensure_drafts_visible();
            self.zoom_target = None;
        }
    }

    pub fn close_draft(&mut self, session_id: usize, draft_id: u64) {
        self.pad_mut(session_id).close_draft(draft_id);
        self.zoom_target = None;
    }

    pub fn clear_drafts(&mut self, session_id: usize) {
        self.pad_mut(session_id).clear_drafts();
        self.zoom_target = None;
    }

    pub fn mark_draft_injected(&mut self, session_id: usize, draft_id: u64) {
        if let Some(pad) = self.pads.get_mut(&session_id)
            && let Some(draft) = pad.drafts.iter_mut().find(|d| d.id == draft_id)
        {
            draft.injected_count = draft.injected_count.saturating_add(1);
        }
    }

    pub fn append_markdown_snippet(&mut self, session_id: usize, snippet: &str) {
        let draft = self.pad_mut(session_id).active_draft_mut();
        let mut text = draft.edit.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(snippet);
        draft.edit = TextEdit::new(&text);
        draft.mode = Mode::Edit;
    }

    pub fn toggle_note_task(&mut self, scope: &SessionScope, offset: usize, checked: bool) {
        let Some(id) = self.active_note_for(scope).map(|n| n.id.clone()) else {
            return;
        };
        if let Some(note) = self.notes.iter_mut().find(|n| n.id == id)
            && let Some(updated) = toggle_task_checkbox(&note.body, offset, checked)
        {
            note.body = updated;
        }
    }

    pub fn toggle_active_draft_task(&mut self, session_id: usize, offset: usize, checked: bool) {
        let draft = self.pad_mut(session_id).active_draft_mut();
        if let Some(updated) = toggle_task_checkbox(&draft.edit.text, offset, checked) {
            draft.edit = TextEdit::new(&updated);
        }
    }

    pub fn delete_note(&mut self, scope: &SessionScope, id: &str) {
        #[cfg(unix)]
        let daemon_target = self.notes.iter().find(|n| n.id == id).and_then(|n| {
            let note_id = n.daemon_note_id?;
            let socket = self.sources.get(&n.host)?.socket.clone();
            Some((socket, note_id))
        });
        self.notes.retain(|n| n.id != id);
        let next = self
            .notes
            .iter()
            .find(|n| n.belongs_to(scope))
            .map(|n| n.id.clone());
        let pad = self.pad_mut(scope.session_id);
        if pad.active_note.as_deref() == Some(id) {
            pad.active_note = next;
        }
        self.mark_active_read_for(scope);
        self.prefetch_note_images_for(scope);
        #[cfg(unix)]
        if let Some((socket, note_id)) = daemon_target {
            std::thread::spawn(move || {
                if let Ok(mut client) = retty_daemon::Client::connect(&socket) {
                    let _ = client.delete_note(note_id);
                }
            });
        }
    }

    /// Clears only the notes belonging to `scope` (never wipes other tabs' daemon notes).
    pub fn clear_notes_for(&mut self, scope: &SessionScope) {
        #[cfg(unix)]
        let daemon_deletes: Vec<(PathBuf, retty_daemon::NoteId)> = self
            .notes
            .iter()
            .filter(|n| n.belongs_to(scope))
            .filter_map(|n| {
                let note_id = n.daemon_note_id?;
                let socket = self.sources.get(&n.host)?.socket.clone();
                Some((socket, note_id))
            })
            .collect();
        self.notes.retain(|n| !n.belongs_to(scope));
        if let Some(pad) = self.pads.get_mut(&scope.session_id) {
            pad.active_note = None;
        }
        self.zoom_target = None;
        #[cfg(unix)]
        if !daemon_deletes.is_empty() {
            std::thread::spawn(move || {
                for (socket, note_id) in daemon_deletes {
                    if let Ok(mut client) = retty_daemon::Client::connect(&socket) {
                        let _ = client.delete_note(note_id);
                    }
                }
            });
        }
    }

    pub fn mark_active_read_for(&mut self, scope: &SessionScope) {
        let Some(id) = self.active_note_for(scope).map(|n| n.id.clone()) else {
            return;
        };
        if let Some(note) = self.notes.iter_mut().find(|n| n.id == id) {
            note.read = true;
        }
    }

    pub fn remove_attachment(&mut self, id: u64) {
        for pad in self.pads.values_mut() {
            for draft in &mut pad.drafts {
                if let Some(pos) = draft.attachments.iter().position(|a| a.id == id) {
                    let removed = draft.attachments.remove(pos);
                    #[cfg(unix)]
                    removed.cancel.cancel();
                    let _ = removed;
                    return;
                }
            }
        }
    }

    #[cfg(all(test, unix))]
    pub fn clear_active_attachments(&mut self, session_id: usize) {
        let draft = self.pad_mut(session_id).active_draft_mut();
        for att in &draft.attachments {
            att.cancel.cancel();
        }
        draft.attachments.clear();
    }

    pub fn insert_attachment_into_draft(&mut self, session_id: usize, id: u64) {
        let draft = self.pad_mut(session_id).active_draft_mut();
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

    #[cfg(unix)]
    pub fn stage_dropped_files(
        &mut self,
        session_id: usize,
        files: Vec<PathBuf>,
        target_host: String,
        remote_target: Option<crate::upload::Target>,
    ) {
        self.pad_mut(session_id).ensure_drafts_visible();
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
                self.pad_mut(session_id)
                    .active_draft_mut()
                    .attachments
                    .push(Attachment {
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
                self.pad_mut(session_id)
                    .active_draft_mut()
                    .attachments
                    .push(Attachment {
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
    pub fn stage_dropped_files(
        &mut self,
        session_id: usize,
        files: Vec<PathBuf>,
        target_host: String,
    ) {
        self.pad_mut(session_id).ensure_drafts_visible();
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
            self.pad_mut(session_id)
                .active_draft_mut()
                .attachments
                .push(Attachment {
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

    pub fn prefetch_note_images_for(&mut self, scope: &SessionScope) {
        #[cfg(unix)]
        {
            let Some(note) = self.active_note_for(scope).cloned() else {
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
        #[cfg(not(unix))]
        let _ = scope;
    }

    #[cfg(unix)]
    pub fn resolve_note_image(&self, note: &StoredNote, src: &str) -> Option<Image> {
        if let Some(meta) = note.images.iter().find(|i| i.src == src)
            && let Some(img) = self.decoded_images.get(&meta.sha256)
        {
            return Some(img.clone());
        }
        self.decoded_images.get(src).cloned()
    }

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

    #[cfg(all(test, unix))]
    pub fn resolve_image(&self, scope: &SessionScope, src: &str) -> Option<Image> {
        if let Some(note) = self.active_note_for(scope)
            && let Some(img) = self.resolve_note_image(note, src)
        {
            return Some(img);
        }
        self.resolve_draft_image(self.pad(scope.session_id).active_draft(), src)
    }

    /// Composes the clean text injected into `session_id`'s terminal from its active Draft:
    /// exact user draft plus any ready attachment paths not already referenced in the draft.
    /// Never adds boilerplate and never appends a trailing Enter.
    pub fn build_injection_text(&self, session_id: usize) -> Result<(u64, String), String> {
        let draft = self.pad(session_id).active_draft();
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
    pub(crate) fn poll(
        &mut self,
        active_scope: Option<&SessionScope>,
        active_scratchpad_visible: bool,
        split_capable: bool,
    ) -> PollResult {
        #[cfg(not(unix))]
        let _ = (active_scope, active_scratchpad_visible, split_capable);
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
                    let mut newly_arrived: Vec<StoredNote> = Vec::new();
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
                        let stored = StoredNote {
                            id: key,
                            host: host.clone(),
                            machine: machine.clone(),
                            title: note.title,
                            body: note.body,
                            session_id: note.session_id.map(|s| s.to_string()),
                            target_session: None,
                            created_at: note.created_at,
                            read: was_read,
                            base_dir: None,
                            daemon_note_id: Some(note.id),
                            images: note.images,
                        };
                        if is_new {
                            newly_arrived.push(stored.clone());
                        }
                        merged.push(stored);
                    }
                    merged.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
                    self.notes = merged;

                    if let Some(newest) = newly_arrived.first() {
                        let viewing_this_note = active_scope.is_some_and(|scope| {
                            active_scratchpad_visible
                                && newest.belongs_to(scope)
                                && self.pad(scope.session_id).messages_visible(split_capable)
                        });
                        if !viewing_this_note {
                            arrived = Some(newest.title.clone());
                        }
                        if let Some(scope) = active_scope
                            && newest.belongs_to(scope)
                        {
                            self.pad_mut(scope.session_id).active_note = Some(newest.id.clone());
                            if viewing_this_note
                                && let Some(n) = self.notes.iter_mut().find(|n| n.id == newest.id)
                            {
                                n.read = true;
                            }
                            self.prefetch_note_images_for(scope);
                        }
                    } else if let Some(scope) = active_scope
                        && active_scratchpad_visible
                    {
                        self.prefetch_note_images_for(scope);
                    }
                }
                #[cfg(unix)]
                Event::Agents {
                    host,
                    machine,
                    agents,
                } => {
                    self.agents.retain(|a| a.host != host);
                    for profile in agents {
                        self.agents.push(convert_agent(&host, &machine, profile));
                    }
                    self.agents.sort_by(|a, b| {
                        b.updated_at
                            .cmp(&a.updated_at)
                            .then(a.host.cmp(&b.host))
                            .then(a.id.cmp(&b.id))
                    });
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
                    'outer: for pad in self.pads.values_mut() {
                        for draft in &mut pad.drafts {
                            if let Some(att) = draft.attachments.iter_mut().find(|a| a.id == id) {
                                att.status = match result {
                                    Ok(path) => AttachmentStatus::Ready(path),
                                    Err(err) => AttachmentStatus::Failed(err),
                                };
                                break 'outer;
                            }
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

    /// Injects a synthetic Agent note directly into `session_id`'s tab in tests without
    /// touching user drafts or any other tab.
    #[cfg(test)]
    pub fn push_test_note(&mut self, session_id: usize, title: &str, body: &str) -> String {
        let id = format!("test:{}:{}", session_id, self.notes.len() + 1);
        self.notes.insert(
            0,
            StoredNote {
                id: id.clone(),
                host: "local".into(),
                machine: "Local".into(),
                title: title.into(),
                body: body.into(),
                session_id: None,
                target_session: Some(session_id),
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
        self.pad_mut(session_id).active_note = Some(id.clone());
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
        sp.pad_mut(1).active_draft_mut().edit = TextEdit::new("Review this patch carefully.");
        assert_eq!(
            sp.build_injection_text(1).unwrap().1,
            "Review this patch carefully."
        );

        sp.pad_mut(1)
            .active_draft_mut()
            .attachments
            .push(Attachment {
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
            sp.build_injection_text(1).unwrap().1,
            "Review this patch carefully.\n\n/tmp/loss.png"
        );
        sp.insert_attachment_into_draft(1, 1);
        assert_eq!(
            sp.build_injection_text(1).unwrap().1,
            "Review this patch carefully.\n![loss.png](</tmp/loss.png>)"
        );
    }

    #[test]
    fn injection_blocks_while_attachments_are_uploading() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        sp.pad_mut(1).active_draft_mut().edit = TextEdit::new("Hello");
        sp.pad_mut(1)
            .active_draft_mut()
            .attachments
            .push(Attachment {
                id: 1,
                name: "big.bin".into(),
                source_path: PathBuf::from("/tmp/big.bin"),
                target_host: "gpu".into(),
                is_image: false,
                status: AttachmentStatus::Uploading,
                #[cfg(unix)]
                cancel: crate::upload::Cancellation::default(),
            });
        assert!(sp.build_injection_text(1).is_err());
    }

    #[test]
    fn per_tab_sessions_isolate_ai_messages_and_user_drafts_completely() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        let scope_a = SessionScope {
            session_id: 1,
            host: "local".into(),
            daemon_id: Some("sess-a".into()),
        };
        let scope_b = SessionScope {
            session_id: 2,
            host: "local".into(),
            daemon_id: Some("sess-b".into()),
        };

        sp.pad_mut(1).active_draft_mut().edit = TextEdit::new("Draft for Agent A");
        sp.pad_mut(2).active_draft_mut().edit = TextEdit::new("Draft for Agent B");
        let note_a = sp.push_test_note(1, "Agent A Report", "# A");
        let note_b = sp.push_test_note(2, "Agent B Report", "# B");

        assert_eq!(sp.notes_for(&scope_a).len(), 1);
        assert_eq!(sp.notes_for(&scope_b).len(), 1);
        assert_eq!(sp.active_note_for(&scope_a).unwrap().id, note_a);
        assert_eq!(sp.active_note_for(&scope_b).unwrap().id, note_b);
        assert_eq!(sp.unread_for(&scope_a), 1);
        assert_eq!(sp.unread_for(&scope_b), 1);

        // Opening Tab A marks A read while leaving Tab B unread and drafts untouched.
        sp.open_for(&scope_a, true);
        assert!(sp.is_open(1));
        assert!(!sp.is_open(2));
        assert_eq!(sp.unread_for(&scope_a), 0);
        assert_eq!(sp.unread_for(&scope_b), 1);
        assert_eq!(sp.pad(1).active_draft().edit.text, "Draft for Agent A");
        assert_eq!(sp.pad(2).active_draft().edit.text, "Draft for Agent B");

        // Clearing Tab A's notes leaves Tab B's notes intact.
        sp.clear_notes_for(&scope_a);
        assert!(sp.notes_for(&scope_a).is_empty());
        assert_eq!(sp.notes_for(&scope_b).len(), 1);
    }
}
