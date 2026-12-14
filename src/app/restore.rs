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
        // Drawers and popovers are transient. Never steal focus on launch.
        state.tools_open = false;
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
                        .chain(
                            self.parked.iter().filter(|&&id| {
                                self.session(id).is_some_and(|t| &t.page_id == page_id)
                            }),
                        )
                        .filter_map(|id| daemon_id(Some(*id)))
                        .collect(),
                    parked: self
                        .parked
                        .iter()
                        .filter(|&&id| self.session(id).is_some_and(|t| &t.page_id == page_id))
                        .filter_map(|&id| daemon_id(Some(id)))
                        .collect(),
                    active: daemon_id(view.active),
                    groups: view
                        .groups
                        .iter()
                        .filter_map(|g| g.translate(|id| daemon_id(Some(*id))))
                        .collect(),
                    tab_meta: view
                        .tab_meta
                        .iter()
                        .filter(|(_, meta)| !meta.is_default())
                        .filter_map(|(&id, meta)| Some((daemon_id(Some(id))?, meta.clone())))
                        .collect(),
                    ..Default::default()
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
        self.collapsed.extend(saved.collapsed);
        let infos = match link.as_ref().map(DaemonLink::sessions) {
            Some(Ok(infos)) => infos,
            Some(Err(error)) => {
                self.warn(error);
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
                        state.warn(error);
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
                        if !claimed.insert(daemon_id.clone()) {
                            continue;
                        }
                        // Never start a hidden job when a parked PTY has disappeared.
                        if runtime.parked.contains(daemon_id) {
                            continue;
                        }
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
            for saved in &runtime.parked {
                if let Some(&id) = by_daemon_id.get(saved)
                    && view.tabs.contains(&id)
                {
                    view.tabs.retain(|&t| t != id);
                    self.parked.push(id);
                }
            }
            view.active = lookup(&runtime.active)
                .filter(|id| view.tabs.contains(id))
                .or_else(|| view.tabs.first().copied());
            for (key, meta) in &runtime.tab_meta {
                if let Some(&id) = by_daemon_id.get(key) {
                    view.tab_meta.insert(id, meta.clone());
                }
            }
            // Old runtimes have no metadata and retain their exact tab order.
            view.tabs
                .sort_by_key(|id| !view.tab_meta.get(id).is_some_and(|meta| meta.pinned));
            for saved in &runtime.groups {
                if let Some(group) = saved.translate(|key| {
                    by_daemon_id
                        .get(key)
                        .copied()
                        .filter(|id| view.tabs.contains(id) && view.group_of(*id).is_none())
                }) {
                    view.groups.push(group);
                }
            }
            if runtime.groups.is_empty()
                && let (Some(left), Some(right)) = (view.active, lookup(&runtime.secondary))
                && left != right
            {
                let focus = if runtime.focus_secondary { right } else { left };
                let mut pair =
                    crate::split::Group::new(vec![left, right], focus, Default::default());
                pair.restore_pair(runtime.split_percent.unwrap_or(50));
                view.groups.push(pair);
                view.active = Some(focus);
            }
            if let Some(id) = view.active {
                view.focus(id);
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
            self.acknowledge(plural!("restore.recreated", lost));
        }
    }
}
