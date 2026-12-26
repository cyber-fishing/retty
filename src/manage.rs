//! Managing machines, work pages and terminals: settings forms, renaming, restarting, dragging.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rune::{TextEdit, Tx};

use crate::app::{AppState, DrawerTab, Panel, SwitchMode};
use crate::config::{Machine, Route, RoutePolicy, home_dir, unique_id};
use crate::core::network_mode::NetworkShareMode;
use crate::import::{ImportForm, expand_home, valid_host, valid_proxy_jump, valid_user};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    Appearance,
    General,
    Agent,
    Servers,
    Shortcuts,
    Help,
}

pub struct SettingsForm {
    pub tab: SettingsTab,
    return_to_inbox: bool,
    pub fields: [TextEdit; 2],
    pub reply_prefs: TextEdit,
    pub appearance: crate::appearance::Appearance,
    pub persist: bool,
    pub reduce_motion: bool,
    pub show_tray: bool,
    pub notify_hud: bool,
    pub notify_sound: bool,
    pub notify_delay_secs: u64,
    pub notify_scope: crate::core::notify::NotifyScope,
    pub notify_push: crate::notify::push::PushFormState,
    pub allow_clipboard: bool,
    pub copy_on_select: bool,
    pub confirm_paste: bool,
    pub auto_receive: bool,
    pub auto_check_updates: bool,
    pub agent_integration: bool,
    pub auto_open_scratchpad: bool,
    pub show_network_badge: bool,
    pub auto_rebuild_missing_remote: bool,
    pub auto_resume_sessions: bool,
    pub shortcuts: BTreeMap<crate::shortcuts::ShortcutAction, crate::shortcuts::KeyBinding>,
    pub recording_shortcut: Option<crate::shortcuts::ShortcutAction>,
    pub shortcut_error: Option<String>,
    pub error: Option<String>,
}

impl SettingsForm {
    pub fn is_dirty(&self, config: &crate::config::AppConfig) -> bool {
        self.appearance != config.appearance
            || self.persist != config.persist_sessions
            || self.reduce_motion != config.reduce_motion
            || self.show_tray != config.show_tray
            || self.notify_hud != config.notify_hud
            || self.notify_sound != config.notify_sound
            || self.notify_delay_secs != config.notify_delay_secs
            || self.notify_scope != config.notify_scope
            || self.notify_push.is_dirty(&config.notify_push)
            || self.allow_clipboard != config.allow_clipboard
            || self.copy_on_select != config.copy_on_select
            || self.confirm_paste != config.confirm_paste
            || self.auto_receive != config.auto_receive
            || self.auto_check_updates != config.auto_check_updates
            || self.agent_integration != config.agent_integration
            || self.auto_open_scratchpad != config.auto_open_scratchpad
            || self.show_network_badge != config.show_network_badge
            || self.auto_rebuild_missing_remote != config.auto_rebuild_missing_remote
            || self.auto_resume_sessions != config.auto_resume_sessions
            || self.shortcuts != config.shortcuts
            || self.fields[0].text != config.font_size.to_string()
            || self.fields[1].text != config.forward_idle_minutes.to_string()
            || self.reply_prefs.text.trim()
                != config
                    .effective_reply_prefs(config.appearance.language.messages())
                    .trim()
    }
}
use crate::terminal::is_env_name;

pub const RENAME_FIELD: &str = "rename-field";

/// The object captured when deletion or destructive disconnect is requested.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeleteTarget {
    Machine(String),
    Page(String),
    KillHost(String),
}

impl DeleteTarget {
    pub(crate) fn valid(&self, state: &AppState) -> bool {
        match self {
            Self::Page(id) => {
                (matches!(&state.panel, Panel::Page(form) if form.page_id == *id)
                    || matches!(&state.panel, Panel::PageMenu(page) if page == id))
                    && state.config.pages.len() > 1
                    && state.config.page(id).is_some()
            }
            Self::Machine(id) => {
                matches!(&state.panel, Panel::Machine(form) if form.id.as_deref() == Some(id))
                    && state
                        .config
                        .machine(id)
                        .is_some_and(|machine| !machine.is_local())
            }
            Self::KillHost(id) => {
                #[cfg(unix)]
                {
                    state
                        .config
                        .machine(id)
                        .is_some_and(|m| !m.is_local() && m.remote_daemon)
                        && state.host_phase(id) != crate::core::host_lifecycle::HostPhase::Idle
                }
                #[cfg(not(unix))]
                {
                    let _ = id;
                    false
                }
            }
        }
    }
}

/// A close confirmation belongs to one live session and one workspace focus.
/// Input or focus changes invalidate it instead of closing a changed target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloseRequest {
    pub(crate) id: usize,
    input_version: u64,
    page_id: String,
    focused: Option<usize>,
}

impl CloseRequest {
    pub(crate) fn new(state: &AppState, id: usize) -> Option<Self> {
        let session = state.session(id).filter(|session| session.alive())?;
        Some(Self {
            id,
            input_version: session.input_version(),
            page_id: state.config.active_page_id.clone(),
            focused: state.focused_id(),
        })
    }

    pub(crate) fn valid(&self, state: &AppState) -> bool {
        self.page_id == state.config.active_page_id
            && self.focused == state.focused_id()
            && state
                .current_view()
                .is_some_and(|view| view.tabs.contains(&self.id))
            && state.session(self.id).is_some_and(|session| {
                session.alive() && session.input_version() == self.input_version
            })
    }
}

fn edit(text: impl Into<String>) -> TextEdit {
    let text = text.into();
    let mut edit = TextEdit::new(text.clone());
    edit.anchor = text.len();
    edit.focus = text.len();
    edit
}

pub const ROUTE_FIELD_BASE: usize = 100;
pub const ROUTE_FIELD_STRIDE: usize = 4;

/// Editable connection channel row inside [`MachineForm`] (direct/ProxyJump SSH or jump-server relay).
pub struct RouteDraft {
    pub id: String,
    pub is_relay: bool,
    pub jump_machine_id: Option<String>,
    pub label: TextEdit,
    pub host: TextEdit,
    pub port: TextEdit,
    pub proxy_jump: TextEdit,
    pub relay_server: TextEdit,
    pub relay_node: TextEdit,
    pub relay_token: TextEdit,
    pub identity_file: Option<PathBuf>,
}

/// Adding or editing an SSH machine.
pub struct MachineForm {
    /// The machine being edited; `None` adds a new one.
    pub id: Option<String>,
    pub fields: [TextEdit; 7],
    pub routes: Vec<RouteDraft>,
    pub route_policy: RoutePolicy,
    pub advanced: bool,
    pub remote_daemon: bool,
    pub share_network: bool,
    pub network_share_mode: NetworkShareMode,
    pub error: Option<String>,
}

/// Editing a work page's definition.
pub struct PageForm {
    pub page_id: String,
    pub fields: [TextEdit; 4],
    pub error: Option<String>,
}

fn executable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.is_absolute()
            && path.is_file()
            && path
                .metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_absolute() && path.is_file()
    }
}

fn parse_env(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| tr!("form.missingEquals", line = line))?;
        let key = key.trim().trim_start_matches("export ").trim();
        if !is_env_name(key) {
            return Err(tr!("form.invalidEnv", key = key));
        }
        env.insert(key.to_owned(), value.trim().to_owned());
    }
    Ok(env)
}

impl AppState {
    /// The text field `index` of the open form (a scratch field once it closed).
    pub fn form_field(&mut self, index: usize) -> &mut TextEdit {
        match &mut self.panel {
            Panel::Settings(form) => {
                if index < form.fields.len() {
                    &mut form.fields[index]
                } else if index == form.fields.len() {
                    &mut form.reply_prefs
                } else if index == form.fields.len() + 1 {
                    &mut form.notify_push.target
                } else if index == form.fields.len() + 2 {
                    &mut form.notify_push.keywords
                } else {
                    &mut self.scratch
                }
            }
            Panel::Import(form) => &mut form.input,
            Panel::Switcher { query, .. } => query,
            Panel::Machine(form) => {
                if index < form.fields.len() {
                    &mut form.fields[index]
                } else if index >= ROUTE_FIELD_BASE {
                    let offset = index - ROUTE_FIELD_BASE;
                    let row = offset / ROUTE_FIELD_STRIDE;
                    let col = offset % ROUTE_FIELD_STRIDE;
                    if let Some(route) = form.routes.get_mut(row) {
                        if route.is_relay {
                            match col {
                                0 => &mut route.label,
                                1 => &mut route.relay_server,
                                2 => &mut route.relay_node,
                                _ => &mut route.relay_token,
                            }
                        } else {
                            match col {
                                0 => &mut route.label,
                                1 => &mut route.host,
                                2 => &mut route.port,
                                _ => &mut route.proxy_jump,
                            }
                        }
                    } else {
                        &mut self.scratch
                    }
                } else {
                    &mut self.scratch
                }
            }
            Panel::Page(form) if index < form.fields.len() => &mut form.fields[index],
            Panel::RenameTerminal(form) => match index {
                0 => &mut form.edit,
                1 => &mut form.restart_cmd,
                _ => &mut self.scratch,
            },
            _ => &mut self.scratch,
        }
    }

    pub fn close_panel(&mut self) {
        #[cfg(unix)]
        {
            self.inbox.actions = None;
            self.inbox.clear_confirmations();
            self.close_probe = None;
        }
        self.panel = Panel::None;
        self.tools_open = false;
        self.tools_machine = None;
        self.scratchpad.zoom_target = None;
        self.scratchpad.drop_hover = false;
        self.settings_parent = None;
        self.server_other_tab = None;
        self.focus_form = false;
        self.confirm_delete = None;
        self.closing = None;
        self.pending_paste = None;
        self.pending_file_send = None;
        self.focus_requested = true;
    }

    pub fn inbox_open(&self) -> bool {
        #[cfg(unix)]
        {
            self.tools_open && matches!(self.drawer_tab, DrawerTab::Inbox)
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    pub fn connections_open(&self) -> bool {
        self.tools_open && matches!(self.drawer_tab, DrawerTab::Connections)
    }

    pub fn scratchpad_available(&self) -> bool {
        self.config.agent_integration
            && self
                .focused_id()
                .and_then(|id| self.session(id))
                .is_some_and(|s| s.alive())
    }

    pub fn scratchpad_open(&self) -> bool {
        self.config.agent_integration
            && self.focused_id().is_some_and(|id| {
                self.scratchpad.is_open(id) && self.session(id).is_some_and(|s| s.alive())
            })
    }

    pub fn scratchpad_unread_for_tab(&self, tab_id: usize) -> usize {
        if !self.config.agent_integration {
            return 0;
        }
        let unread = |id| {
            self.registered_scope(id)
                .map_or(0, |scope| self.scratchpad.unread_for(&scope))
        };
        if let Some(group) = self.current_view().and_then(|v| v.group_of(tab_id)) {
            group.members.iter().copied().map(unread).sum()
        } else {
            unread(tab_id)
        }
    }

    pub(crate) fn confirming_removal(&self) -> bool {
        #[cfg(unix)]
        if self.inbox_open() && self.inbox.confirming() {
            return true;
        }
        self.confirm_delete.is_some() || self.closing.is_some()
    }

    /// The page under the menu may be different from the active page.
    pub(crate) fn request_delete(&mut self) {
        if self.confirm_delete.is_some() {
            return;
        }
        let target = match &self.panel {
            Panel::Page(form) => Some(DeleteTarget::Page(form.page_id.clone())),
            Panel::PageMenu(id) => Some(DeleteTarget::Page(id.clone())),
            Panel::Machine(form) => form.id.clone().map(DeleteTarget::Machine),
            _ => None,
        };
        self.confirm_delete = target.filter(|target| target.valid(self));
    }

    pub(crate) fn confirm_removal(&mut self) {
        if let Some(request) = self.closing.take() {
            if request.valid(self) {
                self.close_terminal(request.id);
            } else {
                self.focus_requested = true;
            }
            return;
        }
        #[cfg(unix)]
        if self.inbox_open() {
            self.inbox.finish_remove();
            return;
        }
        let Some(target) = self.confirm_delete.take() else {
            return;
        };
        if !target.valid(self) {
            return;
        }
        match target {
            DeleteTarget::Page(id) => {
                self.dismiss_panel();
                self.remove_page(&id);
            }
            DeleteTarget::Machine(id) => self.delete_machine(&id),
            DeleteTarget::KillHost(id) => {
                #[cfg(unix)]
                self.kill_host_tasks(&id);
                #[cfg(not(unix))]
                let _ = id;
            }
        }
    }

    /// Escape backs out of a nested menu or remove confirmation before closing its drawer.
    pub fn back(&mut self) {
        if self.closing.take().is_some() {
            self.focus_requested = true;
            return;
        }
        if self.confirm_delete.take().is_some() {
            if matches!(self.panel, Panel::PageMenu(_)) {
                self.close_panel();
            }
            return;
        }
        #[cfg(unix)]
        if self.inbox_open() {
            if self.inbox.actions.take().is_some() {
                self.inbox.clear_confirmations();
                return;
            }
            if self.inbox.confirm_remove.take().is_some()
                || self.inbox.confirm_clear.take().is_some()
            {
                return;
            }
            if self.inbox.filter == crate::inbox::Filter::Servers {
                self.inbox.select(self.inbox.previous);
                return;
            }
            if self.inbox.search_open {
                self.inbox.search_open = false;
                self.inbox.clear_search();
                return;
            }
            if self.inbox.fetch_open {
                self.inbox.fetch_open = false;
                self.inbox.fetch_error = None;
                return;
            }
            self.close_drawer();
            return;
        }
        if self.tools_open {
            if self.net_ui.forward_form_open {
                self.net_ui.forward_form_open = false;
                self.net_ui.forward_error = None;
                return;
            }
            self.close_drawer();
            return;
        }
        if !matches!(self.panel, Panel::None) {
            if let Panel::Settings(form) = &mut self.panel
                && form.recording_shortcut.is_some()
            {
                form.recording_shortcut = None;
                form.shortcut_error = None;
                return;
            }
            self.dismiss_panel();
            return;
        }
        if self.scratchpad_dock_captures_input() {
            if self.scratchpad.zoom_target.is_some() {
                self.scratchpad.close_zoom();
                return;
            }
            self.scratchpad.dock.editor_focused = false;
            self.focus_requested = true;
            return;
        }
        if self.scratchpad_open() {
            if self.scratchpad.zoom_target.is_some() {
                self.scratchpad.close_zoom();
                return;
            }
            self.close_scratchpad();
            return;
        }
        self.dismiss_panel();
    }

    pub fn open_switcher(&mut self) {
        self.begin_panel();
        self.panel = Panel::Switcher {
            mode: SwitchMode::Pages,
            query: Box::new(edit("")),
            selected_for: "__overview_init__".into(),
            selected: 0,
        };
    }

    pub fn open_connection_picker(&mut self) {
        self.begin_panel();
        self.panel = Panel::Switcher {
            mode: SwitchMode::Connect,
            query: Box::new(edit("")),
            selected_for: String::new(),
            selected: 0,
        };
    }

    pub fn select_drawer_tab(&mut self, tab: DrawerTab) {
        if !self.tools_open {
            self.begin_panel();
            self.panel = Panel::None;
            self.focus_form = false;
            self.tools_open = true;
        } else {
            #[cfg(unix)]
            {
                self.inbox.actions = None;
                self.inbox.clear_confirmations();
            }
        }
        self.drawer_tab = tab;
        self.save();
    }

    pub fn close_drawer(&mut self) {
        if !self.tools_open {
            return;
        }
        self.tools_open = false;
        self.tools_machine = None;
        #[cfg(unix)]
        {
            self.inbox.actions = None;
            self.inbox.clear_confirmations();
        }
        self.focus_requested = true;
        self.save();
    }

    pub fn machine_tools(&mut self, id: &str) {
        self.begin_panel();
        self.panel = Panel::None;
        self.focus_form = false;
        self.tools_open = true;
        self.drawer_tab = DrawerTab::Connections;
        self.tools_machine = Some(id.to_owned());
    }

    pub fn toggle_tools(&mut self) {
        if self.tools_open {
            self.close_drawer();
        } else {
            self.begin_panel();
            self.focus_form = false;
            self.panel = Panel::None;
            if self.notify_center.unread_count() > 0 {
                self.drawer_tab = DrawerTab::Notifications;
            } else {
                #[cfg(unix)]
                {
                    self.drawer_tab = if self.inbox.unread() + self.inbox.pending() > 0 {
                        DrawerTab::Inbox
                    } else {
                        DrawerTab::Connections
                    };
                }
                #[cfg(not(unix))]
                {
                    self.drawer_tab = DrawerTab::Connections;
                }
            }
            self.tools_open = true;
            self.save();
        }
    }

    pub fn dismiss_panel(&mut self) {
        self.server_other_tab = None;
        if let Some(parent) = self.settings_parent.take() {
            self.panel = Panel::Settings(parent);
            self.focus_form = false;
            self.confirm_delete = None;
        } else if matches!(&self.panel, Panel::Settings(form) if form.return_to_inbox) {
            self.panel = Panel::None;
            self.focus_form = false;
            #[cfg(unix)]
            {
                self.tools_open = true;
                self.drawer_tab = DrawerTab::Inbox;
            }
        } else {
            self.close_panel();
        }
    }

    pub(crate) fn begin_panel(&mut self) {
        self.closing = None;
        #[cfg(unix)]
        {
            self.close_probe = None;
        }
        self.tools_open = false;
        self.tools_machine = None;
        #[cfg(unix)]
        {
            self.inbox.actions = None;
            self.inbox.clear_confirmations();
        }
        self.pending_paste = None;
        self.pending_file_send = None;
        self.close_search();
        self.focus_form = true;
        self.renaming = None;
        self.confirm_delete = None;
        self.cancel_ime();
        self.focus_requested = false;
    }

    pub fn submit_form(&mut self) {
        match self.panel {
            Panel::Settings(_) => {
                self.save_settings();
            }
            Panel::Page(_) => {
                self.save_page_form();
            }
            Panel::Machine(_) => {
                self.save_machine_form();
            }
            Panel::Split(_) => self.apply_split(),
            Panel::RenameTerminal(_) => {
                self.save_terminal_rename();
            }
            Panel::Import(_) => self.import_selected(),
            Panel::None
            | Panel::Switcher { .. }
            | Panel::MachineMenu(_)
            | Panel::PageMenu(_)
            | Panel::CommandMenu { .. }
            | Panel::TerminalMenu(_) => {}
        }
    }
    pub fn open_inbox(&mut self) {
        #[cfg(unix)]
        {
            self.begin_panel();
            self.focus_form = false;
            self.panel = Panel::None;
            self.tools_open = true;
            self.drawer_tab = DrawerTab::Inbox;
            self.inbox.select(crate::inbox::Filter::All);
            self.inbox.search_open = false;
            self.inbox.fetch_open = false;
            self.inbox.fetch_error = None;
            self.inbox.clear_search();
        }
    }

    pub fn open_scratchpad(&mut self) {
        if !self.config.agent_integration {
            return;
        }
        self.sync_agent_pad_core(None);
        let Some(scope) = self
            .focused_id()
            .and_then(|id| self.live_scratchpad_scope(id))
        else {
            return;
        };
        self.begin_panel();
        self.focus_form = false;
        self.panel = Panel::None;
        let selection = self.selected_text().filter(|v| !v.trim().is_empty());
        self.scratchpad.dock.editor_focused = false;
        self.scratchpad.open_for_with_quote(&scope, selection);
        self.focus_requested = true;
    }

    pub fn quote_terminal_selection(&mut self) {
        if !(self.scratchpad_open() || self.scratchpad_dock_visible()) {
            return;
        }
        let Some(id) = self.focused_id() else { return };
        if let Some(text) = self.scratchpad.take_selection_quote(id) {
            let mut quoted = String::new();
            for line in text.lines() {
                quoted.push_str("> ");
                quoted.push_str(line);
                quoted.push('\n');
            }
            self.scratchpad.append_markdown_snippet(id, &quoted);
            self.focus_requested = true;
        }
    }

    pub fn close_scratchpad(&mut self) {
        if let Some(id) = self.focused_id() {
            self.scratchpad.close_for(id);
            self.scratchpad.dock.set_open(id, false);
        }
        self.scratchpad.dock.editor_focused = false;
        self.focus_requested = true;
    }

    pub fn toggle_scratchpad(&mut self) {
        if self.scratchpad_open() {
            self.close_scratchpad();
        } else {
            self.open_scratchpad();
        }
    }

    pub fn accepts_scratchpad_drop(&self, paths: &[std::path::PathBuf]) -> bool {
        if !(self.scratchpad_open() || self.scratchpad_dock_visible()) || paths.is_empty() {
            return false;
        }
        #[cfg(unix)]
        {
            crate::file_drop::acceptable_paths(paths)
        }
        #[cfg(not(unix))]
        {
            paths.len() <= 256
                && paths
                    .iter()
                    .all(|p| p.to_str().is_some_and(|s| !s.chars().any(char::is_control)))
        }
    }

    pub fn drop_scratchpad_files(&mut self, files: Vec<std::path::PathBuf>) {
        self.scratchpad.drop_hover = false;
        if !self.accepts_scratchpad_drop(&files) {
            return;
        }
        let Some(session_id) = self.focused_id() else {
            return;
        };
        #[cfg(unix)]
        {
            let target_host = self.config.active_page().machine_id.clone();
            let remote_machine = self
                .config
                .machine(&target_host)
                .filter(|m| !m.is_local())
                .cloned();
            let remote_target = if let Some(machine) = remote_machine {
                if !machine.remote_daemon {
                    self.warn(tr!("paste.cacheNeedsDaemon"));
                    return;
                }
                match crate::upload::Target::new(&machine, self.hosts.control(&machine.id)) {
                    Ok(target) => Some(target),
                    Err(err) => {
                        self.warn(err);
                        return;
                    }
                }
            } else {
                None
            };
            self.scratchpad
                .stage_dropped_files(session_id, files, remote_target);
        }
        #[cfg(not(unix))]
        {
            self.scratchpad.stage_dropped_files(session_id, files);
        }
    }

    /// Sends this tab's Scratchpad draft (plus validated attachments) to its registered Agent
    /// by pasting cleanly and automatically submitting a standalone Enter after a short delay,
    /// keeping the Scratchpad open for a seamless conversation loop.
    pub fn inject_scratchpad(&mut self) {
        self.deliver_scratchpad(true);
    }

    /// Inserts this tab's Scratchpad draft into its terminal without auto-submitting Enter
    /// and returns focus to the terminal so the user can edit or submit manually.
    pub fn inject_scratchpad_only(&mut self) {
        self.deliver_scratchpad(false);
    }

    #[cfg(all(test, unix))]
    pub(crate) fn has_pending_submits(&self) -> bool {
        self.scratchpad.core.pending_submit_count() > 0
    }

    #[cfg(all(test, unix))]
    pub(crate) fn pending_submit_count(&self) -> usize {
        self.scratchpad.core.pending_submit_count()
    }

    /// Injects the one-time self-setup prompt into the focused terminal (waiting for Enter)
    /// so the running Agent can configure Retty's Skill following its own conventions.
    pub fn inject_agent_setup_prompt(&mut self) {
        let Some(id) = self.focused_id() else {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        };
        let Some(session) = self.session(id) else {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        };
        if !session.alive() {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        }
        if session.has_pending_input() {
            self.warn(tr!("scratchpad.promptBusy"));
            return;
        }
        let prompt =
            crate::scratchpad::agent_onboarding_prompt(self.appearance().language.messages());
        session.paste(&prompt);
        self.scratchpad.close_for(id);
        self.close_panel();
        self.acknowledge(tr!("scratchpad.setupInjected"));
    }

    #[cfg(unix)]
    pub fn open_inbox_file_in_scratchpad(&mut self, id: retty_daemon::TransferId) {
        let Some(scope) = self
            .focused_id()
            .and_then(|id| self.live_scratchpad_scope(id))
        else {
            return;
        };
        let Some((path, name, machine)) = self
            .inbox
            .entries
            .iter()
            .find(|e| e.record.file.id == id && e.phase == crate::inbox::Phase::Received)
            .map(|e| {
                (
                    e.record.path(&self.inbox.root),
                    e.record.file.name.clone(),
                    e.record.machine.clone(),
                )
            })
        else {
            return;
        };
        match self
            .scratchpad
            .open_markdown_file(&scope, &path, &name, &machine)
        {
            Ok(()) => {
                self.inbox.mark_read(id);
                self.open_scratchpad();
            }
            Err(err) => self.warn(err),
        }
    }

    pub fn open_settings(&mut self) {
        let return_to_inbox = self.inbox_open();
        self.begin_panel();
        self.focus_form = !return_to_inbox && self.window_width >= 680.0;
        self.font_pickers = Default::default();
        self.language_picker = Default::default();
        self.font_catalog.load(self.wake.clone());
        let reply_prefs = self
            .config
            .effective_reply_prefs(self.config.appearance.language.messages());
        self.panel = Panel::Settings(Box::new(SettingsForm {
            tab: if return_to_inbox {
                SettingsTab::General
            } else {
                SettingsTab::Appearance
            },
            return_to_inbox,
            appearance: self.config.appearance.clone(),
            fields: [
                edit(self.config.font_size.to_string()),
                edit(self.config.forward_idle_minutes.to_string()),
            ],
            reply_prefs: TextEdit::new(reply_prefs),
            persist: self.config.persist_sessions,
            reduce_motion: self.config.reduce_motion,
            show_tray: self.config.show_tray,
            notify_hud: self.config.notify_hud,
            notify_sound: self.config.notify_sound,
            notify_delay_secs: self.config.notify_delay_secs,
            notify_scope: self.config.notify_scope,
            notify_push: crate::notify::push::PushFormState::from_config(&self.config.notify_push),
            allow_clipboard: self.config.allow_clipboard,
            copy_on_select: self.config.copy_on_select,
            confirm_paste: self.config.confirm_paste,
            auto_receive: self.config.auto_receive,
            auto_check_updates: self.config.auto_check_updates,
            agent_integration: self.config.agent_integration,
            auto_open_scratchpad: self.config.auto_open_scratchpad,
            show_network_badge: self.config.show_network_badge,
            auto_rebuild_missing_remote: self.config.auto_rebuild_missing_remote,
            auto_resume_sessions: self.config.auto_resume_sessions,
            shortcuts: self.config.shortcuts.clone(),
            recording_shortcut: None,
            shortcut_error: None,
            error: None,
        }));
    }

    pub fn shortcut_label(&self, action: crate::shortcuts::ShortcutAction) -> String {
        crate::shortcuts::effective_binding(&self.config.shortcuts, action).display()
    }

    pub fn start_shortcut_record(&mut self, action: crate::shortcuts::ShortcutAction) {
        if let Panel::Settings(form) = &mut self.panel {
            form.recording_shortcut = if form.recording_shortcut == Some(action) {
                None
            } else {
                Some(action)
            };
            form.shortcut_error = None;
        }
    }

    pub fn record_shortcut_event(&mut self, event: &rune::KeyEvent) -> bool {
        let Panel::Settings(form) = &mut self.panel else {
            return false;
        };
        let Some(action) = form.recording_shortcut else {
            return false;
        };
        if matches!(event.key, rune::Key::Modifier { .. }) {
            return true;
        }
        if event.key == rune::Key::Escape {
            form.recording_shortcut = None;
            form.shortcut_error = None;
            return true;
        }
        let messages = form.appearance.language.messages();
        let Some(binding) = crate::shortcuts::KeyBinding::from_event(event) else {
            form.shortcut_error = Some(tr!(@get messages, "shortcuts.needModifier").to_owned());
            return true;
        };
        match binding.validate() {
            Ok(()) => {}
            Err(crate::shortcuts::BindingError::NeedModifier) => {
                form.shortcut_error = Some(tr!(@get messages, "shortcuts.needModifier").to_owned());
                return true;
            }
            Err(crate::shortcuts::BindingError::ReservedForTerminal) => {
                form.shortcut_error =
                    Some(tr!(@get messages, "shortcuts.reservedTerminal").to_owned());
                return true;
            }
        }
        if let Some(conflict) = crate::shortcuts::find_conflict(&form.shortcuts, action, binding) {
            let name = conflict.label(messages);
            form.shortcut_error = Some(tr!(@get messages, "shortcuts.conflict", action = name));
            return true;
        }
        if binding == action.default_binding() {
            form.shortcuts.remove(&action);
        } else {
            form.shortcuts.insert(action, binding);
        }
        form.recording_shortcut = None;
        form.shortcut_error = None;
        true
    }

    pub fn reset_shortcut(&mut self, action: crate::shortcuts::ShortcutAction) {
        if let Panel::Settings(form) = &mut self.panel {
            form.shortcuts.remove(&action);
            if form.recording_shortcut == Some(action) {
                form.recording_shortcut = None;
            }
            form.shortcut_error = None;
        }
    }

    pub fn reset_all_shortcuts(&mut self) {
        if let Panel::Settings(form) = &mut self.panel {
            form.shortcuts.clear();
            form.recording_shortcut = None;
            form.shortcut_error = None;
        }
    }

    pub fn open_update_settings(&mut self) {
        self.open_settings();
        self.focus_form = false;
        if let Panel::Settings(form) = &mut self.panel {
            form.tab = SettingsTab::General;
        }
    }

    pub fn open_agent_settings(&mut self) {
        self.open_settings();
        self.focus_form = false;
        if let Panel::Settings(form) = &mut self.panel {
            form.tab = SettingsTab::Agent;
        }
    }

    pub fn check_for_updates(&mut self) {
        self.updater
            .check_now(true, std::sync::Arc::clone(&self.wake));
    }

    pub fn install_available_update(&mut self) {
        self.updater
            .start_install(std::sync::Arc::clone(&self.wake));
    }

    pub fn open_servers_settings(&mut self) {
        self.open_settings();
        self.focus_form = false;
        if let Panel::Settings(form) = &mut self.panel {
            form.tab = SettingsTab::Servers;
        }
    }

    /// Server management can switch machines while preferences are still
    /// being previewed. Preserve that draft until Done or Cancel.
    pub fn connect_from_settings(&mut self, id: &str) {
        let Panel::Settings(form) = &self.panel else {
            return;
        };
        let dirty = form.is_dirty(&self.config);
        let draft = std::mem::replace(&mut self.panel, Panel::None);
        self.connect_machine(id);
        if dirty {
            self.panel = draft;
            self.focus_requested = false;
        }
    }

    pub fn save_settings(&mut self) -> bool {
        let Panel::Settings(form) = &mut self.panel else {
            return false;
        };
        let Some(size) = form.fields[0]
            .text
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| (8.0..=32.0).contains(v))
        else {
            form.tab = SettingsTab::Appearance;
            form.error =
                Some(tr!(@get form.appearance.language.messages(), "settings.invalidSize").into());
            return false;
        };
        let Some(lease) = form.fields[1]
            .text
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|v| (1..=1440).contains(v))
        else {
            form.tab = SettingsTab::General;
            form.error =
                Some(tr!(@get form.appearance.language.messages(), "settings.invalidIdle").into());
            return false;
        };
        let restart = form.persist != self.config.persist_sessions;
        if self.config.appearance.language != form.appearance.language {
            form.appearance.language.apply();
        }
        self.config.appearance.clone_from(&form.appearance);
        self.config.font_size = size;
        self.config.forward_idle_minutes = lease;
        self.config.persist_sessions = form.persist;
        self.config.reduce_motion = form.reduce_motion;
        self.config.show_tray = form.show_tray;
        self.config.notify_hud = form.notify_hud;
        self.config.notify_sound = form.notify_sound;
        self.config.notify_delay_secs = form.notify_delay_secs;
        let push_cfg = form.notify_push.to_config();
        if push_cfg.enabled
            && let Err(err) = push_cfg.validate_target()
        {
            form.error = Some(err);
            return false;
        }
        self.config.notify_scope = form.notify_scope;
        self.config.notify_push = push_cfg;
        self.config.allow_clipboard = form.allow_clipboard;
        self.config.copy_on_select = form.copy_on_select;
        self.config.confirm_paste = form.confirm_paste;
        self.config.auto_receive = form.auto_receive;
        self.config.auto_check_updates = form.auto_check_updates;
        self.config.agent_integration = form.agent_integration;
        self.config.auto_open_scratchpad = form.auto_open_scratchpad;
        let badge_changed = self.config.show_network_badge != form.show_network_badge;
        self.config.show_network_badge = form.show_network_badge;
        self.config.auto_rebuild_missing_remote = form.auto_rebuild_missing_remote;
        self.config.auto_resume_sessions = form.auto_resume_sessions;
        self.config.shortcuts = form.shortcuts.clone();
        let default_prefs = crate::config::default_reply_prefs(form.appearance.language.messages());
        let trimmed_prefs = form.reply_prefs.text.replace("\r\n", "\n");
        let trimmed_prefs = trimmed_prefs.trim();
        self.config.reply_prefs =
            (trimmed_prefs != default_prefs.trim()).then(|| trimmed_prefs.to_owned());
        self.apply_agent_integration_setting();
        self.forwards
            .set_idle_lease(std::time::Duration::from_secs(lease * 60));
        self.sync_notify_policy();
        self.dismiss_panel();
        if badge_changed {
            self.fit_visible();
        }
        self.save();
        if restart {
            self.acknowledge(tr!("settings.restart"));
        }
        true
    }

    fn begin_server_panel(&mut self) {
        if matches!(self.panel, Panel::Settings(_))
            && let Panel::Settings(form) = std::mem::replace(&mut self.panel, Panel::None)
        {
            self.settings_parent = Some(form);
        }
        self.begin_panel();
    }
    pub fn switch_server_method(&mut self) {
        let current = std::mem::replace(&mut self.panel, Panel::None);
        if let Some(prev) = self.server_other_tab.take() {
            self.focus_form = matches!(prev, Panel::Machine(_));
            self.panel = prev;
        } else if matches!(current, Panel::Machine(_)) {
            self.open_import();
        } else {
            self.open_machine_form(None);
        }
        self.server_other_tab = Some(current);
    }

    pub fn open_import(&mut self) {
        self.begin_server_panel();
        self.focus_form = false;
        let mut form = ImportForm::default();
        form.load(home_dir().join(".ssh"), self.wake.clone());
        self.panel = Panel::Import(Box::new(form));
    }

    pub fn import_selected(&mut self) {
        let Panel::Import(form) = &mut self.panel else {
            return;
        };
        if form.previewed != form.input.text {
            form.parse(&self.config);
            return;
        }
        if form.pending.is_some() {
            return;
        }
        let count = form.rows.iter().filter(|row| row.selected).count();
        if count == 0 {
            form.summary = tr!("import.none").into();
            return;
        }
        for row in form.rows.drain(..).filter(|row| row.selected) {
            let mut machine = row.machine;
            machine.remote_daemon = cfg!(unix) && !form.direct;
            self.config.upsert_machine(machine);
        }
        self.dismiss_panel();
        self.acknowledge(plural!("import.done", count));
        self.save();
    }

    // ---- machines ------------------------------------------------------------------------

    pub fn open_machine_form(&mut self, id: Option<&str>) {
        let machine = id.and_then(|id| self.config.machine(id)).cloned();
        let form = match machine {
            Some(m) => MachineForm {
                id: Some(m.id.clone()),
                fields: [
                    edit(m.display_name(&crate::i18n::APP).to_owned()),
                    edit(m.host.clone().unwrap_or_default()),
                    edit(m.user.clone().unwrap_or_default()),
                    edit(m.port.map(|port| port.to_string()).unwrap_or_default()),
                    edit(
                        m.identity_file
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    ),
                    edit(
                        m.cwd
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    ),
                    edit(m.shell.clone().unwrap_or_default()),
                ],
                routes: if m.is_local() {
                    Vec::new()
                } else {
                    let raw_routes: Vec<Route> = if m.unified_routes && !m.routes.is_empty() {
                        m.routes.clone()
                    } else {
                        let mut list = Vec::with_capacity(1 + m.routes.len());
                        if let Some(host) = m.host.as_ref().filter(|h| !h.is_empty()) {
                            list.push(Route {
                                id: crate::config::PRIMARY_ROUTE_ID.to_owned(),
                                label: String::new(),
                                host: host.clone(),
                                user: None,
                                port: None,
                                identity_file: None,
                                proxy_jump: m.proxy_jump.clone(),
                                relay: m.relay.clone(),
                            });
                        }
                        list.extend(m.routes.iter().cloned());
                        list
                    };
                    raw_routes
                        .into_iter()
                        .map(|route| {
                            let relay = route.relay.as_ref();
                            RouteDraft {
                                id: route.id,
                                is_relay: relay.is_some(),
                                jump_machine_id: relay.and_then(|r| r.jump_machine_id.clone()),
                                label: edit(route.label),
                                host: edit(match &route.user {
                                    Some(user) if route.host.contains(':') => {
                                        format!("{user}@[{}]", route.host)
                                    }
                                    Some(user) => format!("{user}@{}", route.host),
                                    None => route.host,
                                }),
                                port: edit(route.port.map(|p| p.to_string()).unwrap_or_default()),
                                proxy_jump: edit(route.proxy_jump.unwrap_or_default()),
                                relay_server: edit(
                                    relay.map(|r| r.server.clone()).unwrap_or_default(),
                                ),
                                relay_node: edit(relay.map(|r| r.node.clone()).unwrap_or_default()),
                                relay_token: edit(
                                    relay.map(|r| r.token.clone()).unwrap_or_default(),
                                ),
                                identity_file: route.identity_file,
                            }
                        })
                        .collect()
                },
                route_policy: m.route_policy,
                advanced: true,
                remote_daemon: m.remote_daemon,
                share_network: m.share_network,
                network_share_mode: m.network_share_mode,
                error: None,
            },
            None => MachineForm {
                id: None,
                fields: std::array::from_fn(|_| edit("")),
                routes: Vec::new(),
                route_policy: RoutePolicy::Priority,
                advanced: false,
                remote_daemon: cfg!(unix),
                share_network: false,
                network_share_mode: NetworkShareMode::Auto,
                error: None,
            },
        };
        self.begin_server_panel();
        self.panel = Panel::Machine(Box::new(form));
    }

    pub fn add_machine_route(&mut self) {
        if let Panel::Machine(form) = &mut self.panel {
            if form.routes.len() >= 8 {
                return;
            }
            form.routes.push(RouteDraft {
                id: unique_id("route"),
                is_relay: false,
                jump_machine_id: None,
                label: edit(""),
                host: edit(""),
                port: edit(""),
                proxy_jump: edit(""),
                relay_server: edit(""),
                relay_node: edit(""),
                relay_token: edit(""),
                identity_file: None,
            });
            form.advanced = true;
            form.error = None;
        }
    }

    /// Other configured SSH machines eligible to serve as a Jump/Relay Server.
    pub fn jump_candidates(&self, exclude_id: Option<&str>) -> Vec<(String, String)> {
        self.config
            .machines
            .iter()
            .filter(|m| !m.is_local() && Some(m.id.as_str()) != exclude_id)
            .map(|m| (m.id.clone(), m.name.clone()))
            .collect()
    }

    fn resolve_jump_relay(&self, jump_id: &str) -> Option<(String, String, String)> {
        let jump = self.config.machine(jump_id)?;
        let raw_host = jump.host.as_deref()?.trim();
        if raw_host.is_empty() {
            return None;
        }
        let resolved_host =
            crate::latency::resolve_ssh_hostname(raw_host).unwrap_or_else(|| raw_host.to_owned());
        let server = retty_net::relay::normalize_server_addr(&resolved_host)
            .or_else(|| retty_net::relay::normalize_server_addr(raw_host))?;
        let token = jump
            .relay_token
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(retty_net::relay::generate_token);
        Some((jump.name.clone(), server, token))
    }

    pub fn add_machine_relay_route(&mut self) {
        let exclude = match &self.panel {
            Panel::Machine(form) => form.id.clone(),
            _ => return,
        };
        let default_jump = self
            .jump_candidates(exclude.as_deref())
            .into_iter()
            .next()
            .map(|(id, _)| id);
        let jump_info = default_jump
            .as_deref()
            .and_then(|id| self.resolve_jump_relay(id));

        if let Panel::Machine(form) = &mut self.panel {
            if form.routes.len() >= 8 {
                return;
            }
            let seed = if !form.fields[0].text.trim().is_empty() {
                form.fields[0].text.trim()
            } else {
                form.fields[1].text.trim()
            };
            let slug: String = seed
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            let node = slug.trim_matches('-').to_owned();
            let node = if retty_net::relay::valid_node_id(&node) {
                node
            } else {
                "node".to_owned()
            };
            let (jump_machine_id, label, server, token) =
                if let (Some(jid), Some((jname, s, t))) = (default_jump, jump_info) {
                    (Some(jid), jname, s, t)
                } else {
                    let existing_server = form
                        .routes
                        .iter()
                        .find_map(|r| {
                            let s = r.relay_server.text.trim();
                            (r.is_relay && !s.is_empty()).then(|| s.to_owned())
                        })
                        .unwrap_or_default();
                    let existing_token = form
                        .routes
                        .iter()
                        .find_map(|r| {
                            let t = r.relay_token.text.trim();
                            (r.is_relay && !t.is_empty()).then(|| t.to_owned())
                        })
                        .unwrap_or_else(retty_net::relay::generate_token);
                    (
                        None,
                        tr!("route.relay").to_owned(),
                        existing_server,
                        existing_token,
                    )
                };
            form.routes.push(RouteDraft {
                id: unique_id("route"),
                is_relay: true,
                jump_machine_id,
                label: edit(label),
                host: edit(""),
                port: edit(""),
                proxy_jump: edit(""),
                relay_server: edit(server),
                relay_node: edit(node),
                relay_token: edit(token),
                identity_file: None,
            });
            form.advanced = true;
            form.error = None;
        }
    }

    /// Cycles a relay route between configured Jump Servers and Custom Relay mode.
    pub fn cycle_relay_jump_machine(&mut self, index: usize) {
        let (exclude, current) = match &self.panel {
            Panel::Machine(form) => match form.routes.get(index) {
                Some(route) if route.is_relay => (form.id.clone(), route.jump_machine_id.clone()),
                _ => return,
            },
            _ => return,
        };
        let candidates = self.jump_candidates(exclude.as_deref());
        let next_id = match current.as_deref() {
            None => candidates.first().map(|(id, _)| id.clone()),
            Some(cur) => match candidates.iter().position(|(id, _)| id == cur) {
                Some(pos) if pos + 1 < candidates.len() => Some(candidates[pos + 1].0.clone()),
                _ => None,
            },
        };
        let jump_info = next_id
            .as_deref()
            .and_then(|id| self.resolve_jump_relay(id));
        if let Panel::Machine(form) = &mut self.panel
            && let Some(route) = form.routes.get_mut(index)
        {
            if let (Some(jid), Some((jname, server, token))) = (next_id, jump_info) {
                route.jump_machine_id = Some(jid);
                route.label = edit(jname);
                route.relay_server = edit(server);
                route.relay_token = edit(token);
            } else {
                route.jump_machine_id = None;
                if route.label.text.trim().is_empty() {
                    route.label = edit(tr!("route.relay"));
                }
            }
            form.error = None;
        }
    }

    pub fn regenerate_relay_token(&mut self, index: usize) {
        if let Panel::Machine(form) = &mut self.panel
            && let Some(route) = form.routes.get_mut(index)
            && route.is_relay
        {
            route.relay_token = edit(retty_net::relay::generate_token());
            form.error = None;
        }
    }

    pub fn copy_relay_command(&mut self, index: usize, tx: &mut rune::Tx) {
        let Panel::Machine(form) = &mut self.panel else {
            return;
        };
        let Some(route) = form.routes.get(index) else {
            return;
        };
        let server = route.relay_server.text.trim();
        let node = route.relay_node.text.trim();
        let token = route.relay_token.text.trim();
        if !retty_net::relay::valid_server_addr(server)
            || !retty_net::relay::valid_node_id(node)
            || token.is_empty()
        {
            form.error = Some(tr!("machine.relayNeedFields").into());
            return;
        }
        form.error = None;
        let cmd = retty_net::relay::agent_command(server, node, token);
        tx.copy(cmd);
        self.acknowledge(tr!("machine.relayCopied"));
    }

    pub fn remove_machine_route(&mut self, index: usize) {
        if let Panel::Machine(form) = &mut self.panel
            && index < form.routes.len()
            && (form.id.is_none() || form.routes.len() > 1)
        {
            form.routes.remove(index);
            form.error = None;
        }
    }

    pub fn move_machine_route(&mut self, index: usize, delta: isize) {
        if let Panel::Machine(form) = &mut self.panel {
            let target = index as isize + delta;
            if target >= 0 && (target as usize) < form.routes.len() {
                form.routes.swap(index, target as usize);
            }
        }
    }

    pub fn set_machine_route_policy(&mut self, policy: RoutePolicy) {
        if let Panel::Machine(form) = &mut self.panel {
            form.route_policy = policy;
        }
    }

    pub fn toggle_machine_route_policy(&mut self, host: &str) {
        if let Some(machine) = self.config.machines.iter_mut().find(|m| m.id == host) {
            machine.route_policy = match machine.route_policy {
                RoutePolicy::Priority => RoutePolicy::Fastest,
                RoutePolicy::Fastest => RoutePolicy::Priority,
            };
            self.save();
        }
    }

    pub fn toggle_form_share(&mut self) {
        if let Panel::Machine(form) = &mut self.panel {
            form.share_network = !form.share_network;
        }
    }

    pub fn set_form_network_mode(&mut self, mode: NetworkShareMode) {
        if let Panel::Machine(form) = &mut self.panel {
            form.network_share_mode = mode;
        }
    }

    pub fn set_machine_network_mode(&mut self, id: &str, mode: NetworkShareMode) {
        let Some(machine) = self.config.machines.iter_mut().find(|m| m.id == id) else {
            return;
        };
        if machine.network_share_mode == mode {
            return;
        }
        machine.network_share_mode = mode;
        self.on_network_setting_changed(id);
        self.save();
    }

    /// Validates and saves the machine form. Returns whether it was saved.
    pub fn save_machine_form(&mut self) -> bool {
        let Panel::Machine(form) = &mut self.panel else {
            return false;
        };
        let value = |i: usize| form.fields[i].text.trim().to_owned();
        let existing = form
            .id
            .as_deref()
            .and_then(|id| self.config.machine(id))
            .cloned();
        let is_local = existing.as_ref().is_some_and(Machine::is_local);
        let is_new_remote = !is_local && form.id.is_none();
        let raw_quick_host = value(1);
        if is_new_remote && raw_quick_host.is_empty() && form.routes.is_empty() {
            form.error = Some(tr!("form.hostRequired").into());
            return false;
        }
        let address = if is_new_remote && !raw_quick_host.is_empty() {
            let Some(address) = crate::import::parse_address(&raw_quick_host) else {
                form.error = Some(tr!("machine.badCommand").into());
                return false;
            };
            Some(address)
        } else {
            None
        };
        let quick_host = address
            .as_ref()
            .and_then(|m| m.host.clone())
            .unwrap_or_else(|| raw_quick_host.clone());
        if !is_local && !value(2).is_empty() && !valid_user(&value(2)) {
            form.error = Some(tr!("form.separate").into());
            return false;
        }
        if is_new_remote && !raw_quick_host.is_empty() && !valid_host(&quick_host) {
            form.error = Some(tr!("form.separate").into());
            return false;
        }
        if is_local && value(0).is_empty() {
            form.error = Some(tr!("form.nameRequired").into());
            return false;
        }
        let port = match value(3) {
            text if text.is_empty() => None,
            text => match text.parse::<u16>() {
                Ok(port) if port > 0 => Some(port),
                _ => {
                    form.error = Some(tr!("form.portRange").into());
                    return false;
                }
            },
        };
        if let Some(parsed) = &address
            && (parsed
                .user
                .as_ref()
                .is_some_and(|u| !value(2).is_empty() && *u != value(2))
                || (port.is_some() && parsed.port.is_some() && parsed.port != port))
        {
            form.error = Some(tr!("machine.conflict").into());
            form.advanced = true;
            return false;
        }
        let optional = |text: String| (!text.is_empty()).then_some(text);
        let mut parsed_routes = Vec::new();
        if !is_local {
            if is_new_remote && !raw_quick_host.is_empty() {
                parsed_routes.push(Route {
                    id: crate::config::PRIMARY_ROUTE_ID.to_owned(),
                    label: String::new(),
                    host: quick_host.clone(),
                    user: address.as_ref().and_then(|m| m.user.clone()),
                    port: address.as_ref().and_then(|m| m.port),
                    identity_file: None,
                    proxy_jump: None,
                    relay: None,
                });
            }
            for draft in &form.routes {
                let raw_label = draft.label.text.trim();
                if draft.is_relay {
                    let raw_server = draft.relay_server.text.trim();
                    let raw_node = draft.relay_node.text.trim();
                    let raw_token = draft.relay_token.text.trim();
                    if raw_server.is_empty() && raw_node.is_empty() && raw_token.is_empty() {
                        continue;
                    }
                    let Some(normalized_server) =
                        retty_net::relay::normalize_server_addr(raw_server)
                            .filter(|s| retty_net::relay::valid_server_addr(s))
                    else {
                        form.error = Some(tr!("machine.relayBadServer", server = raw_server));
                        form.advanced = true;
                        return false;
                    };
                    if !retty_net::relay::valid_node_id(raw_node) {
                        form.error = Some(tr!("machine.relayBadNode", node = raw_node));
                        form.advanced = true;
                        return false;
                    }
                    if raw_token.is_empty() {
                        form.error = Some(tr!("machine.relayTokenRequired").into());
                        form.advanced = true;
                        return false;
                    }
                    parsed_routes.push(Route {
                        id: draft.id.clone(),
                        label: raw_label.to_owned(),
                        host: String::new(),
                        user: None,
                        port: None,
                        identity_file: draft.identity_file.clone(),
                        proxy_jump: None,
                        relay: Some(crate::config::RelayRoute {
                            jump_machine_id: draft.jump_machine_id.clone(),
                            server: normalized_server,
                            node: raw_node.to_owned(),
                            token: raw_token.to_owned(),
                        }),
                    });
                    continue;
                }
                let raw_host = draft.host.text.trim();
                let raw_port = draft.port.text.trim();
                let raw_jump = draft.proxy_jump.text.trim();
                if raw_host.is_empty()
                    && raw_label.is_empty()
                    && raw_port.is_empty()
                    && raw_jump.is_empty()
                {
                    continue;
                }
                if let Some((server, node, token)) = retty_net::relay::parse_relay_uri(raw_host) {
                    parsed_routes.push(Route {
                        id: draft.id.clone(),
                        label: if raw_label.is_empty() {
                            tr!("route.relay").into()
                        } else {
                            raw_label.to_owned()
                        },
                        host: String::new(),
                        user: None,
                        port: None,
                        identity_file: draft.identity_file.clone(),
                        proxy_jump: None,
                        relay: Some(crate::config::RelayRoute {
                            jump_machine_id: None,
                            server,
                            node,
                            token,
                        }),
                    });
                    continue;
                }
                let Some(parsed) = crate::import::parse_address(raw_host) else {
                    form.error = Some(tr!("machine.routeBadHost", host = raw_host));
                    form.advanced = true;
                    return false;
                };
                let Some(route_host) = parsed.host.filter(|h| valid_host(h)) else {
                    form.error = Some(tr!("machine.routeBadHost", host = raw_host));
                    form.advanced = true;
                    return false;
                };
                let explicit_port = match raw_port {
                    "" => None,
                    text => match text.parse::<u16>() {
                        Ok(p) if p > 0 => Some(p),
                        _ => {
                            form.error = Some(tr!("machine.routeBadPort").into());
                            form.advanced = true;
                            return false;
                        }
                    },
                };
                if explicit_port.is_some() && parsed.port.is_some() && explicit_port != parsed.port
                {
                    form.error = Some(tr!("machine.conflict").into());
                    form.advanced = true;
                    return false;
                }
                let proxy_jump = if raw_jump.is_empty() {
                    None
                } else if valid_proxy_jump(raw_jump) {
                    Some(raw_jump.to_owned())
                } else {
                    form.error = Some(tr!("machine.routeBadJump", jump = raw_jump));
                    form.advanced = true;
                    return false;
                };
                parsed_routes.push(Route {
                    id: draft.id.clone(),
                    label: raw_label.to_owned(),
                    host: route_host,
                    user: parsed.user,
                    port: explicit_port.or(parsed.port),
                    identity_file: draft.identity_file.clone(),
                    proxy_jump,
                    relay: None,
                });
            }
            if parsed_routes.is_empty() {
                form.error = Some(tr!("machine.routeRequired").into());
                form.advanced = true;
                return false;
            }
        }
        let primary_host = parsed_routes
            .iter()
            .find_map(|r| (!r.host.trim().is_empty()).then(|| r.host.clone()))
            .or_else(|| {
                parsed_routes
                    .iter()
                    .find_map(|r| r.relay.as_ref().map(|rel| rel.node.clone()))
            })
            .unwrap_or_else(|| quick_host.clone());
        let name = match value(0) {
            name if name.is_empty() => primary_host.clone(),
            name => name,
        };
        let mut machine = existing.unwrap_or_else(|| Machine::ssh(&name, &primary_host));
        if machine.display_name(&crate::i18n::APP) != name {
            machine.name = name;
            if is_local {
                machine.default_name = Some(false);
            }
        }
        if !is_local {
            let first = parsed_routes.first();
            machine.host = Some(primary_host);
            machine.user =
                optional(value(2)).or_else(|| address.as_ref().and_then(|m| m.user.clone()));
            machine.port = port.or_else(|| address.as_ref().and_then(|m| m.port));
            machine.identity_file = optional(value(4))
                .map(PathBuf::from)
                .map(|p| expand_home(&p));
            machine.proxy_jump = first.and_then(|r| r.proxy_jump.clone());
            machine.relay = first.and_then(|r| r.relay.clone());
            machine.routes = parsed_routes;
            machine.unified_routes = true;
            machine.route_policy = form.route_policy;
            machine.remote_daemon = form.remote_daemon;
            machine.share_network = form.share_network;
            machine.network_share_mode = form.network_share_mode;
        }
        machine.cwd = optional(value(5)).map(PathBuf::from);
        if is_local {
            machine.shell = optional(value(6)).map(|s| {
                expand_home(std::path::Path::new(&s))
                    .to_string_lossy()
                    .into_owned()
            });
            machine.cwd = machine.cwd.map(|p| expand_home(&p));
        }
        let id = machine.id.clone();
        let changed_endpoint = self.config.machine(&id).is_some_and(|old| {
            !is_local
                && (old.remote_daemon != machine.remote_daemon
                    || (!machine.remote_daemon && old.control_path() != machine.control_path()))
        });
        let retry: Vec<_> = self
            .sessions
            .iter()
            .filter(|session| {
                self.config
                    .page(&session.page_id)
                    .is_some_and(|p| p.machine_id == id)
            })
            .map(|session| session.id)
            .collect();
        if changed_endpoint
            && self.sessions.iter().any(|s| {
                retry.contains(&s.id)
                    && (s.alive()
                        || s.daemon_id().is_some()
                        || matches!(s.status(), crate::terminal::SessionStatus::Connecting(_)))
            })
        {
            form.error = Some(tr!("form.inUse").into());
            return false;
        }
        if is_local && machine.cwd.as_ref().is_some_and(|p| !p.is_dir()) {
            form.error = Some(tr!("form.defaultDirectory").into());
            return false;
        }
        if is_local
            && machine
                .shell
                .as_ref()
                .is_some_and(|s| !executable(std::path::Path::new(s)))
        {
            form.error = Some(tr!("form.executable").into());
            return false;
        }
        #[cfg(unix)]
        if self
            .config
            .machine(&id)
            .is_some_and(|m| m.share_network != machine.share_network)
        {
            self.retry_share(&id);
            if machine.remote_daemon {
                self.hosts.share(&machine, self.wake.clone());
            }
        }
        let jump_provisions: Vec<(String, crate::config::RelayRoute)> = machine
            .routes
            .iter()
            .filter_map(|route| {
                let relay = route.relay.as_ref()?;
                let jump_id = relay.jump_machine_id.clone()?;
                Some((jump_id, relay.clone()))
            })
            .collect();
        for (jump_id, relay) in &jump_provisions {
            if let Some(jump) = self.config.machines.iter_mut().find(|m| m.id == *jump_id)
                && jump.relay_token.is_none()
            {
                jump.relay_token = Some(relay.token.clone());
            }
        }
        self.config.upsert_machine(machine);
        if changed_endpoint {
            #[cfg(unix)]
            self.disconnect_host(&id);
            for tab in retry {
                self.close_terminal(tab);
            }
            if self.config.active_page().machine_id == id {
                self.ensure_terminal();
            }
        }
        self.dismiss_panel();
        self.save();
        #[cfg(unix)]
        if !cfg!(test) || std::env::var_os("RETTY_TEST_SSH_CONFIG").is_some() {
            for (jump_id, relay) in jump_provisions {
                self.provision_jump_relay(&id, &jump_id, &relay);
            }
        }
        true
    }

    /// Removes a remote machine, its pages and their terminals.
    pub fn delete_machine(&mut self, id: &str) {
        if self.config.machine(id).is_none_or(Machine::is_local) {
            return;
        }
        let pages: Vec<String> = self
            .config
            .pages_of(id)
            .map(|page| page.id.clone())
            .collect();
        for page in &pages {
            for terminal in self.page_sessions(page) {
                self.close_terminal(terminal);
            }
            self.pages.remove(page);
        }
        #[cfg(unix)]
        self.disconnect_host(id);
        self.net_ui.invalidate_host(id);
        self.config.remove_machine(id);
        self.forwards.close_machine(id);
        let parent = self.settings_parent.take();
        self.dismiss_panel();
        let active = self.active_page_id();
        self.select_page(&active);
        if let Some(form) = parent {
            self.panel = Panel::Settings(form);
            self.focus_requested = false;
        }
    }

    /// Turns network sharing on or off for a machine. Applies to terminals opened afterwards.
    pub fn toggle_share(&mut self, machine_id: &str) {
        let Some(mut machine) = self.config.machine(machine_id).cloned() else {
            return;
        };
        if machine.is_local() {
            return;
        }
        machine.share_network = !machine.share_network;
        #[cfg(unix)]
        {
            self.retry_share(machine_id);
            if machine.remote_daemon {
                self.hosts.share(&machine, self.wake.clone());
            }
        }
        // The switch reflects intent. Only the acknowledged channel earns a badge.
        self.config.upsert_machine(machine);
        self.on_network_setting_changed(machine_id);
        self.save();
    }

    // ---- pages ---------------------------------------------------------------------------

    pub fn open_page_settings(&mut self, page_id: &str) {
        let Some(page) = self.config.page(page_id).cloned() else {
            return;
        };
        let env: Vec<String> = page.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        self.begin_panel();
        self.panel = Panel::Page(Box::new(PageForm {
            page_id: page.id.clone(),
            fields: [
                edit(page.display_name(&crate::i18n::APP).to_owned()),
                edit(page.cwd.display().to_string()),
                edit(env.join("\n")),
                edit(page.init.join("\n")),
            ],
            error: None,
        }));
    }

    pub fn save_page_form(&mut self) -> bool {
        let Panel::Page(form) = &mut self.panel else {
            return false;
        };
        let env = match parse_env(&form.fields[2].text) {
            Ok(env) => env,
            Err(error) => {
                form.error = Some(error);
                return false;
            }
        };
        let name = form.fields[0].text.trim().to_owned();
        if name.is_empty() {
            form.error = Some(tr!("form.nameRequired").into());
            return false;
        }
        let cwd = form.fields[1].text.trim().to_owned();
        let machine = self
            .config
            .page(&form.page_id)
            .and_then(|p| self.config.machine(&p.machine_id))
            .unwrap();
        let cwd = if cwd.is_empty() {
            machine.default_cwd()
        } else if machine.is_local() {
            let path = expand_home(std::path::Path::new(&cwd));
            if !path.is_dir() {
                form.error = Some(tr!("form.directory").into());
                return false;
            }
            path
        } else {
            PathBuf::from(cwd)
        };
        let init: Vec<String> = form.fields[3]
            .text
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
        let page_id = form.page_id.clone();
        if let Some(page) = self.config.pages.iter_mut().find(|page| page.id == page_id) {
            page.set_name(name);
            page.cwd = cwd;
            page.env = env;
            page.init = init;
        }
        self.panel = Panel::None;
        self.focus_requested = true;
        self.save();
        true
    }

    pub fn move_page(&mut self, page_id: &str, delta: isize) {
        if self.config.move_page(page_id, delta) {
            self.save();
        }
    }

    pub fn start_rename(&mut self, page_id: &str, tx: &mut Tx) {
        let Some(page) = self.config.page(page_id) else {
            return;
        };
        let name = page.display_name(&crate::i18n::APP);
        let mut field = TextEdit::new(name.to_owned());
        field.anchor = 0;
        field.focus = name.len();
        self.focus_requested = false;
        self.renaming = Some((page_id.to_owned(), field));
        tx.focus(RENAME_FIELD, false);
    }

    pub fn rename_field(&mut self) -> &mut TextEdit {
        match &mut self.renaming {
            Some((_, field)) => field,
            None => &mut self.scratch,
        }
    }

    pub fn commit_rename(&mut self) {
        if let Some((page_id, field)) = self.renaming.take()
            && self.config.rename_page(&page_id, &field.text)
        {
            self.save();
        }
        self.focus_requested = true;
    }

    pub fn cancel_rename(&mut self) {
        self.renaming = None;
        self.focus_requested = true;
    }

    // ---- terminals -----------------------------------------------------------------------

    /// Starts a fresh terminal in place of an exited or lost one (same page, tab and side).
    pub fn restart_terminal(&mut self, id: usize) {
        #[cfg(unix)]
        {
            self.cancel_recovery(id);
            self.reset_terminal_paste(id);
        }
        let Some(old) = self.session(id) else { return };
        #[cfg(unix)]
        if old.hosted_remote
            && !matches!(
                old.status(),
                crate::terminal::SessionStatus::Exited(_) | crate::terminal::SessionStatus::Missing
            )
        {
            self.connect_remote(id);
            return;
        }
        let page_id = old.page_id.clone();
        let cwd = old.current_cwd().unwrap_or_else(|| old.cwd.clone());
        let size = old.size();
        let new_id =
            match self.spawn_terminal(&page_id, size, crate::app::StartDirectory::Path(cwd)) {
                Ok(new_id) => new_id,
                Err(error) => {
                    self.warn(error);
                    return;
                }
            };
        if let Some(view) = self.pages.get_mut(&page_id) {
            for tab in &mut view.tabs {
                if *tab == id {
                    *tab = new_id;
                }
            }
            if view.active == Some(id) {
                view.active = Some(new_id);
            }
            for group in &mut view.groups {
                if let Some(slot) = group.members.iter_mut().find(|member| **member == id) {
                    *slot = new_id;
                    if group.focus == id {
                        group.focus = new_id;
                    }
                }
            }
            if let Some(meta) = view.tab_meta.remove(&id) {
                view.tab_meta.insert(new_id, meta);
            }
        }
        if let Some(resume) = self.pending_resumes.remove(&id) {
            self.pending_resumes.insert(new_id, resume);
        }
        self.selections.remove(&id);
        self.bells_seen.remove(&id);
        #[cfg(unix)]
        self.signals_seen.remove(&id);
        self.notify_session_removed(id);
        if let Some(position) = self.sessions.iter().position(|session| session.id == id) {
            let mut old = self.sessions.remove(position);
            old.terminate();
        }
        self.focus_requested = true;
        self.save();
    }

    pub fn tab_has_bell(&self, id: usize) -> bool {
        let Some(session) = self.session(id) else {
            return false;
        };
        session.bell_count() > self.bells_seen.get(&id).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    fn state() -> AppState {
        let mut config = AppConfig {
            persist_sessions: false,
            ..AppConfig::default()
        };
        #[cfg(unix)]
        {
            config.machines[0].shell = Some("/bin/sh".into());
        }
        #[cfg(windows)]
        {
            config.machines[0].shell =
                Some(std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()));
        }
        config.pages[0].cwd = std::env::temp_dir();
        AppState::with_config(config)
    }

    #[test]
    fn env_lines_parse_and_reject_bad_names() {
        let env = parse_env("A=1\n# comment\nexport B = two words\n\n").unwrap();
        assert_eq!(env.get("A").map(String::as_str), Some("1"));
        assert_eq!(env.get("B").map(String::as_str), Some("two words"));
        assert!(parse_env("1A=x").is_err());
        assert!(parse_env("novalue").is_err());
    }

    #[test]
    fn saving_a_machine_does_not_create_a_page_or_connect() {
        let mut state = state();
        state.open_machine_form(None);
        assert!(!state.save_machine_form(), "host is required");
        state.form_field(1).text = "gpu.example".into();
        state.form_field(3).text = "abc".into();
        assert!(!state.save_machine_form(), "port must be a number");
        state.form_field(3).text = "2222".into();
        state.form_field(2).text = "me".into();
        state.toggle_form_share();
        assert!(state.save_machine_form());
        let machine = state
            .config
            .machines
            .iter()
            .find(|m| !m.is_local())
            .unwrap()
            .clone();
        assert_eq!(machine.name, "gpu.example");
        assert_eq!(machine.destination().as_deref(), Some("me@gpu.example"));
        assert_eq!(machine.port, Some(2222));
        assert!(machine.share_network);
        assert_eq!(state.config.active_page().machine_id, "local");
        assert_eq!(state.config.pages_of(&machine.id).count(), 0);
        assert!(state.sessions.is_empty());
        state.delete_machine(&machine.id);
        assert!(state.config.machine(&machine.id).is_none());
        assert!(state.config.active_page().machine_id == "local");
    }

    #[test]
    fn server_action_does_not_commit_or_discard_a_settings_draft() {
        let mut state = state();
        state.open_servers_settings();
        let original = state.config.font_size;
        state.form_field(0).text = "26".into();
        state.connect_from_settings("local");
        assert_eq!(state.form_field(0).text, "26");
        assert_eq!(state.config.font_size, original);
        state.dismiss_panel();
        assert_eq!(state.config.font_size, original);
        assert!(state.focused_session().unwrap().alive());
    }

    #[test]
    fn page_form_saves_root_env_and_init() {
        let mut state = state();
        let page = state.active_page_id();
        state.open_page_settings(&page);
        state.form_field(0).text = "Build".into();
        state.form_field(2).text = "BAD NAME=1".into();
        assert!(!state.save_page_form());
        state.form_field(2).text = "RETTY_TEST_VAR=hello".into();
        state.form_field(3).text = "echo INIT_$((1+1))\n".into();
        assert!(state.save_page_form());
        let page = state.config.page(&page).unwrap();
        assert_eq!(page.name, "Build");
        assert_eq!(
            page.env.get("RETTY_TEST_VAR").map(String::as_str),
            Some("hello")
        );
        assert_eq!(page.init, vec!["echo INIT_$((1+1))".to_owned()]);
    }
    #[test]
    fn delete_confirmation_cannot_follow_a_different_form() {
        let mut state = state();
        let original = state.config.pages[0].id.clone();
        let local = state.config.active_page().machine_id.clone();
        state.new_page(&local);
        let deleted = state.active_page_id();
        state.open_page_settings(&deleted);
        state.request_delete();
        state.request_delete();
        let captured = state.confirm_delete.clone();
        assert_eq!(captured, Some(DeleteTarget::Page(deleted.clone())));

        // Simulate a stale callback after another form has replaced the opener.
        state.open_page_settings(&original);
        state.confirm_delete = captured;
        state.confirm_removal();
        assert!(state.config.page(&deleted).is_some());
        assert!(state.config.page(&original).is_some());
        assert!(state.confirm_delete.is_none());
        assert!(matches!(&state.panel, Panel::Page(form) if form.page_id == original));

        let machine = crate::config::Machine::ssh("Build", "build.invalid");
        let machine_id = machine.id.clone();
        state.config.upsert_machine(machine);
        state.open_machine_form(Some(&machine_id));
        state.request_delete();
        assert_eq!(
            state.confirm_delete,
            Some(DeleteTarget::Machine(machine_id.clone()))
        );
        state.confirm_removal();
        assert!(state.config.machine(&machine_id).is_none());
        state.confirm_removal();
    }

    #[test]
    fn close_confirmation_rechecks_focus_and_input_and_runs_only_once() {
        let mut state = state();
        state.add_terminal();
        let first = state.focused_id().unwrap();
        state.add_terminal();
        let second = state.focused_id().unwrap();
        state.activate_terminal(first);

        state.closing = CloseRequest::new(&state, first);
        state.activate_terminal(second);
        state.confirm_removal();
        assert!(state.session(first).is_some());
        assert!(state.session(second).is_some());
        assert!(state.closing.is_none());

        state.activate_terminal(first);
        state.closing = CloseRequest::new(&state, first);
        state.session(first).unwrap().send("true\r");
        state.confirm_removal();
        assert!(
            state.session(first).is_some(),
            "new input invalidates the close"
        );

        state.closing = CloseRequest::new(&state, first);
        state.confirm_removal();
        assert!(state.session(first).is_none());
        assert!(state.session(second).is_some());
        state.confirm_removal();
        assert!(
            state.session(second).is_some(),
            "a consumed confirmation is inert"
        );
    }
}

#[cfg(test)]
mod connection_tests {
    use super::*;
    #[test]
    fn quick_connect_limits_input_to_an_ssh_destination() {
        let mut state = AppState::with_config(Default::default());
        state.open_machine_form(None);
        for value in [
            "ssh user@host uptime",
            "ssh -o ProxyCommand test",
            "user@host:0",
            "host; echo test",
            "-N",
        ] {
            state.form_field(1).text = value.into();
            assert!(!state.save_machine_form(), "{value}");
        }
        assert_eq!(state.config.machines.len(), 1);
        state.form_field(1).text = "ssh -p 2222 ops@build.example".into();
        state.form_field(3).text = "2022".into();
        assert!(!state.save_machine_form());
        assert!(matches!(state.panel,Panel::Machine(ref f) if f.advanced));
        assert!(state.sessions.is_empty());
    }
}
