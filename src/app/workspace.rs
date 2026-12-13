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
            .ok_or_else(|| "工作页不存在".to_owned())?
            .clone();
        let machine = self
            .config
            .machine(&page.machine_id)
            .ok_or_else(|| "Machine 不存在".to_owned())?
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
                self.focus_secondary = false;
                self.focus_requested = true;
                self.notice = Some(
                    "普通 SSH 登录 · 此标签随窗口关闭。完成登录验证后可返回原标签重试。".into(),
                );
            }
            Err(e) => self.notice = Some(e),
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
        match self.spawn_terminal(&page_id, self.grid[1], StartDirectory::Current) {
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
                view.hidden_secondary = view.secondary.take();
            }
            self.focus_secondary = false;
            self.focus_requested = true;
            self.save();
            return;
        }
        // Reuse the most recent other tab before opening a new terminal.
        if let Some(other) = view
            .hidden_secondary
            .filter(|id| view.tabs.contains(id) && Some(*id) != view.active)
            .or_else(|| {
                view.tabs
                    .iter()
                    .rev()
                    .find(|id| Some(**id) != view.active)
                    .copied()
            })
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
        #[cfg(unix)]
        self.hosts.cancel(id);
        self.selections.remove(&id);
        self.bells_seen.remove(&id);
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
        #[cfg(unix)]
        self.resume_page();
        if self.active_view().tabs.is_empty() {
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
        let old = self.active_page_id();
        if let Some(view) = self.pages.get_mut(&old) {
            view.focus_secondary = self.focus_secondary;
        }
        self.config.active_page_id = page_id.to_owned();
        self.mouse_report = None;
        self.wheel_accum = 0.0;
        if let Some(page) = self.config.page(page_id) {
            self.collapsed.remove(&page.machine_id);
        }
        self.focus_secondary = self
            .pages
            .get(page_id)
            .is_some_and(|v| v.focus_secondary && v.secondary.is_some());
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
}
