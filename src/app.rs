//! Application state: machines, work pages, their terminals and the actions the UI triggers.

mod input;
mod restore;
mod workspace;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use std::time::Duration;

use retty_net::forward::ForwardManager;
use rune::{Key, KeyEvent, TextEdit, Tx};

use crate::config::{AppConfig, PageRuntime, RuntimeState, config_dir};
#[cfg(unix)]
use crate::remote::DaemonLink;
use crate::terminal::{
    INITIAL_COLS, INITIAL_ROWS, KeyModes, SessionStatus, SharedWaker, TerminalSession, encode_key,
};

pub const PANE_PAD_X: f32 = 14.0;
pub const PANE_PAD_Y: f32 = 10.0;
/// Below this main-area width only the focused terminal of a split is shown.
pub const SPLIT_MIN_WIDTH: f32 = 760.0;

pub const PRIMARY_PANE: &str = "pane-primary";
pub const SECONDARY_PANE: &str = "pane-secondary";

/// Terminals of one work page, in tab order, and which are visible.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageView {
    pub tabs: Vec<usize>,
    pub active: Option<usize>,
    pub secondary: Option<usize>,
    pub hidden_secondary: Option<usize>,
    pub split_percent: Option<u8>,
    pub focus_secondary: bool,
}

use crate::storage::Storage;

/// A connection to the session daemon (nothing on platforms without one).
#[cfg(unix)]
pub type Link = DaemonLink;
#[cfg(not(unix))]
pub type Link = ();

pub struct AppState {
    pub config: AppConfig,
    applied_fonts: Option<crate::appearance::Fonts>,
    applied_scheme: Option<rune::ColorScheme>,
    pub font_catalog: crate::appearance::FontCatalog,
    pub font_pickers: [rune_kit_core::ComboboxState; 2],
    persistence: Option<Storage>,
    pub sessions: Vec<TerminalSession>,
    pub pages: HashMap<String, PageView>,
    next_id: usize,
    pub wake: SharedWaker,
    #[cfg(unix)]
    daemon: Option<DaemonLink>,
    #[cfg(unix)]
    pub hosts: crate::hosts::Hosts,
    #[cfg(unix)]
    pub history_job: Option<crate::history::Task>,
    #[cfg(unix)]
    pub inbox: crate::inbox::Inbox,
    pub notice: Option<String>,
    /// Whether keyboard input goes to the right-hand terminal.
    pub focus_secondary: bool,
    /// Rows and columns available to the primary and secondary panes.
    pub grid: [(u16, u16); 2],
    pane_rects: [Option<[f32; 4]>; 2],
    /// Measured advance of one monospace cell.
    pub cell_width: f32,
    /// Input-method composition in progress.
    pub preedit: String,
    pub pending_paste: Option<PendingPaste>,
    pub sidebar_open: bool,
    pub collapsed: HashSet<String>,
    pub window_width: f32,
    pub confirm_delete: bool,
    pub main_width: f32,
    divider_start: Option<u8>,
    /// Ask the UI to move keyboard focus to the focused pane on the next frame.
    pub focus_requested: bool,
    /// Each tab owns its selection, including while another tab has keyboard focus.
    pub selections: HashMap<usize, Selection>,
    /// A mouse button held down while the program receives mouse reports.
    pub(crate) mouse_report: Option<(usize, u8)>,
    pub(crate) wheel_accum: f32,
    pub search: Option<Search>,
    /// A work page being renamed in the sidebar.
    pub renaming: Option<(String, TextEdit)>,
    /// A settings form shown in place of the terminals.
    pub panel: Panel,
    pub(crate) focus_form: bool,
    /// The right-hand tool sidebar (connection, forwards, network sharing).
    pub tools_open: bool,
    pub forwards: ForwardManager,
    /// Last URL per active mapping. Query strings may contain tokens. Never save these to disk.
    pub forward_urls: HashMap<u64, String>,
    /// A tab being dragged towards a pane.
    pub tab_drag: Option<TabDrag>,
    /// Bells already seen per terminal; more than this marks the tab.
    pub(crate) bells_seen: HashMap<usize, u64>,
    /// Edited when a field's form is gone, so `on_edit` always has a target.
    pub(crate) scratch: TextEdit,
    last_tools_tick: f64,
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
    text: String,
    pub preview: String,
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

/// Settings forms that replace the terminal area while open.
pub enum Panel {
    None,
    Inbox,
    Machine(Box<crate::manage::MachineForm>),
    Page(Box<crate::manage::PageForm>),
    Settings(Box<crate::manage::SettingsForm>),
    Import(Box<crate::import::ImportForm>),
}

impl AppState {
    /// Loads saved pages, reconnects to the daemon and restores live terminals.
    pub fn init() -> Self {
        Self::open(config_dir(), || {
            #[cfg(unix)]
            {
                DaemonLink::connect_or_start().map(Some)
            }
            #[cfg(not(unix))]
            {
                Ok(None)
            }
        })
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
                state.notice = Some(tr!("app.fallback", error = error));
                return state;
            }
        };
        config.appearance.language.apply();
        let mut state = Self::with_config(config);
        #[cfg(unix)]
        {
            state.inbox = crate::inbox::Inbox::new(dir.join("inbox"), wake.clone());
        }
        state.wake = wake;
        state.persistence = Some(persistence);
        if state.config.persist_sessions && std::env::var_os("RETTY_NO_DAEMON").is_none() {
            match connect() {
                Ok(Some(link)) => {
                    #[cfg(unix)]
                    {
                        if let Some(mismatch) = &link.mismatch {
                            state.notice = Some(tr!("app.upgrade", mismatch = mismatch));
                        }
                        state.daemon = Some(link);
                    }
                    #[cfg(not(unix))]
                    let () = link;
                }
                Ok(None) => {}
                Err(error) => {
                    state.notice = Some(tr!("app.direct", error = error));
                }
            }
        }
        #[cfg(unix)]
        state.restore();
        #[cfg(unix)]
        if let Some(link) = &state.daemon
            && link.info.as_ref().is_some_and(|info| info.compatible())
            && let Some(local) = state.config.machines.iter().find(|m| m.is_local())
        {
            state
                .inbox
                .watch(&local.id, &local.name, link.socket.clone());
        }
        let startup_notice = state.notice.take();
        state.ensure_terminal();
        state.notice = state.notice.or(startup_notice);
        state.save();
        state
    }

    /// A state that neither touches files nor the daemon, for tests.
    pub fn with_config(config: AppConfig) -> Self {
        let mut config = config;
        config.repair();
        let forward_idle = config.forward_idle_minutes;
        Self {
            config,
            applied_fonts: None,
            applied_scheme: None,
            font_catalog: Default::default(),
            font_pickers: Default::default(),
            persistence: None,
            sessions: Vec::new(),
            pages: HashMap::new(),
            next_id: 1,
            wake: Arc::new(Mutex::new(None)),
            #[cfg(unix)]
            daemon: None,
            #[cfg(unix)]
            hosts: Default::default(),
            #[cfg(unix)]
            history_job: None,
            #[cfg(unix)]
            inbox: crate::inbox::Inbox::new(PathBuf::new(), Default::default()),
            notice: None,
            focus_secondary: false,
            grid: [(INITIAL_ROWS, INITIAL_COLS); 2],
            pane_rects: [None; 2],
            cell_width: 7.8,
            preedit: String::new(),
            pending_paste: None,
            sidebar_open: true,
            collapsed: HashSet::new(),
            window_width: 1280.0,
            confirm_delete: false,
            main_width: 1000.0,
            divider_start: None,
            focus_requested: true,
            selections: HashMap::new(),
            mouse_report: None,
            wheel_accum: 0.0,
            search: None,
            renaming: None,
            panel: Panel::None,
            focus_form: false,
            tools_open: false,
            forwards: ForwardManager::new(Duration::from_secs(forward_idle * 60)),
            forward_urls: HashMap::new(),
            tab_drag: None,
            bells_seen: HashMap::new(),
            scratch: TextEdit::new(""),
            last_tools_tick: -1.0,
        }
    }

    pub fn appearance(&self) -> &crate::appearance::Appearance {
        match &self.panel {
            Panel::Settings(form) => &form.appearance,
            _ => &self.config.appearance,
        }
    }

    pub fn reduce_motion(&self) -> bool {
        match &self.panel {
            Panel::Settings(form) => form.reduce_motion,
            _ => self.config.reduce_motion,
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
        (size * 1.38).round()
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
            self.update_grid(0);
            self.update_grid(1);
            self.fit_visible();
            self.save();
        }
    }

    /// How terminals are hosted, for the tool sidebar.
    pub fn daemon_label(&self) -> String {
        #[cfg(unix)]
        if let Some(machine) = self.config.machine(&self.config.active_page().machine_id)
            && !machine.is_local()
        {
            if let Some(session) = self.focused_session().filter(|s| s.hosted_remote) {
                return match session.status() {
                    SessionStatus::Connecting(_) => tr!("session.connecting").into(),
                    SessionStatus::Lost(_) | SessionStatus::Dormant => {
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

    // ---- lookups -------------------------------------------------------------------------

    pub fn active_page_id(&self) -> String {
        self.config.active_page().id.clone()
    }

    pub fn page_view(&self, page_id: &str) -> PageView {
        self.pages.get(page_id).cloned().unwrap_or_default()
    }

    pub fn active_view(&self) -> PageView {
        self.page_view(&self.config.active_page().id)
    }

    pub fn session(&self, id: usize) -> Option<&TerminalSession> {
        self.sessions.iter().find(|session| session.id == id)
    }

    pub(crate) fn session_mut(&mut self, id: usize) -> Option<&mut TerminalSession> {
        self.sessions.iter_mut().find(|session| session.id == id)
    }

    /// Whether the right-hand pane is shown for the active page.
    pub fn split_visible(&self) -> bool {
        let view = self.active_view();
        view.secondary.is_some()
            && view.secondary != view.active
            && self.main_width >= SPLIT_MIN_WIDTH
    }

    pub fn resize_split(&mut self, drag: &rune::Drag) {
        let Some(view) = self.pages.get_mut(&self.config.active_page_id) else {
            return;
        };
        match drag.phase {
            rune::Phase::Down => self.divider_start = Some(view.split_percent.unwrap_or(50)),
            rune::Phase::Move => {
                if let Some(start) = self.divider_start {
                    let next = f32::from(start) + drag.dx * 100.0 / self.main_width.max(1.0);
                    view.split_percent = Some(next.round().clamp(30.0, 70.0) as u8);
                }
            }
            rune::Phase::Up => {
                if drag.cancelled() {
                    view.split_percent = self.divider_start;
                } else if drag.clicks >= 2 && drag.dx.abs() < 4.0 {
                    view.split_percent = None;
                }
                self.divider_start = None;
                self.save();
            }
        }
    }

    /// The terminal ids drawn in the primary and secondary panes.
    pub fn visible(&self) -> (Option<usize>, Option<usize>) {
        let view = self.active_view();
        if self.split_visible() {
            (view.active, view.secondary)
        } else if self.focus_secondary && view.secondary.is_some() {
            (view.secondary, None)
        } else {
            (view.active, None)
        }
    }

    /// The terminal that receives keyboard input.
    pub fn focused_id(&self) -> Option<usize> {
        let view = self.active_view();
        if self.focus_secondary && view.secondary.is_some() {
            view.secondary
        } else {
            view.active
        }
    }

    pub fn focused_session(&self) -> Option<&TerminalSession> {
        self.focused_id().and_then(|id| self.session(id))
    }

    pub fn terminal_count(&self, page_id: &str) -> usize {
        self.pages.get(page_id).map_or(0, |view| view.tabs.len())
    }

    /// A pane was laid out at `rect`; size its terminal to fit.
    pub fn pane_layout(&mut self, slot: usize, rect: [f32; 4]) {
        let slot = slot.min(1);
        self.pane_rects[slot] = Some(rect);
        self.update_grid(slot);
        self.fit_visible();
    }

    /// The font's measured cell advance changed: every grid needs recomputing.
    pub fn set_cell_width(&mut self, width: f32) {
        if width > 2.0 && (width - self.cell_width).abs() > 0.01 {
            self.cell_width = width;
            self.update_grid(0);
            self.update_grid(1);
            self.fit_visible();
        }
    }

    fn update_grid(&mut self, slot: usize) {
        let Some(rect) = self.pane_rects[slot] else {
            return;
        };
        let cols = ((rect[2] - 2.0 * PANE_PAD_X) / self.cell_width)
            .floor()
            .max(10.0) as u16;
        let rows = ((rect[3] - 2.0 * PANE_PAD_Y) / self.line_height())
            .floor()
            .max(2.0) as u16;
        self.grid[slot] = (rows, cols);
    }

    /// Sizes the visible terminals to their panes (a no-op when they already fit) and lets
    /// hidden ones sync at a lower rate.
    pub(crate) fn fit_visible(&mut self) {
        let (primary, secondary) = self.visible();
        for session in &mut self.sessions {
            session.set_visible(
                matches!(self.panel, Panel::None)
                    && (Some(session.id) == primary || Some(session.id) == secondary),
            );
        }
        for (slot, id) in [(0, primary), (1, secondary)] {
            let (rows, cols) = self.grid[slot];
            if let Some(id) = id
                && let Some(session) = self.session_mut(id)
            {
                session.resize(rows, cols);
            }
        }
    }

    // ---- frame loop ----------------------------------------------------------------------

    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = self.font_catalog.poll();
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
            self.notice = Some(error);
            changed = true;
        }
        #[cfg(unix)]
        {
            changed |= self.poll_hosts();
            changed |= self.poll_history(tx);
            changed |= self.inbox.poll(self.config.auto_receive, &mut self.notice);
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
        for session in &mut self.sessions {
            let (session_changed, session_more) = session.drain_output();
            changed |= session_changed;
            more |= session_more;
            // Programs may set the clipboard (OSC 52), as in other terminals.
            if let Some(text) = session.take_clipboard()
                && self.config.allow_clipboard
            {
                tx.copy(text);
            }
        }
        if self
            .pending_paste
            .as_ref()
            .is_some_and(|p| Some(p.id) != focused || self.session(p.id).is_none_or(|s| !s.alive()))
        {
            self.finish_paste(false);
            changed = true;
        }
        if more {
            tx.wake_after(Duration::from_millis(8));
        }
        if let Some(id) = self.focused_id()
            && let Some(bells) = self.session(id).map(TerminalSession::bell_count)
        {
            self.bells_seen.insert(id, bells);
        }
        // Keep the tool sidebar's forward list fresh while it's open.
        if self.tools_open || !self.forward_urls.is_empty() {
            tx.wake_after(Duration::from_secs(if self.tools_open { 1 } else { 15 }));
            if clock - self.last_tools_tick >= 1.0 {
                self.last_tools_tick = clock;
                let mappings = self.forwards.list();
                self.forward_urls
                    .retain(|id, _| mappings.iter().any(|m| m.id == *id));
                changed |= self.tools_open;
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
            tx.focus(format!("form-field-{index}"), false);
            changed = true;
        }
        if self.focus_requested {
            self.focus_requested = false;
            if self.renaming.is_none() && matches!(self.panel, Panel::None) && self.search.is_none()
            {
                let key = if self.focus_secondary && self.split_visible() {
                    SECONDARY_PANE
                } else {
                    PRIMARY_PANE
                };
                tx.focus(key, false);
                if let Some(id) = self.focused_id() {
                    tx.scroll_into_view(format!("terminal-tab-{id}"));
                }
                tx.scroll_into_view(format!("page-{}", self.active_page_id()));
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
            SessionStatus::Lost(reason) => Some(reason.clone()),
        }
    }
}
