//! Horizontal forest renderer for Page Overview (connected nodes only):
//! `Machine & Network -> WorkPage / Network & Links -> Terminals / Shared Links`.

use super::Target;
use super::*;
use crate::core::notify::SessionActivity;
use crate::network_state::{HelperDeployStatus, NetBadgeKind, TerminalNetCapability, format_bytes};
use crate::terminal::SessionStatus;
use crate::ui::graph_canvas::{self, CurveEdge, LayoutParams, TreeSpec};
use std::path::Path;

pub(super) const OVERVIEW_INIT_MARKER: &str = "__overview_init__";

const MACHINE_LOCAL_H: f32 = 54.;
const MACHINE_REMOTE_H: f32 = 70.;
const PAGE_H: f32 = 52.;
const TERMINAL_TWO_LINE_H: f32 = 48.;
const TERMINAL_ONE_LINE_H: f32 = 34.;
const ROW_GAP: f32 = 8.;
const TREE_GAP: f32 = 16.;
const PAD_Y: f32 = 12.;

#[derive(Default, Clone, Copy)]
pub(super) struct OverviewStats {
    pub machines: usize,
    pub working: usize,
    pub attention: usize,
    pub idle: usize,
    pub shared_links: usize,
}

#[derive(Clone, Copy)]
pub(super) struct NavMoves {
    pub prev: Option<usize>,
    pub next: Option<usize>,
    pub parent: Option<usize>,
    pub first_child: Option<usize>,
}

pub(super) struct NavNode {
    pub target: Target,
    pub parent: Option<usize>,
    pub first_child: Option<usize>,
    pub prev_same_level: Option<usize>,
    pub next_same_level: Option<usize>,
}

impl NavNode {
    pub(super) fn moves(&self) -> NavMoves {
        NavMoves {
            prev: self.prev_same_level,
            next: self.next_same_level,
            parent: self.parent,
            first_child: self.first_child,
        }
    }
}

struct TerminalLeaf {
    nav_idx: usize,
    session_id: usize,
    title: String,
    subtitle: Option<String>,
    activity_badge: (String, rune::Color, f32),
    border_tint: Option<rune::Color>,
    net_badge: Option<(String, rune::Color, f32)>,
    tooltip: String,
    status: SessionStatus,
    focused: bool,
}

struct PageBranch {
    nav_idx: usize,
    id: String,
    title: String,
    cwd: String,
    is_current: bool,
    terminal_count: usize,
    terminals: Vec<TerminalLeaf>,
}

enum NetworkLeaf {
    Forward {
        nav_idx: usize,
        id: u64,
        url: String,
        remote: String,
        active_connections: usize,
        pinned: bool,
        error: Option<String>,
        traffic: Option<String>,
    },
    ReverseShare {
        nav_idx: usize,
        machine_id: String,
        title: String,
        color: rune::Color,
        badge: Option<(String, rune::Color)>,
        detail: String,
    },
}

impl NetworkLeaf {
    fn nav_idx(&self) -> usize {
        match self {
            Self::Forward { nav_idx, .. } | Self::ReverseShare { nav_idx, .. } => *nav_idx,
        }
    }
}

struct NetworkBranch {
    nav_idx: usize,
    machine_id: String,
    meta: String,
    leaves: Vec<NetworkLeaf>,
}

struct MachineBranch {
    nav_idx: usize,
    id: String,
    name: String,
    is_local: bool,
    connecting: bool,
    route_count: usize,
    route_badge: Option<(String, rune::Color)>,
    net_line: Option<(String, rune::Color)>,
    tooltip: String,
    total_terminals: usize,
    forwards_count: usize,
    pages: Vec<PageBranch>,
    network: Option<NetworkBranch>,
}

pub(super) struct TreeModel {
    branches: Vec<MachineBranch>,
    pub nav: Vec<NavNode>,
    pub default_selected: usize,
    pub stats: OverviewStats,
}

fn shorten_cwd(path: &Path, home: &Path) -> String {
    if path == home || path == Path::new("~") {
        return "~".to_owned();
    }
    if let Ok(rel) = path.strip_prefix(home) {
        let s = rel.to_string_lossy();
        if s.is_empty() {
            "~".to_owned()
        } else {
            format!("~/{s}")
        }
    } else {
        path.to_string_lossy().into_owned()
    }
}

fn format_remote(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn format_traffic(tx: u64, rx: u64) -> Option<String> {
    if tx == 0 && rx == 0 {
        return None;
    }
    Some(format!("↑{} ↓{}", format_bytes(tx), format_bytes(rx)))
}

fn micro_pill(label: impl Into<String>, color: rune::Color, fill_alpha: f32) -> El {
    row()
        .shrink_by(0.)
        .h(16.)
        .px(5.)
        .center_y()
        .radius(4.)
        .fill(color.alpha(fill_alpha))
        .border(1., color.alpha((fill_alpha * 1.9).min(0.6)))
        .child(
            text(label.into())
                .font(label_font(9.5, 600.))
                .color(color)
                .nowrap(),
        )
}

fn link_siblings(nav: &mut [NavNode], indices: &[usize]) {
    for (pos, &idx) in indices.iter().enumerate() {
        if pos > 0 {
            nav[idx].prev_same_level = Some(indices[pos - 1]);
        }
        if pos + 1 < indices.len() {
            nav[idx].next_same_level = Some(indices[pos + 1]);
        }
    }
}

fn resolve_terminal_net_pill(
    ui: &Ui,
    state: &AppState,
    session_id: usize,
) -> (Option<(String, rune::Color, f32)>, Option<String>) {
    let resolved = state.terminal_network_state(session_id);
    let badge = match resolved.badge_kind() {
        NetBadgeKind::EbpfWorking => {
            let text = if resolved.capability == TerminalNetCapability::Ipv4Only {
                "eBPF v4"
            } else {
                "eBPF"
            };
            Some((text.to_owned(), ui.online, 0.14))
        }
        NetBadgeKind::EnvWorking => Some(("Env".to_owned(), ui.online, 0.14)),
        NetBadgeKind::EnvDegraded => Some((
            tr!(ui, "switch.treeNetDegraded").to_owned(),
            ui.warning,
            0.16,
        )),
        NetBadgeKind::StaleUpstream => {
            Some((tr!(ui, "switch.treeNetStale").to_owned(), ui.danger, 0.16))
        }
        NetBadgeKind::NotShared => {
            Some((tr!(ui, "switch.treeNetDirect").to_owned(), ui.muted, 0.10))
        }
        NetBadgeKind::Unknown => None,
    };
    let (_, label, _, _) = crate::ui::net_badge::badge_visuals(ui, &resolved);
    let mut help = label.to_owned();
    if let Some(port) = resolved.upstream_port {
        help.push_str(&format!(" · 127.0.0.1:{port}"));
    }
    if let Some(reason) = &resolved.reason {
        help.push_str(&format!(" · {reason}"));
    }
    (badge, Some(help))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveRouteKind {
    Direct,
    Jump,
    Relay,
}

struct ShareLeafInfo {
    title: String,
    color: rune::Color,
    badge: Option<(String, rune::Color)>,
}

struct RemoteNetView {
    route_count: usize,
    route_badge: (String, rune::Color),
    net_line: (String, rune::Color),
    tooltip: String,
    share_leaf: Option<ShareLeafInfo>,
}

fn resolve_remote_network(
    ui: &Ui,
    state: &AppState,
    machine: &crate::config::Machine,
    forwards: &[&retty_net::forward::Mapping],
    shared_port: Option<u16>,
) -> RemoteNetView {
    let routes = machine.all_routes();
    let route_count = routes.len();
    #[cfg(unix)]
    let active_route_id = state.hosts.route_id(&machine.id);
    #[cfg(not(unix))]
    let active_route_id: Option<String> = None;
    #[cfg(unix)]
    let active_route_label = state.hosts.route_label(&machine.id);
    #[cfg(not(unix))]
    let active_route_label: Option<String> = None;

    let active_route = active_route_id
        .as_deref()
        .and_then(|id| routes.iter().find(|r| r.id == id))
        .or_else(|| routes.first());

    let (kind, route_detail) = match active_route {
        Some(route) if route.relay.is_some() => {
            let relay = route.relay.as_ref().unwrap();
            let detail = active_route_label
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{}@{}", relay.node, relay.server));
            (ActiveRouteKind::Relay, Some(detail))
        }
        Some(route)
            if route
                .proxy_jump
                .as_deref()
                .is_some_and(|j| !j.trim().is_empty()) =>
        {
            (
                ActiveRouteKind::Jump,
                route.proxy_jump.as_deref().map(str::to_owned),
            )
        }
        _ => (
            ActiveRouteKind::Direct,
            active_route_label
                .filter(|s| route_count > 1 && !s.trim().is_empty())
                .or_else(|| {
                    (route_count > 1)
                        .then(|| active_route.map(|r| r.display_label(ui.messages)))
                        .flatten()
                }),
        ),
    };

    let route_badge = match kind {
        ActiveRouteKind::Relay => (tr!(ui, "servers.routeKindRelay").to_owned(), ui.accent),
        ActiveRouteKind::Jump => (tr!(ui, "servers.routeKindJump").to_owned(), ui.warning),
        ActiveRouteKind::Direct => (tr!(ui, "servers.routeKindDirect").to_owned(), ui.muted),
    };

    let net_summary = state.host_network_summary(&machine.id);
    let helper_status = state.helper_status(&machine.id);
    let ebpf_active =
        net_summary.ebpf_working > 0 || matches!(helper_status, HelperDeployStatus::Healthy { .. });

    let (net_line, share_leaf) = if let Some(port) = shared_port {
        let (line, color, leaf_badge) = if net_summary.stale_upstream > 0 {
            (
                tr!(ui, "switch.treeShareStale", port = port),
                ui.danger,
                Some((tr!(ui, "switch.treeNetStale").to_owned(), ui.danger)),
            )
        } else if net_summary.env_degraded > 0 {
            (
                tr!(ui, "switch.treeShareDegraded", port = port),
                ui.warning,
                Some((tr!(ui, "switch.treeNetDegraded").to_owned(), ui.warning)),
            )
        } else if ebpf_active {
            (
                tr!(ui, "switch.treeShareEbpf", port = port),
                ui.online,
                None,
            )
        } else {
            (tr!(ui, "switch.treeShareEnv", port = port), ui.online, None)
        };
        let leaf_title = if ebpf_active {
            tr!(ui, "switch.treeShareLeafEbpf").to_owned()
        } else {
            tr!(ui, "switch.treeShareLeafEnv").to_owned()
        };
        (
            (line, color),
            Some(ShareLeafInfo {
                title: leaf_title,
                color,
                badge: leaf_badge,
            }),
        )
    } else {
        let line = match (kind, route_detail.as_deref()) {
            (ActiveRouteKind::Jump | ActiveRouteKind::Relay, Some(via)) => {
                tr!(ui, "switch.treeViaUnshared", via = via)
            }
            (ActiveRouteKind::Direct, Some(label)) => {
                format!("{label} · {}", tr!(ui, "switch.treeNetDirectOnly"))
            }
            _ => tr!(ui, "switch.treeNetDirectOnly").to_owned(),
        };
        ((line, ui.muted), None)
    };

    let mut tooltip_lines = Vec::new();
    tooltip_lines.push(machine.display_name(ui.messages).to_owned());
    if let Some(addr) = machine.destination() {
        tooltip_lines.push(addr);
    }
    let route_line = match &route_detail {
        Some(detail) => format!("{} · {detail}", route_badge.0),
        None => route_badge.0.clone(),
    };
    tooltip_lines.push(route_line);
    tooltip_lines.push(net_line.0.clone());
    for mapping in forwards {
        let url = state
            .forward_urls
            .get(&mapping.id)
            .cloned()
            .unwrap_or_else(|| format!("http://127.0.0.1:{}/", mapping.local_port));
        tooltip_lines.push(format!(
            "{url} → {}",
            format_remote(&mapping.remote_host, mapping.remote_port)
        ));
    }

    RemoteNetView {
        route_count,
        route_badge,
        net_line,
        tooltip: tooltip_lines.join("\n"),
        share_leaf,
    }
}

pub(super) fn build(ui: &Ui, state: &AppState) -> TreeModel {
    let home = crate::config::home_dir();
    let active_page_id = &state.config.active_page_id;
    let focused_sid = state.focused_id();
    let scratchpad_on = state.scratchpad_available();

    let mut branches = Vec::new();
    let mut nav = Vec::new();
    let mut machine_nav_indices = Vec::new();
    let mut page_nav_indices = Vec::new();
    let mut leaf_nav_indices = Vec::new();
    let mut default_selected = None;
    let mut active_page_nav = None;
    let mut stats = OverviewStats::default();

    for machine in &state.config.machines {
        let forwards: Vec<_> = ui
            .mappings
            .iter()
            .filter(|m| m.machine_id == machine.id)
            .collect();
        let shared_port = if machine.is_local() {
            None
        } else {
            state.shared_port(&machine.id)
        };

        // Pre-filter non-empty pages containing active/non-dormant sessions.
        let mut active_pages = Vec::new();
        let mut total_terminals = 0usize;
        for page in state.config.pages_of(&machine.id) {
            let Some(view) = state.pages.get(&page.id) else {
                continue;
            };
            let sids: Vec<usize> = view
                .tabs
                .iter()
                .copied()
                .filter(|&sid| {
                    state
                        .session(sid)
                        .is_some_and(|s| !matches!(s.status(), SessionStatus::Dormant))
                })
                .collect();
            if sids.is_empty() {
                continue;
            }
            total_terminals += sids.len();
            active_pages.push((page, view, sids));
        }

        // Hide unconnected machines and empty local placeholder nodes completely.
        if machine.is_local() {
            if total_terminals == 0 && forwards.is_empty() {
                continue;
            }
        } else {
            let online =
                state.machine_active(&machine.id) || !forwards.is_empty() || shared_port.is_some();
            if !online {
                continue;
            }
        }

        let connecting = !machine.is_local()
            && state.sessions.iter().any(|s| {
                matches!(s.status(), SessionStatus::Connecting(_))
                    && state
                        .config
                        .page(&s.page_id)
                        .is_some_and(|p| p.machine_id == machine.id)
            });

        let machine_target =
            if let Some((root, _, _)) = active_pages.iter().find(|(page, _, _)| page.is_root()) {
                Target::Page(root.id.clone())
            } else if let Some((first, _, _)) = active_pages.first() {
                Target::Page(first.id.clone())
            } else {
                Target::NetworkTools(machine.id.clone())
            };

        let m_nav_idx = nav.len();
        nav.push(NavNode {
            target: machine_target,
            parent: None,
            first_child: None,
            prev_same_level: None,
            next_same_level: None,
        });
        machine_nav_indices.push(m_nav_idx);

        let (route_count, route_badge, net_line, tooltip, share_leaf_info) = if machine.is_local() {
            let mut tip = vec![machine.display_name(ui.messages).to_owned()];
            for mapping in &forwards {
                let url = state
                    .forward_urls
                    .get(&mapping.id)
                    .cloned()
                    .unwrap_or_else(|| format!("http://127.0.0.1:{}/", mapping.local_port));
                tip.push(format!(
                    "{url} → {}",
                    format_remote(&mapping.remote_host, mapping.remote_port)
                ));
            }
            (0, None, None, tip.join("\n"), None)
        } else {
            let view = resolve_remote_network(ui, state, machine, &forwards, shared_port);
            (
                view.route_count,
                Some(view.route_badge),
                Some(view.net_line),
                view.tooltip,
                view.share_leaf,
            )
        };

        let mut page_branches = Vec::new();
        let mut first_child_nav = None;

        for (page, view, sids) in active_pages {
            let p_nav_idx = nav.len();
            nav.push(NavNode {
                target: Target::Page(page.id.clone()),
                parent: Some(m_nav_idx),
                first_child: None,
                prev_same_level: None,
                next_same_level: None,
            });
            first_child_nav.get_or_insert(p_nav_idx);
            page_nav_indices.push(p_nav_idx);
            let is_current = &page.id == active_page_id;
            if is_current {
                active_page_nav = Some(p_nav_idx);
            }

            let entries: Vec<_> = sids
                .iter()
                .filter_map(|&sid| {
                    let session = state.session(sid)?;
                    let custom = view.tab_meta.get(&sid).and_then(|m| m.title.as_deref());
                    Some(crate::tab_title::entry(
                        sid,
                        crate::tab_title::TitleInput {
                            shell: &session.shell_name,
                            program: session.program_title(),
                            cwd: session.display_cwd(),
                            home: &home,
                        },
                        custom,
                    ))
                })
                .collect();
            let short_titles = crate::tab_title::titles(&entries);

            let mut terminals = Vec::new();
            let mut first_leaf_nav = None;
            for sid in sids {
                let Some(session) = state.session(sid) else {
                    continue;
                };
                let title = short_titles
                    .get(&sid)
                    .cloned()
                    .unwrap_or_else(|| session.shell_name.clone());
                let agent_name = scratchpad_on
                    .then(|| {
                        state
                            .session_scope(sid)
                            .and_then(|scope| state.scratchpad.agent_for_scope(&scope))
                            .map(|a| a.name.clone())
                    })
                    .flatten();
                let status = session.status().clone();
                let (activity_badge, border_tint) = match (state.session_activity(sid), &status) {
                    (SessionActivity::Working, _) => {
                        stats.working += 1;
                        (
                            (tr!(ui, "program.working").to_owned(), ui.accent, 0.16),
                            Some(ui.accent.alpha(0.36)),
                        )
                    }
                    (SessionActivity::Blocked, _) => {
                        stats.attention += 1;
                        (
                            (tr!(ui, "program.blocked").to_owned(), ui.warning, 0.16),
                            Some(ui.warning.alpha(0.48)),
                        )
                    }
                    (SessionActivity::Error, _) => {
                        stats.attention += 1;
                        (
                            (tr!(ui, "program.error").to_owned(), ui.danger, 0.16),
                            Some(ui.danger.alpha(0.48)),
                        )
                    }
                    (SessionActivity::Done, _) => {
                        stats.idle += 1;
                        ((tr!(ui, "program.done").to_owned(), ui.online, 0.14), None)
                    }
                    (SessionActivity::Idle, SessionStatus::Connecting(_)) => {
                        stats.working += 1;
                        (
                            (
                                tr!(ui, "switch.treeConnecting").to_owned(),
                                ui.warning,
                                0.14,
                            ),
                            Some(ui.warning.alpha(0.42)),
                        )
                    }
                    (
                        SessionActivity::Idle,
                        SessionStatus::Lost(_) | SessionStatus::Exited(_) | SessionStatus::Missing,
                    ) => {
                        stats.attention += 1;
                        (
                            (tr!(ui, "switch.treeExited").to_owned(), ui.danger, 0.14),
                            Some(ui.danger.alpha(0.48)),
                        )
                    }
                    (SessionActivity::Idle, SessionStatus::Running | SessionStatus::Dormant) => {
                        stats.idle += 1;
                        (
                            (tr!(ui, "switch.treeIdle").to_owned(), ui.faint, 0.10),
                            None,
                        )
                    }
                };
                let subtitle = if let Some(agent) = agent_name {
                    Some(agent)
                } else {
                    let cwd_label = shorten_cwd(session.display_cwd(), &home);
                    (cwd_label != title && cwd_label != "~").then_some(cwd_label)
                };
                let (net_badge, net_help) = if machine.is_local() {
                    (None, None)
                } else {
                    resolve_terminal_net_pill(ui, state, sid)
                };
                let mut tip_parts = vec![title.clone()];
                if let Some(sub) = &subtitle {
                    tip_parts.push(sub.clone());
                }
                if let Some(nh) = net_help {
                    tip_parts.push(nh);
                }
                let focused = is_current && focused_sid == Some(sid);
                let t_nav_idx = nav.len();
                nav.push(NavNode {
                    target: Target::Session {
                        page_id: page.id.clone(),
                        session_id: sid,
                    },
                    parent: Some(p_nav_idx),
                    first_child: None,
                    prev_same_level: None,
                    next_same_level: None,
                });
                first_leaf_nav.get_or_insert(t_nav_idx);
                leaf_nav_indices.push(t_nav_idx);
                if focused {
                    default_selected = Some(t_nav_idx);
                }
                terminals.push(TerminalLeaf {
                    nav_idx: t_nav_idx,
                    session_id: sid,
                    title,
                    subtitle,
                    activity_badge,
                    border_tint,
                    net_badge,
                    tooltip: tip_parts.join("\n"),
                    status,
                    focused,
                });
            }

            let term_count = terminals.len();
            nav[p_nav_idx].first_child = first_leaf_nav;
            page_branches.push(PageBranch {
                nav_idx: p_nav_idx,
                id: page.id.clone(),
                title: page.display_name(ui.messages).to_owned(),
                cwd: shorten_cwd(&page.cwd, &home),
                is_current,
                terminal_count: term_count,
                terminals,
            });
        }

        let network = if !forwards.is_empty() || shared_port.is_some() {
            let n_nav_idx = nav.len();
            nav.push(NavNode {
                target: Target::NetworkTools(machine.id.clone()),
                parent: Some(m_nav_idx),
                first_child: None,
                prev_same_level: None,
                next_same_level: None,
            });
            first_child_nav.get_or_insert(n_nav_idx);
            page_nav_indices.push(n_nav_idx);

            let mut net_leaves = Vec::new();
            let mut first_net_leaf = None;
            for mapping in &forwards {
                let url = state
                    .forward_urls
                    .get(&mapping.id)
                    .cloned()
                    .unwrap_or_else(|| format!("http://127.0.0.1:{}/", mapping.local_port));
                let l_nav_idx = nav.len();
                nav.push(NavNode {
                    target: Target::OpenUrl(url.clone()),
                    parent: Some(n_nav_idx),
                    first_child: None,
                    prev_same_level: None,
                    next_same_level: None,
                });
                first_net_leaf.get_or_insert(l_nav_idx);
                leaf_nav_indices.push(l_nav_idx);
                net_leaves.push(NetworkLeaf::Forward {
                    nav_idx: l_nav_idx,
                    id: mapping.id,
                    url,
                    remote: format_remote(&mapping.remote_host, mapping.remote_port),
                    active_connections: mapping.active_connections,
                    pinned: mapping.pinned,
                    error: mapping.last_error.clone(),
                    traffic: format_traffic(mapping.tx_bytes, mapping.rx_bytes),
                });
            }
            if let Some(port) = shared_port
                && let Some(share) = share_leaf_info
            {
                #[cfg(unix)]
                let traffic = state
                    .hosts
                    .share_traffic(&machine.id)
                    .and_then(|snap| format_traffic(snap.tx_bytes, snap.rx_bytes));
                #[cfg(not(unix))]
                let traffic: Option<String> = None;
                let detail = match traffic {
                    Some(t) => format!("127.0.0.1:{port} · {t}"),
                    None => format!("127.0.0.1:{port} · HTTP+SOCKS5"),
                };
                let l_nav_idx = nav.len();
                nav.push(NavNode {
                    target: Target::NetworkTools(machine.id.clone()),
                    parent: Some(n_nav_idx),
                    first_child: None,
                    prev_same_level: None,
                    next_same_level: None,
                });
                first_net_leaf.get_or_insert(l_nav_idx);
                leaf_nav_indices.push(l_nav_idx);
                net_leaves.push(NetworkLeaf::ReverseShare {
                    nav_idx: l_nav_idx,
                    machine_id: machine.id.clone(),
                    title: share.title,
                    color: share.color,
                    badge: share.badge,
                    detail,
                });
            }
            nav[n_nav_idx].first_child = first_net_leaf;

            let meta = match (forwards.len(), shared_port) {
                (0, Some(port)) => tr!(ui, "switch.treeSharePortMeta", port = port),
                (count, Some(port)) => {
                    format!(
                        "{} · :{port}",
                        tr!(ui, "switch.treeForwardsCount", count = count)
                    )
                }
                (count, None) => tr!(ui, "switch.treeForwardsCount", count = count),
            };
            Some(NetworkBranch {
                nav_idx: n_nav_idx,
                machine_id: machine.id.clone(),
                meta,
                leaves: net_leaves,
            })
        } else {
            None
        };

        nav[m_nav_idx].first_child = first_child_nav;
        stats.shared_links += forwards.len();

        branches.push(MachineBranch {
            nav_idx: m_nav_idx,
            id: machine.id.clone(),
            name: machine.display_name(ui.messages).to_owned(),
            is_local: machine.is_local(),
            connecting,
            route_count,
            route_badge,
            net_line,
            tooltip,
            total_terminals,
            forwards_count: forwards.len(),
            pages: page_branches,
            network,
        });
    }

    link_siblings(&mut nav, &machine_nav_indices);
    link_siblings(&mut nav, &page_nav_indices);
    link_siblings(&mut nav, &leaf_nav_indices);

    stats.machines = branches.len();
    let default_selected = default_selected.or(active_page_nav).unwrap_or(0);
    TreeModel {
        branches,
        nav,
        default_selected,
        stats,
    }
}

fn machine_card(ui: &Ui, branch: &MachineBranch, selected: bool, target: Target) -> El {
    let mut summary = tr!(
        ui,
        "switch.treeSummary",
        pages = branch.pages.len(),
        terminals = branch.total_terminals
    );
    if branch.forwards_count > 0 {
        summary.push_str(" · ");
        summary.push_str(&tr!(
            ui,
            "switch.treeForwardsCount",
            count = branch.forwards_count
        ));
    }
    if branch.route_count > 1 {
        summary.push_str(" · ");
        summary.push_str(&tr!(ui, "switch.treeRoutes", count = branch.route_count));
    }
    let mut header = row().w_full().center_y().gap(6.);
    if branch.is_local {
        header = header.child(symbol(&PROMPT, 13., ui.accent).shrink_by(0.));
    } else {
        let dot_color = if branch.connecting {
            ui.warning
        } else {
            ui.online
        };
        header = header.child(dot(dot_color).shrink_by(0.));
    }
    header = header.child(
        text(branch.name.clone())
            .min_w(0.)
            .grow(1.)
            .truncate_fade()
            .font(label_font(12.5, 650.))
            .color(ui.foreground),
    );
    if branch.is_local {
        header = header.child(micro_pill(tr!(ui, "switch.treeLocalBadge"), ui.muted, 0.10));
    } else if let Some((badge_text, badge_color)) = &branch.route_badge {
        header = header.child(micro_pill(badge_text.clone(), *badge_color, 0.14));
    }

    let mut card = button(ui, col())
        .key(format!("switch-item-{}", branch.nav_idx))
        .role("button")
        .label(format!("{} {}", branch.name, summary))
        .help(branch.tooltip.clone())
        .w_full()
        .h_full()
        .center_y()
        .px(10.)
        .py(6.)
        .gap(3.)
        .radius(10.)
        .fill(if selected {
            ui.accent.alpha(0.14)
        } else {
            ui.raised
        })
        .border(
            1.,
            if selected {
                ui.accent.alpha(0.8)
            } else {
                ui.border
            },
        )
        .hover_border(ui.accent.alpha(0.65))
        .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
        .child(header);
    if let Some((net_text, net_color)) = &branch.net_line {
        card = card.child(
            row()
                .w_full()
                .center_y()
                .gap(4.)
                .child(symbol(&GLOBE, 11., *net_color).shrink_by(0.))
                .child(
                    text(net_text.clone())
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade()
                        .font(label_font(10.5, 550.))
                        .color(*net_color),
                ),
        );
    }
    card.child(
        text(summary)
            .w_full()
            .min_w(0.)
            .truncate_fade()
            .font(label_font(10.5, 500.))
            .color(ui.muted),
    )
}

fn page_card(ui: &Ui, state: &AppState, page: &PageBranch, selected: bool, target: Target) -> El {
    let mut header = row().w_full().center_y().gap(6.);
    if page.is_current {
        header = header.child(
            dot(ui.accent)
                .key(format!("overview-current-{}", page.id))
                .help(tr!(ui, "switch.current"))
                .shrink_by(0.),
        );
    } else {
        header = header.child(symbol(&PAGE, 12.5, ui.muted).shrink_by(0.));
    }
    header = header.child(
        text(page.title.clone())
            .key(format!("overview-title-{}", page.id))
            .min_w(0.)
            .grow(1.)
            .truncate_fade()
            .font(label_font(12., 600.))
            .color(ui.foreground)
            .help(page.title.clone()),
    );
    if let Some(view) = state.pages.get(&page.id) {
        header = header.children(tabs::signal(
            ui,
            state,
            view.tabs.iter().copied(),
            format!("overview-signal-{}", page.id),
        ));
    }
    let meta = format!("{} · {}", page.cwd, page.terminal_count);
    button(ui, col())
        .key(format!("switch-item-{}", page.nav_idx))
        .role("button")
        .checked(page.is_current)
        .label(format!("{} {}", page.title, meta))
        .w_full()
        .h_full()
        .center_y()
        .px(10.)
        .py(5.)
        .gap(2.)
        .radius(9.)
        .fill(if selected {
            ui.accent.alpha(0.14)
        } else if page.is_current {
            ui.accent.alpha(0.06)
        } else {
            ui.field_bg
        })
        .border(
            1.,
            if selected {
                ui.accent.alpha(0.8)
            } else if page.is_current {
                ui.accent.alpha(0.38)
            } else {
                ui.border
            },
        )
        .hover_border(ui.accent.alpha(0.65))
        .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
        .child(header)
        .child(
            text(meta.clone())
                .w_full()
                .min_w(0.)
                .truncate_fade()
                .font(label_font(10.5, 450.).mono())
                .color(ui.faint)
                .help(meta),
        )
}

fn network_branch_card(ui: &Ui, branch: &NetworkBranch, selected: bool, target: Target) -> El {
    let title = tr!(ui, "switch.treeNetBranch");
    button(ui, col())
        .key(format!("switch-item-{}", branch.nav_idx))
        .role("button")
        .label(format!("{title} {}", branch.meta))
        .w_full()
        .h_full()
        .center_y()
        .px(10.)
        .py(5.)
        .gap(2.)
        .radius(9.)
        .fill(if selected {
            ui.accent.alpha(0.14)
        } else {
            ui.online.alpha(0.06)
        })
        .border(
            1.,
            if selected {
                ui.accent.alpha(0.8)
            } else {
                ui.online.alpha(0.36)
            },
        )
        .hover_border(ui.accent.alpha(0.65))
        .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(6.)
                .child(symbol(&PORT_FORWARD, 12.5, ui.online).shrink_by(0.))
                .child(
                    text(title)
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade()
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                ),
        )
        .child(
            text(branch.meta.clone())
                .w_full()
                .min_w(0.)
                .truncate_fade()
                .font(label_font(10.5, 450.).mono())
                .color(ui.online),
        )
}

fn terminal_card(
    ui: &Ui,
    state: &AppState,
    leaf: &TerminalLeaf,
    selected: bool,
    target: Target,
) -> El {
    let signal = tabs::signal(
        ui,
        state,
        std::iter::once(leaf.session_id),
        format!("overview-term-signal-{}", leaf.session_id),
    );
    let indicator_color = if leaf.focused {
        ui.accent
    } else {
        match leaf.status {
            SessionStatus::Running => ui.online,
            SessionStatus::Connecting(_) => ui.warning,
            SessionStatus::Dormant => ui.faint,
            SessionStatus::Lost(_) | SessionStatus::Exited(_) | SessionStatus::Missing => ui.danger,
        }
    };
    let mut header = row().w_full().center_y().gap(6.);
    if let Some(sig) = signal {
        header = header.child(sig.shrink_by(0.));
    } else {
        header = header.child(dot(indicator_color).shrink_by(0.));
    }
    header = header
        .child(
            text(leaf.title.clone())
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .font(label_font(12., if leaf.focused { 650. } else { 550. }))
                .color(ui.foreground),
        )
        .child(micro_pill(
            leaf.activity_badge.0.clone(),
            leaf.activity_badge.1,
            leaf.activity_badge.2,
        ));
    if let Some((badge_text, badge_color, alpha)) = &leaf.net_badge {
        header = header.child(micro_pill(badge_text.clone(), *badge_color, *alpha));
    }
    let mut card = button(ui, col())
        .key(format!("switch-item-{}", leaf.nav_idx))
        .role("button")
        .checked(leaf.focused)
        .label(match &leaf.subtitle {
            Some(sub) => format!("{} {sub}", leaf.title),
            None => leaf.title.clone(),
        })
        .help(leaf.tooltip.clone())
        .w_full()
        .h_full()
        .center_y()
        .px(10.)
        .py(5.)
        .gap(2.)
        .radius(8.)
        .fill(if selected {
            ui.accent.alpha(0.14)
        } else if leaf.focused {
            ui.accent.alpha(0.06)
        } else {
            ui.raised
        })
        .border(
            1.,
            if selected {
                ui.accent.alpha(0.8)
            } else if let Some(tint) = leaf.border_tint {
                tint
            } else if leaf.focused {
                ui.accent.alpha(0.4)
            } else {
                ui.hairline
            },
        )
        .hover_border(ui.accent.alpha(0.65))
        .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
        .child(header);
    if let Some(sub) = &leaf.subtitle {
        card = card.child(
            text(sub.clone())
                .w_full()
                .min_w(0.)
                .truncate_fade()
                .font(label_font(10.5, 450.))
                .color(ui.muted),
        );
    }
    card
}

fn network_leaf_card(ui: &Ui, leaf: &NetworkLeaf, selected: bool, target: Target) -> El {
    match leaf {
        NetworkLeaf::Forward {
            nav_idx,
            url,
            remote,
            active_connections,
            pinned,
            error,
            traffic,
            ..
        } => {
            let mut detail = tr!(
                ui,
                "switch.treeForwardMeta",
                remote = remote,
                count = active_connections
            );
            if let Some(t) = traffic {
                detail.push_str(&format!(" · {t}"));
            }
            let mut help = format!("{url}\n{detail}");
            if let Some(err) = error {
                help.push_str(&format!("\n{err}"));
            }
            let icon_color = if error.is_some() {
                ui.warning
            } else {
                ui.accent
            };
            let mut header = row()
                .w_full()
                .center_y()
                .gap(6.)
                .child(symbol(&OPEN, 12., icon_color).shrink_by(0.))
                .child(
                    text(url.clone())
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade()
                        .font(label_font(11.5, 600.).mono())
                        .color(ui.foreground),
                );
            if error.is_some() {
                header = header.child(micro_pill(
                    tr!(ui, "switch.treeForwardError"),
                    ui.warning,
                    0.16,
                ));
            } else if *pinned {
                header = header.child(micro_pill(
                    tr!(ui, "switch.treeForwardPinned"),
                    ui.accent,
                    0.14,
                ));
            }
            button(ui, col())
                .key(format!("switch-item-{nav_idx}"))
                .role("button")
                .label(format!("{url} {detail}"))
                .help(help)
                .w_full()
                .h_full()
                .center_y()
                .px(10.)
                .py(5.)
                .gap(2.)
                .radius(8.)
                .fill(if selected {
                    ui.accent.alpha(0.14)
                } else {
                    ui.raised
                })
                .border(
                    1.,
                    if selected {
                        ui.accent.alpha(0.8)
                    } else if error.is_some() {
                        ui.warning.alpha(0.42)
                    } else {
                        ui.online.alpha(0.28)
                    },
                )
                .hover_border(ui.accent.alpha(0.65))
                .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
                .child(header)
                .child(
                    text(detail)
                        .w_full()
                        .min_w(0.)
                        .truncate_fade()
                        .font(label_font(10.5, 450.).mono())
                        .color(ui.muted),
                )
        }
        NetworkLeaf::ReverseShare {
            nav_idx,
            title,
            color,
            badge,
            detail,
            ..
        } => {
            let mut header = row()
                .w_full()
                .center_y()
                .gap(6.)
                .child(symbol(&GLOBE, 12., *color).shrink_by(0.))
                .child(
                    text(title.clone())
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade()
                        .font(label_font(11.5, 600.))
                        .color(ui.foreground),
                );
            if let Some((badge_text, badge_color)) = badge {
                header = header.child(micro_pill(badge_text.clone(), *badge_color, 0.16));
            }
            button(ui, col())
                .key(format!("switch-item-{nav_idx}"))
                .role("button")
                .label(format!("{title} {detail}"))
                .help(format!("{title}\n{detail}"))
                .w_full()
                .h_full()
                .center_y()
                .px(10.)
                .py(5.)
                .gap(2.)
                .radius(8.)
                .fill(if selected {
                    ui.accent.alpha(0.14)
                } else {
                    color.alpha(0.06)
                })
                .border(
                    1.,
                    if selected {
                        ui.accent.alpha(0.8)
                    } else {
                        color.alpha(0.32)
                    },
                )
                .hover_border(ui.accent.alpha(0.65))
                .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
                .child(header)
                .child(
                    text(detail.clone())
                        .w_full()
                        .min_w(0.)
                        .truncate_fade()
                        .font(label_font(10.5, 450.).mono())
                        .color(ui.muted),
                )
        }
    }
}

enum PlacedNode<'a> {
    Machine(&'a MachineBranch),
    Page(&'a PageBranch),
    Terminal(&'a TerminalLeaf),
    Network(&'a NetworkBranch),
    NetLeaf(&'a NetworkLeaf),
}

pub(super) fn view(ui: &Ui, state: &AppState, model: &TreeModel, active: usize) -> El {
    let wide = ui.panel.width >= 960.;
    let pad_x = if wide { 24. } else { 16. };
    let col_gap = if wide { 44. } else { 32. };
    let machine_w = if wide { 244. } else { 212. };
    let page_w = if wide { 196. } else { 172. };
    let terminal_w =
        (ui.panel.width - pad_x * 2. - machine_w - page_w - col_gap * 2.).clamp(260., 460.);

    let mut specs = Vec::new();
    let mut placed = Vec::new();
    let mut roots = Vec::new();
    let mut edges_meta: Vec<(usize, usize, bool, bool)> = Vec::new(); // (parent, child, is_network, highlighted)

    for branch in &model.branches {
        let m_idx = specs.len();
        roots.push(m_idx);
        specs.push(TreeSpec {
            width: machine_w,
            height: if branch.is_local {
                MACHINE_LOCAL_H
            } else {
                MACHINE_REMOTE_H
            },
            children: Vec::new(),
        });
        placed.push(PlacedNode::Machine(branch));

        for page in &branch.pages {
            let p_idx = specs.len();
            specs.push(TreeSpec {
                width: page_w,
                height: PAGE_H,
                children: Vec::new(),
            });
            placed.push(PlacedNode::Page(page));
            specs[m_idx].children.push(p_idx);

            let mut page_has_active = active == page.nav_idx || active == branch.nav_idx;
            for leaf in &page.terminals {
                let t_idx = specs.len();
                let h = if leaf.subtitle.is_some() {
                    TERMINAL_TWO_LINE_H
                } else {
                    TERMINAL_ONE_LINE_H
                };
                specs.push(TreeSpec {
                    width: terminal_w,
                    height: h,
                    children: Vec::new(),
                });
                placed.push(PlacedNode::Terminal(leaf));
                specs[p_idx].children.push(t_idx);
                let edge_active = active == leaf.nav_idx || leaf.focused || active == page.nav_idx;
                page_has_active |= active == leaf.nav_idx;
                edges_meta.push((p_idx, t_idx, false, edge_active));
            }

            let mp_active = page_has_active || page.is_current;
            edges_meta.push((m_idx, p_idx, false, mp_active));
        }

        if let Some(net) = &branch.network {
            let n_idx = specs.len();
            specs.push(TreeSpec {
                width: page_w,
                height: PAGE_H,
                children: Vec::new(),
            });
            placed.push(PlacedNode::Network(net));
            specs[m_idx].children.push(n_idx);

            let mut net_has_active = active == net.nav_idx || active == branch.nav_idx;
            for leaf in &net.leaves {
                let l_idx = specs.len();
                specs.push(TreeSpec {
                    width: terminal_w,
                    height: TERMINAL_TWO_LINE_H,
                    children: Vec::new(),
                });
                placed.push(PlacedNode::NetLeaf(leaf));
                specs[n_idx].children.push(l_idx);
                let l_nav = leaf.nav_idx();
                let edge_active = active == l_nav || active == net.nav_idx;
                net_has_active |= active == l_nav;
                edges_meta.push((n_idx, l_idx, true, edge_active));
            }

            edges_meta.push((m_idx, n_idx, true, net_has_active));
        }
    }

    let layout = graph_canvas::layout_forest(
        &specs,
        &roots,
        LayoutParams {
            col_gap,
            row_gap: ROW_GAP,
            tree_gap: TREE_GAP,
            pad_x,
            pad_y: PAD_Y,
        },
    );
    let edges: Vec<CurveEdge> = edges_meta
        .into_iter()
        .map(|(p_idx, c_idx, is_net, highlighted)| {
            let (color, width) = if highlighted {
                (ui.accent.alpha(0.75), 1.8)
            } else if is_net {
                (ui.online.alpha(0.52), 1.6)
            } else {
                (ui.foreground.alpha(0.24), 1.5)
            };
            CurveEdge {
                from: layout.boxes[p_idx].right_port(),
                to: layout.boxes[c_idx].left_port(),
                color,
                width,
                draw_ports: true,
            }
        })
        .collect();
    let scene = graph_canvas::build_edge_scene(layout.width, layout.height, &edges);

    let header_w = (pad_x * 2. + machine_w + col_gap + page_w + col_gap + terminal_w)
        .max(layout.width)
        .max(ui.panel.width);
    let mut graph =
        el().size(layout.width, layout.height)
            .shrink_by(0.)
            .child(graph_canvas::edge_layer(
                &scene,
                layout.width,
                layout.height,
            ));

    for (idx, node) in placed.into_iter().enumerate() {
        let b = layout.boxes[idx];
        let node_el = match node {
            PlacedNode::Machine(branch) => {
                let target = model.nav[branch.nav_idx].target.clone();
                row()
                    .key(format!("overview-machine-{}", branch.id))
                    .absolute(b.x, b.y)
                    .size(b.w, b.h)
                    .child(machine_card(ui, branch, active == branch.nav_idx, target))
            }
            PlacedNode::Page(page) => {
                let target = model.nav[page.nav_idx].target.clone();
                row()
                    .key(format!("overview-page-{}", page.id))
                    .absolute(b.x, b.y)
                    .size(b.w, b.h)
                    .child(page_card(ui, state, page, active == page.nav_idx, target))
            }
            PlacedNode::Terminal(leaf) => {
                let target = model.nav[leaf.nav_idx].target.clone();
                row()
                    .key(format!("overview-terminal-{}", leaf.session_id))
                    .absolute(b.x, b.y)
                    .size(b.w, b.h)
                    .child(terminal_card(
                        ui,
                        state,
                        leaf,
                        active == leaf.nav_idx,
                        target,
                    ))
            }
            PlacedNode::Network(net) => {
                let target = model.nav[net.nav_idx].target.clone();
                row()
                    .key(format!("overview-net-{}", net.machine_id))
                    .absolute(b.x, b.y)
                    .size(b.w, b.h)
                    .child(network_branch_card(ui, net, active == net.nav_idx, target))
            }
            PlacedNode::NetLeaf(leaf) => {
                let target = model.nav[leaf.nav_idx()].target.clone();
                let key = match leaf {
                    NetworkLeaf::Forward { id, .. } => format!("overview-forward-{id}"),
                    NetworkLeaf::ReverseShare { machine_id, .. } => {
                        format!("overview-share-{machine_id}")
                    }
                };
                row()
                    .key(key)
                    .absolute(b.x, b.y)
                    .size(b.w, b.h)
                    .child(network_leaf_card(
                        ui,
                        leaf,
                        active == leaf.nav_idx(),
                        target,
                    ))
            }
        };
        graph = graph.child(node_el);
    }

    col()
        .key("overview-tree-canvas")
        .w(header_w)
        .shrink_by(0.)
        .gap(6.)
        .pb(8.)
        .child(
            row()
                .key("overview-tree-headers")
                .w(header_w)
                .px(pad_x)
                .pt(12.)
                .center_y()
                .child(
                    text(tr!(ui, "switch.treeMachine"))
                        .w(machine_w)
                        .shrink_by(0.)
                        .px(4.)
                        .truncate_fade()
                        .font(label_font(10.5, 650.))
                        .color(ui.faint),
                )
                .child(el().w(col_gap).shrink_by(0.))
                .child(
                    text(tr!(ui, "switch.treeConfig"))
                        .w(page_w)
                        .shrink_by(0.)
                        .px(4.)
                        .truncate_fade()
                        .font(label_font(10.5, 650.))
                        .color(ui.faint),
                )
                .child(el().w(col_gap).shrink_by(0.))
                .child(
                    text(tr!(ui, "switch.treeTerminal"))
                        .w(terminal_w)
                        .shrink_by(0.)
                        .px(4.)
                        .truncate_fade()
                        .font(label_font(10.5, 650.))
                        .color(ui.faint),
                ),
        )
        .child(graph)
}
