//! Application state: machines, work pages, their terminals and the actions the UI triggers.

#[cfg(unix)]
mod drop;
mod groups;
mod input;
#[cfg(unix)]
mod recovery;
mod restore;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use std::time::Duration;

use retty_net::forward::ForwardManager;
use rune::{Key, KeyEvent, TextEdit, Tx};

use crate::config::{AppConfig, PageRuntime, RuntimeState, TabMetadata, config_dir};
#[cfg(unix)]
use crate::remote::DaemonLink;
use crate::terminal::{
    DrainBudget, INITIAL_COLS, INITIAL_ROWS, KeyModes, SessionStatus, SharedWaker, TerminalSession,
    encode_key,
};

pub const PRIMARY_PANE: &str = "pane-primary";
pub const SECONDARY_PANE: &str = "pane-secondary";
pub fn pane_name(slot: usize) -> String {
    match slot {
        0 => PRIMARY_PANE.into(),
        1 => SECONDARY_PANE.into(),
        _ => format!("pane-{slot}"),
    }
}

/// Terminals of one work page, in tab order, and which are visible.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageView {
    pub tabs: Vec<usize>,
    pub active: Option<usize>,
    pub groups: Vec<crate::split::Group<usize>>,
    pub tab_meta: HashMap<usize, TabMetadata>,
}

use crate::storage::Storage;

/// A connection to the session daemon (nothing on platforms without one).
#[cfg(unix)]
pub type Link = DaemonLink;
#[cfg(not(unix))]
pub type Link = ();

/// A single replaceable message. The deadline belongs to this message, so a
/// late failure never inherits a previous acknowledgement's expiry.
#[derive(Debug)]
pub struct Toast {
    pub message: String,
    pub warning: bool,
    until: Option<f64>,
}

impl std::ops::Deref for Toast {
    type Target = str;
    fn deref(&self) -> &str {
        &self.message
    }
}

const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);

/// Discrete caret timing lives in the app because block cursors invert terminal text spans.
/// Its deadline is absolute, so ordinary output polls do not postpone the next blink.
#[derive(Debug)]
struct CursorBlink {
    visible: bool,
    deadline: Option<f64>,
}

impl Default for CursorBlink {
    fn default() -> Self {
        Self {
            visible: true,
            deadline: None,
        }
    }
}

impl CursorBlink {
    fn advance(&mut self, clock: f64, active: bool) -> (bool, Option<Duration>) {
        if !active || !clock.is_finite() {
            *self = Self::default();
            return (false, None);
        }
        let Some(deadline) = self.deadline else {
            self.deadline = Some(clock + CURSOR_BLINK_INTERVAL.as_secs_f64());
            return (true, Some(CURSOR_BLINK_INTERVAL));
        };
        if clock < deadline {
            return (false, Some(Duration::from_secs_f64(deadline - clock)));
        }
        let interval = CURSOR_BLINK_INTERVAL.as_secs_f64();
        let steps = ((clock - deadline) / interval).floor() as u64 + 1;
        let was_visible = self.visible;
        if steps % 2 == 1 {
            self.visible = !self.visible;
        }
        let next = deadline + steps as f64 * interval;
        self.deadline = Some(next);
        (
            was_visible != self.visible,
            Some(Duration::from_secs_f64(next - clock)),
        )
    }
}

pub struct AppState {
    pub config: AppConfig,
    pub tray: crate::tray::StatusMenu,
    applied_fonts: Option<crate::appearance::Fonts>,
    applied_scheme: Option<rune::ColorScheme>,
    pub font_catalog: crate::appearance::FontCatalog,
    pub language_picker: rune_kit_core::SelectState,
    pub font_pickers: [rune_kit_core::ComboboxState; 2],
    persistence: Option<Storage>,
    pub sessions: Vec<TerminalSession>,
    /// Round-robin start for the shared per-frame terminal parsing budget.
    drain_cursor: usize,
    pub(crate) window_focused: bool,
    pub(crate) system_dark: std::cell::Cell<bool>,
    pub(crate) system_reduced_motion: std::cell::Cell<bool>,
    pub pages: HashMap<String, PageView>,
    pub(crate) next_id: usize,
    pub wake: SharedWaker,
    #[cfg(unix)]
    daemon: Option<DaemonLink>,
    #[cfg(unix)]
    recovery: recovery::Recovery,
    #[cfg(unix)]
    pub hosts: crate::hosts::Hosts,
    #[cfg(unix)]
    pub(crate) host_lifecycle: crate::core::host_lifecycle::HostLifecycleCore,
    #[cfg(unix)]
    pub history_job: Option<crate::history::Task>,
    #[cfg(unix)]
    pub inbox: crate::inbox::Inbox,
    pub scratchpad: crate::scratchpad::Scratchpad,
    #[cfg(unix)]
    pub(crate) file_send_tx: std::sync::mpsc::Sender<FileSendOutcome>,
    #[cfg(unix)]
    file_send_rx: std::sync::mpsc::Receiver<FileSendOutcome>,
    #[cfg(unix)]
    pub(crate) paste_tx: std::sync::mpsc::Sender<crate::file_drop::Completion>,
    #[cfg(unix)]
    paste_rx: std::sync::mpsc::Receiver<crate::file_drop::Completion>,
    #[cfg(unix)]
    pub(crate) paste_core: crate::core::paste_guard::PasteUploadCore,
    #[cfg(unix)]
    pub(crate) upload_cancels: HashMap<usize, crate::upload::Cancellation>,
    pub notice: Option<Toast>,
    /// Geometry belongs to the visible slots, never to an individual session.
    pub grid: Vec<(u16, u16)>,
    pane_rects: Vec<Option<[f32; 4]>>,
    /// Measured advance of one monospace cell.
    pub cell_width: f32,
    /// Measured advance of one double-width CJK glyph in the active terminal font.
    pub wide_width: Option<f32>,
    /// Input-method composition in progress.
    pub preedit: String,
    /// UTF-8 byte offset within the active preedit, if supplied by the host.
    pub(crate) preedit_cursor: Option<usize>,
    /// Terminal that opened the current OS composition. Rune keeps routing that
    /// composition here after focus moves, so a commit must not follow the new pane.
    ime_owner: Option<usize>,
    /// The terminal and Rune frame in which the host cleared its marked text.
    ime_finished: Option<(usize, f64)>,
    ime_cancelled: bool,
    /// Temporarily withdraws `ime_cursor` for one frame so the host clears wedged marked text.
    pub(crate) ime_reset_pending: bool,
    pub(crate) ime_reset_shown: std::cell::Cell<bool>,
    cursor_blink: CursorBlink,
    /// Per-pane live spring tracks for smooth cursor gliding.
    pub(crate) cursor_tracks: std::cell::RefCell<HashMap<usize, CursorTrack>>,
    /// Brief visual bell pulse deadline per focused terminal: `(bell_count, until_clock)`.
    pub(crate) bell_flash: HashMap<usize, (u64, f64)>,
    pub pending_paste: Option<PendingPaste>,
    pub pending_file_send: Option<PendingFileSend>,
    pub(crate) parked: Vec<usize>,
    pub(crate) closing: Option<crate::manage::CloseRequest>,
    #[cfg(unix)]
    pub(crate) close_probe: Option<(crate::manage::CloseRequest, std::sync::mpsc::Receiver<bool>)>,
    pub sidebar_open: bool,
    pub collapsed: HashSet<String>,
    pub window_width: f32,
    window_height: Option<f32>,
    pub resize_hint: Option<(usize, Option<f64>)>,
    pub confirm_delete: Option<crate::manage::DeleteTarget>,
    pub main_width: f32,
    pub main_height: f32,
    divider_start: Option<crate::split::DragStart>,
    /// Ask the UI to move keyboard focus to the focused pane on the next frame.
    pub focus_requested: bool,
    /// Each tab owns its selection, including while another tab has keyboard focus.
    pub selections: HashMap<usize, Selection>,
    /// OSC 133 block identity per terminal, independent of the mouse selection.
    pub(crate) command_selection: HashMap<usize, crate::command_blocks::BlockId>,
    pub(crate) command_flash: Option<crate::command_blocks::Flash>,
    /// A mouse button held down while the program receives mouse reports.
    pub(crate) mouse_report: Option<(usize, u8)>,
    /// Active edge auto-scroll while drag-selecting past a pane's top or bottom.
    pub(crate) selection_scroll: Option<SelectionAutoScroll>,
    pub(crate) link_hover: Option<crate::interact::LinkHover>,
    /// Avoid rescanning a long line for every pixel within an ordinary cell, keyed by `(id, row, col, allow_files)`.
    pub(crate) link_miss: Option<(usize, u16, u16, bool)>,
    /// Last hovered terminal cell while the pointer is inside a pane, so modifier presses/releases update link hover live.
    pub(crate) pointer_cell: Option<(usize, u16, u16)>,
    pub(crate) probes: crate::latency::Probes,
    pub(crate) probe_hover: Option<String>,
    /// Terminal and cell of the last no-button motion report, used to deduplicate pixels.
    pub(crate) mouse_hover: Option<(usize, u16, u16)>,
    /// Terminal and target under the initial press, invalidated by dragging.
    pub(crate) pressed_link: Option<(usize, crate::interact::LinkTarget)>,
    pub(crate) wheel_accum: f32,
    pub(crate) wheel_slot: Option<usize>,
    pub search: Option<Search>,
    /// A work page being renamed in the sidebar.
    pub renaming: Option<(String, TextEdit)>,
    /// Transient layer above the workspace.
    pub panel: Panel,
    /// Preserve uncommitted preferences while a server subform is open.
    pub(crate) server_other_tab: Option<Panel>,
    pub(crate) settings_parent: Option<Box<crate::manage::SettingsForm>>,
    pub(crate) focus_form: bool,
    /// The unified right-hand floating drawer (connections, forwards, inbox).
    pub tools_open: bool,
    pub drawer_tab: DrawerTab,
    pub tools_machine: Option<String>,
    pub forwards: ForwardManager,
    /// Last URL per active mapping. Query strings may contain tokens. Never save these to disk.
    pub forward_urls: HashMap<u64, String>,
    /// A tab being dragged towards a pane.
    pub tab_drag: Option<TabDrag>,
    /// Bells already seen per terminal; more than this marks the tab.
    pub(crate) bells_seen: HashMap<usize, u64>,
    #[cfg(unix)]
    pub(crate) signals_seen: HashMap<usize, u64>,
    pub(crate) notify_core: crate::core::notify::NotifyCore,
    pub(crate) notify_hud: crate::notify::hud::NotificationHud,
    pub(crate) chime_player: crate::notify::sound::ChimePlayer,
    last_clock: f64,
    /// Edited when a field's form is gone, so `on_edit` always has a target.
    pub(crate) scratch: TextEdit,
    pub updater: crate::update::Manager,
    last_tools_tick: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonSummary {
    pub build: String,
    pub short_build: String,
    pub expected_short_build: String,
    pub protocol: u32,
    pub pid: u32,
    pub platform: String,
    pub up_to_date: bool,
    pub can_upgrade: bool,
    pub upgrading: bool,
    pub has_payload: bool,
}

pub struct PendingFileSend {
    pub id: usize,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub machine_id: String,
    pub machine_name: String,
    pub remote: bool,
    pub file_name: String,
    pub path: String,
    pub location: Option<String>,
}

#[cfg(unix)]
pub(crate) struct FileSendOutcome {
    pub name: String,
    pub machine: String,
    pub result: Result<(), String>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectionAutoScroll {
    pub slot: usize,
    pub id: usize,
    pub dir: i8,
    pub last_clock: f64,
    pub accum: f32,
}

pub(crate) struct CursorTrack {
    pub rect: rune::Live<[f32; 4]>,
    pub opacity: rune::Live<f32>,
    pub session_id: usize,
    pub grid: (u16, u16),
    pub scroll: usize,
    pub last_input_version: u64,
    pub last_rect: [f32; 4],
    pub last_opacity: f32,
    pub was_visible: bool,
}

/// Where a mouse selection starts and ends: line index (history first) and column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: (usize, u16),
    pub head: (usize, u16),
    /// The word or line the press selected, kept selected while dragging.
    pub anchor_end: (usize, u16),
    pub unit: SelectUnit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectUnit {
    Cell,
    Word,
    Line,
}

impl Selection {
    /// Start and end (inclusive) in reading order.
    pub fn range(&self) -> ((usize, u16), (usize, u16)) {
        let lo = self.anchor.min(self.head);
        let hi = self.anchor_end.max(self.head);
        (lo, hi)
    }

    pub fn is_empty(&self) -> bool {
        self.unit == SelectUnit::Cell && self.anchor == self.head
    }
}

pub(crate) enum StartDirectory {
    Page,
    Current,
    Path(PathBuf),
}

pub struct PendingPaste {
    pub id: usize,
    pub(crate) input_version: u64,
    text: String,
    pub preview: Vec<String>,
    pub lines: usize,
}

/// Find-in-terminal state.
pub struct Search {
    pub terminal: usize,
    pub edit: TextEdit,
    /// Query the matches below were computed for.
    pub(crate) indexed: Option<String>,
    pub matches: Vec<usize>,
    pub current: Option<usize>,
}

pub struct TabDrag {
    pub terminal: usize,
    pub window_x: f32,
    pub dy: f32,
}

pub struct TerminalRename {
    pub terminal: usize,
    pub edit: TextEdit,
    pub error: Option<String>,
}

pub enum SwitchMode {
    // Sample once when opening the overview. No PTY reads, resizes or repeated
    // serialization of every background terminal while the user is browsing.
    Pages(HashMap<String, Vec<String>>),
    Connect,
}

/// Active section inside the unified right-hand floating drawer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DrawerTab {
    #[default]
    Connections,
    #[cfg(unix)]
    Inbox,
}

/// Mutually exclusive forms and popovers.
pub enum Panel {
    None,
    Split(Box<crate::split::Draft>),
    Switcher {
        mode: SwitchMode,
        query: Box<TextEdit>,
        selected_for: String,
        selected: usize,
    },
    MachineMenu(String),
    PageMenu(String),
    CommandMenu {
        id: usize,
        x: f32,
        y: f32,
    },
    TerminalMenu(usize),
    RenameTerminal(Box<TerminalRename>),
    Machine(Box<crate::manage::MachineForm>),
    Page(Box<crate::manage::PageForm>),
    Settings(Box<crate::manage::SettingsForm>),
    Import(Box<crate::import::ImportForm>),
}

impl AppState {
    /// Loads saved pages, reconnects to the daemon and restores live terminals.
    pub fn init() -> Self {
        let mut state = Self::open(config_dir(), || {
            #[cfg(unix)]
            {
                DaemonLink::connect_or_start().map(Some)
            }
            #[cfg(not(unix))]
            {
                Ok(None)
            }
        });
        state.updater = crate::update::Manager::new(true);
        state
    }

    /// Opens the app state stored in `dir`, hosting terminals in the daemon `connect` returns.
    pub fn open(dir: PathBuf, connect: impl FnOnce() -> Result<Option<Link>, String>) -> Self {
        let wake = Arc::new(Mutex::new(None));
        let (config, persistence) = match Storage::open(&dir, wake.clone()) {
            Ok(loaded) => loaded,
            Err(error) => {
                // Do not overwrite malformed or inaccessible files with an empty workspace.
                let mut state = Self::with_config(AppConfig::default());
                state.ensure_terminal();
                state.warn(tr!("app.fallback", error = error));
                return state;
            }
        };
        config.appearance.language.apply();
        let mut state = Self::with_config(config);
        #[cfg(unix)]
        {
            state.inbox = crate::inbox::Inbox::new(dir.join("inbox"), wake.clone());
        }
        state.scratchpad.set_waker(wake.clone());
        state.scratchpad.enable_archive(dir.join("scratchpads"));
        state.wake = wake;
        state.persistence = Some(persistence);
        if state.config.persist_sessions && std::env::var_os("RETTY_NO_DAEMON").is_none() {
            match connect() {
                Ok(Some(link)) => {
                    #[cfg(unix)]
                    {
                        if let Some(mismatch) = &link.mismatch {
                            state.warn(tr!("app.upgrade", mismatch = mismatch));
                        }
                        state.daemon = Some(link);
                    }
                    #[cfg(not(unix))]
                    let () = link;
                }
                Ok(None) => {}
                Err(error) => {
                    state.warn(tr!("app.direct", error = error));
                }
            }
        }
        #[cfg(unix)]
        state.restore();
        #[cfg(not(unix))]
        if let Some(storage) = &state.persistence {
            state.sidebar_open = storage.initial.sidebar_open.unwrap_or(true);
            state
                .collapsed
                .extend(storage.initial.collapsed.iter().cloned());
        }
        #[cfg(unix)]
        if let Some(link) = &state.daemon
            && link.info.as_ref().is_some_and(|info| info.compatible())
            && let Some(local) = state.config.machines.iter().find(|m| m.is_local())
        {
            let host = local.id.clone();
            let machine_name = local.name.clone();
            let identity = crate::core::host_lifecycle::HostIdentity {
                socket: link.socket.clone(),
                daemon_pid: link.info.as_ref().map(|i| i.pid),
                daemon_protocol: link.info.as_ref().map(|i| i.protocol),
                daemon_build: link.info.as_ref().map(|i| i.build.clone()),
            };
            state.apply_host_lifecycle(crate::core::host_lifecycle::HostEvent::Connected {
                host,
                machine_name,
                identity,
            });
        }
        let startup_notice = state.notice.take();
        state.ensure_terminal();
        #[cfg(unix)]
        state.discover_remote_daemons();
        state.notice = state.notice.or(startup_notice);
        state.save();
        state
    }

    /// A state that neither touches files nor the daemon, for tests.
    pub fn with_config(config: AppConfig) -> Self {
        let mut config = config;
        config.repair();
        let forward_idle = config.forward_idle_minutes;
        let notify_hud_enabled = config.notify_hud;
        let notify_sound_enabled = config.notify_sound;
        let reply_prefs = config.effective_reply_prefs(config.appearance.language.messages());
        let mut scratchpad = crate::scratchpad::Scratchpad::new(Default::default());
        scratchpad.set_reply_prefs(reply_prefs);
        #[cfg(unix)]
        let (file_send_tx, file_send_rx) = std::sync::mpsc::channel();
        #[cfg(unix)]
        let (paste_tx, paste_rx) = std::sync::mpsc::channel();
        Self {
            config,
            applied_fonts: None,
            tray: Default::default(),
            applied_scheme: None,
            font_catalog: Default::default(),
            language_picker: Default::default(),
            font_pickers: Default::default(),
            persistence: None,
            sessions: Vec::new(),
            drain_cursor: 0,
            window_focused: true,
            system_dark: std::cell::Cell::new(true),
            system_reduced_motion: std::cell::Cell::new(false),
            pages: HashMap::new(),
            next_id: 1,
            wake: Arc::new(Mutex::new(None)),
            #[cfg(unix)]
            daemon: None,
            #[cfg(unix)]
            recovery: Default::default(),
            #[cfg(unix)]
            hosts: Default::default(),
            #[cfg(unix)]
            host_lifecycle: crate::core::host_lifecycle::HostLifecycleCore::new(),
            #[cfg(unix)]
            history_job: None,
            #[cfg(unix)]
            inbox: crate::inbox::Inbox::new(PathBuf::new(), Default::default()),
            scratchpad,
            #[cfg(unix)]
            file_send_tx,
            #[cfg(unix)]
            file_send_rx,
            #[cfg(unix)]
            paste_tx,
            #[cfg(unix)]
            paste_rx,
            #[cfg(unix)]
            paste_core: crate::core::paste_guard::PasteUploadCore::new(),
            #[cfg(unix)]
            upload_cancels: HashMap::new(),
            notice: None,
            grid: vec![(INITIAL_ROWS, INITIAL_COLS); 2],
            pane_rects: vec![None; 2],
            cell_width: 7.8,
            wide_width: None,
            preedit: String::new(),
            preedit_cursor: None,
            ime_owner: None,
            ime_finished: None,
            ime_cancelled: false,
            ime_reset_pending: false,
            ime_reset_shown: std::cell::Cell::new(false),
            cursor_blink: CursorBlink::default(),
            cursor_tracks: std::cell::RefCell::new(HashMap::new()),
            bell_flash: HashMap::new(),
            pending_paste: None,
            pending_file_send: None,
            parked: Vec::new(),
            closing: None,
            #[cfg(unix)]
            close_probe: None,
            sidebar_open: true,
            collapsed: HashSet::new(),
            window_width: 1280.0,
            window_height: None,
            resize_hint: None,
            confirm_delete: None,
            main_width: 1000.0,
            main_height: 716.0,
            divider_start: None,
            focus_requested: true,
            selections: HashMap::new(),
            command_selection: HashMap::new(),
            command_flash: None,
            mouse_report: None,
            selection_scroll: None,
            link_hover: None,
            link_miss: None,
            pointer_cell: None,
            probes: Default::default(),
            probe_hover: None,
            mouse_hover: None,
            pressed_link: None,
            wheel_accum: 0.0,
            wheel_slot: None,
            search: None,
            renaming: None,
            panel: Panel::None,
            settings_parent: None,
            server_other_tab: None,
            focus_form: false,
            tools_open: false,
            drawer_tab: DrawerTab::Connections,
            tools_machine: None,
            forwards: ForwardManager::new(Duration::from_secs(forward_idle * 60)),
            forward_urls: HashMap::new(),
            tab_drag: None,
            bells_seen: HashMap::new(),
            #[cfg(unix)]
            signals_seen: HashMap::new(),
            notify_core: crate::core::notify::NotifyCore::new(crate::core::notify::NotifyPolicy {
                hud_enabled: notify_hud_enabled,
                sound_enabled: notify_sound_enabled,
                only_when_unfocused: true,
            }),
            notify_hud: crate::notify::hud::NotificationHud::default(),
            chime_player: crate::notify::sound::ChimePlayer::new(false),
            last_clock: 0.0,
            scratch: TextEdit::new(""),
            updater: crate::update::Manager::new(false),
            last_tools_tick: -1.0,
        }
    }

    pub(crate) fn terminal_colors(&self) -> crate::queries::Colors {
        crate::render::Palette::from_appearance(self.appearance(), self.system_dark.get())
            .1
            .colors()
    }

    pub fn appearance(&self) -> &crate::appearance::Appearance {
        match &self.panel {
            Panel::Settings(form) => &form.appearance,
            _ => self
                .settings_parent
                .as_ref()
                .map_or(&self.config.appearance, |f| &f.appearance),
        }
    }

    pub fn reduce_motion(&self) -> bool {
        match &self.panel {
            Panel::Settings(form) => form.reduce_motion,
            _ => self
                .settings_parent
                .as_ref()
                .map_or(self.config.reduce_motion, |f| f.reduce_motion),
        }
    }

    /// Terminal font size in points.
    pub fn font_size(&self) -> f32 {
        self.config.font_size
    }

    /// Height of one terminal row in points.
    pub fn line_height(&self) -> f32 {
        Self::line_height_for(self.config.font_size)
    }

    pub fn line_height_for(size: f32) -> f32 {
        size * 1.56
    }

    /// Changes the font size by `delta` points (0 resets it) and keeps it in the config.
    pub fn zoom(&mut self, delta: f32) {
        let size = if delta == 0.0 {
            crate::config::DEFAULT_FONT_SIZE
        } else {
            (self.config.font_size + delta).clamp(8.0, 32.0)
        };
        if size != self.config.font_size {
            self.config.font_size = size;
            for slot in 0..self.grid.len() {
                self.update_grid(slot);
            }
            self.fit_visible();
            self.save();
        }
    }

    /// How terminals are hosted, for the tool sidebar.
    pub fn shared_port(&self, host: &str) -> Option<u16> {
        #[cfg(unix)]
        return self.hosts.shared_port(host);
        #[cfg(not(unix))]
        {
            let _ = host;
            None
        }
    }

    pub fn machine_active(&self, host: &str) -> bool {
        #[cfg(unix)]
        if self.hosts.connected(host) || self.hosts.syncing(host) {
            return true;
        }
        self.sessions.iter().any(|s| {
            (s.alive() || matches!(s.status(), SessionStatus::Connecting(_)))
                && self
                    .config
                    .page(&s.page_id)
                    .is_some_and(|p| p.machine_id == host)
        })
    }

    pub fn daemon_label(&self) -> String {
        #[cfg(unix)]
        if let Some(machine) = self.config.machine(&self.config.active_page().machine_id)
            && !machine.is_local()
        {
            if let Some(session) = self.focused_session().filter(|s| s.hosted_remote) {
                return match session.status() {
                    SessionStatus::Connecting(_) => tr!("session.connecting").into(),
                    SessionStatus::Lost(_) | SessionStatus::Missing | SessionStatus::Dormant => {
                        tr!("session.disconnected").into()
                    }
                    SessionStatus::Exited(_) => tr!("session.ended").into(),
                    SessionStatus::Running => self
                        .hosts
                        .label(&machine.id)
                        .unwrap_or_else(|| tr!("session.connected").into()),
                };
            }
            return tr!("terminal.ssh").into();
        }
        #[cfg(unix)]
        if let Some(link) = &self.daemon {
            return link.describe();
        }
        tr!("session.direct").to_owned()
    }

    pub fn uses_daemon(&self) -> bool {
        #[cfg(unix)]
        {
            self.daemon.is_some()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Structured daemon version and upgrade state for the local machine or a connected remote host.
    pub fn daemon_summary(&self, machine_id: &str) -> Option<DaemonSummary> {
        #[cfg(unix)]
        {
            let machine = self.config.machine(machine_id)?;
            let expected = retty_daemon::build_id();
            let expected_short = retty_daemon::short_build_id(expected);
            if machine.is_local() {
                let info = self.daemon.as_ref()?.info.as_ref()?;
                let up_to_date =
                    info.build == expected && info.protocol == retty_daemon::PROTOCOL_VERSION;
                return Some(DaemonSummary {
                    short_build: retty_daemon::short_build_id(&info.build),
                    build: info.build.clone(),
                    expected_short_build: expected_short,
                    protocol: info.protocol,
                    pid: info.pid,
                    platform: format!("{} · {}", std::env::consts::OS, std::env::consts::ARCH),
                    up_to_date,
                    can_upgrade: !up_to_date,
                    upgrading: false,
                    has_payload: true,
                });
            }
            let (build, protocol, pid, os, arch) = self.hosts.daemon_info(machine_id)?;
            let up_to_date = build == expected && protocol == retty_daemon::PROTOCOL_VERSION;
            let has_payload = crate::deploy::has_payload_for(os, arch);
            let upgrading = self.hosts.is_upgrading(machine_id);
            Some(DaemonSummary {
                short_build: retty_daemon::short_build_id(&build),
                build,
                expected_short_build: expected_short,
                protocol,
                pid,
                platform: format!("{os} · {arch}"),
                up_to_date,
                can_upgrade: !up_to_date && has_payload && !upgrading,
                upgrading,
                has_payload,
            })
        }
        #[cfg(not(unix))]
        {
            let _ = machine_id;
            None
        }
    }

    /// Triggers a non-destructive daemon upgrade (`retire()` + restart) for the local machine
    /// or a connected remote host, keeping existing PTYs alive.
    pub fn upgrade_daemon(&mut self, machine_id: &str) {
        #[cfg(unix)]
        {
            let Some(machine) = self.config.machine(machine_id) else {
                return;
            };
            if machine.is_local() {
                match DaemonLink::connect_or_start() {
                    Ok(link) => {
                        let version = link
                            .info
                            .as_ref()
                            .map(|i| retty_daemon::short_build_id(&i.build))
                            .unwrap_or_else(|| {
                                retty_daemon::short_build_id(retty_daemon::build_id())
                            });
                        let identity = crate::core::host_lifecycle::HostIdentity {
                            socket: link.socket.clone(),
                            daemon_pid: link.info.as_ref().map(|i| i.pid),
                            daemon_protocol: link.info.as_ref().map(|i| i.protocol),
                            daemon_build: link.info.as_ref().map(|i| i.build.clone()),
                        };
                        self.daemon = Some(link);
                        if let Some(local) = self.config.machines.iter().find(|m| m.is_local()) {
                            let host = local.id.clone();
                            let machine_name = local.name.clone();
                            self.apply_host_lifecycle(
                                crate::core::host_lifecycle::HostEvent::DaemonUpgraded {
                                    host,
                                    machine_name,
                                    identity,
                                },
                            );
                        }
                        self.acknowledge(tr!("daemon.upgraded", version = version));
                    }
                    Err(error) => self.warn(error),
                }
                return;
            }
            self.upgrade_remote_daemon(machine_id);
        }
        #[cfg(not(unix))]
        {
            let _ = machine_id;
        }
    }

    #[cfg(unix)]
    pub(crate) fn local_daemon_socket(&self) -> Option<PathBuf> {
        self.daemon.as_ref().map(|link| link.socket.clone())
    }

    #[cfg(unix)]
    pub(crate) fn local_daemon_identity(
        &self,
    ) -> Option<crate::core::host_lifecycle::HostIdentity> {
        let link = self.daemon.as_ref()?;
        Some(crate::core::host_lifecycle::HostIdentity {
            socket: link.socket.clone(),
            daemon_pid: link.info.as_ref().map(|i| i.pid),
            daemon_protocol: link.info.as_ref().map(|i| i.protocol),
            daemon_build: link.info.as_ref().map(|i| i.build.clone()),
        })
    }

    #[cfg(unix)]
    pub(crate) fn apply_host_lifecycle(&mut self, event: crate::core::host_lifecycle::HostEvent) {
        for effect in self.host_lifecycle.step(event) {
            match effect {
                crate::core::host_lifecycle::HostEffect::Watch {
                    generation,
                    force_restart,
                } => {
                    self.inbox.watch(
                        &generation.host,
                        &generation.machine_name,
                        generation.identity.socket.clone(),
                        force_restart,
                    );
                    self.scratchpad.watch(
                        &generation.host,
                        &generation.machine_name,
                        generation.identity.socket,
                        force_restart,
                    );
                }
                crate::core::host_lifecycle::HostEffect::Disconnect { host } => {
                    self.inbox.disconnect(&host);
                    self.scratchpad.disconnect(&host);
                }
            }
        }
    }

    #[cfg(unix)]
    pub(crate) fn is_uploading(&self, id: usize) -> bool {
        self.paste_core.is_uploading(id)
    }

    #[cfg(unix)]
    pub(crate) fn is_cancelling_upload(&self, id: usize) -> bool {
        self.paste_core.is_cancelling(id)
    }

    #[cfg(unix)]
    pub(crate) fn has_deferred_paste(&self, id: usize) -> bool {
        self.paste_core.has_deferred(id)
    }

    #[cfg(unix)]
    pub(crate) fn drop_hover_target(&self) -> Option<usize> {
        self.paste_core.drop_hover()
    }

    #[cfg(unix)]
    pub(crate) fn take_deferred_paste(&mut self, id: usize) {
        let can_paste = self.can_paste(id);
        let preedit_active = !self.preedit.is_empty();
        let effects = self
            .paste_core
            .step(crate::core::paste_guard::PasteEvent::TakeDeferred {
                terminal: id,
                can_paste,
                preedit_active,
            });
        self.apply_paste_effects(effects);
    }

    #[cfg(unix)]
    pub(crate) fn reset_terminal_paste(&mut self, id: usize) {
        let effects = self
            .paste_core
            .step(crate::core::paste_guard::PasteEvent::TerminalReset { terminal: id });
        self.apply_paste_effects(effects);
    }

    #[cfg(all(test, unix))]
    pub(crate) fn register_synthetic_upload(
        &mut self,
        terminal: usize,
        session_instance: u64,
        input_version: u64,
    ) -> u64 {
        static NEXT_SYNTHETIC_JOB: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(100_000);
        let job_id = NEXT_SYNTHETIC_JOB.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let guard = crate::core::paste_guard::PasteGuard {
            terminal,
            session_instance,
            input_version,
            job_id,
        };
        let _ = self
            .paste_core
            .step(crate::core::paste_guard::PasteEvent::RegisterSyntheticJob { guard });
        self.upload_cancels
            .insert(terminal, crate::upload::Cancellation::default());
        job_id
    }

    #[cfg(unix)]
    pub(crate) fn apply_paste_effects(
        &mut self,
        effects: Vec<crate::core::paste_guard::PasteEffect>,
    ) -> bool {
        use crate::core::paste_guard::{PasteAck, PasteEffect};

        let mut changed = false;
        for effect in effects {
            changed = true;
            match effect {
                PasteEffect::SpawnUpload { .. } => {}
                PasteEffect::CancelToken { terminal } => {
                    if let Some(cancel) = self.upload_cancels.remove(&terminal) {
                        cancel.cancel();
                    }
                }
                PasteEffect::PasteText { terminal, text } => self.paste_for(terminal, &text),
                PasteEffect::Acknowledge(ack) => {
                    let msg = match ack {
                        PasteAck::Busy => tr!("paste.busy"),
                        PasteAck::Cancelling => tr!("upload.cancelling"),
                        PasteAck::Cancelled => tr!("upload.cancelled"),
                        PasteAck::Skipped => tr!("paste.skipped"),
                        PasteAck::Deferred => tr!("paste.deferred"),
                    };
                    self.acknowledge(msg);
                }
                PasteEffect::WarnCacheFailed(error) => {
                    self.warn(tr!("paste.cacheFailed", error = error));
                }
            }
        }
        changed
    }

    // ---- lookups -------------------------------------------------------------------------

    pub fn active_page_id(&self) -> String {
        self.config.active_page().id.clone()
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn page_view(&self, page_id: &str) -> PageView {
        self.pages.get(page_id).cloned().unwrap_or_default()
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn active_view(&self) -> PageView {
        self.page_view(&self.config.active_page().id)
    }

    pub fn session(&self, id: usize) -> Option<&TerminalSession> {
        self.sessions.iter().find(|session| session.id == id)
    }

    pub(crate) fn session_mut(&mut self, id: usize) -> Option<&mut TerminalSession> {
        self.sessions.iter_mut().find(|session| session.id == id)
    }

    pub fn current_view(&self) -> Option<&PageView> {
        self.pages.get(&self.config.active_page_id)
    }

    pub fn focused_id(&self) -> Option<usize> {
        self.current_view()?.active
    }

    pub fn focused_session(&self) -> Option<&TerminalSession> {
        self.focused_id().and_then(|id| self.session(id))
    }

    pub fn terminal_count(&self, page_id: &str) -> usize {
        self.pages.get(page_id).map_or(0, |view| view.tabs.len())
    }

    /// Only window resizes show dimensions, never initial layout or a drawer/tab change.
    pub fn window_layout(&mut self, width: f32, height: f32) {
        if self
            .window_height
            .is_some_and(|h| h != height || self.window_width != width)
        {
            self.resize_hint = self
                .focused_id()
                .filter(|_| self.terminal_active())
                .map(|id| (id, None));
        }
        self.window_width = width;
        self.window_height = Some(height);
    }

    /// A pane was laid out at `rect`; size its terminal to fit.
    pub fn pane_layout(&mut self, slot: usize, rect: [f32; 4]) {
        if slot >= self.grid.len() {
            self.grid.resize(slot + 1, (INITIAL_ROWS, INITIAL_COLS));
            self.pane_rects.resize(slot + 1, None);
        }
        self.pane_rects[slot] = Some(rect);
        self.update_grid(slot);
        if let Some(&id) = self.visible_ids().get(slot) {
            let (rows, cols) = self.grid[slot];
            if let Some(session) = self.session_mut(id) {
                session.resize(rows, cols);
            }
        }
    }

    /// The font's measured cell advance changed: every grid needs recomputing.
    pub fn set_cell_width(&mut self, width: f32) {
        if width > 2.0 && (width - self.cell_width).abs() > 0.01 {
            self.cell_width = width;
            for slot in 0..self.grid.len() {
                self.update_grid(slot);
            }
            self.fit_visible();
        }
    }

    /// Records the measured advance of one CJK wide glyph in the terminal font.
    pub fn set_wide_width(&mut self, width: f32) {
        if width.is_finite()
            && width > 2.0
            && self
                .wide_width
                .is_none_or(|prev| (width - prev).abs() > 0.01)
        {
            self.wide_width = Some(width);
        }
    }

    /// Extra letter spacing (in logical points) needed so each CJK wide glyph occupies
    /// exactly two monospace cells instead of drifting against cursor, selection, and backgrounds.
    pub fn wide_letter_spacing(&self) -> f32 {
        let Some(wide) = self.wide_width else {
            return 0.0;
        };
        let target = 2.0 * self.cell_width;
        let delta = target - wide;
        if delta.abs() <= 0.05 || wide > self.cell_width * 2.5 {
            return 0.0;
        }
        delta.clamp(-self.cell_width * 0.5, self.cell_width * 1.2)
    }

    pub fn pane_size(&self, slot: usize) -> (f32, f32) {
        self.pane_rects
            .get(slot)
            .copied()
            .flatten()
            .map_or((self.main_width, self.main_height), |r| (r[2], r[3]))
    }

    fn update_grid(&mut self, slot: usize) {
        let Some(rect) = self.pane_rects[slot] else {
            return;
        };
        let cols = (rect[2] / self.cell_width).floor().max(10.0) as u16;
        let rows = (rect[3] / self.line_height()).floor().max(2.0) as u16;
        self.grid[slot] = (rows, cols);
    }

    /// Sizes the visible terminals to their panes (a no-op when they already fit) and lets
    /// hidden ones sync at a lower rate.
    pub(crate) fn fit_visible(&mut self) {
        let visible = self
            .pages
            .get(&self.config.active_page_id)
            .map_or(&[][..], |v| {
                v.visible_ids(self.main_width, self.main_height)
            });
        for session in &mut self.sessions {
            let slot = visible.iter().position(|id| *id == session.id);
            session.set_visible(slot.is_some());
            // A restored PTY already has a real size. Sending the placeholder
            // grid before layout can pull history into view and shift images.
            if let Some(i) = slot
                && self.pane_rects.get(i).is_some_and(Option::is_some)
                && let Some(&(rows, cols)) = self.grid.get(i)
            {
                session.resize(rows, cols);
            }
        }
    }

    // ---- frame loop ----------------------------------------------------------------------

    pub fn acknowledge(&mut self, message: impl Into<String>) {
        self.notice = Some(Toast {
            message: message.into(),
            warning: false,
            until: None,
        });
    }

    pub fn warn(&mut self, message: impl Into<String>) {
        self.notice = Some(Toast {
            message: message.into(),
            warning: true,
            until: None,
        });
    }

    /// Whether the focused pane, rather than a form or an unfocused window, owns the caret.
    pub(crate) fn terminal_active(&self) -> bool {
        self.window_focused
            && matches!(self.panel, Panel::None)
            && self.search.is_none()
            && self.closing.is_none()
            && !self.tools_open
            && !self.scratchpad_open()
            && self.pending_paste.is_none()
            && self.pending_file_send.is_none()
            && self.renaming.is_none()
    }

    fn cursor_reduce_motion(&self) -> bool {
        self.reduce_motion() || self.system_reduced_motion.get()
    }

    pub(crate) fn cursor_visible(&self, style: retty_vt::CursorStyle) -> bool {
        !crate::render::cursor_blinks(style)
            || self.cursor_reduce_motion()
            || self.cursor_blink.visible
    }

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = self.font_catalog.poll();
        if self.ime_reset_pending {
            if self.ime_reset_shown.get() {
                self.ime_reset_pending = false;
                self.ime_reset_shown.set(false);
                changed = true;
            } else {
                tx.wake_after(Duration::from_millis(16));
            }
        }
        changed |= self.poll_latency(clock, tx);
        #[cfg(unix)]
        while let Ok(done) = self.file_send_rx.try_recv() {
            changed = true;
            match done.result {
                Ok(()) => self.acknowledge(tr!(
                    "links.fileQueued",
                    name = done.name,
                    machine = done.machine
                )),
                Err(error) => {
                    self.warn(tr!("links.fileSendFailed", name = done.name, error = error))
                }
            }
        }
        #[cfg(unix)]
        while let Ok(done) = self.paste_rx.try_recv() {
            let id = done.terminal;
            let current_session =
                self.session(id)
                    .map(|s| crate::core::paste_guard::PasteSessionSnapshot {
                        terminal: id,
                        alive: s.alive(),
                        visible: self.visible_ids().contains(&id),
                        session_instance: s.instance(),
                        input_version: s.input_version(),
                    });
            let guard = crate::core::paste_guard::PasteGuard {
                terminal: id,
                session_instance: done.session,
                input_version: done.input_version,
                job_id: done.job,
            };
            let was_uploading = self.paste_core.is_uploading(id);
            let effects =
                self.paste_core
                    .step(crate::core::paste_guard::PasteEvent::UploadCompleted {
                        guard,
                        result: done.result,
                        current_session,
                        can_paste: self.can_paste(id),
                        preedit_active: !self.preedit.is_empty(),
                    });
            if was_uploading && !self.paste_core.is_uploading(id) {
                self.upload_cancels.remove(&id);
                changed = true;
            }
            changed |= self.apply_paste_effects(effects);
        }
        #[cfg(unix)]
        if self.paste_core.needs_sync() {
            let visible = self.visible_ids();
            let sessions = self
                .sessions
                .iter()
                .map(|s| crate::core::paste_guard::PasteSessionSnapshot {
                    terminal: s.id,
                    alive: s.alive(),
                    visible: visible.contains(&s.id),
                    session_instance: s.instance(),
                    input_version: s.input_version(),
                })
                .collect();
            let ui_blocks_hover = self.closing.is_some()
                || !matches!(self.panel, Panel::None)
                || self.tools_open
                || self.search.is_some()
                || self.renaming.is_some()
                || self.pending_paste.is_some()
                || self.pending_file_send.is_some();
            let prev_hover = self.paste_core.drop_hover();
            let effects =
                self.paste_core
                    .step(crate::core::paste_guard::PasteEvent::SyncSessions {
                        sessions,
                        ui_blocks_hover,
                    });
            if self.paste_core.drop_hover() != prev_hover {
                changed = true;
            }
            changed |= self.apply_paste_effects(effects);
        }
        let scheme = self.appearance().theme.scheme();
        if self.applied_scheme != Some(scheme) {
            tx.set_color_scheme(scheme);
            self.applied_scheme = Some(scheme);
            changed = true;
        }
        let fonts = &self.appearance().fonts;
        if self.applied_fonts.as_ref() != Some(fonts) {
            fonts.apply(tx, self.applied_fonts.is_none());
            self.applied_fonts = Some(fonts.clone());
            changed = true;
        }
        if let Panel::Import(form) = &mut self.panel {
            changed |= form.poll(&self.config);
        }
        if let Some(error) = self.persistence.as_ref().and_then(Storage::error) {
            self.warn(error);
            changed = true;
        }
        let (update_changed, effect) = self
            .updater
            .poll(self.config.auto_check_updates, Arc::clone(&self.wake));
        changed |= update_changed;
        match effect {
            crate::update::PollEffect::None => {}
            crate::update::PollEffect::Notice(message) => self.acknowledge(message),
            crate::update::PollEffect::Warn(message) => self.warn(message),
            crate::update::PollEffect::QuitForRestart => {
                self.save();
                if let Some(handle) = &self.tray.handle {
                    handle.quit();
                }
            }
        }
        #[cfg(unix)]
        {
            changed |= self.poll_hosts();
            changed |= self.poll_close();
            changed |= self.poll_history(tx);
            self.inbox.set_visible(self.inbox_open());
            let mut issue = None;
            changed |= self
                .inbox
                .poll_window(self.config.auto_receive, &mut issue, tx);
            let confirmation = self.inbox.confirmation.take();
            if let Some(issue) = issue {
                self.warn(issue);
            } else if let Some(message) = confirmation {
                self.acknowledge(message);
            }
        }
        {
            changed |= self.scratchpad.zoom.poll(clock, tx);
            let mut drained = self.scratchpad.drain_events();
            changed |= drained.changed;
            if self
                .scratchpad
                .core
                .needs_sync(!self.scratchpad.agents.is_empty())
            {
                changed |= self.sync_agent_pad_core(Some(tx));
            }
            if drained.has_notes_or_history() {
                let scopes: Vec<crate::scratchpad::SessionScope> = self
                    .sessions
                    .iter()
                    .filter_map(|s| self.session_scope(s.id))
                    .collect();
                let active_scope = self.focused_scratchpad_scope();
                let active_visible =
                    self.scratchpad_open() && !self.tools_open && matches!(self.panel, Panel::None);
                let arrived = self.scratchpad.apply_drained_notes(
                    &mut drained,
                    &scopes,
                    active_scope.as_ref(),
                    active_visible,
                );
                if let Some(title) = arrived
                    && self.scratchpad_available()
                {
                    self.acknowledge(tr!("scratchpad.arrived", title = title));
                }
            }
            #[cfg(unix)]
            if let Some(error) = drained.deletion_error {
                self.warn(tr!("scratchpad.revokeFailed", error = error));
            }
            #[cfg(unix)]
            for done in drained.staged {
                self.finish_staged_injection(done);
            }
            if self.scratchpad.core.needs_tick() {
                changed |= self.tick_agent_pad_core(clock, tx);
            }
            if let Some(error) = self.scratchpad.archive_error() {
                self.warn(tr!("config.save", error = error));
            }
        }
        let focused = self.focused_id();
        if self
            .search
            .as_ref()
            .is_some_and(|s| Some(s.terminal) != focused)
        {
            self.close_search();
            changed = true;
        }
        let mut more = false;
        let mut active_tab_titles_changed = false;
        let terminal_active = self.terminal_active();
        let colors = self.terminal_colors();
        let session_count = self.sessions.len();
        let mut drain_budget = DrainBudget::default();
        if session_count != 0 {
            self.drain_cursor %= session_count;
        }
        for offset in 0..session_count {
            // Rotate the first consumer so a continuously busy terminal cannot
            // permanently starve the sessions behind it of the shared budget.
            let index = (self.drain_cursor + offset) % session_count;
            let session = &mut self.sessions[index];
            session.set_palette(colors);
            let title_rev_before = (session.page_id == self.config.active_page_id)
                .then(|| session.tab_title_revision());
            let (session_changed, session_more) = session.drain_output_within(&mut drain_budget);
            if let Some(before) = title_rev_before
                && session.tab_title_revision() != before
            {
                active_tab_titles_changed = true;
            }
            session.report_focus(terminal_active && Some(session.id) == focused);
            if let Some(delay) = session.sync_delay() {
                tx.wake_after(delay);
            }
            if session_changed && self.link_hover.as_ref().is_some_and(|h| h.id == session.id) {
                self.link_hover = None;
            }
            if session_changed && self.link_miss.is_some_and(|(id, _, _, _)| id == session.id) {
                self.link_miss = None;
            }
            if session_changed
                && let Some(scroll) = self.selection_scroll
                && scroll.id == session.id
            {
                tx.recheck_held_drag(pane_name(scroll.slot));
            }
            changed |= session_changed;
            more |= session_more;
            // Programs may set the clipboard (OSC 52), as in other terminals.
            if let Some(text) = session.take_clipboard()
                && self.config.allow_clipboard
            {
                tx.copy(text);
            }
        }
        if session_count != 0 {
            self.drain_cursor = (self.drain_cursor + 1) % session_count;
        }
        if let Some(hit) = &mut self.link_hover
            && let Some(until) = hit.flash_until
        {
            if clock >= until {
                hit.flash_until = None;
                changed = true;
            } else {
                tx.wake_after(Duration::from_secs_f64((until - clock).min(0.32)));
            }
        }
        if self.command_flash.is_some() {
            if let Some(until) = self.expire_command_flash(clock) {
                tx.wake_after(Duration::from_secs_f64((until - clock).min(0.7)));
            } else {
                changed = true;
            }
        }
        let blink_active = terminal_active
            && self.preedit.is_empty()
            && !self.cursor_reduce_motion()
            && self.focused_session().is_some_and(|session| {
                session.alive()
                    && session.scroll_offset() == 0
                    && !session.screen().hide_cursor()
                    && !session.steady_inline_cursor()
                    && crate::render::cursor_blinks(session.screen().cursor_style())
            });
        let (blink_changed, blink_delay) = self.cursor_blink.advance(clock, blink_active);
        changed |= blink_changed;
        if let Some(delay) = blink_delay {
            tx.wake_after(delay);
        }
        // An SSH exit can be the last event before the window sleeps.
        #[cfg(unix)]
        {
            changed |= self.poll_direct_shares();
            changed |= self.poll_recovery(tx);
        }
        if self
            .confirm_delete
            .as_ref()
            .is_some_and(|target| !target.valid(self))
        {
            self.confirm_delete = None;
            changed = true;
        }
        if self
            .closing
            .as_ref()
            .is_some_and(|request| !request.valid(self))
        {
            self.closing = None;
            self.focus_requested = true;
            changed = true;
        }
        if self.pending_paste.as_ref().is_some_and(|p| {
            Some(p.id) != focused
                || self
                    .session(p.id)
                    .is_none_or(|s| !s.alive() || s.input_version() != p.input_version)
        }) {
            self.finish_paste(false);
            changed = true;
        }
        if self
            .pending_file_send
            .as_ref()
            .is_some_and(|p| Some(p.id) != focused || self.session(p.id).is_none())
        {
            self.finish_file_send(false);
            changed = true;
        }
        if more {
            tx.wake_after(Duration::from_millis(8));
        }
        if let Some(id) = self.focused_id()
            && let Some(bells) = self.session(id).map(TerminalSession::bell_count)
        {
            let prev = self.bells_seen.insert(id, bells).unwrap_or(0);
            if bells > prev {
                self.bell_flash.insert(id, (bells, clock + 0.48));
                changed = true;
            }
            #[cfg(unix)]
            if matches!(self.panel, Panel::None)
                && !self.tools_open
                && let Some((seq, _)) = self.session(id).and_then(TerminalSession::program_signal)
            {
                self.signals_seen.insert(id, seq);
            }
        }
        if !self.bell_flash.is_empty() {
            let mut next_wake: Option<f64> = None;
            let before = self.bell_flash.len();
            self.bell_flash.retain(|_, &mut (_, until)| {
                if clock >= until {
                    false
                } else {
                    next_wake = Some(next_wake.map_or(until, |cur| cur.min(until)));
                    true
                }
            });
            if self.bell_flash.len() != before {
                changed = true;
            }
            if let Some(until) = next_wake {
                tx.wake_after(Duration::from_secs_f64((until - clock).min(0.48)));
            }
        }
        #[cfg(unix)]
        let connected = self.hosts.has_connections();
        #[cfg(not(unix))]
        let connected = false;
        // Refresh the tiny connection badges even when the drawer is closed.
        if self.tools_open || connected || !self.forward_urls.is_empty() {
            tx.wake_after(Duration::from_secs(if self.tools_open { 1 } else { 4 }));
            if clock - self.last_tools_tick >= 1.0 {
                self.last_tools_tick = clock;
                #[cfg(unix)]
                {
                    changed |= self.hosts.expire_disconnected();
                }
                let before = self.forward_urls.len();
                let mappings = self.forwards.list();
                self.forward_urls
                    .retain(|id, _| mappings.iter().any(|m| m.id == *id));
                changed |= self.tools_open || self.forward_urls.len() != before;
            }
        }
        changed |= self.update_tray(clock, tx);
        self.last_clock = clock;
        self.poll_notifications(clock, tx);
        if let Some((id, deadline)) = self.resize_hint {
            let until = deadline.unwrap_or(clock + 0.7);
            if clock >= until || self.focused_id() != Some(id) || !self.terminal_active() {
                self.resize_hint = None;
                changed = true;
            } else {
                changed |= deadline.is_none();
                self.resize_hint = Some((id, Some(until)));
                tx.wake_after(Duration::from_secs_f64((until - clock).min(0.7)));
            }
        }
        if let Some(toast) = &mut self.notice {
            let duration = if toast.warning { 4.5 } else { 2.4 };
            let until = *toast.until.get_or_insert(clock + duration);
            if clock >= until {
                self.notice = None;
                changed = true;
            } else {
                tx.wake_after(Duration::from_secs_f64((until - clock).min(duration)));
            }
        }
        // Tabs switched or panes swapped without a layout change still need the right size.
        self.fit_visible();
        if std::mem::take(&mut self.focus_form) && !matches!(self.panel, Panel::None) {
            let index = match &self.panel {
                Panel::Machine(form) if form.id.is_none() => 1,
                _ => 0,
            };
            let field = self.form_field(index);
            field.anchor = 0;
            field.focus = field.text.len();
            if let Panel::Switcher { selected, .. } = &self.panel {
                tx.focus("quick-query", false);
                tx.scroll_into_view(format!("switch-item-{selected}"));
            } else {
                tx.focus(format!("form-field-{index}"), false);
            }
            changed = true;
        }
        if self.focus_requested {
            self.focus_requested = false;
            if self.renaming.is_none()
                && matches!(self.panel, Panel::None)
                && self.search.is_none()
                && !self.tools_open
            {
                if self.scratchpad_open() {
                    tx.focus_in("scratchpad-editor", "input", false);
                } else {
                    tx.focus(pane_name(self.focused_slot()), false);
                }
                if let Some(id) = self.focused_id() {
                    tx.scroll_into_view(format!("terminal-tab-{id}"));
                }
                let page = self.config.active_page();
                tx.scroll_into_view(if page.is_root() {
                    format!("machine-open-{}", page.machine_id)
                } else {
                    format!("page-{}", page.id)
                });
                changed = true;
            }
        } else if active_tab_titles_changed
            && self.renaming.is_none()
            && matches!(self.panel, Panel::None)
            && let Some(id) = self.focused_id()
        {
            // Keep the active tab revealed if an earlier tab widens on a late OSC title/cwd update.
            tx.scroll_into_view(format!("terminal-tab-{id}"));
        }
        changed
    }

    pub fn status_label(session: &TerminalSession) -> Option<String> {
        match session.status() {
            SessionStatus::Running => None,
            SessionStatus::Connecting(message) => Some(message.clone()),
            SessionStatus::Dormant => Some(tr!("session.retained").into()),
            SessionStatus::Exited(Some(255)) if session.is_remote() => {
                Some(tr!("session.sshFailed").into())
            }
            SessionStatus::Exited(Some(code)) => Some(tr!("session.exitCode", code = code)),
            SessionStatus::Exited(None) => Some(tr!("session.exited").into()),
            SessionStatus::Missing => Some(tr!("host.missing").into()),
            SessionStatus::Lost(reason) => Some(reason.clone()),
        }
    }

    pub(crate) fn agent_run_state(&self, id: usize) -> Option<crate::scratchpad::AgentRunState> {
        let scope = self.session_scope(id)?;
        self.scratchpad
            .agent_for_scope(&scope)
            .and_then(|agent| agent.run_state)
    }

    pub(crate) fn session_activity(&self, id: usize) -> crate::core::notify::SessionActivity {
        use crate::core::notify::{SessionActivity, merge_activity};
        #[cfg(unix)]
        let terminal = self
            .session(id)
            .and_then(TerminalSession::program_signal)
            .map(|(_, state)| match state {
                retty_daemon::program::State::Working => SessionActivity::Working,
                retty_daemon::program::State::Done => SessionActivity::Done,
                retty_daemon::program::State::Error => SessionActivity::Error,
                retty_daemon::program::State::Blocked => SessionActivity::Blocked,
            });
        #[cfg(not(unix))]
        let terminal = None;

        let agent = self.agent_run_state(id).map(|state| match state {
            crate::scratchpad::AgentRunState::Idle => SessionActivity::Idle,
            crate::scratchpad::AgentRunState::Working => SessionActivity::Working,
            crate::scratchpad::AgentRunState::Blocked => SessionActivity::Blocked,
            crate::scratchpad::AgentRunState::Done => SessionActivity::Done,
        });
        merge_activity(terminal, agent)
    }

    pub(crate) fn sync_notify_policy(&mut self) {
        let policy = crate::core::notify::NotifyPolicy {
            hud_enabled: self.config.notify_hud,
            sound_enabled: self.config.notify_sound,
            only_when_unfocused: true,
        };
        let effects = self.notify_core.step(
            crate::core::notify::NotifyEvent::PolicyUpdated(policy),
            self.last_clock,
        );
        self.apply_notify_effects(effects, None);
    }

    pub(crate) fn notify_session_removed(&mut self, id: usize) {
        let effects = self.notify_core.step(
            crate::core::notify::NotifyEvent::SessionRemoved(id),
            self.last_clock,
        );
        self.apply_notify_effects(effects, None);
    }

    pub fn dismiss_notification(&mut self, alert_id: u64) {
        let effects = self.notify_core.step(
            crate::core::notify::NotifyEvent::Dismiss(alert_id),
            self.last_clock,
        );
        self.apply_notify_effects(effects, None);
    }

    pub fn activate_notification(&mut self, alert_id: u64) {
        let effects = self.notify_core.step(
            crate::core::notify::NotifyEvent::Activate(alert_id),
            self.last_clock,
        );
        self.apply_notify_effects(effects, None);
    }

    fn poll_notifications(&mut self, clock: f64, tx: &mut Tx) {
        use crate::core::notify::{NotifyEvent, SessionSignalSnapshot};
        let mut effects = self.notify_core.step(
            NotifyEvent::FocusChanged {
                window_focused: self.window_focused,
                focused_session: self.focused_id(),
            },
            clock,
        );

        let ids_and_bells: Vec<(usize, u64)> = self
            .sessions
            .iter()
            .map(|s| (s.id, s.bell_count()))
            .collect();
        let lang = self.config.appearance.language.messages();
        let home = crate::config::home_dir();

        for (id, bell_count) in ids_and_bells {
            let activity = self.session_activity(id);
            if !self.notify_core.needs_observe(id, activity, bell_count) {
                continue;
            }
            let Some(session) = self.session(id) else {
                continue;
            };
            let page_id = session.page_id.clone();
            let machine_name = self
                .config
                .page(&page_id)
                .and_then(|p| self.config.machine(&p.machine_id))
                .map(|m| m.display_name(lang).to_owned())
                .unwrap_or_else(|| tr!(@get lang, "machine.local").to_owned());
            let custom = self
                .pages
                .get(&page_id)
                .and_then(|view| view.tab_meta.get(&id))
                .and_then(|meta| meta.title.as_deref());
            let tab_title = crate::tab_title::full_title(crate::tab_title::TitleInput {
                shell: &session.shell_name,
                program: session.program_title(),
                cwd: session.display_cwd(),
                home: &home,
            });
            let tab_title = custom
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or(tab_title);
            let agent_name = self
                .session_scope(id)
                .and_then(|scope| self.scratchpad.agent_for_scope(&scope))
                .map(|agent| agent.name.clone());
            let snap = SessionSignalSnapshot {
                session_id: id,
                page_id,
                machine_name,
                tab_title,
                agent_name,
                activity,
                bell_count,
            };
            effects.extend(
                self.notify_core
                    .step(NotifyEvent::SessionObserved(snap), clock),
            );
        }

        if !self.notify_core.active_alerts().is_empty() {
            effects.extend(self.notify_core.step(NotifyEvent::Tick, clock));
        }
        self.apply_notify_effects(effects, Some(tx));
    }

    #[cfg(test)]
    pub(crate) fn apply_notify_effects_for_test(
        &mut self,
        effects: Vec<crate::core::notify::NotifyEffect>,
    ) {
        self.apply_notify_effects(effects, None);
    }

    fn apply_notify_effects(
        &mut self,
        effects: Vec<crate::core::notify::NotifyEffect>,
        mut tx: Option<&mut Tx>,
    ) {
        use crate::core::notify::NotifyEffect;
        let dark =
            crate::render::Palette::from_appearance(self.appearance(), self.system_dark.get()).0;
        for effect in effects {
            match effect {
                NotifyEffect::SyncHud(alerts) => {
                    let lang = self.config.appearance.language.messages();
                    self.notify_hud.sync(&alerts, dark, lang);
                }
                NotifyEffect::PlayChime(kind) => {
                    self.chime_player.play(kind);
                }
                NotifyEffect::FocusSession {
                    session_id,
                    page_id,
                } => {
                    if self.config.page(&page_id).is_some() {
                        self.select_page(&page_id);
                    }
                    if self.session(session_id).is_some() {
                        self.activate_terminal(session_id);
                    }
                }
                NotifyEffect::WakeAfter(duration) => {
                    if let Some(tx) = tx.as_deref_mut() {
                        tx.wake_after(duration);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn stuck_drag_state(&self) -> Option<&'static str> {
        if self.divider_start.is_some() {
            Some("divider_start")
        } else if self.selection_scroll.is_some() {
            Some("selection_scroll")
        } else if self.pressed_link.is_some() {
            Some("pressed_link")
        } else if self.mouse_report.is_some() {
            Some("mouse_report")
        } else if self.tab_drag.is_some() {
            Some("tab_drag")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    fn cursor_blink_is_quiet_when_inactive_and_between_deadlines() {
        let mut blink = CursorBlink::default();
        assert_eq!(blink.advance(1.0, false), (false, None));

        let (changed, wake) = blink.advance(1.0, true);
        assert!(changed && blink.visible);
        assert_eq!(wake, Some(Duration::from_millis(500)));
        for _ in 0..10 {
            let (changed, wake) = blink.advance(1.1, true);
            assert!(!changed);
            assert_eq!(wake, Some(Duration::from_millis(400)));
        }

        assert_eq!(
            blink.advance(1.5, true),
            (true, Some(Duration::from_millis(500)))
        );
        assert!(!blink.visible);
        assert_eq!(
            blink.advance(2.0, true),
            (true, Some(Duration::from_millis(500)))
        );
        assert!(blink.visible);

        assert_eq!(blink.advance(2.1, false), (false, None));
        assert!(blink.visible);
        assert_eq!(blink.advance(100.0, false), (false, None));
    }

    #[test]
    fn reduced_motion_keeps_a_blinking_cursor_steady() {
        let mut state = AppState::with_config(AppConfig::default());
        state.cursor_blink.visible = false;
        assert!(!state.cursor_visible(retty_vt::CursorStyle::BlinkBlock));
        assert!(state.cursor_visible(retty_vt::CursorStyle::SteadyBlock));
        state.system_reduced_motion.set(true);
        assert!(state.cursor_visible(retty_vt::CursorStyle::BlinkBlock));
    }

    #[test]
    fn cursor_blink_catches_up_without_moving_its_deadline() {
        let mut blink = CursorBlink::default();
        blink.advance(1.0, true);
        let (changed, wake) = blink.advance(2.2, true);
        assert!(
            !changed,
            "two elapsed half-periods leave the cursor visible"
        );
        assert!(blink.visible);
        assert_eq!(wake, Some(Duration::from_millis(300)));
    }
}
