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
    pub(crate) uploading: HashSet<usize>,
    #[cfg(unix)]
    pub(crate) upload_jobs: HashMap<usize, crate::file_drop::Active>,
    #[cfg(unix)]
    pub(crate) file_drop_hover: Option<usize>,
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
    #[cfg(unix)]
    pub(crate) deferred: HashMap<usize, String>,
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
    /// Avoid rescanning a long line for every pixel within an ordinary cell.
    pub(crate) link_miss: Option<(usize, u16, u16)>,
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
    /// Edited when a field's form is gone, so `on_edit` always has a target.
    pub(crate) scratch: TextEdit,
    /// Delayed standalone Enter keys queued after pasting a Scratchpad message into a registered Agent.
    pub(crate) pending_submits: Vec<PendingScratchpadSubmit>,
    pub updater: crate::update::Manager,
    last_tools_tick: f64,
}

/// Delay between bracketed paste end and standalone Enter so TUIs submit rather than insert a newline.
pub(crate) const SCRATCHPAD_SUBMIT_DELAY: f64 = 0.05;

#[derive(Clone, Debug)]
pub(crate) struct PendingScratchpadSubmit {
    pub terminal: usize,
    pub session_instance: u64,
    pub input_version: u64,
    pub agent_id: String,
    pub fire_at: Option<f64>,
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
            state
                .inbox
                .watch(&local.id, &local.name, link.socket.clone());
            state
                .scratchpad
                .watch(&local.id, &local.name, link.socket.clone());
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
            uploading: HashSet::new(),
            #[cfg(unix)]
            upload_jobs: HashMap::new(),
            #[cfg(unix)]
            file_drop_hover: None,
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
            #[cfg(unix)]
            deferred: HashMap::new(),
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
            scratch: TextEdit::new(""),
            pending_submits: Vec::new(),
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
                        let sock = link.socket.clone();
                        self.daemon = Some(link);
                        if let Some(local) = self.config.machines.iter().find(|m| m.is_local()) {
                            let id = local.id.clone();
                            let name = local.name.clone();
                            self.inbox.watch(&id, &name, sock.clone());
                            self.scratchpad.watch(&id, &name, sock);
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
            let Some(active) = self.upload_jobs.get(&done.terminal) else {
                continue;
            };
            if active.id != done.job {
                continue;
            }
            let cancelled = active.cancelled;
            self.upload_jobs.remove(&done.terminal);
            self.uploading.remove(&done.terminal);
            changed = true;
            if cancelled {
                self.acknowledge(tr!("upload.cancelled"));
                continue;
            }
            // A restarted/reconnected terminal can retain its numeric id. Its
            // backend instance cannot: never defer an old path into that session.
            if self
                .session(done.terminal)
                .is_none_or(|session| session.instance() != done.session)
            {
                continue;
            }
            if !self.can_paste(done.terminal) {
                self.acknowledge(tr!("paste.skipped"));
                continue;
            }
            match done.result {
                Ok(text)
                    if self
                        .session(done.terminal)
                        .is_some_and(|s| s.input_version() != done.input_version)
                        || !self.preedit.is_empty() =>
                {
                    self.deferred.insert(done.terminal, text);
                    self.acknowledge(tr!("paste.deferred"));
                }
                Ok(text) => self.paste_for(done.terminal, &text),
                Err(error) => self.warn(tr!("paste.cacheFailed", error = error)),
            }
        }
        #[cfg(unix)]
        {
            let stale: Vec<usize> = self
                .upload_jobs
                .iter()
                .filter_map(|(&id, active)| {
                    self.session(id)
                        .is_none_or(|session| {
                            !session.alive() || session.instance() != active.session
                        })
                        .then_some(id)
                })
                .collect();
            for id in stale {
                self.abandon_upload(id);
                changed = true;
            }
            if self.file_drop_hover.is_some_and(|id| {
                !self.visible_ids().contains(&id)
                    || !self.session(id).is_some_and(TerminalSession::alive)
                    || self.closing.is_some()
                    || !matches!(self.panel, Panel::None)
                    || self.tools_open
                    || self.search.is_some()
                    || self.renaming.is_some()
                    || self.pending_paste.is_some()
                    || self.pending_file_send.is_some()
            }) {
                self.file_drop_hover = None;
                changed = true;
            }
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
            let scopes: Vec<crate::scratchpad::SessionScope> = self
                .sessions
                .iter()
                .filter_map(|s| self.session_scope(s.id))
                .collect();
            let active_scope = self.focused_scratchpad_scope();
            let active_visible =
                self.scratchpad_open() && !self.tools_open && matches!(self.panel, Panel::None);
            let poll = self
                .scratchpad
                .poll(&scopes, active_scope.as_ref(), active_visible);
            changed |= poll.changed;
            // A revoked registration must not restore a stale open view when it returns.
            for scope in &scopes {
                let id = scope.session_id;
                if self.scratchpad.is_open(id) && self.registered_scope(id).is_none() {
                    if Some(id) == self.focused_id() {
                        self.scratchpad.close_for(id);
                        if !self.tools_open && matches!(self.panel, Panel::None) {
                            self.focus_requested = true;
                        }
                    } else {
                        let pad = self.scratchpad.pad_mut(id);
                        pad.open = false;
                        pad.selection_quote = None;
                    }
                    changed = true;
                }
            }
            self.scratchpad.schedule_save(clock, tx);
            if let Some(error) = self.scratchpad.archive_error() {
                self.warn(tr!("config.save", error = error));
            }
            if let Some(title) = poll.arrived
                && self.scratchpad_available()
            {
                self.acknowledge(tr!("scratchpad.arrived", title = title));
            }
            #[cfg(unix)]
            if let Some(error) = poll.deletion_error {
                self.warn(tr!("scratchpad.revokeFailed", error = error));
            }
            #[cfg(unix)]
            for done in poll.staged {
                self.finish_staged_injection(done);
            }
            changed |= self.poll_pending_submits(clock, tx);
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
            let (session_changed, session_more) = session.drain_output_within(&mut drain_budget);
            session.report_focus(terminal_active && Some(session.id) == focused);
            if let Some(delay) = session.sync_delay() {
                tx.wake_after(delay);
            }
            if session_changed && self.link_hover.as_ref().is_some_and(|h| h.id == session.id) {
                self.link_hover = None;
            }
            if session_changed && self.link_miss.is_some_and(|(id, _, _)| id == session.id) {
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
