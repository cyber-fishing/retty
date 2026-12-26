//! Saved definitions (machines and work pages) and the runtime state that lets Retty find its
//! terminals again after a restart.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use retty_net::share::NetworkShare;
use rune_i18n::I18n;
use serde::{Deserialize, Serialize};

use crate::core::network_mode::NetworkShareMode;
use crate::terminal::{TerminalTarget, default_shell, ssh_control_path};

pub const PRIMARY_ROUTE_ID: &str = "primary";

/// How a multi-route machine selects among its configured access routes.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RoutePolicy {
    /// Follow the configured order (primary, then backups), using fast parallel
    /// reachability pre-probing so unreachable routes are skipped immediately.
    #[default]
    Priority,
    /// Prefer the lowest-latency reachable route across all configured routes.
    Fastest,
}

impl RoutePolicy {
    fn is_default(&self) -> bool {
        *self == Self::Priority
    }
}

/// Zero-trust blind public relay ("mirror reflection") endpoint.
/// Desktop OpenSSH connects via `ProxyCommand` through `server` to `node`,
/// while the target intranet server registers outbound with the same `token`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayRoute {
    /// Optional ID of an existing Retty SSH machine acting as the Jump/Relay Server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_machine_id: Option<String>,
    /// Public relay server address `host[:port]` (defaults to `:7443`).
    pub server: String,
    /// Registered node ID of the target server on the relay.
    pub node: String,
    /// Shared HMAC-SHA256 authentication token (never sent in plaintext).
    pub token: String,
}

impl RelayRoute {
    pub fn is_valid(&self) -> bool {
        retty_net::relay::valid_server_addr(&self.server)
            && retty_net::relay::valid_node_id(&self.node)
            && !self.token.trim().is_empty()
    }
}

/// An alternate tunnel/route reaching the same logical server (e.g., Tailscale IP,
/// LAN IP, an `~/.ssh/config` jump/tunnel alias, or a blind public relay).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Route {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayRoute>,
}

#[cfg(test)]
impl Route {
    pub fn new(label: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            id: unique_id("route"),
            label: label.into(),
            host: host.into(),
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
            relay: None,
        }
    }

    pub fn relay(
        label: impl Into<String>,
        host: impl Into<String>,
        server: impl Into<String>,
        node: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        Self {
            id: unique_id("route"),
            label: label.into(),
            host: host.into(),
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
            relay: Some(RelayRoute {
                jump_machine_id: None,
                server: server.into(),
                node: node.into(),
                token: token.into(),
            }),
        }
    }
}

/// A concrete SSH route ready to probe or connect, with inherited machine defaults applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRoute {
    pub id: String,
    pub label: String,
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<PathBuf>,
    pub proxy_jump: Option<String>,
    pub relay: Option<RelayRoute>,
}

impl ResolvedRoute {
    pub fn destination(&self) -> String {
        match self.user.as_deref() {
            Some(user) if !user.is_empty() => format!("{user}@{}", self.host),
            _ => self.host.clone(),
        }
    }

    pub fn display_label(&self, messages: &I18n) -> String {
        if !self.label.trim().is_empty() {
            self.label.clone()
        } else if let Some(relay) = &self.relay {
            format!("{} ({})", tr!(@get messages, "route.relay"), relay.node)
        } else if !self.host.is_empty() {
            self.host.clone()
        } else {
            tr!(@get messages, "route.primary").to_owned()
        }
    }

    /// Short address line shown under each route in the tools drawer.
    pub fn target_summary(&self) -> String {
        if let Some(relay) = &self.relay {
            return format!("relay://{} · {}", relay.server, relay.node);
        }
        let mut target = self.destination();
        if let Some(port) = self.port {
            target.push_str(&format!(":{port}"));
        }
        if let Some(jump) = self.proxy_jump.as_deref().filter(|j| !j.is_empty()) {
            target.push_str(&format!(" · via {jump}"));
        }
        target
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub name: String,
    /// Missing in older configs. Only infer defaults for the original local IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_name: Option<bool>,
    /// SSH host. `None` means this computer.
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub identity_file: Option<PathBuf>,
    /// Optional SSH ProxyJump (`-J`) for this host/route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
    /// Optional blind public relay transport for this machine/route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayRoute>,
    /// Auto-managed shared token when this machine acts as a Jump/Relay Server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    /// Access channels (direct LAN/public/Tailscale IP, SSH ProxyJump, or jump-server relay)
    /// reaching this server. When `unified_routes` is true, every channel lives here as an
    /// equal, nameable entry with no privileged primary tier.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<Route>,
    /// True once this machine's channels have been migrated into the flat equal `routes` list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unified_routes: bool,
    /// Automatic route selection strategy when multiple routes are configured.
    #[serde(default, skip_serializing_if = "RoutePolicy::is_default")]
    pub route_policy: RoutePolicy,
    /// Program for local terminals. Defaults to `$SHELL`.
    #[serde(default)]
    pub shell: Option<String>,
    /// Starting directory for new work pages on this machine.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Let remote programs reach the network through this computer (reverse SOCKS over SSH).
    #[serde(default)]
    pub share_network: bool,
    /// Transparent network driver mode when `share_network` is enabled (`auto`: Linux cgroup v2
    /// eBPF -> env fallback; `env`: env proxy vars only; `tun`: explicit Phase-2 rootless TUN).
    #[serde(default, skip_serializing_if = "NetworkShareMode::is_default")]
    pub network_share_mode: NetworkShareMode,
    /// Older configurations used ordinary SSH. Only newly added hosts opt into installation.
    #[serde(default)]
    pub remote_daemon: bool,
}

impl Machine {
    pub fn local() -> Self {
        Self {
            id: "local".into(),
            name: tr!("machine.local").into(),
            default_name: None,
            host: None,
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
            relay: None,
            relay_token: None,
            routes: Vec::new(),
            unified_routes: false,
            route_policy: RoutePolicy::Priority,
            shell: None,
            cwd: None,
            share_network: false,
            network_share_mode: NetworkShareMode::Auto,
            remote_daemon: false,
        }
    }

    /// A new SSH machine with a unique id.
    pub fn ssh(name: &str, host: &str) -> Self {
        Self {
            id: unique_id("machine"),
            name: name.to_owned(),
            host: Some(host.to_owned()),
            remote_daemon: cfg!(unix),
            ..Self::local()
        }
    }

    pub fn display_name(&self, messages: &I18n) -> &str {
        if self.is_local() && self.default_name.unwrap_or(self.id == "local") {
            return crate::i18n::default_label(&self.name, messages, "machine.local");
        }
        &self.name
    }

    pub fn is_local(&self) -> bool {
        self.host.as_deref().is_none_or(str::is_empty) && self.routes.is_empty()
    }

    pub fn has_multiple_routes(&self) -> bool {
        !self.is_local() && self.all_routes().len() > 1
    }

    /// Ordered access channels for this machine. In unified mode (`unified_routes == true`),
    /// every channel is stored equally in `self.routes` with its own optional name and order.
    /// Legacy configs (`unified_routes == false`) continue prepending the top-level endpoint.
    pub fn all_routes(&self) -> Vec<ResolvedRoute> {
        let fallback_host = self
            .routes
            .iter()
            .find_map(|r| (!r.host.trim().is_empty()).then(|| r.host.clone()))
            .or_else(|| self.host.as_ref().filter(|h| !h.is_empty()).cloned());

        if self.unified_routes && !self.routes.is_empty() {
            let mut list = Vec::with_capacity(self.routes.len());
            for route in &self.routes {
                let route_host = if !route.host.trim().is_empty() {
                    route.host.clone()
                } else if let Some(relay) = route.relay.as_ref().filter(|r| r.is_valid()) {
                    fallback_host.clone().unwrap_or_else(|| relay.node.clone())
                } else {
                    continue;
                };
                list.push(ResolvedRoute {
                    id: route.id.clone(),
                    label: route.label.clone(),
                    host: route_host,
                    user: route.user.clone().or_else(|| self.user.clone()),
                    port: route.port.or(self.port),
                    identity_file: route
                        .identity_file
                        .clone()
                        .or_else(|| self.identity_file.clone()),
                    proxy_jump: if route.relay.is_some() {
                        None
                    } else {
                        route.proxy_jump.clone().or_else(|| self.proxy_jump.clone())
                    },
                    relay: route.relay.clone(),
                });
            }
            return list;
        }

        let Some(host) = self.host.as_ref().filter(|h| !h.is_empty()) else {
            return Vec::new();
        };
        let mut list = Vec::with_capacity(1 + self.routes.len());
        list.push(ResolvedRoute {
            id: PRIMARY_ROUTE_ID.to_owned(),
            label: String::new(),
            host: host.clone(),
            user: self.user.clone(),
            port: self.port,
            identity_file: self.identity_file.clone(),
            proxy_jump: self.proxy_jump.clone(),
            relay: self.relay.clone(),
        });
        for route in &self.routes {
            let route_host = if !route.host.trim().is_empty() {
                route.host.clone()
            } else if route.relay.as_ref().is_some_and(RelayRoute::is_valid) {
                // Relay route with empty host inherits the primary SSH host so
                // OpenSSH checks the exact same known_hosts entry.
                host.clone()
            } else {
                continue;
            };
            list.push(ResolvedRoute {
                id: route.id.clone(),
                label: route.label.clone(),
                host: route_host,
                user: route.user.clone().or_else(|| self.user.clone()),
                port: route.port.or(self.port),
                identity_file: route
                    .identity_file
                    .clone()
                    .or_else(|| self.identity_file.clone()),
                proxy_jump: if route.relay.is_some() {
                    None
                } else {
                    route.proxy_jump.clone().or_else(|| self.proxy_jump.clone())
                },
                relay: route.relay.clone(),
            });
        }
        list
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn route_by_id(&self, id: &str) -> Option<ResolvedRoute> {
        self.all_routes().into_iter().find(|r| r.id == id)
    }

    /// Returns a copy of this machine targeting `route`, preserving its logical
    /// identity (`id`, `name`, `share_network`, `remote_daemon`).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn with_route(&self, route: &ResolvedRoute) -> Self {
        let mut copy = self.clone();
        copy.host = Some(route.host.clone());
        copy.user = route.user.clone();
        copy.port = route.port;
        copy.identity_file = route.identity_file.clone();
        copy.proxy_jump = if route.relay.is_some() {
            None
        } else {
            route.proxy_jump.clone()
        };
        copy.relay = route.relay.clone();
        copy
    }

    pub fn destination(&self) -> Option<String> {
        if self.unified_routes
            && let Some(first) = self.all_routes().into_iter().next()
        {
            return Some(first.destination());
        }
        self.host
            .as_ref()
            .filter(|host| !host.is_empty())
            .map(|host| match self.user.as_deref() {
                Some(user) if !user.is_empty() => format!("{user}@{host}"),
                _ => host.clone(),
            })
    }

    pub fn control_path(&self) -> PathBuf {
        // A changed account or relay must never reuse the previous destination's master.
        ssh_control_path(&format!(
            "{}:{:?}:{:?}:{:?}:{:?}:{}",
            self.id,
            self.destination(),
            self.port,
            self.identity_file,
            self.relay.as_ref().map(|r| (&r.server, &r.node)),
            retty_net::compression_option()
        ))
    }

    pub fn target(&self) -> TerminalTarget {
        match self.destination() {
            Some(destination) => {
                let share = self.network_share();
                TerminalTarget::Ssh {
                    destination,
                    port: self.port,
                    identity_file: self.identity_file.clone(),
                    control_path: self.control_path(),
                    // Plain SSH asks its authenticated ControlMaster separately.
                    // Passing -R here would make a later acknowledgement ambiguous.
                    extra_args: Vec::new(),
                    remote_env: share.as_ref().map(NetworkShare::env).unwrap_or_default(),
                }
            }
            None => TerminalTarget::Local {
                shell: self.shell.clone().unwrap_or_else(default_shell),
            },
        }
    }

    /// The reverse multi-protocol proxy entry remote programs use when network sharing is on.
    pub fn network_share(&self) -> Option<NetworkShare> {
        (cfg!(unix) && self.share_network && !self.is_local())
            .then(|| NetworkShare::for_machine(&self.id))
    }

    /// Environment passed to hosted remote daemon sessions when network sharing is on,
    /// including `RETTY_NET_MODE`, `RETTY_NET_UPSTREAM`, and optional `RETTY_NET_GENERATION`
    /// so `retty-daemon` can transparently upgrade to Linux cgroup v2 eBPF or fall back to
    /// env proxy vars while recording exact per-session upstream binding.
    #[cfg(test)]
    pub fn network_share_env(&self) -> Vec<(String, String)> {
        self.network_share_env_with_generation(0)
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn network_share_env_with_generation(&self, generation: u64) -> Vec<(String, String)> {
        let Some(share) = self.network_share() else {
            return Vec::new();
        };
        let mut env = share.env();
        let mode = match self.network_share_mode {
            NetworkShareMode::Auto => "auto",
            NetworkShareMode::Tun => "tun",
            NetworkShareMode::Env => "env",
        };
        env.push(("RETTY_NET_MODE".into(), mode.into()));
        env.push(("RETTY_NET_UPSTREAM".into(), share.listen_spec()));
        if generation > 0 {
            env.push(("RETTY_NET_GENERATION".into(), generation.to_string()));
        }
        env
    }

    /// Where new work pages start: the configured directory, else home (`~` remotely).
    pub fn default_cwd(&self) -> PathBuf {
        match &self.cwd {
            Some(cwd) => cwd.clone(),
            None if self.is_local() => home_dir(),
            None => PathBuf::from("~"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkPage {
    pub id: String,
    pub name: String,
    /// Missing in older configs. Only infer defaults for the original local IDs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_name: Option<bool>,
    pub machine_id: String,
    /// Root directory new terminals in this page start in.
    pub cwd: PathBuf,
    /// Environment variables set in every new terminal of this page.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Commands typed into every new terminal after it starts (e.g. activating a virtualenv).
    #[serde(default)]
    pub init: Vec<String>,
}

impl WorkPage {
    pub fn default_for(machine: &Machine) -> Self {
        Self {
            default_name: Some(true),
            ..Self::new(tr!("workspace.default"), machine)
        }
    }

    // A machine's ungrouped tabs still need a stable owner for daemon restore.
    // Never hide a user name, even if someone edited a generated entry in JSON.
    pub fn is_root(&self) -> bool {
        self.default_name
            .unwrap_or(self.id == "page-1" && self.machine_id == "local")
            && matches!(
                self.name.as_str(),
                "General" | "常用" | "Terminal" | "临时终端"
            )
    }

    pub fn display_name(&self, messages: &I18n) -> &str {
        if self.is_root() {
            return tr!(@get messages, "workspace.default");
        }
        &self.name
    }

    pub fn set_name(&mut self, name: String) {
        if self.display_name(&crate::i18n::APP) != name {
            self.name = name;
            self.default_name = Some(false);
        }
    }

    pub fn new(name: &str, machine: &Machine) -> Self {
        Self {
            id: unique_id("page"),
            name: name.to_owned(),
            default_name: None,
            machine_id: machine.id.clone(),
            cwd: machine.default_cwd(),
            env: BTreeMap::new(),
            init: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub machines: Vec<Machine>,
    pub pages: Vec<WorkPage>,
    pub active_page_id: String,
    /// Host local terminals in the Retty daemon so they survive closing the window.
    pub persist_sessions: bool,
    pub appearance: crate::appearance::Appearance,
    /// Terminal font size in points.
    pub font_size: f32,
    /// Minutes an unused port forward is kept before it is closed.
    pub forward_idle_minutes: u64,
    pub reduce_motion: bool,
    pub show_tray: bool,
    pub notify_hud: bool,
    pub notify_sound: bool,
    pub notify_delay_secs: u64,
    #[serde(
        default,
        skip_serializing_if = "crate::core::notify::NotifyScope::is_default"
    )]
    pub notify_scope: crate::core::notify::NotifyScope,
    #[serde(
        default,
        skip_serializing_if = "crate::notify::push::NotifyPushConfig::is_default"
    )]
    pub notify_push: crate::notify::push::NotifyPushConfig,
    pub allow_clipboard: bool,
    pub copy_on_select: bool,
    pub confirm_paste: bool,
    pub auto_receive: bool,
    pub auto_check_updates: bool,
    /// Enable Agent adaptation (Scratchpad, hook bindings, live `PREFS.md` sync).
    /// Defaults to `false` (pure terminal mode).
    pub agent_integration: bool,
    /// Automatically open the Scratchpad when an Agent binds to the focused terminal.
    pub auto_open_scratchpad: bool,
    /// Show the non-intrusive bottom-right network status floating pill inside remote terminal panes.
    pub show_network_badge: bool,
    /// Automatically rebuild remote sessions reported as missing after a remote host reboot.
    pub auto_rebuild_missing_remote: bool,
    /// Automatically run saved reboot resume commands instead of showing a manual Resume button.
    pub auto_resume_sessions: bool,
    /// User's live Reply Preferences synced to local & remote daemons (`PREFS.md`).
    /// `None` uses the built-in localized default preset; `Some("")` explicitly disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_prefs: Option<String>,
    /// User-customized application keyboard shortcuts (only non-default overrides are stored).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shortcuts: BTreeMap<crate::shortcuts::ShortcutAction, crate::shortcuts::KeyBinding>,
}

pub const DEFAULT_FONT_SIZE: f32 = 14.0;

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            machines: vec![Machine::local()],
            pages: vec![WorkPage {
                id: "page-1".into(),
                ..WorkPage::default_for(&Machine::local())
            }],
            active_page_id: "page-1".into(),
            persist_sessions: cfg!(unix),
            appearance: Default::default(),
            font_size: DEFAULT_FONT_SIZE,
            forward_idle_minutes: 15,
            reduce_motion: false,
            show_tray: cfg!(target_os = "macos"),
            notify_hud: true,
            notify_sound: true,
            notify_delay_secs: crate::core::notify::DEFAULT_SETTLE_DELAY_SECS,
            notify_scope: crate::core::notify::NotifyScope::All,
            notify_push: Default::default(),
            allow_clipboard: true,
            copy_on_select: false,
            confirm_paste: true,
            auto_receive: true,
            auto_check_updates: true,
            agent_integration: false,
            auto_open_scratchpad: false,
            show_network_badge: true,
            auto_rebuild_missing_remote: false,
            auto_resume_sessions: false,
            reply_prefs: None,
            shortcuts: BTreeMap::new(),
        }
    }
}

pub fn default_reply_prefs(messages: &I18n) -> String {
    tr!(@get messages, "scratchpad.defaultReplyPrefs").to_owned()
}

impl AppConfig {
    pub fn effective_reply_prefs(&self, messages: &I18n) -> String {
        match &self.reply_prefs {
            Some(custom) => custom.clone(),
            None => default_reply_prefs(messages),
        }
    }

    pub fn load_from(path: &Path) -> io::Result<Self> {
        let mut config: Self = read_json(path)?;
        config.repair();
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_json(path, self)
    }

    pub fn repair(&mut self) {
        if self.machines.is_empty() {
            self.machines.push(Machine::local());
        }
        let mut seen = std::collections::HashSet::new();
        self.machines
            .retain(|machine| seen.insert(machine.id.clone()));
        for machine in &mut self.machines {
            if machine.is_local() {
                machine.routes.clear();
                machine.unified_routes = false;
                machine.proxy_jump = None;
                machine.relay = None;
                machine.relay_token = None;
                continue;
            }
            let mut route_ids = std::collections::HashSet::new();
            if !machine.unified_routes {
                route_ids.insert(PRIMARY_ROUTE_ID.to_owned());
            }
            machine.routes.retain(|route| {
                !route.host.trim().is_empty()
                    || route.relay.as_ref().is_some_and(RelayRoute::is_valid)
            });
            for route in &mut machine.routes {
                if route.id.trim().is_empty() || !route_ids.insert(route.id.clone()) {
                    route.id = unique_id("route");
                    route_ids.insert(route.id.clone());
                }
            }
            if machine.unified_routes && machine.routes.is_empty() {
                machine.unified_routes = false;
            }
        }
        let machines = &self.machines;
        self.pages
            .retain(|page| machines.iter().any(|machine| machine.id == page.machine_id));
        let mut seen = std::collections::HashSet::new();
        self.pages.retain(|page| seen.insert(page.id.clone()));
        if !self.machines.iter().any(Machine::is_local) {
            let mut local = Machine::local();
            if self.machine(&local.id).is_some() {
                local.id = unique_id("local");
            }
            self.machines.insert(0, local);
        }
        let local = self.machines.iter().find(|m| m.is_local()).unwrap();
        if !self.pages.iter().any(|p| p.machine_id == local.id) {
            self.pages.push(WorkPage::default_for(local));
        }
        // Retain duplicate legacy contexts as ordinary, reachable Pages.
        let mut roots = std::collections::HashSet::new();
        for page in &mut self.pages {
            if page.is_root() && !roots.insert(page.machine_id.clone()) {
                page.default_name = Some(false);
            }
        }
        self.appearance.fonts.repair();
        if !(8.0..=32.0).contains(&self.font_size) {
            self.font_size = DEFAULT_FONT_SIZE;
        }
        self.forward_idle_minutes = self.forward_idle_minutes.clamp(1, 24 * 60);
        self.notify_delay_secs = self.notify_delay_secs.min(60);
        self.notify_push.normalize();
        if !self.pages.iter().any(|page| page.id == self.active_page_id) {
            // A stale ID (including deletion) must never start a different
            // SSH destination just because it is first in the saved list.
            let fallback = self
                .pages
                .iter()
                .find(|p| p.machine_id == local.id)
                .unwrap();
            self.active_page_id.clone_from(&fallback.id);
        }
    }

    pub fn machine(&self, id: &str) -> Option<&Machine> {
        self.machines.iter().find(|machine| machine.id == id)
    }

    pub fn page(&self, id: &str) -> Option<&WorkPage> {
        self.pages.iter().find(|page| page.id == id)
    }

    pub fn active_page(&self) -> &WorkPage {
        self.page(&self.active_page_id)
            .unwrap_or_else(|| &self.pages[0])
    }

    pub fn pages_of<'a>(&'a self, machine_id: &'a str) -> impl Iterator<Item = &'a WorkPage> + 'a {
        self.pages
            .iter()
            .filter(move |page| page.machine_id == machine_id)
    }

    /// Adds a page on `machine_id`, makes it active and returns its id.
    pub fn new_page(&mut self, machine_id: &str) -> Option<String> {
        let machine = self.machine(machine_id)?.clone();
        let taken: Vec<&str> = self.pages.iter().map(|page| page.name.as_str()).collect();
        let name = (1..)
            .map(|number| tr!("workspace.number", number = number))
            .find(|name| !taken.contains(&name.as_str()))
            .expect("an unused name exists");
        let page = WorkPage::new(&name, &machine);
        let id = page.id.clone();
        // Keep pages grouped: insert after the machine's last page.
        let at = self
            .pages
            .iter()
            .rposition(|page| page.machine_id == machine.id)
            .map_or(self.pages.len(), |index| index + 1);
        self.pages.insert(at, page);
        self.active_page_id.clone_from(&id);
        Some(id)
    }

    pub fn rename_page(&mut self, id: &str, name: &str) -> bool {
        let name = name.trim();
        match self.pages.iter_mut().find(|page| page.id == id) {
            Some(page) if !name.is_empty() => {
                page.set_name(name.to_owned());
                true
            }
            _ => false,
        }
    }

    /// Moves a page up (negative) or down among the pages of its machine.
    pub fn move_page(&mut self, id: &str, delta: isize) -> bool {
        let Some(index) = self.pages.iter().position(|page| page.id == id) else {
            return false;
        };
        let machine = self.pages[index].machine_id.clone();
        let siblings: Vec<usize> = (0..self.pages.len())
            .filter(|i| self.pages[*i].machine_id == machine && !self.pages[*i].is_root())
            .collect();
        let Some(at) = siblings.iter().position(|i| *i == index) else {
            return false;
        };
        let target = at as isize + delta;
        if target < 0 || target >= siblings.len() as isize {
            return false;
        }
        self.pages.swap(index, siblings[target as usize]);
        true
    }

    /// Adds or replaces a machine (matched by id).
    pub fn upsert_machine(&mut self, machine: Machine) {
        match self.machines.iter_mut().find(|m| m.id == machine.id) {
            Some(existing) => *existing = machine,
            None => self.machines.push(machine),
        }
    }

    /// Removes a remote machine and its pages. The local machine stays.
    pub fn remove_machine(&mut self, id: &str) -> Vec<String> {
        if self.machine(id).is_none_or(Machine::is_local) {
            return Vec::new();
        }
        self.machines.retain(|machine| machine.id != id);
        let removed: Vec<String> = self
            .pages
            .iter()
            .filter(|page| page.machine_id == id)
            .map(|page| page.id.clone())
            .collect();
        self.pages.retain(|page| page.machine_id != id);
        self.repair();
        removed
    }

    /// Removes a page. The last page of all can't be removed.
    pub fn remove_page(&mut self, id: &str) -> bool {
        if self.pages.len() <= 1 {
            return false;
        }
        let Some(index) = self.pages.iter().position(|page| page.id == id) else {
            return false;
        };
        let removed = self.pages.remove(index);
        if self.active_page_id == id {
            if let Some(sibling) = self
                .pages
                .iter()
                .enumerate()
                .filter(|(_, p)| p.machine_id == removed.machine_id)
                .min_by_key(|(at, _)| at.abs_diff(index))
                .map(|(_, p)| p)
            {
                self.active_page_id.clone_from(&sibling.id);
            } else {
                self.repair();
            }
        }
        true
    }
}

pub const MAX_RESUME_CMD_BYTES: usize = 512;

/// Validates an optional single-line shell command used to resume a terminal after a reboot.
/// Rejects control characters (including `\r`, `\n`, `\0`, ESC) and commands exceeding 512 bytes.
pub fn sanitize_resume_cmd(raw: &str) -> Result<Option<String>, &'static str> {
    if raw.chars().any(char::is_control) {
        return Err("control");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_RESUME_CMD_BYTES {
        return Err("length");
    }
    Ok(Some(trimmed.to_owned()))
}

/// Persisted single-line command that can safely resume a recreated terminal after a reboot.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SessionResume {
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

/// Sanitized non-sensitive runtime environment delta captured from an Agent process.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CapturedRuntimeEnv {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub path_prepend: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub redacted_count: usize,
}

impl CapturedRuntimeEnv {
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.path_prepend.is_empty() && self.vars.is_empty() && self.redacted_count == 0
    }

    pub fn entry_count(&self) -> usize {
        self.vars.len() + usize::from(!self.path_prepend.is_empty())
    }

    /// Produces a safe `(KEY, VALUE)` list for injecting into a recreated PTY's environment.
    pub fn to_spawn_env(&self, base_path: Option<&str>) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .vars
            .iter()
            .filter(|(k, v)| {
                !k.starts_with("RETTY_")
                    && k.as_str() != "PATH"
                    && !v.is_empty()
                    && !v.chars().any(char::is_control)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !self.path_prepend.is_empty() {
            let mut merged: Vec<&str> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for entry in &self.path_prepend {
                let t = entry.trim();
                if !t.is_empty() && !t.contains(':') && seen.insert(t) {
                    merged.push(t);
                }
            }
            if let Some(base) = base_path {
                for entry in base.split(':').filter(|s| !s.is_empty()) {
                    if seen.insert(entry) {
                        merged.push(entry);
                    }
                }
            }
            if !merged.is_empty() {
                out.push(("PATH".into(), merged.join(":")));
            }
        }
        out
    }
}

/// Captured live context streamed from a registered Agent for freeze/thaw recovery.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentFreezeContext {
    pub cwd: Option<PathBuf>,
    pub runtime_env: Option<CapturedRuntimeEnv>,
}

impl AgentFreezeContext {
    #[cfg(unix)]
    pub fn from_daemon(
        cwd: Option<String>,
        env: Option<retty_daemon::CapturedEnv>,
    ) -> Option<Self> {
        let cwd = cwd.filter(|s| !s.trim().is_empty()).map(PathBuf::from);
        let runtime_env = env.map(|e| CapturedRuntimeEnv {
            path_prepend: e.path_prepend,
            vars: e.vars,
            redacted_count: e.redacted_count,
        });
        (cwd.is_some() || runtime_env.as_ref().is_some_and(|e| !e.is_empty()))
            .then_some(Self { cwd, runtime_env })
    }
}

/// One tab saved inside a Desktop freeze snapshot (`freeze.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FrozenTab {
    pub page_id: String,
    pub host: String,
    pub cwd: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_cmd: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_agent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_env: Option<CapturedRuntimeEnv>,
}

/// Atomic workspace snapshot written by `Storage` during an explicit Freeze or shutdown fallback.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct FreezeSnapshot {
    pub version: u32,
    pub freeze_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_host: Option<String>,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_page_id: Option<String>,
    pub tabs: Vec<FrozenTab>,
}

const MAX_FREEZE_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;

impl FreezeSnapshot {
    pub fn summary(&self) -> crate::core::freeze::FrozenSummary {
        let agent_count = self.tabs.iter().filter(|t| t.is_agent).count();
        let plain_count = self.tabs.len().saturating_sub(agent_count);
        crate::core::freeze::FrozenSummary {
            freeze_id: self.freeze_id,
            scope: match &self.scope_host {
                Some(host) => crate::core::freeze::FreezeScope::Host(host.clone()),
                None => crate::core::freeze::FreezeScope::Workspace,
            },
            created_at_secs: self.created_at,
            agent_count,
            plain_count,
        }
    }

    pub fn load_from(path: &Path) -> io::Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => {
                if bytes.len() > MAX_FREEZE_SNAPSHOT_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "freeze.json exceeds 2 MiB; refusing to overwrite",
                    ));
                }
                let parsed: Self = serde_json::from_slice(&bytes).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "freeze.json is corrupted; refusing to overwrite",
                    )
                })?;
                Ok(Some(parsed))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_json(path, self)
    }
}

/// User-owned presentation state for one terminal. Automatic OSC titles remain
/// runtime data and are deliberately not persisted.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TabMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Optional explicit single-line shell command to resume this tab after a reboot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_cmd: Option<String>,
}

impl TabMetadata {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// Which daemon sessions belong to which page, and how the page was laid out.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PageRuntime {
    /// Daemon session ids in tab order.
    pub sessions: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parked: Vec<String>,
    pub active: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<crate::split::Group<String>>,
    /// Custom titles, pin state, and optional reboot commands, keyed like `sessions` by daemon id.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tab_meta: BTreeMap<String, TabMetadata>,
    /// Last known working directory per saved session id, used to recreate tabs in place after a reboot.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub session_cwds: BTreeMap<String, PathBuf>,
    /// Optional safe resume command per saved session id (from tab `restart_cmd` or Agent `resume_cmd`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub session_resumes: BTreeMap<String, SessionResume>,
    // Fields written by two-pane releases, kept for migration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub focus_secondary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden_secondary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split_percent: Option<u8>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuntimeState {
    pub pages: BTreeMap<String, PageRuntime>,
    pub collapsed: Vec<String>,
    pub sidebar_open: Option<bool>,
    pub tools_open: bool,
}

impl RuntimeState {
    pub fn load_from(path: &Path) -> io::Result<Self> {
        read_json(path)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_json(path, self)
    }
}

fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e),
    }
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|error| io::Error::other(error.to_string()))?;
    // A unique 0600 sibling also avoids following a stale .tmp symlink.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map(|_| ()).map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub fn home_dir() -> PathBuf {
    #[cfg(not(test))]
    {
        static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        HOME.get_or_init(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
        })
        .clone()
    }
    #[cfg(test)]
    {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("RETTY_CONFIG_DIR") {
        return PathBuf::from(path);
    }
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(path).join("Retty");
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("retty")
}

pub fn unique_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{millis:x}{count:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_a_local_machine_and_page() {
        let config = AppConfig::default();
        assert_eq!(config.machines, vec![Machine::local()]);
        assert_eq!(config.pages.len(), 1);
        assert_eq!(config.pages[0].machine_id, "local");
        assert!(config.pages[0].is_root());
        assert_eq!(config.persist_sessions, cfg!(unix));
    }

    #[test]
    fn generated_contexts_do_not_hide_renamed_or_duplicate_legacy_pages() {
        let mut cfg = AppConfig::default();
        for name in ["常用", "General", "Edited by hand"] {
            let mut page = WorkPage::default_for(&cfg.machines[0]);
            page.name = name.into();
            cfg.pages.push(page);
        }
        let mut named = WorkPage::new("General", &cfg.machines[0]);
        named.default_name = Some(false);
        cfg.pages.push(named);
        cfg.repair();
        assert_eq!(cfg.pages.len(), 5);
        assert_eq!(cfg.pages.iter().filter(|p| p.is_root()).count(), 1);
        assert!(!cfg.move_page("page-1", 1));
        assert!(cfg.pages.iter().skip(1).all(|p| !p.is_root()));
        let mut old = AppConfig::default();
        old.pages[0].default_name = None;
        old.pages[0].name = "Custom".into();
        old.repair();
        assert!(!old.pages[0].is_root());
    }

    #[test]
    fn machine_builds_an_ssh_destination_and_target() {
        let mut machine = Machine::local();
        machine.id = "gpu".into();
        machine.host = Some("example.test".into());
        machine.user = Some("dev".into());
        assert_eq!(machine.destination().as_deref(), Some("dev@example.test"));
        assert!(!machine.is_local());
        assert!(matches!(machine.target(), TerminalTarget::Ssh { .. }));
        assert_eq!(machine.default_cwd(), PathBuf::from("~"));
    }

    #[test]
    fn repair_drops_orphans_and_fixes_the_active_page() {
        let mut config = AppConfig {
            machines: vec![],
            pages: vec![WorkPage {
                id: "orphan".into(),
                machine_id: "gone".into(),
                ..WorkPage::new("Orphan", &Machine::local())
            }],
            active_page_id: "missing".into(),
            persist_sessions: false,
            font_size: 100.0,
            forward_idle_minutes: 0,
            ..AppConfig::default()
        };
        config.repair();
        assert_eq!(config.machines, vec![Machine::local()]);
        assert_eq!(config.pages.len(), 1);
        assert_eq!(config.active_page_id, config.pages[0].id);
        assert_eq!(config.font_size, DEFAULT_FONT_SIZE);
        assert_eq!(config.forward_idle_minutes, 1);
    }

    #[test]
    fn pages_are_renamed_and_reordered_within_their_machine() {
        let mut config = AppConfig::default();
        let remote = Machine::ssh("GPU", "gpu.test");
        let remote_id = remote.id.clone();
        config.upsert_machine(remote);
        config.pages[0].set_name("Tests".into());
        let a = config.pages[0].id.clone();
        let r = config.new_page(&remote_id).unwrap();
        let b = config.new_page("local").unwrap();
        // b is grouped with the other local page, before the remote one.
        let order: Vec<&str> = config.pages.iter().map(|page| page.id.as_str()).collect();
        assert_eq!(order, [a.as_str(), b.as_str(), r.as_str()]);
        assert!(config.move_page(&b, -1));
        assert_eq!(config.pages[0].id, b);
        assert!(!config.move_page(&b, -1));
        assert!(!config.move_page(&r, 1));
        assert!(config.rename_page(&b, "  Build  "));
        assert_eq!(config.page(&b).unwrap().name, "Build");
        assert!(!config.rename_page(&b, "   "));
        assert_eq!(config.remove_machine(&remote_id), vec![r.clone()]);
        assert!(config.page(&r).is_none());
        assert!(config.remove_machine("local").is_empty());
    }

    #[test]
    fn stale_page_ids_and_deletion_never_activate_an_unrelated_server() {
        let mut cfg = AppConfig::default();
        let machine = Machine::ssh("other", "other.test");
        cfg.pages.insert(0, WorkPage::new("Other", &machine));
        cfg.upsert_machine(machine);
        cfg.active_page_id = "missing".into();
        cfg.repair();
        assert_eq!(cfg.active_page().machine_id, "local");
        let page = cfg.new_page("local").unwrap();
        cfg.remove_page(&page);
        assert_eq!(cfg.active_page().machine_id, "local");
        cfg.remove_page("page-1");
        assert_eq!(cfg.active_page().machine_id, "local");
    }

    #[test]
    fn pages_are_created_named_and_removed() {
        let mut config = AppConfig::default();
        let id = config.new_page("local").unwrap();
        assert_eq!(config.active_page_id, id);
        assert_eq!(
            config.page(&id).unwrap().name,
            tr!("workspace.number", number = 1)
        );
        let second = config.new_page("local").unwrap();
        assert_ne!(id, second);
        assert_eq!(
            config.page(&second).unwrap().name,
            tr!("workspace.number", number = 2)
        );
        assert!(config.new_page("nope").is_none());
        assert!(config.remove_page(&second));
        assert_ne!(config.active_page_id, second);
        assert!(config.remove_page(&id));
        assert!(!config.remove_page(&config.pages[0].id.clone()));
    }

    #[test]
    fn config_and_runtime_round_trip_through_json_files() {
        let dir = std::env::temp_dir().join(unique_id("retty-config-test"));
        let config_path = dir.join("config.json");
        let mut config = AppConfig::default();
        config.new_page("local");
        config.save(&config_path).unwrap();
        let loaded = AppConfig::load_from(&config_path).unwrap();
        assert_eq!(loaded.pages, config.pages);
        assert_eq!(loaded.active_page_id, config.active_page_id);

        let legacy: RuntimeState =
            serde_json::from_str(r#"{"pages":{"page-1":{"sessions":["old"],"active":"old"}}}"#)
                .unwrap();
        assert!(legacy.pages["page-1"].tab_meta.is_empty());

        let state_path = dir.join("state.json");
        let mut state = RuntimeState::default();
        state.pages.insert(
            "page-1".into(),
            PageRuntime {
                sessions: vec!["a".into(), "b".into()],
                active: Some("b".into()),
                secondary: Some("a".into()),
                tab_meta: BTreeMap::from([(
                    "a".into(),
                    TabMetadata {
                        title: Some("发布 🚀".into()),
                        pinned: true,
                        restart_cmd: None,
                    },
                )]),
                ..PageRuntime::default()
            },
        );
        state.save(&state_path).unwrap();
        assert_eq!(RuntimeState::load_from(&state_path).unwrap(), state);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn older_config_files_without_new_fields_still_load() {
        let json = br#"{"machines":[{"id":"local","name":"Local machine","host":null,"user":null,"port":null,"identity_file":null}],"pages":[{"id":"page-1","name":"General","machine_id":"local","cwd":"/"}],"active_page_id":"page-1"}"#;
        let config: AppConfig = serde_json::from_slice(json).unwrap();
        assert_eq!(
            config.machines[0],
            Machine {
                name: "Local machine".into(),
                ..Machine::local()
            }
        );
        assert_eq!(config.persist_sessions, cfg!(unix));
    }

    #[test]
    fn machine_multi_route_serialization_inheritance_and_repair() {
        // Legacy JSON without routes/route_policy/proxy_jump deserializes cleanly.
        let legacy = r#"{
            "id": "m-gpu",
            "name": "GPU",
            "host": "10.0.0.5",
            "user": "alice",
            "port": 2222,
            "identity_file": "/home/alice/.ssh/id_ed25519",
            "remote_daemon": true,
            "share_network": true
        }"#;
        let mut machine: Machine = serde_json::from_str(legacy).unwrap();
        assert!(!machine.has_multiple_routes());
        assert_eq!(machine.route_policy, RoutePolicy::Priority);
        assert!(machine.routes.is_empty());
        assert_eq!(machine.all_routes().len(), 1);
        assert_eq!(machine.all_routes()[0].id, PRIMARY_ROUTE_ID);

        // Backup routes inherit user/port/identity_file when omitted, and override when set.
        machine.routes.push(Route {
            id: "ts".into(),
            label: "Tailscale".into(),
            host: "100.88.1.5".into(),
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
            relay: None,
        });
        machine.routes.push(Route {
            id: "jump".into(),
            label: "Bastion".into(),
            host: "192.168.1.5".into(),
            user: Some("ops".into()),
            port: Some(2200),
            identity_file: Some(PathBuf::from("/home/alice/.ssh/ops_key")),
            proxy_jump: Some("bastion.example.com".into()),
            relay: None,
        });
        assert!(machine.has_multiple_routes());
        let resolved = machine.all_routes();
        assert_eq!(resolved.len(), 3);
        assert_eq!(resolved[1].user.as_deref(), Some("alice"));
        assert_eq!(resolved[1].port, Some(2222));
        assert_eq!(
            resolved[1].identity_file.as_deref(),
            Some(std::path::Path::new("/home/alice/.ssh/id_ed25519"))
        );
        assert_eq!(resolved[2].user.as_deref(), Some("ops"));
        assert_eq!(resolved[2].port, Some(2200));
        assert_eq!(
            resolved[2].proxy_jump.as_deref(),
            Some("bastion.example.com")
        );

        let routed = machine.with_route(&resolved[2]);
        assert_eq!(routed.id, machine.id);
        assert_eq!(routed.name, machine.name);
        assert_eq!(routed.host.as_deref(), Some("192.168.1.5"));
        assert_eq!(routed.user.as_deref(), Some("ops"));
        assert_eq!(routed.port, Some(2200));
        assert_eq!(routed.proxy_jump.as_deref(), Some("bastion.example.com"));
        assert!(routed.remote_daemon);
        assert!(routed.share_network);
        assert!(machine.route_by_id("ts").is_some());
        assert!(machine.route_by_id(PRIMARY_ROUTE_ID).is_some());

        // AppConfig::repair removes blank hosts, deduplicates/fixes reserved IDs, and cleans local.
        let mut cfg = AppConfig::default();
        cfg.machines[0].routes.push(Route::new("bad", "1.2.3.4"));
        machine.routes.push(Route {
            id: "".into(),
            label: "EmptyHost".into(),
            host: "   ".into(),
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
            relay: None,
        });
        machine.routes.push(Route {
            id: PRIMARY_ROUTE_ID.into(),
            label: "ReservedId".into(),
            host: "100.88.1.6".into(),
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
            relay: None,
        });
        machine.routes.push(Route {
            id: "ts".into(),
            label: "DuplicateId".into(),
            host: "100.88.1.7".into(),
            user: None,
            port: None,
            identity_file: None,
            proxy_jump: None,
            relay: None,
        });
        cfg.upsert_machine(machine);
        cfg.repair();

        assert!(cfg.machines[0].routes.is_empty());
        let repaired = cfg.machine("m-gpu").unwrap();
        assert_eq!(repaired.routes.len(), 4);
        let ids: std::collections::HashSet<&str> =
            repaired.routes.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids.len(), 4);
        assert!(!ids.contains(PRIMARY_ROUTE_ID));
        assert!(!ids.contains(""));

        // Relay route with empty host survives repair() and inherits primary SSH host for known_hosts.
        let mut relay_machine = Machine::ssh("Office", "10.0.0.5");
        relay_machine.user = Some("dev".into());
        relay_machine.routes.push(Route::relay(
            "镜面中继",
            "",
            "vps.example.com:7443",
            "office-gpu",
            "secret-token",
        ));
        let mut relay_cfg = AppConfig::default();
        let relay_id = relay_machine.id.clone();
        relay_cfg.upsert_machine(relay_machine);
        relay_cfg.repair();
        let m = relay_cfg.machine(&relay_id).unwrap();
        assert_eq!(m.routes.len(), 1);
        let resolved = m.all_routes();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[1].host, "10.0.0.5");
        assert_eq!(resolved[1].user.as_deref(), Some("dev"));
        assert!(resolved[1].relay.is_some());
        assert_eq!(
            resolved[1].target_summary(),
            "relay://vps.example.com:7443 · office-gpu"
        );
        let routed = m.with_route(&resolved[1]);
        assert!(routed.relay.is_some());
        assert!(routed.proxy_jump.is_none());
    }

    #[test]
    fn network_share_mode_defaults_to_auto_and_populates_daemon_env() {
        let mut machine = Machine::ssh("GPU", "gpu.example.com");
        assert_eq!(machine.network_share_mode, NetworkShareMode::Auto);
        assert!(machine.network_share_env().is_empty());

        machine.share_network = true;
        #[cfg(unix)]
        {
            let env = machine.network_share_env();
            assert!(
                env.iter()
                    .any(|(k, v)| k == "RETTY_NET_MODE" && v == "auto")
            );
            assert!(
                env.iter()
                    .any(|(k, v)| k == "RETTY_NET_UPSTREAM" && v.starts_with("127.0.0.1:"))
            );
            assert!(env.iter().any(|(k, _)| k == "HTTP_PROXY"));
        }

        // Default `Auto` is skipped on serialization for backward compatibility; explicit `Env` persists.
        let json_auto = serde_json::to_string(&machine).unwrap();
        assert!(!json_auto.contains("network_share_mode"));
        let decoded_auto: Machine = serde_json::from_str(&json_auto).unwrap();
        assert_eq!(decoded_auto.network_share_mode, NetworkShareMode::Auto);

        machine.network_share_mode = NetworkShareMode::Env;
        let json_env = serde_json::to_string(&machine).unwrap();
        assert!(json_env.contains(r#""network_share_mode":"env""#));
        let decoded_env: Machine = serde_json::from_str(&json_env).unwrap();
        assert_eq!(decoded_env.network_share_mode, NetworkShareMode::Env);
        #[cfg(unix)]
        {
            let env = decoded_env.network_share_env();
            assert!(env.iter().any(|(k, v)| k == "RETTY_NET_MODE" && v == "env"));
        }
    }

    #[test]
    fn page_runtime_persists_session_cwds_resumes_and_validates_commands() {
        assert_eq!(sanitize_resume_cmd("   "), Ok(None));
        assert_eq!(
            sanitize_resume_cmd("  tmux attach || tmux  "),
            Ok(Some("tmux attach || tmux".into()))
        );
        assert!(sanitize_resume_cmd("echo hi\nrm -rf /").is_err());
        assert!(sanitize_resume_cmd("echo hi\r").is_err());
        assert!(sanitize_resume_cmd(&"x".repeat(MAX_RESUME_CMD_BYTES + 1)).is_err());

        let mut rt = PageRuntime::default();
        rt.sessions.push("remote:abc".into());
        rt.tab_meta.insert(
            "remote:abc".into(),
            TabMetadata {
                title: Some("API".into()),
                pinned: true,
                restart_cmd: Some("tmux attach -t api".into()),
            },
        );
        rt.session_cwds
            .insert("remote:abc".into(), PathBuf::from("/srv/api"));
        rt.session_resumes.insert(
            "remote:abc".into(),
            SessionResume {
                command: "demo-agent --resume conv-1".into(),
                label: Some("Demo Agent".into()),
            },
        );
        let json = serde_json::to_string(&rt).unwrap();
        let decoded: PageRuntime = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, rt);

        // Legacy JSON without new fields deserializes cleanly with safe defaults (`false`).
        let cfg: AppConfig = serde_json::from_str("{}").unwrap();
        assert!(!cfg.auto_rebuild_missing_remote);
        assert!(!cfg.auto_resume_sessions);
    }
}
