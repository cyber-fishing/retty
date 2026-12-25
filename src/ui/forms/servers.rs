//! Settings -> Servers & Network Topology page.
//! Displays configured servers, route counts, Direct/ProxyJump/Relay relationships,
//! live route latency probes, capabilities, and connect/detach/clear actions.

use super::*;
use crate::config::{Machine, ResolvedRoute, RoutePolicy};
use crate::core::network_mode::NetworkShareMode;
use crate::latency::{Endpoint, Reading};
use crate::terminal::SessionStatus;
use std::collections::{HashMap, HashSet};

const LOCAL_NODE_W: f32 = 128.;
const SERVER_NODE_W: f32 = 168.;
const STEM_W: f32 = 12.;
const GUTTER_W: f32 = 18.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RouteKind {
    Direct,
    Jump,
    Relay,
}

fn route_kind(route: &ResolvedRoute) -> RouteKind {
    if route.relay.is_some() {
        RouteKind::Relay
    } else if route
        .proxy_jump
        .as_deref()
        .is_some_and(|j| !j.trim().is_empty())
    {
        RouteKind::Jump
    } else {
        RouteKind::Direct
    }
}

fn route_kind_label(ui: &Ui, kind: RouteKind) -> &'static str {
    match kind {
        RouteKind::Direct => tr!(ui, "servers.routeKindDirect"),
        RouteKind::Jump => tr!(ui, "servers.routeKindJump"),
        RouteKind::Relay => tr!(ui, "servers.routeKindRelay"),
    }
}

fn route_kind_color(ui: &Ui, kind: RouteKind) -> rune::Color {
    match kind {
        RouteKind::Direct => ui.muted,
        RouteKind::Jump => ui.warning,
        RouteKind::Relay => ui.accent,
    }
}

fn share_mode_label(mode: NetworkShareMode) -> &'static str {
    match mode {
        NetworkShareMode::Auto => "Auto",
        NetworkShareMode::Tun => "TUN",
        NetworkShareMode::Env => "Env",
    }
}

fn machine_connecting(state: &AppState, machine_id: &str) -> bool {
    state.sessions.iter().any(|s| {
        matches!(s.status(), SessionStatus::Connecting(_))
            && state
                .config
                .page(&s.page_id)
                .is_some_and(|p| p.machine_id == machine_id)
    })
}

fn route_probe_display(
    ui: &Ui,
    reading: Option<Reading>,
    proxied: bool,
) -> (Option<String>, rune::Color) {
    if proxied {
        return (None, ui.faint);
    }
    match reading {
        Some(Reading::Timed(duration)) => (Some(latency_duration(duration)), ui.online),
        Some(Reading::TimedOut) => (Some(tr!(ui, "latency.timeout").to_owned()), ui.warning),
        Some(Reading::Unreachable) => (Some(tr!(ui, "latency.unreachable").to_owned()), ui.danger),
        Some(Reading::Unknown) | Some(Reading::Pending) | None => (None, ui.faint),
    }
}

fn kind_badge(_ui: &Ui, label: impl Into<String>, color: rune::Color, fill_alpha: f32) -> El {
    let text_value = label.into();
    row()
        .shrink_by(0.)
        .h(18.)
        .px(6.)
        .center_y()
        .radius(4.)
        .fill(color.alpha(fill_alpha))
        .border(1., color.alpha(fill_alpha * 1.9))
        .child(
            text(text_value)
                .font(label_font(10., 600.))
                .color(color)
                .nowrap(),
        )
}

fn metric_tile(
    ui: &Ui,
    key: &'static str,
    label: &'static str,
    value: usize,
    color: rune::Color,
) -> El {
    col()
        .key(key)
        .min_w(112.)
        .grow(1.)
        .flex_basis(112.)
        .px(10.)
        .py(8.)
        .gap(2.)
        .radius(9.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            text(value.to_string())
                .font(label_font(18., 700.).mono())
                .color(color),
        )
        .child(
            text(label)
                .w_full()
                .min_w(0.)
                .truncate_fade()
                .font(label_font(11., 500.))
                .color(ui.muted),
        )
}

fn branch_gutter(idx: usize, total: usize, line_color: rune::Color) -> El {
    if total <= 1 {
        return col()
            .w(GUTTER_W)
            .shrink_by(0.)
            .h_full()
            .center_y()
            .child(el().w_full().h(1.).fill(line_color));
    }
    let top_color = if idx == 0 {
        rune::Color::TRANSPARENT
    } else {
        line_color
    };
    let bottom_color = if idx + 1 == total {
        rune::Color::TRANSPARENT
    } else {
        line_color
    };
    row()
        .w(GUTTER_W)
        .shrink_by(0.)
        .h_full()
        .child(
            col()
                .w(1.)
                .shrink_by(0.)
                .h_full()
                .child(el().w(1.).grow(1.).fill(top_color))
                .child(el().w(1.).h(1.).shrink_by(0.).fill(line_color))
                .child(el().w(1.).grow(1.).fill(bottom_color)),
        )
        .child(
            col()
                .w(GUTTER_W - 1.)
                .shrink_by(0.)
                .h_full()
                .center_y()
                .child(el().w_full().h(1.).fill(line_color)),
        )
}

fn route_edge_summary(ui: &Ui, routes: &[ResolvedRoute]) -> String {
    let mut labels = Vec::new();
    for kind in [RouteKind::Direct, RouteKind::Jump, RouteKind::Relay] {
        if routes.iter().any(|r| route_kind(r) == kind) {
            labels.push(route_kind_label(ui, kind));
        }
    }
    let count_text = tr!(ui, "servers.routeCount", count = routes.len());
    if labels.is_empty() {
        count_text
    } else {
        format!("{count_text} · {}", labels.join("/"))
    }
}

fn topology_children_map(
    remotes: &[&Machine],
) -> (HashMap<String, Vec<String>>, Vec<String>, HashSet<String>) {
    let valid_ids: HashSet<&str> = remotes.iter().map(|m| m.id.as_str()).collect();
    let mut relay_hosts = HashSet::new();
    let mut parent_of: HashMap<String, String> = HashMap::new();

    for m in remotes {
        let routes = m.all_routes();
        let mut jump_ids = HashSet::new();
        for route in &routes {
            if let Some(relay) = &route.relay
                && let Some(jump_id) = relay.jump_machine_id.as_deref()
                && jump_id != m.id
                && valid_ids.contains(jump_id)
            {
                relay_hosts.insert(jump_id.to_owned());
                jump_ids.insert(jump_id.to_owned());
            }
        }
        if !routes.is_empty()
            && routes.iter().all(|r| {
                r.relay
                    .as_ref()
                    .and_then(|rel| rel.jump_machine_id.as_deref())
                    .is_some_and(|jid| jid != m.id && valid_ids.contains(jid))
            })
            && jump_ids.len() == 1
            && let Some(single_parent) = jump_ids.into_iter().next()
        {
            parent_of.insert(m.id.clone(), single_parent);
        }
    }

    // Break any cycle deterministically by falling back to root.
    let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut roots = Vec::new();
    for m in remotes {
        let mut chosen_parent = parent_of.get(&m.id).cloned();
        if let Some(cursor) = chosen_parent.clone() {
            let mut seen = HashSet::new();
            seen.insert(m.id.clone());
            if cursor == m.id || !seen.insert(cursor.clone()) {
                chosen_parent = None;
            } else {
                let mut walk = parent_of.get(&cursor).cloned();
                while let Some(next) = walk {
                    if !seen.insert(next.clone()) {
                        chosen_parent = None;
                        break;
                    }
                    walk = parent_of.get(&next).cloned();
                }
            }
        }
        if let Some(pid) = chosen_parent {
            children_map.entry(pid).or_default().push(m.id.clone());
        } else {
            roots.push(m.id.clone());
        }
    }

    (children_map, roots, relay_hosts)
}

#[allow(clippy::too_many_arguments)]
fn render_topology_branch(
    ui: &Ui,
    state: &AppState,
    machine_id: &str,
    by_id: &HashMap<&str, &Machine>,
    children_map: &HashMap<String, Vec<String>>,
    relay_hosts: &HashSet<String>,
    visited: &mut HashSet<String>,
    line_color: rune::Color,
) -> Option<El> {
    if !visited.insert(machine_id.to_owned()) {
        return None;
    }
    let machine = *by_id.get(machine_id)?;
    let routes = machine.all_routes();
    let online = state.machine_active(&machine.id);
    let connecting = machine_connecting(state, &machine.id);
    let edge_color = if online {
        ui.online
    } else if connecting {
        ui.warning
    } else {
        ui.foreground.alpha(0.28)
    };
    let dot_color = if online {
        ui.online
    } else if connecting {
        ui.warning
    } else {
        ui.faint
    };
    let name = machine.display_name(ui.messages).to_owned();
    let is_relay_host = relay_hosts.contains(&machine.id);
    #[cfg(unix)]
    let active_route_id = state.hosts.route_id(&machine.id);
    #[cfg(not(unix))]
    let active_route_id: Option<String> = None;

    let sub_line = active_route_id
        .as_deref()
        .and_then(|rid| routes.iter().find(|r| r.id == rid))
        .map(|r| r.display_label(ui.messages))
        .or_else(|| machine.destination())
        .unwrap_or_default();

    let edit_id = machine.id.clone();
    let phase = state.host_phase(&machine.id);
    let (phase_label, phase_color) = match phase {
        crate::core::host_lifecycle::HostPhase::Attached => {
            (tr!(ui, "host.phaseAttached"), ui.online)
        }
        crate::core::host_lifecycle::HostPhase::Detached => {
            (tr!(ui, "host.phaseDetached"), ui.accent)
        }
        crate::core::host_lifecycle::HostPhase::Idle => (tr!(ui, "host.phaseIdle"), ui.muted),
    };
    let mut node_badges =
        row()
            .w_full()
            .gap(4.)
            .flex_wrap()
            .child(kind_badge(ui, phase_label, phase_color, 0.12));
    if is_relay_host {
        node_badges = node_badges.child(kind_badge(
            ui,
            tr!(ui, "servers.relayHostBadge"),
            ui.accent,
            0.12,
        ));
    }
    if machine.share_network {
        node_badges = node_badges.child(kind_badge(
            ui,
            share_mode_label(machine.network_share_mode),
            ui.online,
            0.10,
        ));
    }
    let has_badges = true;

    let mut card = button(ui, col())
        .key(format!("topo-node-{}", machine.id))
        .role("button")
        .label(name.clone())
        .w(SERVER_NODE_W)
        .shrink_by(0.)
        .px(9.)
        .py(7.)
        .gap(3.)
        .radius(8.)
        .fill(ui.raised)
        .border(
            1.,
            if online {
                ui.online.alpha(0.42)
            } else {
                ui.border
            },
        )
        .hover_border(ui.accent.alpha(0.65))
        .on_press(move |s: &mut AppState| s.open_machine_form(Some(&edit_id)))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(5.)
                .child(dot(dot_color).shrink_by(0.))
                .child(
                    text(name)
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade()
                        .font(label_font(12., 650.))
                        .color(ui.foreground),
                ),
        )
        .child(
            text(sub_line.clone())
                .w_full()
                .min_w(0.)
                .truncate_fade()
                .font(label_font(10., 450.).mono())
                .color(ui.muted)
                .help(sub_line),
        );
    if has_badges {
        card = card.child(node_badges);
    }

    let edge_text = route_edge_summary(ui, &routes);
    let edge = row()
        .center_y()
        .shrink_by(0.)
        .child(el().w(8.).h(1.).shrink_by(0.).fill(edge_color))
        .child(
            row()
                .key(format!("topo-edge-{}", machine.id))
                .shrink_by(0.)
                .h(18.)
                .px(6.)
                .center_y()
                .radius(9.)
                .fill(edge_color.alpha(0.12))
                .border(1., edge_color.alpha(0.32))
                .child(
                    text(edge_text)
                        .font(label_font(9.5, 600.))
                        .color(if online {
                            ui.online
                        } else if connecting {
                            ui.warning
                        } else {
                            ui.muted
                        })
                        .nowrap(),
                ),
        )
        .child(el().w(8.).h(1.).shrink_by(0.).fill(edge_color));

    let mut branch = row().center_y().child(edge).child(card);

    if let Some(child_ids) = children_map.get(machine_id)
        && !child_ids.is_empty()
    {
        let mut child_rows = Vec::new();
        for cid in child_ids {
            if let Some(el) = render_topology_branch(
                ui,
                state,
                cid,
                by_id,
                children_map,
                relay_hosts,
                visited,
                line_color,
            ) {
                child_rows.push(el);
            }
        }
        if !child_rows.is_empty() {
            let total = child_rows.len();
            let mut sub_col = col().gap(0.);
            for (idx, child_el) in child_rows.into_iter().enumerate() {
                sub_col = sub_col.child(
                    row()
                        .child(branch_gutter(idx, total, line_color))
                        .child(col().py(4.).child(child_el)),
                );
            }
            branch = branch
                .child(el().w(STEM_W).h(1.).shrink_by(0.).fill(line_color))
                .child(sub_col);
        }
    }

    Some(branch)
}

fn topology_card(
    ui: &Ui,
    state: &AppState,
    local: Option<&Machine>,
    remotes: &[&Machine],
    children_map: &HashMap<String, Vec<String>>,
    roots: &[String],
    relay_hosts: &HashSet<String>,
) -> El {
    let line_color = ui.foreground.alpha(0.18);
    let local_name = local
        .map(|m| m.display_name(ui.messages))
        .unwrap_or_else(|| tr!(ui, "machine.local"))
        .to_owned();

    let header = row()
        .w_full()
        .center_y()
        .gap(8.)
        .flex_wrap()
        .child(
            row()
                .grow(1.)
                .min_w(140.)
                .center_y()
                .gap(6.)
                .child(symbol(&LINK, 14., ui.accent).shrink_by(0.))
                .child(
                    text(tr!(ui, "servers.topologyTitle"))
                        .min_w(0.)
                        .truncate_fade()
                        .font(label_font(12.5, 650.))
                        .color(ui.foreground),
                ),
        )
        .child(
            row()
                .shrink_by(0.)
                .center_y()
                .gap(5.)
                .child(kind_badge(
                    ui,
                    tr!(ui, "servers.routeKindDirect"),
                    ui.muted,
                    0.10,
                ))
                .child(kind_badge(
                    ui,
                    tr!(ui, "servers.routeKindJump"),
                    ui.warning,
                    0.12,
                ))
                .child(kind_badge(
                    ui,
                    tr!(ui, "servers.routeKindRelay"),
                    ui.accent,
                    0.12,
                )),
        );

    let local_node = col()
        .key("topo-node-local")
        .w(LOCAL_NODE_W)
        .shrink_by(0.)
        .px(10.)
        .py(8.)
        .gap(2.)
        .radius(8.)
        .fill(ui.raised)
        .border(1., ui.accent.alpha(0.42))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(5.)
                .child(symbol(&PROMPT, 12.5, ui.accent).shrink_by(0.))
                .child(
                    text(local_name)
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade()
                        .font(label_font(12., 650.))
                        .color(ui.foreground),
                ),
        )
        .child(
            text(tr!(ui, "servers.topologyLocalRole"))
                .w_full()
                .min_w(0.)
                .truncate_fade()
                .font(label_font(10., 500.))
                .color(ui.muted),
        );

    let diagram_body = if remotes.is_empty() {
        row()
            .center_y()
            .gap(10.)
            .child(local_node)
            .child(el().w(24.).h(1.).shrink_by(0.).fill(line_color))
            .child(
                text(tr!(ui, "servers.topologyEmpty"))
                    .font(label_font(11.5, 500.))
                    .color(ui.faint),
            )
    } else {
        let by_id: HashMap<&str, &Machine> = remotes.iter().map(|m| (m.id.as_str(), *m)).collect();
        let mut visited = HashSet::new();
        let mut root_branches = Vec::new();
        for rid in roots {
            if let Some(el) = render_topology_branch(
                ui,
                state,
                rid,
                &by_id,
                children_map,
                relay_hosts,
                &mut visited,
                line_color,
            ) {
                root_branches.push(el);
            }
        }
        // Render any remaining detached nodes so nothing is ever hidden.
        for m in remotes {
            if !visited.contains(&m.id)
                && let Some(el) = render_topology_branch(
                    ui,
                    state,
                    &m.id,
                    &by_id,
                    children_map,
                    relay_hosts,
                    &mut visited,
                    line_color,
                )
            {
                root_branches.push(el);
            }
        }
        let total = root_branches.len();
        let mut col_children = col().gap(0.);
        for (idx, child_el) in root_branches.into_iter().enumerate() {
            col_children = col_children.child(
                row()
                    .child(branch_gutter(idx, total, line_color))
                    .child(col().py(4.).child(child_el)),
            );
        }
        row()
            .center_y()
            .child(local_node)
            .child(el().w(STEM_W).h(1.).shrink_by(0.).fill(line_color))
            .child(col_children)
    };

    col()
        .key("servers-topology-diagram")
        .w_full()
        .px(12.)
        .py(11.)
        .gap(9.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(header)
        .child(
            row().w_full().scroll_x().child(
                col()
                    .key("servers-topology-canvas")
                    .px(2.)
                    .py(2.)
                    .child(diagram_body),
            ),
        )
}

fn local_server_card(ui: &Ui, state: &AppState, machine: &Machine) -> El {
    let id = machine.id.clone();
    let name = machine.display_name(ui.messages).to_owned();
    let pages_count = state.config.pages_of(&machine.id).count();
    let terminals_count: usize = state
        .config
        .pages_of(&machine.id)
        .map(|p| state.terminal_count(&p.id))
        .sum();
    let summary = tr!(
        ui,
        "servers.localSummary",
        pages = pages_count,
        terminals = terminals_count
    );

    row()
        .w_full()
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            button(
                ui,
                row()
                    .key(format!("server-settings-{id}"))
                    .role("button")
                    .label(name.clone())
                    .w_full()
                    .px(12.)
                    .py(10.)
                    .center_y()
                    .radius(10.)
                    .gap(10.),
            )
            .grow(1.)
            .min_w(0.)
            .on_press(move |s: &mut AppState| s.open_machine_form(Some(&id)))
            .child(symbol(&PROMPT, 15., ui.accent).shrink_by(0.))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(2.)
                    .child(
                        text(name)
                            .min_w(0.)
                            .truncate_fade()
                            .font(label_font(13., 650.))
                            .color(ui.foreground),
                    )
                    .child(
                        text(summary)
                            .min_w(0.)
                            .truncate_fade()
                            .font(label_font(11., 500.))
                            .color(ui.muted),
                    ),
            )
            .child(
                symbol(&RIGHT, 15., ui.muted)
                    .key(format!("machine-open-icon-{}", machine.id))
                    .shrink_by(0.),
            ),
        )
}

fn remote_server_card(
    ui: &Ui,
    state: &AppState,
    machine: &Machine,
    machine_names: &HashMap<&str, &str>,
    is_relay_host: bool,
) -> El {
    let id = machine.id.clone();
    let name = machine.display_name(ui.messages).to_owned();
    let phase = state.host_phase(&machine.id);
    let connected = phase == crate::core::host_lifecycle::HostPhase::Attached;
    let detached = phase == crate::core::host_lifecycle::HostPhase::Detached;
    let connecting = machine_connecting(state, &machine.id);
    let routes = machine.all_routes();
    let route_count_text = tr!(ui, "servers.routeCount", count = routes.len());

    #[cfg(unix)]
    let active_route = state.hosts.route_id(&machine.id);
    #[cfg(not(unix))]
    let active_route: Option<String> = None;

    let (phase_label, phase_color) = match phase {
        crate::core::host_lifecycle::HostPhase::Attached => {
            (tr!(ui, "host.phaseAttached"), ui.online)
        }
        crate::core::host_lifecycle::HostPhase::Detached => {
            (tr!(ui, "host.phaseDetached"), ui.accent)
        }
        crate::core::host_lifecycle::HostPhase::Idle => (tr!(ui, "host.phaseIdle"), ui.muted),
    };
    let mut badges = row().w_full().gap(5.).flex_wrap().center_y();
    badges = badges.child(
        row()
            .key(format!("server-phase-{}", machine.id))
            .shrink_by(0.)
            .child(kind_badge(ui, phase_label, phase_color, 0.12)),
    );
    badges = badges.child(kind_badge(
        ui,
        if machine.remote_daemon {
            tr!(ui, "servers.daemonHosted")
        } else {
            tr!(ui, "servers.daemonPlain")
        },
        if machine.remote_daemon {
            ui.accent
        } else {
            ui.muted
        },
        0.10,
    ));
    if machine.share_network {
        badges = badges.child(kind_badge(
            ui,
            tr!(
                ui,
                "servers.networkShareOn",
                mode = share_mode_label(machine.network_share_mode)
            ),
            ui.online,
            0.10,
        ));
    }
    if is_relay_host {
        badges = badges.child(kind_badge(
            ui,
            tr!(ui, "servers.relayHostBadge"),
            ui.accent,
            0.12,
        ));
    }

    let status_dot = if connected {
        dot(ui.online)
            .key(format!("machine-online-{}", machine.id))
            .shrink_by(0.)
    } else if connecting {
        dot(ui.warning).shrink_by(0.)
    } else if detached {
        dot(ui.accent).shrink_by(0.)
    } else {
        dot(ui.faint).shrink_by(0.)
    };

    let main_btn = button(
        ui,
        row()
            .key(format!("server-settings-{id}"))
            .role("button")
            .label(name.clone())
            .w_full()
            .px(8.)
            .py(6.)
            .center_y()
            .radius(8.)
            .gap(9.),
    )
    .grow(1.)
    .min_w(0.)
    .on_press(move |s: &mut AppState| s.open_machine_form(Some(&id)))
    .child(status_dot)
    .child(
        col()
            .grow(1.)
            .min_w(0.)
            .gap(4.)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(7.)
                    .child(
                        text(name)
                            .min_w(0.)
                            .shrink()
                            .truncate_fade()
                            .font(label_font(13., 650.))
                            .color(ui.foreground),
                    )
                    .child(
                        row()
                            .key(format!("server-routes-count-{}", machine.id))
                            .shrink_by(0.)
                            .h(18.)
                            .px(6.)
                            .center_y()
                            .radius(4.)
                            .fill(ui.raised)
                            .border(1., ui.border)
                            .child(
                                text(route_count_text)
                                    .font(label_font(10., 600.))
                                    .color(ui.body)
                                    .nowrap(),
                            ),
                    ),
            )
            .child(badges),
    )
    .child(
        symbol(&RIGHT, 15., ui.muted)
            .key(format!("machine-open-icon-{}", machine.id))
            .shrink_by(0.),
    );

    let mut header_row = row().w_full().center_y().gap(6.).child(main_btn);
    if !connected {
        let connect_id = machine.id.clone();
        header_row = header_row.child(
            text_button(
                ui,
                format!("connect-server-{connect_id}"),
                if detached {
                    tr!(ui, "host.reattach")
                } else {
                    tr!(ui, "host.attach")
                },
                false,
                move |s, _| s.connect_from_settings(&connect_id),
            )
            .h(26.)
            .px(10.)
            .shrink_by(0.),
        );
        #[cfg(unix)]
        if detached && machine.remote_daemon {
            let kill_id = machine.id.clone();
            header_row = header_row.child(
                button(ui, row())
                    .key(format!("kill-server-{kill_id}"))
                    .role("button")
                    .label(tr!(ui, "host.kill"))
                    .help(tr!(ui, "host.killHelp"))
                    .size(26., 26.)
                    .center()
                    .radius(6.)
                    .fill(ui.danger.alpha(0.10))
                    .border(1., ui.danger.alpha(0.32))
                    .shrink_by(0.)
                    .on_press(move |s: &mut AppState| s.request_kill_host(&kill_id))
                    .child(symbol(&TRASH, 13.5, ui.danger)),
            );
        }
    } else {
        #[cfg(unix)]
        {
            let detach_id = machine.id.clone();
            let kill_id = machine.id.clone();
            header_row = header_row
                .child(
                    text_button(
                        ui,
                        format!("detach-server-{detach_id}"),
                        tr!(ui, "host.detachShort"),
                        false,
                        move |s, _| s.detach_host(&detach_id),
                    )
                    .h(26.)
                    .px(8.)
                    .shrink_by(0.)
                    .help(tr!(ui, "host.detachHelp")),
                )
                .child(
                    button(ui, row())
                        .key(format!("kill-server-{kill_id}"))
                        .role("button")
                        .label(tr!(ui, "host.kill"))
                        .help(tr!(ui, "host.killHelp"))
                        .size(26., 26.)
                        .center()
                        .radius(6.)
                        .fill(ui.danger.alpha(0.10))
                        .border(1., ui.danger.alpha(0.32))
                        .shrink_by(0.)
                        .on_press(move |s: &mut AppState| s.request_kill_host(&kill_id))
                        .child(symbol(&TRASH, 13.5, ui.danger)),
                );
        }
    }

    let mut routes_col = col()
        .key(format!("server-routes-{}", machine.id))
        .w_full()
        .gap(5.)
        .pt(6.)
        .border_sides([1., 0., 0., 0.], ui.hairline);

    if routes.len() > 1 {
        let policy_label = match machine.route_policy {
            RoutePolicy::Priority => tr!(ui, "route.policyPriority"),
            RoutePolicy::Fastest => tr!(ui, "route.policyFastest"),
        };
        let toggle_id = machine.id.clone();
        routes_col = routes_col.child(
            row()
                .w_full()
                .px(2.)
                .center_y()
                .gap(8.)
                .child(
                    text(tr!(ui, "servers.routesHeading", count = routes.len()))
                        .grow(1.)
                        .min_w(0.)
                        .truncate_fade()
                        .font(label_font(10.5, 600.))
                        .color(ui.muted),
                )
                .child(
                    button(ui, row())
                        .key(format!("server-route-policy-{}", machine.id))
                        .role("button")
                        .label(format!("{}: {policy_label}", tr!(ui, "route.policy")))
                        .shrink_by(0.)
                        .h(20.)
                        .px(7.)
                        .center_y()
                        .radius(5.)
                        .fill(ui.raised)
                        .border(1., ui.border)
                        .on_press(move |s: &mut AppState| s.toggle_machine_route_policy(&toggle_id))
                        .child(
                            text(policy_label)
                                .font(label_font(10., 600.))
                                .color(ui.body)
                                .nowrap(),
                        ),
                ),
        );
    }

    for (idx, route) in routes.into_iter().enumerate() {
        let is_active = connected && active_route.as_deref() == Some(route.id.as_str());
        let kind = route_kind(&route);
        let endpoint = Endpoint::route(&route);
        let reading = endpoint.as_ref().and_then(|e| state.probes.get(e));
        let (rtt_opt, probe_color) = route_probe_display(ui, reading, endpoint.is_none());
        let dot_color = if is_active { ui.online } else { probe_color };
        let label = route.display_label(ui.messages);
        let target = route.target_summary();
        let jump_hint = route
            .relay
            .as_ref()
            .and_then(|rel| rel.jump_machine_id.as_deref())
            .and_then(|jid| machine_names.get(jid).copied())
            .map(|jname| tr!(ui, "servers.relayVia", host = jname));

        let mut title_row = row().w_full().center_y().gap(6.).child(
            text(label.clone())
                .min_w(0.)
                .shrink()
                .truncate_fade()
                .font(label_font(11.5, 600.))
                .color(ui.foreground)
                .help(label),
        );
        if let Some(via) = jump_hint {
            title_row = title_row.child(
                text(via.clone())
                    .min_w(0.)
                    .shrink()
                    .truncate_fade()
                    .font(label_font(10., 550.))
                    .color(ui.accent)
                    .help(via),
            );
        }

        let mut row_el = row()
            .key(format!("server-route-{}-{}", machine.id, route.id))
            .w_full()
            .px(8.)
            .py(6.)
            .gap(7.)
            .center_y()
            .radius(7.)
            .fill(if is_active {
                ui.accent.alpha(0.10)
            } else {
                ui.raised
            })
            .border(
                1.,
                if is_active {
                    ui.accent.alpha(0.32)
                } else {
                    rune::Color::TRANSPARENT
                },
            )
            .child(
                text(format!("#{}", idx + 1))
                    .shrink_by(0.)
                    .font(label_font(10., 600.).mono())
                    .color(ui.faint),
            )
            .child(dot(dot_color).shrink_by(0.))
            .child(kind_badge(
                ui,
                route_kind_label(ui, kind),
                route_kind_color(ui, kind),
                if kind == RouteKind::Direct {
                    0.10
                } else {
                    0.12
                },
            ))
            .child(
                col().grow(1.).min_w(0.).gap(1.5).child(title_row).child(
                    text(target.clone())
                        .w_full()
                        .min_w(0.)
                        .truncate_fade()
                        .font(label_font(10., 450.).mono())
                        .color(ui.faint)
                        .help(target),
                ),
            );

        if let Some(rtt) = rtt_opt {
            row_el = row_el.child(
                text(rtt)
                    .shrink_by(0.)
                    .font(label_font(10., 550.).mono())
                    .color(probe_color),
            );
        }

        if is_active {
            row_el = row_el.child(kind_badge(ui, tr!(ui, "route.active"), ui.online, 0.14));
        } else if machine.remote_daemon {
            #[cfg(unix)]
            {
                let host = machine.id.clone();
                let rid = route.id.clone();
                let action = if connected {
                    tr!(ui, "route.switch")
                } else {
                    tr!(ui, "route.connect")
                };
                row_el = row_el.child(
                    text_button(
                        ui,
                        format!("server-route-switch-{}-{}", machine.id, route.id),
                        action,
                        false,
                        move |s, _| s.switch_route(&host, &rid),
                    )
                    .h(22.)
                    .px(7.)
                    .shrink_by(0.),
                );
            }
        }

        routes_col = routes_col.child(row_el);
    }

    col()
        .w_full()
        .px(8.)
        .py(8.)
        .gap(6.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(header_row)
        .child(routes_col)
}

pub(super) fn view(ui: &Ui, state: &AppState) -> El {
    let local = state.config.machines.iter().find(|m| m.is_local());
    let remotes: Vec<&Machine> = state
        .config
        .machines
        .iter()
        .filter(|m| !m.is_local())
        .collect();
    let machine_names: HashMap<&str, &str> = state
        .config
        .machines
        .iter()
        .map(|m| (m.id.as_str(), m.display_name(ui.messages)))
        .collect();

    let configured_count = remotes.len();
    let online_count = remotes
        .iter()
        .filter(|m| state.machine_active(&m.id))
        .count();
    let mut total_routes = 0usize;
    let mut indirect_routes = 0usize;
    for m in &remotes {
        for route in m.all_routes() {
            total_routes += 1;
            if route_kind(&route) != RouteKind::Direct {
                indirect_routes += 1;
            }
        }
    }

    let (children_map, roots, relay_hosts) = topology_children_map(&remotes);

    let mut content = col()
        .w_full()
        .pb(12.)
        .gap(12.)
        .child(
            row()
                .gap(9.)
                .center_y()
                .w_full()
                .child(text_button(
                    ui,
                    "add-machine",
                    tr!(ui, "machine.add"),
                    true,
                    |s, _| s.open_machine_form(None),
                ))
                .child(text_button(
                    ui,
                    "import-machines",
                    tr!(ui, "import.title"),
                    false,
                    |s, _| s.open_import(),
                )),
        )
        .child(
            row()
                .key("servers-topology-metrics")
                .w_full()
                .gap(8.)
                .flex_wrap()
                .child(metric_tile(
                    ui,
                    "servers-metric-configured",
                    tr!(ui, "servers.metricConfigured"),
                    configured_count,
                    ui.foreground,
                ))
                .child(metric_tile(
                    ui,
                    "servers-metric-online",
                    tr!(ui, "servers.metricOnline"),
                    online_count,
                    if online_count > 0 {
                        ui.online
                    } else {
                        ui.muted
                    },
                ))
                .child(metric_tile(
                    ui,
                    "servers-metric-routes",
                    tr!(ui, "servers.metricRoutes"),
                    total_routes,
                    ui.accent,
                ))
                .child(metric_tile(
                    ui,
                    "servers-metric-indirect",
                    tr!(ui, "servers.metricIndirect"),
                    indirect_routes,
                    if indirect_routes > 0 {
                        ui.warning
                    } else {
                        ui.muted
                    },
                )),
        )
        .child(topology_card(
            ui,
            state,
            local,
            &remotes,
            &children_map,
            &roots,
            &relay_hosts,
        ))
        .child(super::divider(ui));

    let mut active = col().key("servers-connected").w_full().gap(8.);
    let mut saved = col().key("servers-saved").w_full().gap(8.);
    let mut has_active = false;
    let mut has_saved = false;

    for machine in &state.config.machines {
        if machine.is_local() {
            active = active.child(local_server_card(ui, state, machine));
            has_active = true;
            continue;
        }
        let card = remote_server_card(
            ui,
            state,
            machine,
            &machine_names,
            relay_hosts.contains(&machine.id),
        );
        if state.machine_active(&machine.id) {
            active = active.child(card);
            has_active = true;
        } else {
            saved = saved.child(card);
            has_saved = true;
        }
    }

    if has_active {
        content = content
            .child(super::settings::section_heading(
                ui,
                "settings-connected-heading",
                tr!(ui, "settings.connected"),
            ))
            .child(active);
    }
    if has_saved {
        content = content
            .child(super::settings::section_heading(
                ui,
                "settings-saved-heading",
                tr!(ui, "settings.savedServers"),
            ))
            .child(saved);
    }
    content
}
