//! Desktop network state queries, helper deploy actions, and low-frequency traffic
//! sampling attached to [`AppState`] (#39, #35, #40).

#[cfg(unix)]
use std::time::Instant;

use retty_net::{TrafficRates, TrafficSnapshot};

use super::{AppState, DrawerTab};
use crate::config::{Machine, WorkPage};
use crate::core::network_mode::NetworkShareMode;
use crate::network_state::{
    CachedTerminalNet, HelperDeployStatus, HostNetworkSummary, ModeChangeNotice,
    ResolvedTerminalNetwork, TerminalNetCapability, TerminalNetDriver, TerminalNetEntry,
    TerminalNetHealth, TerminalNetRequested, TerminalNetworkInfo, resolve_terminal_network,
};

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

impl AppState {
    pub fn share_generation(&self, host: &str) -> u64 {
        #[cfg(unix)]
        {
            self.hosts.share_generation(host)
        }
        #[cfg(not(unix))]
        {
            let _ = host;
            0
        }
    }

    /// Resolves the true, per-terminal network sharing status for terminal `id` (#39).
    /// Never infers old terminal behavior from the machine's current toggle alone.
    pub fn terminal_network_state(&self, id: usize) -> ResolvedTerminalNetwork {
        let Some(session) = self.session(id) else {
            return ResolvedTerminalNetwork::unknown();
        };
        let Some(page) = self.config.page(&session.page_id) else {
            return ResolvedTerminalNetwork::unknown();
        };
        let Some(machine) = self.config.machine(&page.machine_id) else {
            return ResolvedTerminalNetwork::unknown();
        };
        if machine.is_local() {
            return ResolvedTerminalNetwork::local();
        }
        let host = &machine.id;
        let live_port = self.shared_port(host);
        let live_gen = self.share_generation(host);
        let helper_gen = self.net_ui.helper_restart_generation(host);

        #[cfg(unix)]
        let (raw, session_helper_gen) = if let Some(daemon) = session.daemon() {
            let cached_helper_gen = self
                .net_ui
                .session_meta
                .get(&id)
                .map_or(helper_gen, |c| c.helper_generation);
            // Live daemon session: authoritative source is `daemon.network()`.
            // `None` means an older daemon/holder -> strictly resolve as `Unknown`.
            (
                daemon.network().map(TerminalNetworkInfo::from),
                cached_helper_gen,
            )
        } else if let Some(cached) = self.net_ui.session_meta.get(&id) {
            (Some(cached.info.clone()), cached.helper_generation)
        } else {
            (None, helper_gen)
        };
        #[cfg(not(unix))]
        let (raw, session_helper_gen) = self
            .net_ui
            .session_meta
            .get(&id)
            .map_or((None, helper_gen), |c| {
                (Some(c.info.clone()), c.helper_generation)
            });

        resolve_terminal_network(
            raw.as_ref(),
            false,
            live_port,
            live_gen,
            helper_gen,
            session_helper_gen,
        )
    }

    /// Computes a complete per-terminal summary across all pages belonging to `host` (#39).
    pub fn host_network_summary(&self, host: &str) -> HostNetworkSummary {
        let mut summary = HostNetworkSummary::default();
        let home = crate::config::home_dir();
        let mut entries = Vec::new();
        for session in &self.sessions {
            let Some(page) = self.config.page(&session.page_id) else {
                continue;
            };
            if page.machine_id != host {
                continue;
            }
            let custom = self
                .pages
                .get(&session.page_id)
                .and_then(|v| v.tab_meta.get(&session.id))
                .and_then(|m| m.title.as_deref());
            entries.push(crate::tab_title::entry(
                session.id,
                crate::tab_title::TitleInput {
                    shell: &session.shell_name,
                    program: session.program_title(),
                    cwd: session.display_cwd(),
                    home: &home,
                },
                custom,
            ));
        }
        let short_titles = crate::tab_title::titles(&entries);
        for session in &self.sessions {
            let Some(page) = self.config.page(&session.page_id) else {
                continue;
            };
            if page.machine_id != host {
                continue;
            }
            let title = short_titles
                .get(&session.id)
                .cloned()
                .unwrap_or_else(|| session.shell_name.clone());
            let detail = crate::tab_title::full_title(crate::tab_title::TitleInput {
                shell: &session.shell_name,
                program: session.program_title(),
                cwd: session.display_cwd(),
                home: &home,
            });
            let resolved = self.terminal_network_state(session.id);
            summary.push(TerminalNetEntry {
                id: session.id,
                page_name: page.display_name(&crate::i18n::APP).to_owned(),
                title,
                detail,
                resolved,
            });
        }
        summary
    }

    /// Records immutable spawn-time network metadata for plain (non-daemon) SSH terminals.
    pub(crate) fn record_plain_ssh_terminal_network(&mut self, id: usize, machine: &Machine) {
        if machine.is_local() || machine.remote_daemon {
            return;
        }
        let info = if let Some(share) = machine.network_share() {
            TerminalNetworkInfo {
                requested: TerminalNetRequested::EnvOnly,
                actual_driver: TerminalNetDriver::Env,
                health: TerminalNetHealth::Working,
                capability: TerminalNetCapability::DualStack,
                reason: None,
                upstream_port: Some(share.remote_port),
                upstream_generation: self.share_generation(&machine.id),
                cgroup_id: None,
            }
        } else {
            TerminalNetworkInfo {
                requested: TerminalNetRequested::Off,
                actual_driver: TerminalNetDriver::None,
                health: TerminalNetHealth::NotShared,
                capability: TerminalNetCapability::None,
                reason: None,
                upstream_port: None,
                upstream_generation: 0,
                cgroup_id: None,
            }
        };
        let helper_gen = self.net_ui.helper_restart_generation(&machine.id);
        self.net_ui.session_meta.insert(
            id,
            CachedTerminalNet {
                info,
                helper_generation: helper_gen,
            },
        );
    }

    /// Whether the floating bottom-right network badge & 30px safe area apply to pane `id` (#40).
    pub fn show_network_badge_for_pane(&self, id: usize) -> bool {
        if !self.config.show_network_badge {
            return false;
        }
        let Some(session) = self.session(id) else {
            return false;
        };
        let Some(page) = self.config.page(&session.page_id) else {
            return false;
        };
        self.config
            .machine(&page.machine_id)
            .is_some_and(|m| !m.is_local())
    }

    /// Opens the existing Connections & Ports drawer for the pane's host without stealing
    /// terminal focus (#40).
    pub fn open_network_details_for_pane(&mut self, id: usize) {
        let Some(machine_id) = self
            .session(id)
            .and_then(|s| self.config.page(&s.page_id))
            .map(|p| p.machine_id.clone())
        else {
            return;
        };
        self.tools_open = true;
        self.drawer_tab = DrawerTab::Connections;
        self.tools_machine = Some(machine_id.clone());
        #[cfg(unix)]
        if self
            .net_ui
            .helper
            .get(&machine_id)
            .is_none_or(|h| h.status == HelperDeployStatus::Idle)
        {
            self.probe_net_helper(&machine_id);
        }
        self.tick_network_ui();
    }

    /// Toggles the 8-proxy-env-var explanation card inside Settings → General.
    pub fn toggle_env_vars_help(&mut self) {
        self.net_ui.env_vars_expanded = !self.net_ui.env_vars_expanded;
    }

    /// Toggles the per-terminal proxy details list inside Connections & Ports.
    pub fn toggle_terminals_network_details(&mut self, host: &str) {
        if !self.net_ui.terminals_expanded.remove(host) {
            self.net_ui.terminals_expanded.insert(host.to_owned());
        }
    }

    /// Opens a fresh terminal on `host` (used by the "New terminal" CTA after mode change, #39).
    pub fn new_terminal_for_host(&mut self, host: &str) {
        let Some(machine) = self.config.machine(host).cloned() else {
            return;
        };
        let page_id = if self.config.active_page().machine_id == host {
            self.config.active_page_id.clone()
        } else if let Some(page) = self.config.pages.iter().find(|p| p.machine_id == host) {
            page.id.clone()
        } else {
            let root = WorkPage::default_for(&machine);
            let id = root.id.clone();
            self.config.pages.push(root);
            id
        };
        self.select_page(&page_id);
        self.add_terminal();
    }

    /// Current helper deployment status for `host` (#35).
    pub fn helper_status(&self, host: &str) -> HelperDeployStatus {
        self.net_ui
            .helper
            .get(host)
            .map_or(HelperDeployStatus::Idle, |h| h.status.clone())
    }

    /// Called whenever `share_network` or `network_share_mode` changes on `host` (#39/#35).
    pub(crate) fn on_network_setting_changed(&mut self, host: &str) {
        let Some(machine) = self.config.machine(host).cloned() else {
            return;
        };
        self.net_ui.mode_change_notice.insert(
            host.to_owned(),
            ModeChangeNotice {
                share_enabled: machine.share_network,
                mode: machine.network_share_mode,
            },
        );
        if !machine.share_network || machine.network_share_mode != NetworkShareMode::Auto {
            self.net_ui.invalidate_host(host);
        } else {
            #[cfg(unix)]
            self.probe_net_helper(host);
        }
    }

    /// Low-frequency (~1 Hz) sampling of data-plane traffic counters while the
    /// Connections & Ports drawer is visible (#40). Zero per-packet IPC.
    pub(crate) fn tick_network_ui(&mut self) {
        #[cfg(unix)]
        if self.tools_open {
            let host = self
                .tools_machine
                .clone()
                .unwrap_or_else(|| self.config.active_page().machine_id.clone());
            let now = Instant::now();
            if let Some(snap) = self.hosts.share_traffic(&host) {
                self.net_ui
                    .traffic
                    .entry(host)
                    .or_default()
                    .update(snap, now);
            } else if let Some(sampler) = self.net_ui.traffic.get_mut(&host) {
                sampler.clear();
            }
        }
    }

    /// Latest low-frequency traffic snapshot and computed throughput for `host` (#40).
    pub fn host_traffic(&self, host: &str) -> Option<(TrafficSnapshot, TrafficRates)> {
        let sampler = self.net_ui.traffic.get(host)?;
        sampler.last_sampled?;
        Some((sampler.snapshot, sampler.rates))
    }

    /// Whether a background tab containing terminal `id` has an active network anomaly (#39/#40).
    pub fn tab_has_network_anomaly(&self, id: usize) -> bool {
        self.focused_id() != Some(id) && self.terminal_network_state(id).has_background_anomaly()
    }

    pub fn toggle_manual_forward_form(&mut self) {
        self.net_ui.forward_form_open = !self.net_ui.forward_form_open;
        self.net_ui.forward_error = None;
    }

    /// Parses a user-entered remote forward target: bare port (`5432` -> `127.0.0.1:5432`),
    /// `host:port`, or bracketed IPv6 `[::1]:8000`.
    pub fn parse_forward_target(raw: &str) -> Option<(String, u16)> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(port) = trimmed.parse::<u16>() {
            return (port > 0).then(|| ("127.0.0.1".to_owned(), port));
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            let (host, tail) = rest.split_once("]:")?;
            let port = tail.trim().parse::<u16>().ok().filter(|&p| p > 0)?;
            return (!host.trim().is_empty()).then(|| (host.trim().to_owned(), port));
        }
        let (host, port_str) = trimmed.rsplit_once(':')?;
        let host = host.trim();
        if host.is_empty() || host.contains(char::is_whitespace) || host.contains(':') {
            return None;
        }
        let port = port_str.trim().parse::<u16>().ok().filter(|&p| p > 0)?;
        Some((host.to_owned(), port))
    }

    /// Creates a pinned manual port forward for `machine_id` from the Connections drawer form.
    pub fn submit_manual_forward(&mut self, machine_id: &str) -> bool {
        use retty_net::forward::{Connector, SshConnector, TcpConnector};
        use std::sync::Arc;

        self.net_ui.forward_error = None;
        let Some((remote_host, remote_port)) =
            Self::parse_forward_target(&self.net_ui.forward_remote.text)
        else {
            self.net_ui.forward_error = Some(tr!("tools.forwardInvalidTarget").to_owned());
            return false;
        };
        let local_raw = self.net_ui.forward_local.text.trim();
        let local_port = if local_raw.is_empty() {
            None
        } else {
            match local_raw.parse::<u16>().ok().filter(|&p| p > 0) {
                Some(p) => Some(p),
                None => {
                    self.net_ui.forward_error = Some(tr!("tools.forwardInvalidLocal").to_owned());
                    return false;
                }
            }
        };
        let Some(machine) = self.config.machine(machine_id).cloned() else {
            self.net_ui.forward_error = Some(tr!("machine.missing").to_owned());
            return false;
        };
        let connector: Arc<dyn Connector> = if machine.is_local() {
            Arc::new(TcpConnector)
        } else {
            #[cfg(unix)]
            let hosted = machine
                .remote_daemon
                .then(|| self.hosts.network(&machine.id))
                .flatten();
            #[cfg(not(unix))]
            let hosted: Option<Arc<dyn Connector>> = None;
            if let Some(net) = hosted {
                net
            } else if let Some(destination) = machine.destination() {
                Arc::new(SshConnector {
                    destination,
                    port: machine.port,
                    identity_file: machine.identity_file.clone(),
                    control_path: machine.control_path(),
                })
            } else {
                self.net_ui.forward_error = Some(tr!("deploy.destination").to_owned());
                return false;
            }
        };
        match self.forwards.ensure_custom(
            &machine.id,
            connector,
            &remote_host,
            remote_port,
            local_port,
            true,
        ) {
            Ok(mapping) => {
                let url = format!("http://127.0.0.1:{}/", mapping.local_port);
                self.forward_urls.insert(mapping.id, url);
                self.net_ui.forward_remote = rune::TextEdit::new("");
                self.net_ui.forward_local = rune::TextEdit::new("");
                self.net_ui.forward_form_open = false;
                self.net_ui.forward_error = None;
                self.acknowledge(tr!(
                    "links.forwarded",
                    name = machine.name,
                    host = remote_host,
                    port = remote_port,
                    local = mapping.local_port
                ));
                true
            }
            Err(error) => {
                self.net_ui.forward_error = Some(tr!("links.forwardError", error = error));
                false
            }
        }
    }
}
