//! Application state: machines, work pages, their terminals and the actions the UI triggers.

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
}

struct Persistence {
    config: PathBuf,
    state: PathBuf,
}

/// A connection to the session daemon (nothing on platforms without one).
#[cfg(unix)]
pub type Link = DaemonLink;
#[cfg(not(unix))]
pub type Link = ();

pub struct AppState {
    pub config: AppConfig,
    persistence: Option<Persistence>,
    pub sessions: Vec<TerminalSession>,
    pub pages: HashMap<String, PageView>,
    next_id: usize,
    pub wake: SharedWaker,
    #[cfg(unix)]
    daemon: Option<DaemonLink>,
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
    pub sidebar_open: bool,
    pub main_width: f32,
    /// Ask the UI to move keyboard focus to the focused pane on the next frame.
    pub focus_requested: bool,
    /// Text selected with the mouse.
    pub selection: Option<Selection>,
    /// A mouse button held down while the program receives mouse reports.
    pub(crate) mouse_report: Option<(usize, u8)>,
    pub(crate) wheel_accum: f32,
    pub search: Option<Search>,
    /// A work page being renamed in the sidebar.
    pub renaming: Option<(String, TextEdit)>,
    /// A settings form shown in place of the terminals.
    pub panel: Panel,
    /// The right-hand tool sidebar (connection, forwards, network sharing).
    pub tools_open: bool,
    pub forwards: ForwardManager,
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
    pub terminal: usize,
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
    Machine(Box<crate::manage::MachineForm>),
    Page(Box<crate::manage::PageForm>),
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
        let persistence = Persistence {
            config: dir.join("config.json"),
            state: dir.join("state.json"),
        };
        let config = AppConfig::load_from(&persistence.config);
        let mut state = Self::with_config(config);
        state.persistence = Some(persistence);
        if state.config.persist_sessions && std::env::var_os("RETTY_NO_DAEMON").is_none() {
            match connect() {
                Ok(Some(link)) => {
                    #[cfg(unix)]
                    {
                        if let Some(mismatch) = &link.mismatch {
                            state.notice = Some(format!(
                                "{mismatch}。正在运行的终端不受影响，关闭全部终端后重启 Retty 即可升级"
                            ));
                        }
                        state.daemon = Some(link);
                        state.restore();
                    }
                    #[cfg(not(unix))]
                    let () = link;
                }
                Ok(None) => {}
                Err(error) => {
                    state.notice = Some(format!("{error}。本次终端将随窗口关闭。"));
                }
            }
        }
        state.ensure_terminal();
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
            persistence: None,
            sessions: Vec::new(),
            pages: HashMap::new(),
            next_id: 1,
            wake: Arc::new(Mutex::new(None)),
            #[cfg(unix)]
            daemon: None,
            notice: None,
            focus_secondary: false,
            grid: [(INITIAL_ROWS, INITIAL_COLS); 2],
            pane_rects: [None; 2],
            cell_width: 7.8,
            preedit: String::new(),
            sidebar_open: true,
            main_width: 1000.0,
            focus_requested: true,
            selection: None,
            mouse_report: None,
            wheel_accum: 0.0,
            search: None,
            renaming: None,
            panel: Panel::None,
            tools_open: false,
            forwards: ForwardManager::new(Duration::from_secs(forward_idle * 60)),
            tab_drag: None,
            bells_seen: HashMap::new(),
            scratch: TextEdit::new(""),
            last_tools_tick: -1.0,
        }
    }

    /// Terminal font size in points.
    pub fn font_size(&self) -> f32 {
        self.config.font_size
    }

    /// Height of one terminal row in points.
    pub fn line_height(&self) -> f32 {
        (self.config.font_size * 1.38).round()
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
        if let Some(link) = &self.daemon {
            return link.describe();
        }
        "直连（终端随窗口关闭）".to_owned()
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

    // ---- terminals -----------------------------------------------------------------------

    /// Starts a terminal for `page_id` in the page root, or `cwd` when given.
    pub(crate) fn spawn_terminal(
        &mut self,
        page_id: &str,
        size: (u16, u16),
        cwd: Option<PathBuf>,
    ) -> Result<usize, String> {
        let page = self
            .config
            .page(page_id)
            .ok_or_else(|| "工作页不存在".to_owned())?
            .clone();
        let machine = self
            .config
            .machine(&page.machine_id)
            .ok_or_else(|| "Machine 不存在".to_owned())?
            .clone();
        let target = machine.target();
        let cwd = cwd.unwrap_or_else(|| page.cwd.clone());
        let env: Vec<(String, String)> = page
            .env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let id = self.next_id;
        self.next_id += 1;

        let mut session = 'spawned: {
            #[cfg(unix)]
            if let Some(link) = self.daemon.clone() {
                target.prepare()?;
                let launch = target.launch(&cwd, &env);
                let info = link.create(&launch, size)?;
                break 'spawned TerminalSession::from_daemon(
                    id,
                    page.id.clone(),
                    cwd.clone(),
                    target.display_name(),
                    (info.size.rows, info.size.cols),
                    info.pid,
                    !machine.is_local(),
                    |frames, ended| link.open(&info, frames, ended),
                    Arc::clone(&self.wake),
                )?;
            }
            TerminalSession::spawn(
                id,
                page.id.clone(),
                cwd.clone(),
                target,
                &env,
                Arc::clone(&self.wake),
            )?
        };
        session.resize(size.0, size.1);
        for command in page
            .init
            .iter()
            .filter(|command| !command.trim().is_empty())
        {
            session.send(format!("{}\r", command.trim_end()));
        }
        self.sessions.push(session);
        Ok(id)
    }

    /// Opens a terminal in the active page and focuses it.
    pub fn add_terminal(&mut self) {
        let page_id = self.active_page_id();
        match self.spawn_terminal(&page_id, self.grid[0], None) {
            Ok(id) => {
                let view = self.pages.entry(page_id).or_default();
                view.tabs.push(id);
                view.active = Some(id);
                if view.secondary == Some(id) {
                    view.secondary = None;
                }
                self.focus_secondary = false;
                self.focus_requested = true;
                self.notice = None;
                self.save();
            }
            Err(error) => self.notice = Some(error),
        }
    }

    /// Opens a new terminal on the right, keeping the current one on the left.
    pub fn open_right(&mut self) {
        let page_id = self.active_page_id();
        if self.active_view().active.is_none() {
            self.add_terminal();
            return;
        }
        // The helper terminal starts where the current one is working.
        let cwd = self
            .focused_session()
            .and_then(TerminalSession::current_cwd);
        match self.spawn_terminal(&page_id, self.grid[1], cwd) {
            Ok(id) => {
                let view = self.pages.entry(page_id).or_default();
                view.tabs.push(id);
                view.secondary = Some(id);
                self.focus_secondary = true;
                self.focus_requested = true;
                self.save();
            }
            Err(error) => self.notice = Some(error),
        }
    }

    /// Hides the right pane if shown, otherwise shows it (opening a terminal when needed).
    pub fn toggle_right(&mut self) {
        let page_id = self.active_page_id();
        let view = self.active_view();
        if view.secondary.is_some() {
            if let Some(view) = self.pages.get_mut(&page_id) {
                view.secondary = None;
            }
            self.focus_secondary = false;
            self.focus_requested = true;
            self.save();
            return;
        }
        // Reuse the most recent other tab before opening a new terminal.
        if let Some(other) = view
            .tabs
            .iter()
            .rev()
            .find(|id| Some(**id) != view.active)
            .copied()
        {
            if let Some(view) = self.pages.get_mut(&page_id) {
                view.secondary = Some(other);
            }
            self.focus_secondary = true;
            self.focus_requested = true;
            self.save();
        } else {
            self.open_right();
        }
    }

    /// Selects a terminal tab. The right pane's terminal stays where it is.
    pub fn activate_terminal(&mut self, id: usize) {
        let page_id = self.active_page_id();
        let Some(view) = self.pages.get_mut(&page_id) else {
            return;
        };
        if !view.tabs.contains(&id) {
            return;
        }
        if view.secondary == Some(id) {
            self.focus_secondary = true;
        } else {
            view.active = Some(id);
            self.focus_secondary = false;
        }
        self.focus_requested = true;
        self.save();
    }

    pub fn cycle_terminal(&mut self, step: isize) {
        let view = self.active_view();
        if view.tabs.is_empty() {
            return;
        }
        let current = self
            .focused_id()
            .and_then(|id| view.tabs.iter().position(|tab| *tab == id))
            .unwrap_or(0);
        let next = (current as isize + step).rem_euclid(view.tabs.len() as isize) as usize;
        self.activate_terminal(view.tabs[next]);
    }

    pub fn activate_index(&mut self, index: usize) {
        if let Some(id) = self.active_view().tabs.get(index).copied() {
            self.activate_terminal(id);
        }
    }

    /// Ends a terminal's program and removes its tab.
    pub fn close_terminal(&mut self, id: usize) {
        let Some(position) = self.sessions.iter().position(|session| session.id == id) else {
            return;
        };
        let mut session = self.sessions.remove(position);
        session.terminate();
        let page_id = session.page_id.clone();
        drop(session);
        if let Some(view) = self.pages.get_mut(&page_id) {
            let index = view.tabs.iter().position(|tab| *tab == id).unwrap_or(0);
            view.tabs.retain(|tab| *tab != id);
            if view.secondary == Some(id) {
                view.secondary = None;
                self.focus_secondary = false;
            }
            if view.active == Some(id) {
                view.active = view
                    .tabs
                    .iter()
                    .copied()
                    .filter(|tab| Some(*tab) != view.secondary)
                    .nth(index.saturating_sub(1))
                    .or_else(|| {
                        view.tabs
                            .iter()
                            .copied()
                            .find(|tab| Some(*tab) != view.secondary)
                    });
                if view.active.is_none() {
                    // Only the right-hand terminal is left: it becomes the main one.
                    view.active = view.secondary.take();
                    self.focus_secondary = false;
                }
            }
        }
        self.focus_requested = true;
        self.save();
    }

    pub fn close_focused(&mut self) {
        if let Some(id) = self.focused_id() {
            self.close_terminal(id);
        }
    }

    /// Makes sure the active page has at least one terminal.
    pub fn ensure_terminal(&mut self) {
        if self.active_view().tabs.is_empty() {
            self.add_terminal();
        }
    }

    // ---- pages ---------------------------------------------------------------------------

    pub fn select_page(&mut self, page_id: &str) {
        if self.config.page(page_id).is_none() {
            return;
        }
        self.config.active_page_id = page_id.to_owned();
        self.focus_secondary = false;
        self.focus_requested = true;
        self.preedit.clear();
        self.ensure_terminal();
        self.save();
    }

    pub fn new_page(&mut self, machine_id: &str) {
        if let Some(page_id) = self.config.new_page(machine_id) {
            self.select_page(&page_id);
        }
    }

    pub fn remove_page(&mut self, page_id: &str) {
        if self.config.pages.len() <= 1 {
            self.notice = Some("至少保留一个工作页".into());
            return;
        }
        let ids = self.page_view(page_id).tabs;
        for id in ids {
            self.close_terminal(id);
        }
        self.pages.remove(page_id);
        self.config.remove_page(page_id);
        let active = self.active_page_id();
        self.select_page(&active);
    }

    // ---- input ---------------------------------------------------------------------------

    /// Handles a key pressed in a terminal pane. Returns whether it was consumed.
    pub fn pane_key(&mut self, slot: usize, event: &KeyEvent) -> bool {
        let (primary, secondary) = self.visible();
        let Some(id) = (if slot == 0 { primary } else { secondary }) else {
            return false;
        };
        let mods = event.mods;
        // History scrolling stays in the app.
        if mods.shift && !mods.cmd && !mods.ctrl {
            let page = i32::from(self.grid[slot.min(1)].0.saturating_sub(1).max(1));
            let delta = match event.key {
                Key::PageUp => Some(page),
                Key::PageDown => Some(-page),
                Key::Up => Some(1),
                Key::Down => Some(-1),
                _ => None,
            };
            if let Some(delta) = delta
                && let Some(session) = self.session_mut(id)
                && !session.screen().alternate_screen()
            {
                session.scroll_by(delta as isize);
                return true;
            }
        }
        let Some(session) = self.session(id) else {
            return false;
        };
        if !session.alive() {
            if mods.cmd || mods.ctrl {
                return false;
            }
            match &event.key {
                Key::Enter => self.close_terminal(id),
                Key::Text(text) if text.eq_ignore_ascii_case("r") => self.restart_terminal(id),
                _ => return false,
            }
            return true;
        }
        let Some(bytes) = encode_key(event, KeyModes::of(session.screen())) else {
            return false;
        };
        let scrolled = session.scroll_offset() > 0;
        self.selection = None;
        if scrolled && let Some(session) = self.session_mut(id) {
            session.scroll_to(0);
        }
        if let Some(session) = self.session(id) {
            session.send(bytes);
        }
        true
    }

    pub fn pane_paste(&mut self, slot: usize, text: &str) {
        let (primary, secondary) = self.visible();
        if let Some(id) = if slot == 0 { primary } else { secondary }
            && let Some(session) = self.session_mut(id)
        {
            if session.scroll_offset() > 0 {
                session.scroll_to(0);
            }
            session.paste(text);
        }
    }

    /// Input-method events for the focused terminal.
    pub fn ime(&mut self, event: &rune::Ime) -> bool {
        match event {
            rune::Ime::Preedit(text, ..) => {
                self.preedit.clone_from(text);
                true
            }
            rune::Ime::Commit(text) => {
                self.preedit.clear();
                if let Some(session) = self.focused_session() {
                    session.send(text.as_bytes().to_vec());
                }
                true
            }
            rune::Ime::Disabled => {
                self.preedit.clear();
                true
            }
            _ => false,
        }
    }

    /// The pane clicked or focused by the user.
    pub fn focus_slot(&mut self, slot: usize) {
        let secondary = slot == 1 && self.split_visible();
        if self.focus_secondary != secondary {
            self.focus_secondary = secondary;
            self.preedit.clear();
        }
    }

    /// Application shortcuts, reached when the terminal didn't consume the key.
    pub fn shortcut(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        let shift = event.mods.shift;
        let alt = event.mods.alt;
        if event.mods.cmd && alt && matches!(event.key, Key::Up | Key::Down) {
            let page = self.active_page_id();
            let delta = if event.key == Key::Up { -1 } else { 1 };
            if self.config.move_page(&page, delta) {
                self.save();
            }
        } else if event.key == Key::Escape && !matches!(self.panel, Panel::None) {
            self.close_panel();
        } else if event.is_command('t') {
            self.add_terminal();
        } else if event.is_command('w') {
            self.close_focused();
        } else if event.is_command('d') {
            if shift {
                self.toggle_right();
            } else {
                self.open_right();
            }
        } else if event.is_command('n') {
            let machine = self.config.active_page().machine_id.clone();
            self.new_page(&machine);
        } else if event.is_command('b') {
            if shift {
                self.tools_open = !self.tools_open;
            } else {
                self.sidebar_open = !self.sidebar_open;
            }
        } else if event.is_command('f') {
            self.open_search(tx);
        } else if event.is_command('g') {
            self.search_step(!shift);
        } else if event.is_command('=') || event.is_command('+') {
            self.zoom(1.0);
        } else if event.is_command('-') {
            self.zoom(-1.0);
        } else if event.is_command('0') {
            self.zoom(0.0);
        } else if event.is_command('k') {
            self.clear_history();
        } else if event.is_command(',') {
            self.open_page_settings(&self.active_page_id());
        } else if event.is_command(']') || (shift && event.is_command('}')) {
            self.cycle_terminal(1);
        } else if event.is_command('[') || (shift && event.is_command('{')) {
            self.cycle_terminal(-1);
        } else if event.is_command('c') {
            let text = if shift {
                self.focused_session().map(TerminalSession::contents)
            } else if alt {
                self.recent_output(200)
            } else {
                self.selected_text()
            };
            match text {
                Some(text) if !text.is_empty() => tx.copy(text),
                _ => return false,
            }
        } else if event.is_command('a') {
            self.select_all();
        } else if let rune::Key::Command(digit @ '1'..='9') = event.key {
            self.activate_index(digit as usize - '1' as usize);
        } else {
            return false;
        }
        true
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
            session.set_visible(Some(session.id) == primary || Some(session.id) == secondary);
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
        let mut changed = false;
        let mut more = false;
        for session in &mut self.sessions {
            let (session_changed, session_more) = session.drain_output();
            changed |= session_changed;
            more |= session_more;
            // Programs may set the clipboard (OSC 52), as in other terminals.
            if let Some(text) = session.take_clipboard() {
                tx.copy(text);
            }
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
        if self.tools_open {
            tx.wake_after(Duration::from_secs(1));
            if clock - self.last_tools_tick >= 1.0 {
                self.last_tools_tick = clock;
                changed = true;
            }
        }
        // Tabs switched or panes swapped without a layout change still need the right size.
        self.fit_visible();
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
                changed = true;
            }
        }
        changed
    }

    // ---- persistence ---------------------------------------------------------------------

    /// Saves page definitions and, with the daemon, which sessions belong to which page.
    pub fn save(&self) {
        let Some(persistence) = &self.persistence else {
            return;
        };
        if let Err(error) = self.config.save(&persistence.config) {
            eprintln!("retty: saving config failed: {error}");
        }
        if !self.uses_daemon() {
            return;
        }
        let mut state = RuntimeState::default();
        let daemon_id = |id: Option<usize>| {
            id.and_then(|id| self.session(id))
                .and_then(TerminalSession::daemon_id)
                .map(|id| id.to_string())
        };
        for (page_id, view) in &self.pages {
            state.pages.insert(
                page_id.clone(),
                PageRuntime {
                    sessions: view
                        .tabs
                        .iter()
                        .filter_map(|id| daemon_id(Some(*id)))
                        .collect(),
                    active: daemon_id(view.active),
                    secondary: daemon_id(view.secondary),
                },
            );
        }
        if let Err(error) = state.save(&persistence.state) {
            eprintln!("retty: saving session state failed: {error}");
        }
    }

    /// Re-attaches the daemon's sessions to the pages they belonged to.
    #[cfg(unix)]
    fn restore(&mut self) {
        let Some(link) = self.daemon.clone() else {
            return;
        };
        let Some(persistence) = &self.persistence else {
            return;
        };
        let saved = RuntimeState::load_from(&persistence.state);
        let infos = match link.sessions() {
            Ok(infos) => infos,
            Err(error) => {
                self.notice = Some(error);
                return;
            }
        };
        let mut by_daemon_id: HashMap<String, usize> = HashMap::new();
        let mut claimed: HashSet<String> = HashSet::new();
        let page_ids: Vec<String> = self
            .config
            .pages
            .iter()
            .map(|page| page.id.clone())
            .collect();
        let active_page = self.active_page_id();

        let attach =
            |state: &mut Self, page_id: &str, info: &retty_daemon::SessionInfo| -> Option<usize> {
                let page = state.config.page(page_id)?.clone();
                let id = state.next_id;
                state.next_id += 1;
                let program = info
                    .shell
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("shell")
                    .to_owned();
                let remote = program == "ssh";
                let shell_name = match (
                    remote,
                    info.args.iter().rev().find(|arg| !arg.contains(' ')),
                ) {
                    (true, Some(destination)) => format!("ssh {destination}"),
                    _ => program,
                };
                match TerminalSession::from_daemon(
                    id,
                    page.id.clone(),
                    info.initial_cwd.clone(),
                    shell_name,
                    (info.size.rows, info.size.cols),
                    info.pid,
                    remote,
                    |frames, ended| link.open(info, frames, ended),
                    Arc::clone(&state.wake),
                ) {
                    Ok(session) => {
                        state.sessions.push(session);
                        state.pages.entry(page.id).or_default().tabs.push(id);
                        Some(id)
                    }
                    Err(error) => {
                        state.notice = Some(error);
                        None
                    }
                }
            };

        let mut lost = 0;
        for page_id in &page_ids {
            let Some(runtime) = saved.pages.get(page_id) else {
                continue;
            };
            for daemon_id in &runtime.sessions {
                match infos.iter().find(|info| info.id.to_string() == *daemon_id) {
                    Some(info) => {
                        if claimed.insert(daemon_id.clone())
                            && let Some(id) = attach(self, page_id, info)
                        {
                            by_daemon_id.insert(daemon_id.clone(), id);
                        }
                    }
                    None => {
                        // The daemon restarted (or the machine rebooted): rebuild the terminal
                        // from the page definition in the same place.
                        lost += 1;
                        if let Ok(id) = self.spawn_terminal(page_id, self.grid[0], None) {
                            self.pages.entry(page_id.clone()).or_default().tabs.push(id);
                            by_daemon_id.insert(daemon_id.clone(), id);
                        }
                    }
                }
            }
            let view = self.pages.entry(page_id.clone()).or_default();
            let lookup =
                |key: &Option<String>| key.as_ref().and_then(|key| by_daemon_id.get(key)).copied();
            view.active = lookup(&runtime.active).or_else(|| view.tabs.first().copied());
            view.secondary = lookup(&runtime.secondary).filter(|id| Some(*id) != view.active);
        }

        // Sessions no page remembers: keep running ones visible, clean up finished ones.
        for info in &infos {
            let daemon_id = info.id.to_string();
            if claimed.contains(&daemon_id) {
                continue;
            }
            if matches!(info.status, retty_daemon::Status::Running) {
                if let Some(id) = attach(self, &active_page, info) {
                    let view = self.pages.entry(active_page.clone()).or_default();
                    view.active.get_or_insert(id);
                }
            } else {
                link.close(info.id);
            }
        }
        if lost > 0 {
            self.notice = Some(format!(
                "{lost} 个终端的会话已不在 daemon 中（daemon 可能重启过），已按工作页配置重新创建"
            ));
        }
    }

    pub fn status_label(session: &TerminalSession) -> Option<String> {
        match session.status() {
            SessionStatus::Running => None,
            SessionStatus::Exited(Some(255)) if session.is_remote() => {
                Some("SSH 连接已断开或无法建立（255）".into())
            }
            SessionStatus::Exited(Some(code)) => Some(format!("进程已退出，代码 {code}")),
            SessionStatus::Exited(None) => Some("进程已退出".into()),
            SessionStatus::Lost(reason) => Some(reason.clone()),
        }
    }
}
