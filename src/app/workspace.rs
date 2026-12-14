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
        #[cfg(unix)]
        let inherit = parent
            .filter(|s| s.hosted_remote)
            .and_then(TerminalSession::daemon_id);
        let env: Vec<(String, String)> = page
            .env
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let id = self.next_id;
        self.next_id += 1;

        #[cfg(unix)]
        if machine.remote_daemon && !machine.is_local() {
            let mut session =
                TerminalSession::pending(id, page.id, cwd, target.display_name(), None);
            session.resize(size.0, size.1);
            self.sessions.push(session);
            self.connect_remote_from(id, inherit);
            return Ok(id);
        }

        let mut session = 'spawned: {
            #[cfg(unix)]
            if let Some(link) = self.daemon.clone() {
                target.prepare()?;
                let launch = target.launch(&cwd, &env, &page.init);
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
                &page.init,
                Arc::clone(&self.wake),
            )?
        };
        session.resize(size.0, size.1);
        // Never type initialization commands into an SSH password or host-key prompt.
        for command in page
            .init
            .iter()
            .filter(|command| machine.is_local() && !command.trim().is_empty())
        {
            session.send(format!("{}\r", command.trim_end()));
        }
        self.sessions.push(session);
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
                self.sessions.push(session);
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

    /// Ends a terminal's program and removes its tab.
    pub fn close_terminal(&mut self, id: usize) {
        let Some(position) = self.sessions.iter().position(|session| session.id == id) else {
            return;
        };
        #[cfg(unix)]
        self.hosts.cancel(id);
        #[cfg(unix)]
        self.cancel_recovery(id);
        self.parked.retain(|&tab| tab != id);
        #[cfg(unix)]
        self.deferred.remove(&id);
        self.selections.remove(&id);
        self.bells_seen.remove(&id);
        #[cfg(unix)]
        self.signals_seen.remove(&id);
        let mut session = self.sessions.remove(position);
        session.terminate();
        let page_id = session.page_id.clone();
        drop(session);
        if let Some(view) = self.pages.get_mut(&page_id) {
            view.remove_terminal(id);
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
        self.mouse_report = None;
        self.wheel_accum = 0.0;
        if let Some(page) = self.config.page(page_id) {
            self.collapsed.remove(&page.machine_id);
        }
        self.focus_requested = true;
        self.preedit.clear();
        self.ensure_terminal();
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
            let version = session.input_version();
            let (tx, rx) = std::sync::mpsc::channel();
            let waker = self.wake.clone();
            self.close_probe = Some((id, version, rx));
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
            self.closing = Some(id);
        } else {
            self.close_terminal(id);
        }
    }

    #[cfg(unix)]
    pub(super) fn poll_close(&mut self) -> bool {
        let Some((id, version, rx)) = self.close_probe.take() else {
            return false;
        };
        let busy = match rx.try_recv() {
            Ok(busy) => busy,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.close_probe = Some((id, version, rx));
                return false;
            }
            Err(_) => true,
        };
        if !matches!(self.panel, Panel::None)
            || self.tools_open
            || self.search.is_some()
            || self.renaming.is_some()
            || self.pending_paste.is_some()
            || !self.current_view().is_some_and(|v| v.tabs.contains(&id))
            || !self
                .session(id)
                .is_some_and(|t| t.input_version() == version)
        {
            return false;
        }
        if busy {
            self.closing = Some(id);
        } else {
            self.close_terminal(id);
        }
        true
    }

    pub(crate) fn keep_terminal(&mut self) {
        if let Some(id) = self.closing.take()
            && let Some(session) = self.session(id)
            && session.daemon_id().is_some()
            && let Some(view) = self.pages.get_mut(&session.page_id.clone())
        {
            view.remove_terminal(id);
            self.parked.push(id);
            self.focus_requested = true;
            self.save();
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
