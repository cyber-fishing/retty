//! Terminal and page lifecycles, including split placement and focus.
use super::*;

impl AppState {
    /// Opening a split inherits the active shell directory. Normal tabs
    /// start in the configured page root and restarts retain their own path.
    pub(crate) fn spawn_terminal(
        &mut self,
        page_id: &str,
        size: (u16, u16),
        directory: StartDirectory,
    ) -> Result<usize, String> {
        self.spawn_terminal_with_options(page_id, size, directory, true)
    }

    /// Duplication starts only a fresh shell. Page initialization belongs to an
    /// ordinary new terminal, not to a copy of an existing interactive session.
    fn spawn_terminal_without_init(
        &mut self,
        page_id: &str,
        size: (u16, u16),
        directory: StartDirectory,
    ) -> Result<usize, String> {
        self.spawn_terminal_with_options(page_id, size, directory, false)
    }

    fn spawn_terminal_with_options(
        &mut self,
        page_id: &str,
        size: (u16, u16),
        directory: StartDirectory,
        initialize: bool,
    ) -> Result<usize, String> {
        self.spawn_terminal_with_env(page_id, size, directory, initialize, &[])
    }

    pub(crate) fn spawn_terminal_with_env(
        &mut self,
        page_id: &str,
        size: (u16, u16),
        directory: StartDirectory,
        initialize: bool,
        extra_env: &[(String, String)],
    ) -> Result<usize, String> {
        let page = self
            .config
            .page(page_id)
            .ok_or_else(|| tr!("workspace.missing").to_owned())?
            .clone();
        let machine = self
            .config
            .machine(&page.machine_id)
            .ok_or_else(|| tr!("machine.missing").to_owned())?
            .clone();
        let target = machine.target();
        let parent = matches!(directory, StartDirectory::Current)
            .then(|| self.focused_session())
            .flatten()
            .filter(|s| s.alive() && s.page_id == page_id);
        let cwd = match directory {
            StartDirectory::Path(path) => path,
            _ => parent
                .and_then(TerminalSession::current_cwd)
                .unwrap_or_else(|| page.cwd.clone()),
        };
        // A stale local OSC 7 path must not make duplication fail. Use the same
        // page fallback as a new terminal, then let the normal checked_cwd guard
        // reject a configuration whose fallback is unavailable too.
        let cwd = if !initialize && machine.is_local() && !cwd.is_dir() {
            let fallback = page.cwd.clone();
            if fallback.is_dir() {
                fallback
            } else {
                machine.default_cwd()
            }
        } else {
            cwd
        };
        let init = if initialize {
            page.init.as_slice()
        } else {
            &[]
        };
        #[cfg(unix)]
        let inherit = parent
            .filter(|s| s.hosted_remote)
            .and_then(TerminalSession::daemon_id);
        let mut env: Vec<(String, String)> = page
            .env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        env.push((
            "RETTY_AGENT_INTEGRATION".into(),
            if self.config.agent_integration {
                "1"
            } else {
                "0"
            }
            .into(),
        ));
        for (key, value) in extra_env {
            if let Some(slot) = env.iter_mut().find(|(k, _)| k == key) {
                slot.1 = value.clone();
            } else {
                env.push((key.clone(), value.clone()));
            }
        }
        let id = self.next_id;
        self.next_id += 1;

        #[cfg(unix)]
        if machine.remote_daemon && !machine.is_local() {
            let mut session =
                TerminalSession::pending(id, page.id, cwd, target.display_name(), None);
            session.resize(size.0, size.1);
            self.sessions.push(session);
            if !extra_env.is_empty() {
                self.pending_thaw_env.insert(id, extra_env.to_vec());
            }
            self.connect_remote_from(id, inherit, initialize);
            return Ok(id);
        }

        #[allow(unused_labels)]
        let mut session = 'spawned: {
            #[cfg(unix)]
            if let Some(link) = self.daemon.clone() {
                target.prepare()?;
                let launch = target.launch(&cwd, &env, init);
                let info = link.create(&launch, size, self.terminal_colors())?;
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
                init,
                Arc::clone(&self.wake),
            )?
        };
        session.resize(size.0, size.1);
        // Never type initialization commands into an SSH password or host-key prompt.
        for command in init
            .iter()
            .filter(|command| machine.is_local() && !command.trim().is_empty())
        {
            session.send(format!("{}\r", command.trim_end()));
        }
        self.sessions.push(session);
        self.record_plain_ssh_terminal_network(id, &machine);
        Ok(id)
    }

    /// Explicit interactive login for a password, host-key prompt, or unsupported host.
    /// Leave the remote session id in its original tab for a later retry.
    pub fn plain_ssh(&mut self) {
        let page = self.config.active_page().clone();
        let Some(mut machine) = self
            .config
            .machine(&page.machine_id)
            .cloned()
            .filter(|m| !m.is_local())
        else {
            return;
        };
        machine.share_network = false;
        let id = self.next_id;
        self.next_id += 1;
        match TerminalSession::spawn(
            id,
            page.id.clone(),
            "~".into(),
            machine.target(),
            &[],
            &[],
            self.wake.clone(),
        ) {
            Ok(session) => {
                self.cancel_ime();
                self.sessions.push(session);
                self.record_plain_ssh_terminal_network(id, &machine);
                let view = self.pages.entry(page.id).or_default();
                view.tabs.push(id);
                view.active = Some(id);
                self.focus_requested = true;
                self.acknowledge(tr!("ssh.loginTab"));
            }
            Err(e) => self.warn(e),
        }
    }

    /// Opens a terminal in the active page and focuses it.
    pub fn add_terminal(&mut self) {
        let page_id = self.active_page_id();
        match self.spawn_terminal(&page_id, self.grid[0], StartDirectory::Page) {
            Ok(id) => {
                let view = self.pages.entry(page_id).or_default();
                view.tabs.push(id);
                view.active = Some(id);
                self.focus_requested = true;
                self.notice = None;
                self.save();
            }
            Err(error) => self.warn(error),
        }
    }

    /// Opens an independent shell beside the source's page, never a clone of
    /// its PTY. No screen history, pending input, command or init line is read.
    pub fn duplicate_terminal(&mut self, id: usize) {
        let Some(source) = self.session(id) else {
            return;
        };
        if !self
            .current_view()
            .is_some_and(|view| view.tabs.contains(&id))
        {
            return;
        }
        let page_id = source.page_id.clone();
        let size = source.size();
        let cwd = source
            .current_cwd()
            .unwrap_or_else(|| source.display_cwd().to_path_buf());
        match self.spawn_terminal_without_init(&page_id, size, StartDirectory::Path(cwd)) {
            Ok(new_id) => {
                let view = self.pages.entry(page_id).or_default();
                // The copy starts unpinned and automatic; pinned order is stable.
                view.tabs.push(new_id);
                view.active = Some(new_id);
                self.focus_requested = true;
                self.notice = None;
                self.save();
            }
            Err(error) => self.warn(error),
        }
    }

    fn terminal_targets(&self, id: usize) -> Vec<usize> {
        self.current_view().map_or_else(Vec::new, |view| {
            view.group_of(id).map_or_else(
                || view.tabs.contains(&id).then_some(id).into_iter().collect(),
                |group| group.members.clone(),
            )
        })
    }

    pub fn custom_tab_title(&self, id: usize) -> Option<&str> {
        let session = self.session(id)?;
        self.pages
            .get(&session.page_id)?
            .tab_meta
            .get(&id)?
            .title
            .as_deref()
    }

    pub fn custom_tab_restart_cmd(&self, id: usize) -> Option<&str> {
        let session = self.session(id)?;
        self.pages
            .get(&session.page_id)?
            .tab_meta
            .get(&id)?
            .restart_cmd
            .as_deref()
    }

    /// Rebuilds a missing remote session in-place (preserving tab slot, split group,
    /// custom tab metadata, last working directory, and any pending resume command).
    pub fn rebuild_missing_remote_terminal(&mut self, id: usize, focus: bool) -> Option<usize> {
        #[cfg(unix)]
        {
            self.cancel_recovery(id);
            self.reset_terminal_paste(id);
            self.hosts.cancel(id);
        }
        let old = self.session(id)?;
        let page_id = old.page_id.clone();
        let cwd = old.current_cwd().unwrap_or_else(|| old.cwd.clone());
        let size = old.size();
        let new_id = match self.spawn_terminal(&page_id, size, StartDirectory::Path(cwd)) {
            Ok(new_id) => new_id,
            Err(error) => {
                self.warn(error);
                return None;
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
        {
            self.signals_seen.remove(&id);
            self.auto_rebuilt_remote.remove(&id);
        }
        self.notify_session_removed(id);
        if let Some(position) = self.sessions.iter().position(|session| session.id == id) {
            let mut old = self.sessions.remove(position);
            old.terminate();
        }
        if focus {
            self.focus_requested = true;
        }
        self.save();
        Some(new_id)
    }

    /// Executes a tab's pending post-reboot resume command once and clears the prompt.
    pub fn run_pending_resume(&mut self, id: usize) -> bool {
        let Some(resume) = self.pending_resumes.get(&id).cloned() else {
            return false;
        };
        let Some(session) = self.session(id) else {
            self.pending_resumes.remove(&id);
            return false;
        };
        if !session.alive() {
            return false;
        }
        let Ok(Some(cmd)) = crate::config::sanitize_resume_cmd(&resume.command) else {
            self.pending_resumes.remove(&id);
            return false;
        };
        session.send(format!("{cmd}\r"));
        self.pending_resumes.remove(&id);
        if self.focused_id() == Some(id) {
            self.focus_requested = true;
        }
        self.save();
        true
    }

    /// Dismisses a tab's post-reboot resume prompt without running the command.
    pub fn dismiss_pending_resume(&mut self, id: usize) {
        if self.pending_resumes.remove(&id).is_some() {
            self.save();
        }
    }

    pub fn tab_pinned(&self, id: usize) -> bool {
        self.session(id).is_some_and(|session| {
            self.pages
                .get(&session.page_id)
                .and_then(|view| view.tab_meta.get(&id))
                .is_some_and(|meta| meta.pinned)
        })
    }

    pub fn tab_group_pinned(&self, id: usize) -> bool {
        let targets = self.terminal_targets(id);
        !targets.is_empty() && targets.iter().all(|&id| self.tab_pinned(id))
    }

    /// Rune finishes composition on the original pane before opening this menu.
    pub fn open_terminal_menu(&mut self, id: usize) {
        if !self
            .current_view()
            .is_some_and(|view| view.tabs.contains(&id))
        {
            return;
        }
        #[cfg(unix)]
        {
            self.close_probe = None;
        }
        self.focus_form = false;
        self.focus_requested = false;
        self.panel = Panel::TerminalMenu(id);
    }

    pub fn start_terminal_rename(&mut self, id: usize, tx: &mut Tx) {
        let Some(session) = self.session(id) else {
            return;
        };
        if !self
            .current_view()
            .is_some_and(|view| view.tabs.contains(&id))
        {
            return;
        }
        let had_custom_title = self.custom_tab_title(id).is_some();
        let initial = self
            .custom_tab_title(id)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let home = crate::config::home_dir();
                let entry = crate::tab_title::entry(
                    id,
                    crate::tab_title::TitleInput {
                        shell: &session.shell_name,
                        program: session.program_title(),
                        cwd: session.display_cwd(),
                        home: &home,
                    },
                    None,
                );
                crate::tab_title::titles(&[entry])
                    .remove(&id)
                    .unwrap_or_else(|| session.shell_name.clone())
            });
        let initial_restart_cmd = self
            .custom_tab_restart_cmd(id)
            .unwrap_or_default()
            .to_owned();
        let mut edit = TextEdit::new(initial.clone());
        edit.anchor = 0;
        edit.focus = initial.len();
        let mut restart_cmd = TextEdit::new(initial_restart_cmd.clone());
        restart_cmd.anchor = initial_restart_cmd.len();
        restart_cmd.focus = initial_restart_cmd.len();
        self.focus_requested = false;
        self.focus_form = false;
        self.panel = Panel::RenameTerminal(Box::new(TerminalRename {
            terminal: id,
            edit,
            restart_cmd,
            initial_title: initial,
            had_custom_title,
            initial_restart_cmd,
            error: None,
        }));
        tx.focus("form-field-0", false);
    }

    pub fn save_terminal_rename(&mut self) -> bool {
        let Panel::RenameTerminal(form) = &mut self.panel else {
            return false;
        };
        let id = form.terminal;
        let name = form.edit.text.trim().to_owned();
        let validated_cmd = match crate::config::sanitize_resume_cmd(&form.restart_cmd.text) {
            Ok(cmd) => cmd,
            Err(_) => {
                form.error = Some(tr!("terminal.restartCmdInvalid").into());
                return false;
            }
        };
        let restart_cmd_changed =
            validated_cmd.as_deref().unwrap_or("") != form.initial_restart_cmd.as_str();
        if name.is_empty() && !restart_cmd_changed && validated_cmd.is_none() {
            form.error = Some(tr!("terminal.nameRequired").into());
            return false;
        }
        let had_custom_title = form.had_custom_title;
        let title_unchanged = name == form.initial_title;
        let targets = self.terminal_targets(id);
        if targets.is_empty() {
            self.close_panel();
            return false;
        }
        if let Some(view) = self.pages.get_mut(&self.config.active_page_id) {
            for target_id in targets {
                let meta = view.tab_meta.entry(target_id).or_default();
                if name.is_empty() {
                    meta.title = None;
                } else if had_custom_title || !title_unchanged || !restart_cmd_changed {
                    meta.title = Some(name.clone());
                }
                meta.restart_cmd = validated_cmd.clone();
                if meta.is_default() {
                    view.tab_meta.remove(&target_id);
                }
            }
        }
        self.close_panel();
        self.save();
        true
    }

    pub fn restore_terminal_title(&mut self, id: usize) {
        let targets = self.terminal_targets(id);
        let Some(view) = self.pages.get_mut(&self.config.active_page_id) else {
            return;
        };
        let mut changed = false;
        for id in targets {
            if let Some(meta) = view.tab_meta.get_mut(&id) {
                changed |= meta.title.take().is_some();
                if meta.is_default() {
                    view.tab_meta.remove(&id);
                }
            }
        }
        if changed {
            self.save();
        }
    }

    /// Pinned tabs sort first with stable relative order. Unpinning is the same
    /// stable sort in reverse; pinning never protects a tab from normal close.
    pub fn toggle_terminal_pin(&mut self, id: usize) {
        let targets = self.terminal_targets(id);
        if targets.is_empty() {
            return;
        }
        let pinned = !targets.iter().all(|&id| self.tab_pinned(id));
        let Some(view) = self.pages.get_mut(&self.config.active_page_id) else {
            return;
        };
        for id in targets {
            view.tab_meta.entry(id).or_default().pinned = pinned;
        }
        view.tabs
            .sort_by_key(|id| !view.tab_meta.get(id).is_some_and(|meta| meta.pinned));
        self.save();
    }

    /// Ends a terminal's program and removes its tab.
    pub fn close_terminal(&mut self, id: usize) {
        self.scratchpad.remove_session(id);
        self.net_ui.remove_terminal(id);
        if self
            .closing
            .as_ref()
            .is_some_and(|request| request.id == id)
        {
            self.closing = None;
        }
        #[cfg(unix)]
        if self
            .close_probe
            .as_ref()
            .is_some_and(|(request, _)| request.id == id)
        {
            self.close_probe = None;
        }
        if self
            .pending_paste
            .as_ref()
            .is_some_and(|paste| paste.id == id)
        {
            self.pending_paste = None;
        }
        if self
            .pending_file_send
            .as_ref()
            .is_some_and(|send| send.id == id)
        {
            self.pending_file_send = None;
        }
        let Some(position) = self.sessions.iter().position(|session| session.id == id) else {
            return;
        };
        if self.focused_id() == Some(id) || self.ime_owner == Some(id) {
            self.cancel_ime();
        }
        #[cfg(unix)]
        self.hosts.cancel(id);
        #[cfg(unix)]
        self.cancel_recovery(id);
        self.parked.retain(|&tab| tab != id);
        #[cfg(unix)]
        self.reset_terminal_paste(id);
        self.selections.remove(&id);
        if self.selection_scroll.is_some_and(|s| s.id == id) {
            self.selection_scroll = None;
        }
        self.command_selection.remove(&id);
        self.command_flash = self.command_flash.filter(|flash| flash.id != id);
        self.bells_seen.remove(&id);
        self.bell_flash.remove(&id);
        #[cfg(unix)]
        self.signals_seen.remove(&id);
        self.pending_resumes.remove(&id);
        self.auto_thaw_resumes.remove(&id);
        self.pending_thaw_env.remove(&id);
        self.restored_notice.remove(&id);
        #[cfg(unix)]
        self.auto_rebuilt_remote.remove(&id);
        self.notify_session_removed(id);
        let mut session = self.sessions.remove(position);
        session.terminate();
        let page_id = session.page_id.clone();
        drop(session);
        if let Some(view) = self.pages.get_mut(&page_id) {
            view.remove_terminal(id);
            view.tab_meta.remove(&id);
        }
        self.focus_requested = true;
        self.save();
    }

    pub fn close_focused(&mut self) {
        if let Some(id) = self.focused_id() {
            self.request_close(id);
        }
    }

    /// Makes sure the active page has at least one terminal.
    pub fn ensure_terminal(&mut self) {
        #[cfg(unix)]
        self.resume_page();
        if self.current_view().is_none_or(|v| v.tabs.is_empty()) && self.last_parked().is_none() {
            self.add_terminal();
        }
    }

    // ---- pages ---------------------------------------------------------------------------

    pub fn select_page(&mut self, page_id: &str) {
        if self.config.page(page_id).is_none() {
            return;
        }
        self.close_panel();
        self.close_search();
        self.renaming = None;
        self.config.active_page_id = page_id.to_owned();
        #[cfg(unix)]
        {
            let _ = self
                .paste_core
                .step(crate::core::paste_guard::PasteEvent::ClearDropHover);
        }
        self.mouse_report = None;
        self.selection_scroll = None;
        self.wheel_accum = 0.0;
        if let Some(page) = self.config.page(page_id) {
            self.collapsed.remove(&page.machine_id);
        }
        self.focus_requested = true;
        self.cancel_ime();
        self.ensure_terminal();
        if let Some(scope) = self.focused_scratchpad_scope()
            && self.scratchpad_open()
        {
            self.scratchpad.sync_visible_for(&scope);
            self.focus_requested = true;
        }
        self.save();
    }

    pub fn new_page(&mut self, machine_id: &str) {
        let previous = self.active_page_id();
        if let Some(page_id) = self.config.new_page(machine_id) {
            self.config.active_page_id = previous;
            self.select_page(&page_id);
        }
    }

    /// Ungrouped tabs live on the machine row. Saving/importing a destination
    /// never allocates a page or connects to a host.
    pub fn connect_machine(&mut self, machine_id: &str) {
        let Some(machine) = self.config.machine(machine_id) else {
            return;
        };
        let reconnect = !machine.is_local() && !self.machine_active(machine_id);
        let existing = self
            .config
            .pages_of(machine_id)
            .find(|page| page.is_root())
            .map(|page| page.id.clone());
        let id = match existing {
            Some(id) => id,
            None => {
                let root = crate::config::WorkPage::default_for(machine);
                let id = root.id.clone();
                self.config.pages.push(root);
                id
            }
        };
        self.select_page(&id);
        if reconnect
            && let Some(session) = self.focused_session()
            && matches!(
                session.status(),
                SessionStatus::Lost(_) | SessionStatus::Exited(_)
            )
        {
            self.restart_terminal(session.id);
        }
    }

    /// Saves the machine form and immediately connects to the newly created server.
    pub fn save_and_connect_machine_form(&mut self) -> bool {
        let existing: HashSet<String> = self.config.machines.iter().map(|m| m.id.clone()).collect();
        if !self.save_machine_form() {
            return false;
        }
        if let Some(new_id) = self
            .config
            .machines
            .iter()
            .find(|m| !existing.contains(&m.id))
            .map(|m| m.id.clone())
        {
            self.connect_machine(&new_id);
        }
        true
    }

    /// Imports selected SSH hosts and connects to the first newly saved server.
    pub fn import_and_connect_selected(&mut self) {
        let existing: HashSet<String> = self.config.machines.iter().map(|m| m.id.clone()).collect();
        self.import_selected();
        if let Some(new_id) = self
            .config
            .machines
            .iter()
            .find(|m| !existing.contains(&m.id))
            .map(|m| m.id.clone())
        {
            self.connect_machine(&new_id);
        }
    }

    pub fn remove_page(&mut self, page_id: &str) {
        if self.config.pages.len() <= 1 {
            self.warn(tr!("workspace.required"));
            return;
        }
        let ids = self.page_sessions(page_id);
        for id in ids {
            self.close_terminal(id);
        }
        self.pages.remove(page_id);
        self.config.remove_page(page_id);
        let active = self.active_page_id();
        self.select_page(&active);
    }
}

impl AppState {
    pub(crate) fn page_sessions(&self, page: &str) -> Vec<usize> {
        self.sessions
            .iter()
            .filter(|s| s.page_id == page)
            .map(|s| s.id)
            .collect()
    }

    /// A query may cross SSH. Never wait for it on the event thread and
    /// never close a replacement shell or a terminal that has new input.
    pub(crate) fn request_close(&mut self, id: usize) {
        if self.closing.is_some() {
            return;
        }
        #[cfg(unix)]
        if self
            .close_probe
            .as_ref()
            .is_some_and(|(request, _)| request.id == id)
        {
            return;
        }
        #[cfg(unix)]
        {
            self.close_probe = None;
        }
        let Some(session) = self.session(id) else {
            return;
        };
        if !session.alive() {
            self.close_terminal(id);
            return;
        }
        #[cfg(unix)]
        if (!session.is_remote() || session.hosted_remote)
            && let Some(link) = session.daemon()
        {
            let socket = link.socket.clone();
            let uuid = link.id();
            let Some(request) = crate::manage::CloseRequest::new(self, id) else {
                return;
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let waker = self.wake.clone();
            self.close_probe = Some((request, rx));
            std::thread::spawn(move || {
                let busy = retty_daemon::Client::connect(&socket)
                    .and_then(|mut c| c.busy(uuid))
                    .unwrap_or(true);
                let _ = tx.send(busy);
                crate::terminal::wake(&waker);
            });
            return;
        }
        if session.needs_confirmation() {
            self.closing = crate::manage::CloseRequest::new(self, id);
        } else {
            self.close_terminal(id);
        }
    }

    #[cfg(unix)]
    pub(super) fn poll_close(&mut self) -> bool {
        let Some((request, rx)) = self.close_probe.take() else {
            return false;
        };
        let busy = match rx.try_recv() {
            Ok(busy) => busy,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.close_probe = Some((request, rx));
                return false;
            }
            Err(_) => true,
        };
        if !matches!(self.panel, Panel::None)
            || self.tools_open
            || self.search.is_some()
            || self.renaming.is_some()
            || self.pending_paste.is_some()
            || self.pending_file_send.is_some()
            || !request.valid(self)
        {
            return false;
        }
        if busy {
            self.closing = Some(request);
        } else {
            self.close_terminal(request.id);
        }
        true
    }

    pub(crate) fn keep_terminal(&mut self) {
        if let Some(request) = self.closing.take() {
            if request.valid(self)
                && let Some(session) = self.session(request.id)
                && session.daemon_id().is_some()
                && let Some(view) = self.pages.get_mut(&session.page_id.clone())
            {
                view.remove_terminal(request.id);
                self.parked.push(request.id);
                self.save();
            }
            self.focus_requested = true;
        }
    }

    pub(crate) fn last_parked(&self) -> Option<usize> {
        self.parked.iter().rev().copied().find(|&id| {
            self.session(id)
                .is_some_and(|s| s.page_id == self.config.active_page_id)
        })
    }

    pub(crate) fn restore_tab(&mut self, id: usize) {
        if self.last_parked() != Some(id) {
            return;
        }
        self.parked.retain(|&t| t != id);
        self.pages
            .entry(self.active_page_id())
            .or_default()
            .tabs
            .push(id);
        self.activate_terminal(id);
        #[cfg(unix)]
        self.resume_page();
    }
}
