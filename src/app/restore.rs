//! Save page layouts and reconnect to the daemon sessions they refer to.
use super::*;

impl AppState {
    /// Saves page definitions and, with the daemon, which sessions belong to which page.
    pub fn save(&self) {
        let Some(persistence) = &self.persistence else {
            return;
        };
        let mut state = if self.uses_daemon() {
            RuntimeState::default()
        } else {
            persistence.initial.clone()
        };
        state.collapsed = self
            .collapsed
            .iter()
            .filter(|id| self.config.machine(id).is_some())
            .cloned()
            .collect();
        state.collapsed.sort();
        state.sidebar_open = Some(self.sidebar_open);
        state.tools_open = self.tools_open;
        state.pages.retain(|id, _| self.config.page(id).is_some());
        let daemon_id = |id: Option<usize>| {
            id.and_then(|id| self.session(id)).and_then(|s| {
                s.daemon_id().map(|id| {
                    if s.hosted_remote {
                        format!("remote:{id}")
                    } else {
                        id.to_string()
                    }
                })
            })
        };
        for (page_id, view) in &self.pages {
            if !self.uses_daemon()
                && !self
                    .config
                    .page(page_id)
                    .and_then(|p| self.config.machine(&p.machine_id))
                    .is_some_and(|m| m.remote_daemon)
            {
                continue;
            }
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
                    hidden_secondary: daemon_id(view.hidden_secondary),
                    split_percent: view.split_percent,
                    focus_secondary: if page_id == &self.config.active_page_id {
                        self.focus_secondary
                    } else {
                        view.focus_secondary
                    },
                },
            );
        }
        persistence.save(&self.config, state);
    }

    /// Re-attaches the daemon's sessions to the pages they belonged to.
    #[cfg(unix)]
    pub(super) fn restore(&mut self) {
        let link = self.daemon.clone();
        let Some(persistence) = &self.persistence else {
            return;
        };
        let saved = persistence.initial.clone();
        self.sidebar_open = saved.sidebar_open.unwrap_or(true);
        self.tools_open = saved.tools_open;
        self.collapsed.extend(saved.collapsed);
        let infos = match link.as_ref().map(DaemonLink::sessions) {
            Some(Ok(infos)) => infos,
            Some(Err(error)) => {
                self.notice = Some(error);
                self.daemon = None;
                Vec::new()
            }
            None => Vec::new(),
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
                let link = link.as_ref()?;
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
            by_daemon_id.clear();
            for daemon_id in &runtime.sessions {
                if let Some(remote) = daemon_id.strip_prefix("remote:") {
                    let Some(page) = self.config.page(page_id) else {
                        continue;
                    };
                    let Some(machine) = self.config.machine(&page.machine_id) else {
                        continue;
                    };
                    if machine.remote_daemon
                        && !machine.is_local()
                        && let Ok(previous) = remote.parse()
                        && claimed.insert(daemon_id.clone())
                    {
                        let id = self.next_id;
                        self.next_id += 1;
                        self.sessions.push(TerminalSession::pending(
                            id,
                            page_id.clone(),
                            page.cwd.clone(),
                            machine.target().display_name(),
                            Some(previous),
                        ));
                        self.pages.entry(page_id.clone()).or_default().tabs.push(id);
                        by_daemon_id.insert(daemon_id.clone(), id);
                    }
                    continue;
                }
                if self.daemon.is_none() {
                    continue;
                }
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
                        if let Ok(id) =
                            self.spawn_terminal(page_id, self.grid[0], StartDirectory::Page)
                        {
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
            view.hidden_secondary = lookup(&runtime.hidden_secondary);
            view.split_percent = runtime.split_percent.map(|v| v.clamp(30, 70));
            view.focus_secondary = runtime.focus_secondary && view.secondary.is_some();
            if *page_id == active_page {
                self.focus_secondary = view.focus_secondary;
            }
        }

        // Never present an unassigned local shell as running on the active remote host.
        let local_page = self
            .config
            .pages
            .iter()
            .find(|p| {
                self.config
                    .machine(&p.machine_id)
                    .is_some_and(|m| m.is_local())
            })
            .map(|p| p.id.clone());
        for info in &infos {
            let daemon_id = info.id.to_string();
            if claimed.contains(&daemon_id) {
                continue;
            }
            if matches!(info.status, retty_daemon::Status::Running) {
                if let Some(page) = &local_page
                    && let Some(id) = attach(self, page, info)
                {
                    let view = self.pages.entry(page.clone()).or_default();
                    view.active.get_or_insert(id);
                }
            } else if let Some(link) = &link {
                link.close(info.id);
            }
        }
        if lost > 0 {
            self.notice = Some(format!(
                "{lost} 个终端的会话已不在 daemon 中（daemon 可能重启过），已按工作页配置重新创建"
            ));
        }
    }
}
