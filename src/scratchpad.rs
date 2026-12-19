//! Tab-owned Causal Timeline Scratchpad: each terminal session owns an independent
//! `SessionPad` presenting a single unified chronological timeline (`#1 → #2 → #3 → ○ #4`)
//! where every turn causally pairs the user's message with the Agent's rendered Markdown
//! reply (+ LaTeX math, Mermaid, bundled images), navigated by a collapsible left
//! Timeline Spine with pinning and anchored by one clean advancing Composer.

mod archive;
mod svg;
#[cfg(unix)]
use crate::core::agent_pad::TargetGuard;
use crate::core::agent_pad::{
    AgentLeaseSource, AgentPadCore, DeliveryPayload, Effect as CoreEffect, Event as CoreEvent,
    PadKey,
};
use crate::terminal::{SharedWaker, wake};
use rune::{Image, ImageCache, TextEdit};
use rune_kit_core::ImageZoom;
use std::collections::{HashMap, HashSet};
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

/// Minimum tab content width required for side-by-side Split layout or showing the Spine beside content.
pub(crate) const SPLIT_MIN_WIDTH: f32 = 720.0;

const MAX_LOCAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DECODED_IMAGES: usize = 64;
const DEFAULT_SPLIT_RATIO: f32 = 0.50;
const MIN_SPLIT_RATIO: f32 = 0.28;
const MAX_SPLIT_RATIO: f32 = 0.72;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn now_millis_monotonic() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut prev = LAST.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let next = wall.max(prev.saturating_add(1));
        match LAST.compare_exchange_weak(
            prev,
            next,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

/// Identifies a specific Retty terminal session for routing AI notes and isolating timelines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionScope {
    pub session_id: usize,
    pub host: String,
    pub daemon_id: Option<String>,
    pub conversation_key: Option<String>,
}

/// Active view mode inside the advancing Composer.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Preview,
    #[default]
    Edit,
}

/// Workspace layout inside a Tab's Scratchpad.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimelineLayout {
    /// Default: Left collapsible Timeline Spine + Right (selected step top, advancing Composer bottom).
    #[default]
    Advance,
    /// Long-form writing: Left Timeline reader + draggable divider + Right tall Composer.
    Split,
    /// Continuous reading: All steps `#1 → #2 → #3` stacked chronologically (hides Composer).
    Stream,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum AttachmentStatus {
    #[cfg_attr(not(unix), allow(dead_code))]
    Uploading,
    Ready(String),
    Failed(String),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Attachment {
    pub id: u64,
    pub name: String,
    pub source_path: PathBuf,
    pub is_image: bool,
    pub status: AttachmentStatus,
    #[cfg(unix)]
    #[serde(skip)]
    cancel: crate::upload::Cancellation,
}

/// Read-only incoming message pushed by an Agent (`retty capture` / `retty note`) or opened from Inbox.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct StoredNote {
    pub id: String,
    pub host: String,
    pub machine: String,
    pub title: String,
    pub body: String,
    /// Optional triggering user prompt captured from hook/transcript (for terminal-typed turns).
    pub prompt: Option<String>,
    pub session_id: Option<String>,
    pub conversation_key: Option<String>,
    /// Explicit local Retty session binding (for Inbox-opened `.md` files and tests).
    pub target_session: Option<usize>,
    pub created_at: u64,
    #[serde(default)]
    pub observed_at_ms: u64,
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
    #[cfg(unix)]
    fn from_daemon(host: &str, machine: &str, note: retty_daemon::Note, was_read: bool) -> Self {
        Self {
            id: format!("{host}:{}", note.id),
            host: host.to_owned(),
            machine: machine.to_owned(),
            title: note.title,
            body: note.body,
            prompt: note.prompt,
            session_id: note.session_id.map(|s| s.to_string()),
            conversation_key: note.conversation_key,
            target_session: None,
            created_at: note.created_at,
            observed_at_ms: 0,
            read: was_read,
            base_dir: None,
            daemon_note_id: Some(note.id),
            images: note.images,
        }
    }

    pub fn sort_ms(&self) -> u64 {
        if self.observed_at_ms > 0 {
            self.observed_at_ms
        } else {
            self.created_at.saturating_mul(1000)
        }
    }

    /// Named conversations never fall back to matching the originating PTY.
    /// Returns true if this note belongs to the given Retty terminal session.
    pub fn belongs_to(&self, scope: &SessionScope) -> bool {
        if self.conversation_key.is_some() || scope.conversation_key.is_some() {
            return self.host == scope.host && self.conversation_key == scope.conversation_key;
        }
        if let Some(target) = self.target_session {
            return target == scope.session_id;
        }
        if let Some(sid) = self.session_id.as_deref() {
            return self.host == scope.host && scope.daemon_id.as_deref() == Some(sid);
        }
        // Unaddressed notes must never fan out to all terminals on one machine.
        false
    }
}

/// One user message committed onto this Tab's Timeline by injecting from the Composer.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct SentStep {
    pub id: u64,
    pub text: String,
    pub attachments: Vec<String>,
    pub created_at: u64,
    #[serde(default)]
    pub created_at_ms: u64,
    /// Paired Agent reply (`StoredNote.id`) once the Agent completes this turn.
    pub paired_note_id: Option<String>,
}

impl SentStep {
    pub fn sort_ms(&self) -> u64 {
        if self.created_at_ms > 0 {
            self.created_at_ms
        } else {
            self.created_at.saturating_mul(1000)
        }
    }
}

/// One unified chronological step on a Tab's causal Timeline (`#1`, `#2`, `#3`…).
#[derive(Clone, Debug)]
pub struct TimelineStep {
    /// 1-based chronological step number.
    pub index: usize,
    /// Stable step identifier (`sent:<id>` or `note:<first_note_id>`).
    pub key: String,
    /// Concise single-line topic shown in the Timeline Spine and step header.
    pub summary: String,
    /// User message that initiated this step (from Composer or captured terminal input).
    pub user_text: Option<String>,
    /// Attachment names sent from the Composer on this step.
    pub user_attachments: Vec<String>,
    /// Chronological Agent reply segments produced for this turn (empty while waiting).
    pub notes: Vec<StoredNote>,
    pub pinned: bool,
    pub unread: bool,
}

impl TimelineStep {
    /// Returns the combined Markdown body across all reply segments in chronological order.
    pub fn combined_body(&self) -> Option<String> {
        if self.notes.is_empty() {
            return None;
        }
        Some(
            self.notes
                .iter()
                .map(|n| n.body.as_str())
                .collect::<Vec<_>>()
                .join("\n\n---\n\n"),
        )
    }
}

/// Single clean Composer advancing this Tab's Timeline to step `#(N+1)`.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct Composer {
    #[serde(with = "archive::editor")]
    pub edit: TextEdit,
    pub mode: Mode,
    pub attachments: Vec<Attachment>,
    pub deliver_as_file: bool,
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
            mode: Mode::Edit,
            attachments: Vec::new(),
            deliver_as_file: false,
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
        self.mode = Mode::Edit;
        self.attachments.clear();
        self.deliver_as_file = false;
    }
}

/// Payload prepared for terminal injection + Timeline step commit.
pub type InjectionPayload = DeliveryPayload;

/// Independent Scratchpad Timeline state owned by one conversation or anonymous PTY.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct SessionPad {
    pub layout: TimelineLayout,
    pub spine_open: bool,
    pub pinned_only: bool,
    pub split_ratio: f32,
    /// Selected step key (`"sent:<id>"` or `"note:<id>"`); `None` follows latest step.
    pub selected_step: Option<String>,
    /// Pinned step keys marked as key decisions / milestones.
    pub pinned_keys: HashSet<String>,
    /// User steps injected from this Tab's Composer in chronological order.
    pub sent_steps: Vec<SentStep>,
    /// Single active Composer for advancing the timeline to `#(N+1)`.
    pub composer: Composer,
    next_step_id: u64,
}

impl Default for SessionPad {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionPad {
    pub fn new() -> Self {
        Self {
            layout: TimelineLayout::Advance,
            spine_open: true,
            pinned_only: false,
            split_ratio: DEFAULT_SPLIT_RATIO,
            selected_step: None,
            pinned_keys: HashSet::new(),
            sent_steps: Vec::new(),
            composer: Composer::new(),
            next_step_id: 1,
        }
    }

    pub fn can_shortcut_inject(&self) -> bool {
        self.layout != TimelineLayout::Stream
    }

    fn ensure_composer_visible(&mut self) {
        if self.layout == TimelineLayout::Stream {
            self.layout = TimelineLayout::Advance;
        }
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

fn summarize_text(text: &str, limit: usize) -> String {
    if let Some(first) = text
        .lines()
        .map(clean_heading_line)
        .find(|line| !line.is_empty())
    {
        return truncate_chars(&first, limit);
    }
    String::new()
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

fn prompts_match(sent: &str, captured: &str) -> bool {
    let a = sent.trim();
    let b = captured.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.starts_with(b) || b.starts_with(a)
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
    pub tx_id: u64,
    pub terminal: usize,
    pub session_instance: u64,
    pub input_version: u64,
    pub agent_id: String,
    pub payload: InjectionPayload,
    pub auto_submit: bool,
    pub result: Result<String, String>,
}

pub(crate) struct DrainedScratchpad {
    pub changed: bool,
    #[cfg(unix)]
    pub deletion_error: Option<String>,
    #[cfg(unix)]
    pub staged: Vec<StagedInjection>,
    #[cfg(unix)]
    history: Vec<(usize, String, Vec<StoredNote>)>,
    #[cfg(unix)]
    notes: Vec<(String, String, Vec<retty_daemon::Note>)>,
}

impl DrainedScratchpad {
    pub(crate) fn has_notes_or_history(&self) -> bool {
        #[cfg(unix)]
        {
            !self.history.is_empty() || !self.notes.is_empty()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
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

/// Live lifecycle state of a registered Agent session pushed from the daemon.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentRunState {
    Idle,
    Working,
    Blocked,
    Done,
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
    pub conversation_key: Option<String>,
    pub binding_id: Option<String>,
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
    pub run_state: Option<AgentRunState>,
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
        conversation_key: profile.conversation_key(),
        binding_id: profile.binding_id.map(|id| id.to_string()),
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
        run_state: profile.run_state.map(|s| match s {
            retty_daemon::AgentRunState::Idle => AgentRunState::Idle,
            retty_daemon::AgentRunState::Working => AgentRunState::Working,
            retty_daemon::AgentRunState::Blocked => AgentRunState::Blocked,
            retty_daemon::AgentRunState::Done => AgentRunState::Done,
        }),
        updated_at: profile.updated_at,
    }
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
    History {
        terminal: usize,
        writer: String,
        notes: Vec<StoredNote>,
    },
    #[cfg(unix)]
    Notes {
        host: String,
        machine: String,
        notes: Vec<retty_daemon::Note>,
    },
    #[cfg(unix)]
    Agents {
        source: Arc<Stop>,
        host: String,
        machine: String,
        agents: Vec<retty_daemon::AgentProfile>,
    },
    #[cfg(unix)]
    ImageLoaded {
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
    #[cfg(unix)]
    AgentDeleteFailed(String),
}

#[cfg(unix)]
#[derive(Hash, PartialEq, Eq)]
enum Subscription {
    Agents,
    Notes,
}

#[cfg(unix)]
#[derive(Default)]
struct Stop {
    stopped: AtomicBool,
    streams: Mutex<HashMap<Subscription, retty_daemon::ShutdownHandle>>,
}

#[cfg(unix)]
impl Stop {
    fn active(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }
    fn register(
        &self,
        kind: Subscription,
        handle: retty_daemon::ShutdownHandle,
    ) -> std::io::Result<()> {
        let mut streams = self.streams.lock().unwrap();
        if !self.active() {
            let _ = handle.shutdown();
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        // A reconnect replaces the prior socket clone instead of retaining it.
        streams.insert(kind, handle);
        Ok(())
    }
    fn shutdown_all(&self) {
        self.stopped.store(true, Ordering::Release);
        let handles: Vec<_> = self.streams.lock().unwrap().drain().collect();
        for (_, handle) in handles {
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
    pub(crate) core: AgentPadCore,
    archive: archive::Archive,
    pads: HashMap<PadKey, SessionPad>,
    default_pad: SessionPad,
    pub notes: Vec<StoredNote>,
    pub agents: Vec<RegisteredAgent>,
    #[cfg_attr(not(unix), allow(dead_code))]
    reply_prefs: String,
    pub split_width: f32,
    split_drag_start: Option<(usize, f32)>,
    pub drop_hover: bool,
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
            core: AgentPadCore::new(),
            archive: archive::Archive::default(),
            pads: HashMap::new(),
            default_pad: SessionPad::new(),
            notes: Vec::new(),
            agents: Vec::new(),
            reply_prefs: String::new(),
            split_width: 0.0,
            split_drag_start: None,
            drop_hover: false,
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
        let key = self.core.pad_key(session_id);
        self.pads.get(&key).unwrap_or(&self.default_pad)
    }

    pub fn pad_mut(&mut self, session_id: usize) -> &mut SessionPad {
        let key = self.core.pad_key(session_id);
        if let PadKey::Conversation(conv) = &key {
            self.core.mark_dirty(conv.clone());
        }
        self.pads.entry(key).or_default()
    }

    pub fn is_open(&self, session_id: usize) -> bool {
        self.core.is_open(session_id)
    }

    pub fn is_injecting(&self, session_id: usize) -> bool {
        self.core.is_staging_remote_for(session_id)
    }

    pub fn selection_quote(&self, session_id: usize) -> Option<&str> {
        self.core.selection_quote(session_id)
    }

    pub fn take_selection_quote(&mut self, session_id: usize) -> Option<String> {
        self.core.take_selection_quote(session_id)
    }

    pub(crate) fn agent_lease_sources(&self) -> Vec<AgentLeaseSource> {
        self.agents
            .iter()
            .map(|a| AgentLeaseSource {
                host: a.host.clone(),
                machine: a.machine.clone(),
                agent_id: a.id.clone(),
                session_id: a.session_id.clone(),
                conversation_key: a.conversation_key.clone(),
                binding_id: a.binding_id.clone(),
                healthy: a.fail_count() == 0,
            })
            .collect()
    }

    /// Executes Scratchpad-local effects (`LoadPad`, `SavePad`, `CancelPadUploads`,
    /// `FetchHistory`, `ClearPadUiState`, `ArchiveError`) and returns remaining App effects.
    pub(crate) fn apply_pad_effects(&mut self, effects: Vec<CoreEffect>) -> Vec<CoreEffect> {
        let mut remaining = Vec::new();
        for effect in effects {
            match effect {
                CoreEffect::LoadPad(key) => {
                    let outcome = self.load_conversation_from_disk(&key);
                    let follow = self.core.step(CoreEvent::PadLoaded {
                        conversation: key,
                        outcome,
                    });
                    for e in follow {
                        if let CoreEffect::ArchiveError(msg) = e {
                            self.record_archive_error(msg);
                        } else {
                            remaining.push(e);
                        }
                    }
                }
                CoreEffect::SavePad(key) => self.checkpoint_conversation(&key),
                CoreEffect::CancelPadUploads(key) => self.cancel_pad_uploads(&key),
                CoreEffect::FetchHistory {
                    terminal,
                    conversation,
                    daemon_session_id,
                    binding_id,
                    writer_id,
                    machine,
                } => {
                    #[cfg(unix)]
                    self.spawn_history_fetch(
                        terminal,
                        &conversation,
                        &daemon_session_id,
                        &binding_id,
                        &writer_id,
                        &machine,
                    );
                    #[cfg(not(unix))]
                    let _ = (
                        terminal,
                        conversation,
                        daemon_session_id,
                        binding_id,
                        writer_id,
                        machine,
                    );
                }
                CoreEffect::ClearPadUiState => self.clear_pad_ui_state(),
                CoreEffect::ArchiveError(msg) => self.record_archive_error(msg),
                other => remaining.push(other),
            }
        }
        remaining
    }

    fn clear_pad_ui_state(&mut self) {
        self.zoom_target = None;
        self.drop_hover = false;
        self.split_drag_start = None;
    }

    pub fn remove_session(&mut self, session_id: usize) {
        let effects = self.core.step(CoreEvent::TerminalClosed {
            terminal: session_id,
        });
        let _ = self.apply_pad_effects(effects);
        if let Some(mut pad) = self.pads.remove(&PadKey::Pty(session_id)) {
            pad.composer.clear();
        }
        self.notes.retain(|n| n.target_session != Some(session_id));
        if self
            .split_drag_start
            .is_some_and(|(id, _)| id == session_id)
        {
            self.split_drag_start = None;
        }
    }

    #[cfg(unix)]
    pub fn notes_for<'a>(&'a self, scope: &'a SessionScope) -> Vec<&'a StoredNote> {
        self.notes.iter().filter(|n| n.belongs_to(scope)).collect()
    }

    pub fn unread_for(&self, scope: &SessionScope) -> usize {
        self.notes
            .iter()
            .filter(|n| !n.read && n.belongs_to(scope))
            .count()
    }

    /// Builds the unified chronological Timeline (`#1 → #2 → #3 …`) for `scope`, merging
    /// committed Composer steps with paired or direct Agent notes and grouping consecutive
    /// Agent reply segments produced between two user inputs into one turn.
    pub fn timeline_for(&self, scope: &SessionScope) -> Vec<TimelineStep> {
        let pad = self.pad(scope.session_id);
        // `self.notes` is maintained newest-first, so reverse index preserves exact arrival
        // order even when two notes share a 1-second timestamp and random UUIDs.
        let total_notes = self.notes.len();
        let mut remaining_notes: HashMap<&str, (&StoredNote, usize)> = self
            .notes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.belongs_to(scope))
            .map(|(idx, n)| (n.id.as_str(), (n, total_notes - idx)))
            .collect();

        enum RawItem<'a> {
            Sent {
                sent: &'a SentStep,
                paired: Option<(&'a StoredNote, usize)>,
            },
            Note(&'a StoredNote, usize),
        }

        struct SortEntry<'a> {
            sort_time: u64,
            sort_kind: u8,
            sort_seq: u64,
            sort_id: String,
            item: RawItem<'a>,
        }

        let mut items: Vec<SortEntry<'_>> = Vec::new();
        for sent in &pad.sent_steps {
            let paired = sent
                .paired_note_id
                .as_deref()
                .and_then(|nid| remaining_notes.remove(nid));
            let sort_time = paired
                .as_ref()
                .map_or(sent.sort_ms(), |(n, _)| sent.sort_ms().min(n.sort_ms()));
            items.push(SortEntry {
                sort_time,
                sort_kind: 0,
                sort_seq: sent.id,
                sort_id: format!("{:020}", sent.id),
                item: RawItem::Sent { sent, paired },
            });
        }

        // Unpaired notes (direct terminal turns, follow-up segments in a turn, manual notes, or files).
        for (note, rank) in remaining_notes.into_values() {
            items.push(SortEntry {
                sort_time: note.sort_ms(),
                sort_kind: 1,
                sort_seq: rank as u64,
                sort_id: note.id.clone(),
                item: RawItem::Note(note, rank),
            });
        }

        items.sort_by(|a, b| {
            a.sort_time
                .cmp(&b.sort_time)
                .then(a.sort_kind.cmp(&b.sort_kind))
                .then(a.sort_seq.cmp(&b.sort_seq))
                .then(a.sort_id.cmp(&b.sort_id))
        });

        struct MergedStep {
            step: TimelineStep,
            ranks: Vec<usize>,
            can_merge: bool,
        }

        let mut merged: Vec<MergedStep> = Vec::new();
        for entry in items {
            match entry.item {
                RawItem::Sent { sent, paired } => {
                    let key = format!("sent:{}", sent.id);
                    let (notes, ranks) = match paired {
                        Some((n, r)) => (vec![n.clone()], vec![r]),
                        None => (Vec::new(), Vec::new()),
                    };
                    merged.push(MergedStep {
                        step: TimelineStep {
                            index: 0,
                            key,
                            summary: String::new(),
                            user_text: Some(sent.text.clone()),
                            user_attachments: sent.attachments.clone(),
                            notes,
                            pinned: false,
                            unread: false,
                        },
                        ranks,
                        can_merge: true,
                    });
                }
                RawItem::Note(note, rank) => {
                    if note.id.starts_with("file:") {
                        merged.push(MergedStep {
                            step: TimelineStep {
                                index: 0,
                                key: format!("note:{}", note.id),
                                summary: String::new(),
                                user_text: note.prompt.clone(),
                                user_attachments: Vec::new(),
                                notes: vec![note.clone()],
                                pinned: false,
                                unread: false,
                            },
                            ranks: vec![rank],
                            can_merge: false,
                        });
                        continue;
                    }

                    let should_merge = if let Some(prev) = merged.last().filter(|m| m.can_merge) {
                        match note.prompt.as_deref() {
                            // No new user prompt between segments (e.g. manual `retty note`,
                            // background-task wakeup, or continuation reply).
                            None => true,
                            // Same user prompt across multiple Stop hooks in one turn
                            // (including staged-file turns matched via prior segment prompt).
                            Some(note_prompt) => {
                                prev.step
                                    .user_text
                                    .as_deref()
                                    .is_some_and(|p| prompts_match(p, note_prompt))
                                    || prev
                                        .step
                                        .notes
                                        .last()
                                        .and_then(|n| n.prompt.as_deref())
                                        .is_some_and(|p| prompts_match(p, note_prompt))
                            }
                        }
                    } else {
                        false
                    };

                    if should_merge && let Some(prev) = merged.last_mut().filter(|m| m.can_merge) {
                        let mut paired_notes: Vec<(StoredNote, usize)> = prev
                            .step
                            .notes
                            .drain(..)
                            .zip(prev.ranks.drain(..))
                            .collect();
                        paired_notes.push((note.clone(), rank));
                        paired_notes.sort_by(|(na, ra), (nb, rb)| {
                            na.sort_ms()
                                .cmp(&nb.sort_ms())
                                .then(ra.cmp(rb))
                                .then(na.id.cmp(&nb.id))
                        });
                        for (n, r) in paired_notes {
                            prev.step.notes.push(n);
                            prev.ranks.push(r);
                        }
                    } else {
                        merged.push(MergedStep {
                            step: TimelineStep {
                                index: 0,
                                key: format!("note:{}", note.id),
                                summary: String::new(),
                                user_text: note.prompt.clone(),
                                user_attachments: Vec::new(),
                                notes: vec![note.clone()],
                                pinned: false,
                                unread: false,
                            },
                            ranks: vec![rank],
                            can_merge: true,
                        });
                    }
                }
            }
        }

        merged
            .into_iter()
            .enumerate()
            .map(|(i, MergedStep { mut step, .. })| {
                step.index = i + 1;
                step.summary = step
                    .notes
                    .iter()
                    .rev()
                    .find_map(|n| {
                        let t = n.title.trim();
                        (!t.is_empty()).then(|| truncate_chars(t, 36))
                    })
                    .or_else(|| {
                        step.user_text
                            .as_deref()
                            .map(|t| summarize_text(t, 36))
                            .filter(|s| !s.is_empty())
                    })
                    .or_else(|| step.user_attachments.first().cloned())
                    .unwrap_or_else(|| {
                        if step.key.starts_with("sent:") {
                            "…".to_owned()
                        } else {
                            "Agent".to_owned()
                        }
                    });
                step.unread = step.notes.iter().any(|n| !n.read);
                step.pinned = pad.pinned_keys.contains(&step.key)
                    || step
                        .notes
                        .iter()
                        .any(|n| pad.pinned_keys.contains(&format!("note:{}", n.id)));
                step
            })
            .collect()
    }

    #[cfg(unix)]
    fn step_key_for_note(&self, scope: &SessionScope, note_id: &str) -> Option<String> {
        self.timeline_for(scope)
            .into_iter()
            .find(|step| step.notes.iter().any(|n| n.id == note_id))
            .map(|step| step.key)
    }

    /// Resolves the active step in `scope` (falls back to the newest step on the timeline).
    pub fn selected_step_for(&self, scope: &SessionScope) -> Option<TimelineStep> {
        let steps = self.timeline_for(scope);
        if steps.is_empty() {
            return None;
        }
        if let Some(key) = self.pad(scope.session_id).selected_step.as_deref()
            && let Some(found) = steps.iter().find(|s| s.key == key)
        {
            return Some(found.clone());
        }
        steps.into_iter().last()
    }

    pub fn effective_as_file(&self, session_id: usize) -> bool {
        self.pad(session_id).composer.effective_as_file()
    }

    pub fn can_shortcut_inject(&self, session_id: usize) -> bool {
        self.pad(session_id).can_shortcut_inject()
    }

    /// Opens the Scratchpad Timeline for `scope`, highlighting any unread Agent step while
    /// keeping the user's in-progress Composer untouched.
    pub fn open_for_with_quote(&mut self, scope: &SessionScope, selection_quote: Option<String>) {
        let steps = self.timeline_for(scope);
        let target_key = steps
            .iter()
            .rev()
            .find(|s| s.unread)
            .or_else(|| steps.last())
            .map(|s| s.key.clone());

        let effects = self.core.step(CoreEvent::OpenPad {
            terminal: scope.session_id,
            selection_quote,
        });
        let _ = self.apply_pad_effects(effects);
        let pad = self.pad_mut(scope.session_id);
        if let Some(key) = target_key
            && (pad.selected_step.is_none() || steps.iter().any(|s| s.unread && s.key == key))
        {
            pad.selected_step = Some(key);
        }
        self.mark_selected_read_for(scope);
        self.prefetch_note_images_for(scope);
    }

    pub fn sync_visible_for(&mut self, scope: &SessionScope) {
        if !self.is_open(scope.session_id) {
            return;
        }
        self.mark_selected_read_for(scope);
        self.prefetch_note_images_for(scope);
    }

    pub fn close_for(&mut self, session_id: usize) {
        let effects = self.core.step(CoreEvent::ClosePad {
            terminal: session_id,
        });
        let _ = self.apply_pad_effects(effects);
    }

    pub fn select_step(&mut self, scope: &SessionScope, key: &str) {
        let steps = self.timeline_for(scope);
        if let Some(step) = steps.iter().find(|s| s.key == key) {
            for note in &step.notes {
                if let Some(stored) = self.notes.iter_mut().find(|n| n.id == note.id) {
                    stored.read = true;
                }
            }
            self.pad_mut(scope.session_id).selected_step = Some(key.to_owned());
            self.zoom_target = None;
            self.prefetch_note_images_for(scope);
        }
    }

    pub fn set_layout(&mut self, scope: &SessionScope, layout: TimelineLayout) {
        self.pad_mut(scope.session_id).layout = layout;
        self.zoom_target = None;
        self.mark_selected_read_for(scope);
        self.prefetch_note_images_for(scope);
    }

    pub fn toggle_spine(&mut self, session_id: usize) {
        let pad = self.pad_mut(session_id);
        pad.spine_open = !pad.spine_open;
    }

    pub fn toggle_pinned_only(&mut self, session_id: usize) {
        let pad = self.pad_mut(session_id);
        pad.pinned_only = !pad.pinned_only;
    }

    pub fn toggle_pin_step(&mut self, session_id: usize, key: &str) {
        let pad = self.pad_mut(session_id);
        if !pad.pinned_keys.remove(key) {
            pad.pinned_keys.insert(key.to_owned());
        }
    }

    /// Commits a user message onto `session_id`'s Timeline after clean terminal injection,
    /// advancing the timeline forward by one step and clearing the Composer for the next turn.
    pub fn commit_injected_step(
        &mut self,
        session_id: usize,
        display_text: String,
        attachment_names: Vec<String>,
    ) -> u64 {
        let pad = self.pad_mut(session_id);
        let id = pad.next_step_id;
        pad.next_step_id += 1;
        pad.sent_steps.push(SentStep {
            id,
            text: display_text,
            attachments: attachment_names,
            created_at: now_secs(),
            created_at_ms: now_millis_monotonic(),
            paired_note_id: None,
        });
        pad.selected_step = Some(format!("sent:{id}"));
        pad.composer.clear();
        id
    }

    /// Appends a crisp Markdown citation of `key` into this Tab's Composer without discarding
    /// existing composer text.
    pub fn quote_step_to_composer(&mut self, scope: &SessionScope, key: &str) {
        let steps = self.timeline_for(scope);
        let Some(step) = steps.iter().find(|s| s.key == key) else {
            return;
        };
        let excerpt_source = step
            .notes
            .last()
            .map(|n| n.body.as_str())
            .or(step.user_text.as_deref())
            .unwrap_or("");
        let excerpt: Vec<String> = excerpt_source
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("```"))
            .take(3)
            .map(|l| format!("> {}", truncate_chars(l, 120)))
            .collect();
        let mut quote = format!("> **#{} · {}**\n", step.index, step.summary);
        if !excerpt.is_empty() {
            quote.push_str(&excerpt.join("\n"));
            quote.push('\n');
        }
        quote.push('\n');

        let pad = self.pad_mut(scope.session_id);
        pad.ensure_composer_visible();
        let mut text = pad.composer.edit.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push_str("\n\n");
        }
        text.push_str(&quote);
        pad.composer.replace_text(&text);
        pad.composer.mode = Mode::Edit;
        self.zoom_target = None;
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

    /// Let the daemon's live snapshot confirm removal before changing the UI.
    pub fn delete_agent(
        &mut self,
        host: &str,
        id: &str,
        session_id: Option<String>,
        binding_id: Option<String>,
    ) {
        #[cfg(unix)]
        if let Some(source) = self.sources.get(host)
            && let Some(sid) = session_id.and_then(|s| s.parse().ok())
        {
            let socket = source.socket.clone();
            let agent_id = id.to_owned();
            let binding_id = binding_id.and_then(|value| value.parse().ok());
            let tx = self.tx.clone();
            let waker = self.wake.clone();
            let _ = std::thread::Builder::new()
                .name("retty-agent-del".into())
                .spawn(move || {
                    if let Err(error) = retty_daemon::Client::connect(&socket)
                        .and_then(|mut c| c.unregister_binding(&agent_id, sid, binding_id))
                    {
                        let _ = tx.send(Event::AgentDeleteFailed(error.to_string()));
                        wake(&waker);
                    }
                });
        }
        #[cfg(not(unix))]
        let _ = (host, id, session_id, binding_id);
    }

    /// A host-level installation, or a registration for a sibling PTY, never grants access.
    pub fn agent_for_scope(&self, scope: &SessionScope) -> Option<&RegisteredAgent> {
        let sid = scope.daemon_id.as_deref()?;
        self.agents.iter().find(|a| {
            a.host == scope.host && a.session_id.as_deref() == Some(sid) && a.fail_count() == 0
        })
    }

    #[cfg(test)]
    pub fn push_test_agent(&mut self, agent: RegisteredAgent) {
        self.agents.retain(|a| {
            !(a.host == agent.host && a.id == agent.id && a.session_id == agent.session_id)
        });
        self.agents.insert(0, agent);
    }

    /// Starts watching notes, reply prefs sync, and registered agents on a local or remote daemon.
    #[cfg(unix)]
    pub fn watch(&mut self, host: &str, machine: &str, socket: PathBuf, force_restart: bool) {
        if !force_restart && self.sources.get(host).is_some_and(|s| s.socket == socket) {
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
                            if !info.supports_session_agents() {
                                return Ok(false);
                            }
                            drop(client);
                            let mut sub = retty_daemon::Client::subscribe_agents(&socket)?;
                            stop.register(Subscription::Agents, sub.shutdown_handle()?)?;
                            while stop.active() {
                                let agents = sub.recv()?;
                                let _ = tx.send(Event::Agents {
                                    source: stop.clone(),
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
                                let _ = tx.send(Event::Agents {
                                    source: stop.clone(),
                                    host: host_id.clone(),
                                    machine: machine_name.clone(),
                                    agents: Vec::new(),
                                });
                                wake(&waker);
                                failures = failures.min(12);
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
                        stop.register(Subscription::Notes, sub.shutdown_handle()?)?;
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
        self.agents.retain(|a| a.host != host);
        if let Some(source) = self.sources.remove(host) {
            source.stop.shutdown_all();
        }
    }

    /// Opens an existing local Markdown file (for example from the desktop Inbox) onto
    /// `scope`'s Timeline without touching the active Composer.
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
        let id = format!(
            "file:{}:{}:{}",
            scope.host,
            scope
                .conversation_key
                .clone()
                .unwrap_or_else(|| scope.session_id.to_string()),
            path.display()
        );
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
                prompt: None,
                session_id: None,
                conversation_key: scope.conversation_key.clone(),
                target_session: scope.conversation_key.is_none().then_some(scope.session_id),
                created_at: now_secs(),
                observed_at_ms: now_millis_monotonic(),
                read: true,
                base_dir,
                daemon_note_id: None,
                images: Vec::new(),
            },
        );
        self.known_ids.insert(id.clone());
        let step_key = format!("note:{id}");
        self.select_step(scope, &step_key);
        Ok(())
    }

    pub fn append_markdown_snippet(&mut self, session_id: usize, snippet: &str) {
        let pad = self.pad_mut(session_id);
        pad.ensure_composer_visible();
        let mut text = pad.composer.edit.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(snippet);
        pad.composer.replace_text(&text);
        pad.composer.mode = Mode::Edit;
    }

    pub fn toggle_step_note_task(&mut self, note_id: &str, offset: usize, checked: bool) {
        self.core.mark_all_bound_dirty();
        if let Some(note) = self.notes.iter_mut().find(|n| n.id == note_id)
            && let Some(updated) = toggle_task_checkbox(&note.body, offset, checked)
        {
            note.body = updated;
        }
    }

    pub fn toggle_composer_task(&mut self, session_id: usize, offset: usize, checked: bool) {
        let composer = &mut self.pad_mut(session_id).composer;
        if let Some(updated) = toggle_task_checkbox(&composer.edit.text, offset, checked) {
            composer.replace_text(&updated);
        }
    }

    /// Removes one step (`sent:<id>` or `note:<id>`) from this Tab's Timeline (and deletes
    /// all paired or merged daemon notes belonging to that turn).
    pub fn delete_step(&mut self, scope: &SessionScope, key: &str) {
        if !self.core.matches_scope(
            scope.session_id,
            &scope.host,
            scope.conversation_key.as_deref(),
        ) {
            return;
        }
        let mut notes_to_delete: Vec<String> = self
            .timeline_for(scope)
            .into_iter()
            .find(|s| s.key == key)
            .map(|s| s.notes.into_iter().map(|n| n.id).collect())
            .unwrap_or_default();

        if let Some(raw_id) = key.strip_prefix("sent:")
            && let Ok(step_id) = raw_id.parse::<u64>()
        {
            let pad = self.pad_mut(scope.session_id);
            if let Some(pos) = pad.sent_steps.iter().position(|s| s.id == step_id) {
                let removed = pad.sent_steps.remove(pos);
                if let Some(nid) = removed.paired_note_id
                    && !notes_to_delete.contains(&nid)
                {
                    notes_to_delete.push(nid);
                }
            }
            pad.pinned_keys.remove(key);
            if pad.selected_step.as_deref() == Some(key) {
                pad.selected_step = None;
            }
        } else if let Some(note_id) = key.strip_prefix("note:") {
            if !notes_to_delete.iter().any(|id| id == note_id) {
                notes_to_delete.push(note_id.to_owned());
            }
            let pad = self.pad_mut(scope.session_id);
            pad.pinned_keys.remove(key);
            if pad.selected_step.as_deref() == Some(key) {
                pad.selected_step = None;
            }
        }

        {
            let pad = self.pad_mut(scope.session_id);
            for nid in &notes_to_delete {
                pad.pinned_keys.remove(&format!("note:{nid}"));
            }
        }

        for note_id in notes_to_delete {
            if self
                .notes
                .iter()
                .any(|n| n.id == note_id && n.belongs_to(scope))
            {
                self.delete_stored_note(&note_id);
            }
        }
        self.mark_selected_read_for(scope);
        self.prefetch_note_images_for(scope);
    }

    fn delete_stored_note(&mut self, id: &str) {
        #[cfg(unix)]
        let daemon_target = self.notes.iter().find(|n| n.id == id).and_then(|n| {
            let note_id = n.daemon_note_id?;
            let socket = self.sources.get(&n.host)?.socket.clone();
            Some((socket, note_id))
        });
        self.archive.removed.insert(id.to_string());
        self.notes.retain(|n| n.id != id);
        #[cfg(unix)]
        if let Some((socket, note_id)) = daemon_target {
            std::thread::spawn(move || {
                if let Ok(mut client) = retty_daemon::Client::connect(&socket) {
                    let _ = client.delete_note(note_id);
                }
            });
        }
    }

    /// Clears this Tab's entire Timeline (committed steps + notes belonging to `scope`) while
    /// keeping the user's in-progress Composer and all other Tabs untouched.
    pub fn clear_timeline_for(&mut self, scope: &SessionScope) {
        if !self.core.matches_scope(
            scope.session_id,
            &scope.host,
            scope.conversation_key.as_deref(),
        ) {
            return;
        }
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
        self.archive.removed.extend(
            self.notes
                .iter()
                .filter(|n| n.belongs_to(scope))
                .map(|n| n.id.clone()),
        );
        self.notes.retain(|n| !n.belongs_to(scope));
        let pad_key = self.core.pad_key(scope.session_id);
        if let PadKey::Conversation(conv) = &pad_key {
            self.core.mark_dirty(conv.clone());
        }
        if let Some(pad) = self.pads.get_mut(&pad_key) {
            pad.sent_steps.clear();
            pad.pinned_keys.clear();
            pad.pinned_only = false;
            pad.selected_step = None;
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

    pub fn mark_selected_read_for(&mut self, scope: &SessionScope) {
        if self.pad(scope.session_id).layout == TimelineLayout::Stream {
            for note in &mut self.notes {
                if note.belongs_to(scope) {
                    note.read = true;
                }
            }
            return;
        }
        let Some(step) = self.selected_step_for(scope) else {
            return;
        };
        for note in step.notes {
            if let Some(stored) = self.notes.iter_mut().find(|n| n.id == note.id) {
                stored.read = true;
            }
        }
    }

    pub fn remove_attachment(&mut self, id: u64) {
        self.core.mark_all_bound_dirty();
        for pad in self.pads.values_mut() {
            if let Some(pos) = pad.composer.attachments.iter().position(|a| a.id == id) {
                let removed = pad.composer.attachments.remove(pos);
                #[cfg(unix)]
                removed.cancel.cancel();
                let _ = removed;
                return;
            }
        }
    }

    #[cfg(all(test, unix))]
    pub fn clear_composer_attachments(&mut self, session_id: usize) {
        let composer = &mut self.pad_mut(session_id).composer;
        for att in &composer.attachments {
            att.cancel.cancel();
        }
        composer.attachments.clear();
    }

    pub fn insert_attachment_into_composer(&mut self, session_id: usize, id: u64) {
        let composer = &mut self.pad_mut(session_id).composer;
        let Some(att) = composer.attachments.iter().find(|a| a.id == id) else {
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
        let mut text = composer.edit.text.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&snippet);
        composer.replace_text(&text);
    }

    #[cfg(unix)]
    pub fn stage_dropped_files(
        &mut self,
        session_id: usize,
        files: Vec<PathBuf>,
        remote_target: Option<crate::upload::Target>,
    ) {
        self.pad_mut(session_id).ensure_composer_visible();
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
        self.pad_mut(session_id).ensure_composer_visible();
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
        if self.decoded_images.len() >= MAX_DECODED_IMAGES
            && !self.decoded_images.contains_key(&key)
        {
            self.decoded_images.clear();
        }
        self.decoded_images.insert(key, image);
    }

    pub fn prefetch_composer_images(&mut self, session_id: usize) {
        #[cfg(unix)]
        {
            let text = self.pad(session_id).composer.edit.text.clone();
            for src in retty_daemon::notes::extract_local_images(&text) {
                if self.decoded_images.contains_key(&src) {
                    continue;
                }
                let raw = src.strip_prefix("file://").unwrap_or(&src);
                let path = Path::new(raw);
                if !path.is_absolute() {
                    continue;
                }
                if let Ok(meta) = std::fs::metadata(path)
                    && meta.is_file()
                    && meta.len() > 0
                    && meta.len() <= MAX_LOCAL_IMAGE_BYTES
                    && let Ok(bytes) = std::fs::read(path)
                {
                    let img = self.load_image_bytes(bytes);
                    self.insert_decoded_image(src, img);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = session_id;
    }

    pub fn prefetch_note_images_for(&mut self, scope: &SessionScope) {
        #[cfg(unix)]
        {
            let notes: Vec<StoredNote> =
                if self.pad(scope.session_id).layout == TimelineLayout::Stream {
                    self.notes_for(scope).into_iter().cloned().collect()
                } else {
                    self.selected_step_for(scope)
                        .map(|s| s.notes)
                        .unwrap_or_default()
                };
            for note in notes {
                self.prefetch_single_note_images(&note);
            }
        }
        #[cfg(not(unix))]
        let _ = scope;
    }

    #[cfg(unix)]
    fn prefetch_single_note_images(&mut self, note: &StoredNote) {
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
                        let img = self.load_image_bytes(bytes);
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
                    .map(prepare_fetched_image)
                    .map_err(|e| e.to_string());
                    let _ = tx.send(Event::ImageLoaded { key, image: res });
                    wake(&waker);
                })
                .ok();
        }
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

    #[cfg(all(test, unix))]
    pub fn resolve_image(&self, scope: &SessionScope, src: &str) -> Option<Image> {
        if let Some(step) = self.selected_step_for(scope) {
            for note in step.notes.iter().rev() {
                if let Some(img) = self.resolve_note_image(note, src) {
                    return Some(img);
                }
            }
        }
        self.resolve_composer_image(&self.pad(scope.session_id).composer, src)
    }

    /// Composes the clean text injected into `session_id`'s terminal from its Composer:
    /// exact user text plus any ready attachment paths not already referenced in the text.
    /// Never adds boilerplate and never appends a trailing Enter.
    pub fn build_injection_payload(&self, session_id: usize) -> Result<InjectionPayload, String> {
        let composer = &self.pad(session_id).composer;
        if composer.has_uploading_attachments() {
            return Err(tr!("scratchpad.uploadingBusy").into());
        }
        let body = composer.edit.text.trim_end_matches('\0');
        let mut extra_paths = Vec::new();
        let mut attachment_names = Vec::new();
        for att in &composer.attachments {
            if let AttachmentStatus::Ready(path) = &att.status {
                attachment_names.push(att.name.clone());
                if !body.contains(path.as_str()) {
                    extra_paths.push(quote_path_for_shell(path));
                }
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
        let display_text = if trimmed.is_empty() {
            attachment_names.join(", ")
        } else {
            trimmed.to_owned()
        };
        Ok(InjectionPayload {
            wire_text,
            display_text,
            attachment_names,
        })
    }

    #[cfg(unix)]
    pub(crate) fn spawn_remote_stage(
        &self,
        tx_id: u64,
        guard: TargetGuard,
        payload: InjectionPayload,
        auto_submit: bool,
        target: crate::upload::Target,
    ) -> std::io::Result<()> {
        let tx = self.tx.clone();
        let waker = self.wake.clone();
        std::thread::Builder::new()
            .name("retty-scratch-stage".into())
            .spawn(move || {
                let cancel = crate::upload::Cancellation::default();
                let result = target
                    .stage_bytes_cancellable(payload.wire_text.as_bytes(), "scratchpad.md", &cancel)
                    .map(|p| quote_path_for_shell(&p));
                let _ = tx.send(Event::StagedDraftDone(StagedInjection {
                    tx_id,
                    terminal: guard.terminal,
                    session_instance: guard.session_instance,
                    input_version: guard.input_version,
                    agent_id: guard.writer_id,
                    payload,
                    auto_submit,
                    result,
                }));
                wake(&waker);
            })?;
        Ok(())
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

    /// Pairs a newly arrived daemon note onto the best matching unpaired `SentStep` in `session_id`.
    /// Returns the resulting Timeline step key (`sent:<id>` if paired, else `note:<id>`).
    #[cfg(any(unix, test))]
    fn pair_new_note(&mut self, session_id: usize, note: &StoredNote) -> String {
        let pad = self.pad_mut(session_id);
        let already_paired = pad
            .sent_steps
            .iter()
            .find(|s| s.paired_note_id.as_deref() == Some(note.id.as_str()))
            .map(|s| s.id);
        if let Some(id) = already_paired {
            return format!("sent:{id}");
        }
        // Only pair real daemon notes (never inbox-opened local files).
        let is_file_note = note.id.starts_with("file:");
        if !is_file_note {
            let prompt_match = note.prompt.as_deref().and_then(|p| {
                pad.sent_steps
                    .iter()
                    .rev()
                    .find(|s| s.paired_note_id.is_none() && prompts_match(&s.text, p))
                    .map(|s| s.id)
            });
            let fallback_unpaired = pad
                .sent_steps
                .iter()
                .rev()
                .find(|s| s.paired_note_id.is_none() && s.created_at <= note.created_at + 10)
                .map(|s| s.id);
            if let Some(step_id) = prompt_match.or(fallback_unpaired)
                && let Some(step) = pad.sent_steps.iter_mut().find(|s| s.id == step_id)
            {
                step.paired_note_id = Some(note.id.clone());
                return format!("sent:{step_id}");
            }
        }
        format!("note:{}", note.id)
    }

    /// Drains background channels (`Agents`, `Notes`, `History`, images, uploads, staged drafts)
    /// without running conversation pairing yet so `AgentPadCore::step(Event::Sync)` always
    /// reconciles bindings and loads archives before pairing newly arrived notes/history.
    pub(crate) fn drain_events(&mut self) -> DrainedScratchpad {
        let mut changed = false;
        #[cfg(unix)]
        let mut staged = Vec::new();
        #[cfg(unix)]
        let mut deletion_error = None;
        #[cfg(unix)]
        let mut history = Vec::new();
        #[cfg(unix)]
        let mut notes = Vec::new();

        while let Ok(event) = self.rx.try_recv() {
            changed = true;
            match event {
                #[cfg(unix)]
                Event::History {
                    terminal,
                    writer,
                    notes: batch,
                } => history.push((terminal, writer, batch)),
                #[cfg(unix)]
                Event::Notes {
                    host,
                    machine,
                    notes: batch,
                } => notes.push((host, machine, batch)),
                #[cfg(unix)]
                Event::AgentDeleteFailed(error) => deletion_error = Some(error),
                #[cfg(unix)]
                Event::Agents {
                    source,
                    host,
                    machine,
                    agents,
                } => {
                    if !source.active() {
                        continue;
                    }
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
                Event::ImageLoaded { key, image } => {
                    self.fetching_images.remove(&key);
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
                Event::AttachmentDone { id, result } => {
                    self.core.mark_all_bound_dirty();
                    for pad in self.pads.values_mut() {
                        if let Some(att) = pad.composer.attachments.iter_mut().find(|a| a.id == id)
                        {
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
                    staged.push(done);
                }
            }
        }
        DrainedScratchpad {
            changed,
            #[cfg(unix)]
            deletion_error,
            #[cfg(unix)]
            staged,
            #[cfg(unix)]
            history,
            #[cfg(unix)]
            notes,
        }
    }

    /// Applies drained History and Notes batches AFTER `AgentPadCore::step(Event::Sync)` has
    /// updated `TerminalAttachment` leases and loaded any persistent conversation archives.
    pub(crate) fn apply_drained_notes(
        &mut self,
        drained: &mut DrainedScratchpad,
        scopes: &[SessionScope],
        active_scope: Option<&SessionScope>,
        active_scratchpad_visible: bool,
    ) -> Option<String> {
        #[cfg(not(unix))]
        {
            let _ = (drained, scopes, active_scope, active_scratchpad_visible);
            None
        }
        #[cfg(unix)]
        {
            let mut arrived: Option<String> = None;
            for (terminal, writer, batch) in std::mem::take(&mut drained.history) {
                if let Some(conv) = self.core.accepts_history(terminal, &writer).cloned() {
                    let mut added = false;
                    for note in batch {
                        if note.host == conv.host
                            && note.conversation_key.as_deref() == Some(conv.conversation.as_str())
                            && self.known_ids.insert(note.id.clone())
                        {
                            self.notes.push(note);
                            added = true;
                        }
                    }
                    if added {
                        self.core.mark_dirty(conv);
                    }
                }
            }

            for (host, machine, notes) in std::mem::take(&mut drained.notes) {
                let prev_meta: HashMap<String, (bool, u64)> = self
                    .notes
                    .iter()
                    .filter(|n| n.host == host)
                    .map(|n| (n.id.clone(), (n.read, n.observed_at_ms)))
                    .collect();
                let mut newly_arrived: Vec<StoredNote> = Vec::new();
                // A daemon window is bounded. Keep already observed conversation
                // history locally even when a reply rolls off that window.
                let live: HashSet<_> = notes.iter().map(|n| n.id).collect();
                let mut merged: Vec<StoredNote> = self
                    .notes
                    .iter()
                    .filter(|n| {
                        n.host != host
                            || n.daemon_note_id.is_none()
                            || (n.conversation_key.is_some()
                                && n.daemon_note_id.is_some_and(|id| !live.contains(&id)))
                    })
                    .cloned()
                    .collect();
                let now_sec = now_secs();
                // Iterate oldest-first so freshly arrived notes within the same second get
                // strictly increasing `observed_at_ms` matching their true arrival order.
                for note in notes.into_iter().rev() {
                    let key = format!("{host}:{}", note.id);
                    if self.archive.removed.contains(&key) {
                        continue;
                    }
                    let is_new = self.known_ids.insert(key.clone());
                    let (was_read, prev_ms) = prev_meta.get(&key).copied().unwrap_or((false, 0));
                    let mut stored = StoredNote::from_daemon(&host, &machine, note, was_read);
                    stored.observed_at_ms = if prev_ms > 0 {
                        prev_ms
                    } else if now_sec.abs_diff(stored.created_at) <= 2 {
                        now_millis_monotonic()
                    } else {
                        0
                    };
                    if is_new {
                        newly_arrived.push(stored.clone());
                    }
                    merged.push(stored);
                }
                merged.sort_by(|a, b| b.sort_ms().cmp(&a.sort_ms()).then(b.id.cmp(&a.id)));
                self.notes = merged;

                // Pair newly arrived notes chronologically onto any matching session's Timeline.
                for arrived_note in &newly_arrived {
                    for scope in scopes {
                        if arrived_note.belongs_to(scope) {
                            let fallback_key = self.pair_new_note(scope.session_id, arrived_note);
                            let step_key = self
                                .step_key_for_note(scope, &arrived_note.id)
                                .unwrap_or(fallback_key);
                            self.pad_mut(scope.session_id).selected_step = Some(step_key);
                        }
                    }
                }

                if let Some(scope) = active_scope
                    && let Some(newest) = newly_arrived
                        .iter()
                        .rev()
                        .find(|note| note.belongs_to(scope))
                {
                    if !active_scratchpad_visible {
                        arrived = Some(newest.title.clone());
                    }
                    if active_scratchpad_visible {
                        self.mark_selected_read_for(scope);
                    }
                    self.prefetch_note_images_for(scope);
                } else if let Some(scope) = active_scope
                    && active_scratchpad_visible
                {
                    self.prefetch_note_images_for(scope);
                }
            }
            arrived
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
    /// touching the Composer or any other tab. Pairs onto any pending SentStep automatically.
    #[cfg(test)]
    pub fn push_test_note(&mut self, session_id: usize, title: &str, body: &str) -> String {
        self.push_test_note_with_prompt(session_id, title, body, None)
    }

    #[cfg(test)]
    pub fn push_test_note_with_prompt(
        &mut self,
        session_id: usize,
        title: &str,
        body: &str,
        prompt: Option<&str>,
    ) -> String {
        let id = format!("test:{}:{}", session_id, self.notes.len() + 1);
        let stored = StoredNote {
            id: id.clone(),
            host: "local".into(),
            machine: "Local".into(),
            title: title.into(),
            body: body.into(),
            prompt: prompt.map(ToOwned::to_owned),
            session_id: None,
            conversation_key: None,
            target_session: Some(session_id),
            created_at: now_secs(),
            observed_at_ms: now_millis_monotonic(),
            read: false,
            #[cfg(unix)]
            base_dir: None,
            #[cfg(unix)]
            daemon_note_id: None,
            #[cfg(unix)]
            images: Vec::new(),
        };
        self.notes.insert(0, stored.clone());
        self.known_ids.insert(id.clone());
        let step_key = self.pair_new_note(session_id, &stored);
        self.pad_mut(session_id).selected_step = Some(step_key);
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

/// One-time self-bootstrap prompt that instructs any running Agent to configure the slim Retty
/// Skill, capture/prefs hooks, run `retty verify`, and self-register via `retty register`.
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
        sp.pad_mut(1).composer.edit = TextEdit::new("Review this patch carefully.");
        assert_eq!(
            sp.build_injection_payload(1).unwrap().wire_text,
            "Review this patch carefully."
        );

        sp.pad_mut(1).composer.attachments.push(Attachment {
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
        sp.pad_mut(1).composer.edit = TextEdit::new("Hello");
        sp.pad_mut(1).composer.attachments.push(Attachment {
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
    fn timeline_pairs_user_step_with_agent_reply_and_isolates_tabs() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        let scope_a = SessionScope {
            session_id: 1,
            host: "local".into(),
            conversation_key: None,
            daemon_id: Some("sess-a".into()),
        };
        let scope_b = SessionScope {
            session_id: 2,
            host: "local".into(),
            conversation_key: None,
            daemon_id: Some("sess-b".into()),
        };

        // Step 1 on Tab A: user injects from Composer -> waiting for Agent.
        sp.commit_injected_step(1, "Investigate memory leak".into(), vec!["heap.svg".into()]);
        assert!(sp.pad(1).composer.is_empty());
        let before_reply = sp.timeline_for(&scope_a);
        assert_eq!(before_reply.len(), 1);
        assert_eq!(before_reply[0].index, 1);
        assert_eq!(
            before_reply[0].user_text.as_deref(),
            Some("Investigate memory leak")
        );
        assert!(before_reply[0].notes.is_empty());

        // Agent replies -> automatically pairs into Step #1 (no duplicate step!).
        sp.push_test_note_with_prompt(
            1,
            "Leak Root Cause",
            "## Root Cause\n\nCache never evicted.",
            Some("Investigate memory leak"),
        );
        let after_reply = sp.timeline_for(&scope_a);
        assert_eq!(after_reply.len(), 1);
        assert_eq!(after_reply[0].summary, "Leak Root Cause");
        assert_eq!(after_reply[0].user_attachments, vec!["heap.svg"]);
        assert_eq!(after_reply[0].notes.len(), 1);
        assert_eq!(sp.unread_for(&scope_a), 1);

        // Step 2 on Tab A: user typed directly in terminal -> capture carries prompt + reply.
        sp.push_test_note_with_prompt(
            1,
            "Patch Applied",
            "Eviction cap added.",
            Some("Add LRU eviction"),
        );
        let two_steps = sp.timeline_for(&scope_a);
        assert_eq!(two_steps.len(), 2);
        assert_eq!(two_steps[1].index, 2);
        assert_eq!(two_steps[1].user_text.as_deref(), Some("Add LRU eviction"));

        // Pin Step #1 and quote Step #1 into Composer (advancing to #3).
        let key_1 = two_steps[0].key.clone();
        sp.toggle_pin_step(1, &key_1);
        assert!(sp.timeline_for(&scope_a)[0].pinned);
        sp.quote_step_to_composer(&scope_a, &key_1);
        assert!(
            sp.pad(1)
                .composer
                .edit
                .text
                .contains("#1 · Leak Root Cause")
        );

        // Tab B stays completely isolated.
        sp.push_test_note(2, "Agent B Report", "# B");
        assert_eq!(sp.timeline_for(&scope_b).len(), 1);
        sp.open_for_with_quote(&scope_a, None);
        assert_eq!(sp.unread_for(&scope_b), 1);

        sp.clear_timeline_for(&scope_a);
        assert!(sp.timeline_for(&scope_a).is_empty());
        assert_eq!(sp.timeline_for(&scope_b).len(), 1);
    }

    #[test]
    fn merges_multiple_agent_outputs_within_one_user_turn_and_splits_on_next_input() {
        let mut sp = Scratchpad::new(SharedWaker::default());
        let scope = SessionScope {
            session_id: 1,
            host: "local".into(),
            conversation_key: None,
            daemon_id: Some("sess-merge".into()),
        };

        // Turn 1 (Composer): user sends one prompt, AI emits 3 segments before next user input.
        sp.commit_injected_step(1, "Push and wrap up CI".into(), Vec::new());
        sp.push_test_note_with_prompt(
            1,
            "Watching CI",
            "Watching GitHub Actions in background.",
            Some("Push and wrap up CI"),
        );
        sp.push_test_note_with_prompt(
            1,
            "Interim Progress",
            "Fixed 3 platform issues; rebuilding.",
            None,
        );
        sp.push_test_note_with_prompt(
            1,
            "All Green",
            "All checks passed and issues closed.",
            Some("Push and wrap up CI"),
        );

        let steps = sp.timeline_for(&scope);
        assert_eq!(
            steps.len(),
            1,
            "consecutive AI outputs in one turn must merge"
        );
        assert_eq!(steps[0].notes.len(), 3);
        assert_eq!(steps[0].summary, "All Green");
        assert_eq!(
            steps[0]
                .notes
                .iter()
                .map(|n| n.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Watching CI", "Interim Progress", "All Green"]
        );
        let combined = steps[0].combined_body().unwrap();
        assert!(combined.contains("Watching GitHub Actions"));
        assert!(combined.contains("Fixed 3 platform issues"));
        assert!(combined.contains("All checks passed"));
        assert_eq!(sp.unread_for(&scope), 3);

        // Selecting/reading the merged step marks all segments read at once.
        sp.select_step(&scope, &steps[0].key);
        assert_eq!(sp.unread_for(&scope), 0);

        // Turn 2 (direct terminal input, no SentStep): 2 AI segments merge, new prompt splits.
        sp.push_test_note_with_prompt(
            1,
            "Checking Status",
            "Querying issue state.",
            Some("Check open issues"),
        );
        sp.push_test_note_with_prompt(
            1,
            "Issue Summary",
            "21 closed, 6 open.",
            Some("Check open issues"),
        );
        sp.push_test_note_with_prompt(
            1,
            "Bumped 1.0.2",
            "Updated workspace to 1.0.2.",
            Some("Bump version to 1.0.2"),
        );

        let steps = sp.timeline_for(&scope);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1].notes.len(), 2);
        assert_eq!(steps[1].summary, "Issue Summary");
        assert_eq!(steps[1].user_text.as_deref(), Some("Check open issues"));
        assert_eq!(steps[2].notes.len(), 1);
        assert_eq!(steps[2].user_text.as_deref(), Some("Bump version to 1.0.2"));

        // Standalone file notes never merge into an AI turn or with each other.
        for (idx, (title, body)) in [("spec-a.md", "# Spec A"), ("spec-b.md", "# Spec B")]
            .into_iter()
            .enumerate()
        {
            sp.notes.insert(
                0,
                StoredNote {
                    id: format!("file:local:1:spec-{idx}"),
                    host: "local".into(),
                    machine: "Local".into(),
                    title: title.into(),
                    body: body.into(),
                    prompt: None,
                    session_id: None,
                    conversation_key: None,
                    target_session: Some(1),
                    created_at: now_secs(),
                    observed_at_ms: now_millis_monotonic(),
                    read: true,
                    #[cfg(unix)]
                    base_dir: None,
                    #[cfg(unix)]
                    daemon_note_id: None,
                    #[cfg(unix)]
                    images: Vec::new(),
                },
            );
        }
        assert_eq!(sp.timeline_for(&scope).len(), 5);

        // Deleting a merged step deletes all constituent notes of that turn.
        let turn1_key = steps[0].key.clone();
        sp.delete_step(&scope, &turn1_key);
        let after_delete = sp.timeline_for(&scope);
        assert_eq!(after_delete.len(), 4);
        assert!(!after_delete.iter().any(|s| s.key == turn1_key));
        assert!(!sp.notes.iter().any(|n| n.title == "Watching CI"
            || n.title == "Interim Progress"
            || n.title == "All Green"));
    }
}
