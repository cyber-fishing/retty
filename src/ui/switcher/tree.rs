//! Horizontal forest renderer for Page Overview (connected nodes only):
//! `Online machines -> Config -> Terminal`.

use super::Target;
use super::*;
use crate::core::notify::SessionActivity;
use crate::terminal::SessionStatus;
use crate::ui::graph_canvas::{self, CurveEdge, LayoutParams, TreeSpec};
use std::path::Path;

pub(super) const OVERVIEW_INIT_MARKER: &str = "__overview_init__";

const MACHINE_H: f32 = 54.;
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

#[derive(Clone, Copy)]
enum TerminalState {
    Working,
    Blocked,
    Error,
    Done,
    Connecting,
    Stopped,
    Bell,
    Idle,
}

struct TerminalLeaf {
    nav_idx: usize,
    session_id: usize,
    title: String,
    subtitle: Option<String>,
    state_kind: TerminalState,
    state_label: &'static str,
    border_tint: Option<rune::Color>,
    grouped: bool,
    tooltip: String,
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

struct MachineBranch {
    nav_idx: usize,
    id: String,
    name: String,
    is_local: bool,
    connecting: bool,
    tooltip: String,
    total_terminals: usize,
    pages: Vec<PageBranch>,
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

        // Show only machines with active terminals; remote hosts must also be connected.
        if total_terminals == 0 || (!machine.is_local() && !state.machine_active(&machine.id)) {
            continue;
        }

        let connecting = !machine.is_local()
            && state.sessions.iter().any(|s| {
                matches!(s.status(), SessionStatus::Connecting(_))
                    && state
                        .config
                        .page(&s.page_id)
                        .is_some_and(|p| p.machine_id == machine.id)
            });

        let machine_target = active_pages
            .iter()
            .find(|(page, _, _)| page.is_root())
            .or_else(|| active_pages.first())
            .map(|(page, _, _)| Target::Page(page.id.clone()))
            .expect("machine has active pages");

        let m_nav_idx = nav.len();
        nav.push(NavNode {
            target: machine_target,
            parent: None,
            first_child: None,
            prev_same_level: None,
            next_same_level: None,
        });
        machine_nav_indices.push(m_nav_idx);

        let name = machine.display_name(ui.messages).to_owned();
        let tooltip = match machine.destination() {
            Some(addr) if !machine.is_local() && addr != name => format!("{name}\n{addr}"),
            _ => name.clone(),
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
                let status = session.status();
                let grouped = view.group_of(sid).is_some();
                let has_bell = state.tab_has_bell(sid);
                let (state_kind, state_label, border_tint) =
                    match (state.session_activity(sid), status) {
                        (SessionActivity::Working, _) => {
                            stats.working += 1;
                            (
                                TerminalState::Working,
                                tr!(ui, "program.working"),
                                Some(ui.accent.alpha(0.36)),
                            )
                        }
                        (SessionActivity::Blocked, _) => {
                            stats.attention += 1;
                            (
                                TerminalState::Blocked,
                                tr!(ui, "program.blocked"),
                                Some(ui.warning.alpha(0.48)),
                            )
                        }
                        (SessionActivity::Error, _) => {
                            stats.attention += 1;
                            (
                                TerminalState::Error,
                                tr!(ui, "program.error"),
                                Some(ui.danger.alpha(0.48)),
                            )
                        }
                        (SessionActivity::Done, _) => {
                            stats.idle += 1;
                            (TerminalState::Done, tr!(ui, "program.done"), None)
                        }
                        (SessionActivity::Idle, SessionStatus::Connecting(_)) => {
                            stats.working += 1;
                            (
                                TerminalState::Connecting,
                                tr!(ui, "switch.treeConnecting"),
                                Some(ui.warning.alpha(0.42)),
                            )
                        }
                        (
                            SessionActivity::Idle,
                            SessionStatus::Lost(_)
                            | SessionStatus::Exited(_)
                            | SessionStatus::Missing,
                        ) => {
                            stats.attention += 1;
                            (
                                TerminalState::Stopped,
                                tr!(ui, "switch.treeExited"),
                                Some(ui.danger.alpha(0.48)),
                            )
                        }
                        (
                            SessionActivity::Idle,
                            SessionStatus::Running | SessionStatus::Dormant,
                        ) if has_bell => {
                            stats.attention += 1;
                            (TerminalState::Bell, tr!(ui, "notify.bell"), None)
                        }
                        (
                            SessionActivity::Idle,
                            SessionStatus::Running | SessionStatus::Dormant,
                        ) => {
                            stats.idle += 1;
                            (TerminalState::Idle, tr!(ui, "switch.treeIdle"), None)
                        }
                    };
                let subtitle = if let Some(agent) = agent_name {
                    Some(agent)
                } else {
                    let cwd_label = shorten_cwd(session.display_cwd(), &home);
                    (cwd_label != title && cwd_label != "~").then_some(cwd_label)
                };
                let tip = match &subtitle {
                    Some(sub) => format!("{title}\n{sub}\n{state_label}"),
                    None => format!("{title}\n{state_label}"),
                };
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
                    state_kind,
                    state_label,
                    border_tint,
                    grouped,
                    tooltip: tip,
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

        nav[m_nav_idx].first_child = first_child_nav;

        branches.push(MachineBranch {
            nav_idx: m_nav_idx,
            id: machine.id.clone(),
            name,
            is_local: machine.is_local(),
            connecting,
            tooltip,
            total_terminals,
            pages: page_branches,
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
    let summary = tr!(
        ui,
        "switch.treeSummary",
        pages = branch.pages.len(),
        terminals = branch.total_terminals
    );
    let mut header = row().w_full().center_y().gap(6.);
    if branch.is_local {
        header = header.child(symbol(&PROMPT, 14., ui.accent).shrink_by(0.));
    } else {
        let mut indicator = dot(if branch.connecting {
            ui.warning
        } else {
            ui.online
        })
        .shrink_by(0.);
        if branch.connecting && !ui.reduce_motion {
            indicator = indicator.cycle(BREATHE_CYCLE);
        }
        header = header.child(indicator);
    }
    header = header.child(
        text(branch.name.clone())
            .min_w(0.)
            .grow(1.)
            .truncate_fade()
            .font(label_font(12.5, 650.))
            .color(ui.foreground),
    );

    button(ui, col())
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
        .on_press(move |s: &mut AppState, _: &mut Tx| target.open(s))
        .child(header)
        .child(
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
            symbol(&FOLDER_OPEN, 14., ui.accent)
                .key(format!("overview-current-{}", page.id))
                .help(tr!(ui, "switch.current"))
                .shrink_by(0.),
        );
    } else {
        header = header.child(symbol(&PAGE, 14., ui.muted).shrink_by(0.));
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
        .on_press(move |s: &mut AppState, _: &mut Tx| target.open(s))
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

fn terminal_card(ui: &Ui, leaf: &TerminalLeaf, selected: bool, target: Target) -> El {
    let state_key = format!("overview-term-signal-{}", leaf.session_id);
    let label = leaf.state_label;
    let leading_child = match leaf.state_kind {
        TerminalState::Working => spinner(ui, 13., ui.accent)
            .key(state_key)
            .label(label)
            .help(label),
        TerminalState::Blocked => symbol(&CIRCLE_HELP, 13., ui.warning)
            .key(state_key)
            .label(label)
            .help(label),
        TerminalState::Error => symbol(&ALERT, 13., ui.danger)
            .key(state_key)
            .label(label)
            .help(label),
        TerminalState::Done => symbol(&CHECK, 13., ui.online)
            .key(state_key)
            .label(label)
            .help(label),
        TerminalState::Connecting => spinner(ui, 13., ui.warning)
            .key(state_key)
            .label(label)
            .help(label),
        TerminalState::Stopped => symbol(&UNPLUG, 13., ui.danger)
            .key(state_key)
            .label(label)
            .help(label),
        TerminalState::Bell => {
            let mut b = dot(ui.accent).key(state_key).label(label).help(label);
            if !ui.reduce_motion {
                b = b.cycle(BREATHE_CYCLE);
            }
            b
        }
        TerminalState::Idle => symbol(
            tabs::program_icon(&leaf.title, leaf.grouped),
            14.5,
            if leaf.focused { ui.accent } else { ui.muted },
        )
        .key(state_key)
        .label(label)
        .help(label),
    };
    let header = row()
        .w_full()
        .center_y()
        .gap(6.)
        .child(
            row()
                .size(15., 15.)
                .center()
                .shrink_by(0.)
                .child(leading_child),
        )
        .child(
            text(leaf.title.clone())
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .font(label_font(12., if leaf.focused { 650. } else { 550. }))
                .color(ui.foreground),
        );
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
        .on_press(move |s: &mut AppState, _: &mut Tx| target.open(s))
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

enum PlacedNode<'a> {
    Machine(&'a MachineBranch),
    Page(&'a PageBranch),
    Terminal(&'a TerminalLeaf),
}

pub(super) fn view(
    ui: &Ui,
    state: &AppState,
    model: &TreeModel,
    active: usize,
    viewport_w: f32,
    viewport_h: f32,
) -> El {
    let wide = ui.panel.width >= 960.;
    let pad_x = if wide { 24. } else { 16. };
    let col_gap = if wide { 44. } else { 32. };
    let machine_w = if wide { 244. } else { 212. };
    let page_w = if wide { 196. } else { 172. };
    let terminal_w =
        (ui.panel.width - pad_x * 2. - machine_w - page_w - col_gap * 2.).clamp(260., 380.);

    let mut specs = Vec::new();
    let mut placed = Vec::new();
    let mut roots = Vec::new();
    let mut edges_meta: Vec<(usize, usize, bool)> = Vec::new(); // (parent, child, highlighted)

    for branch in &model.branches {
        let m_idx = specs.len();
        roots.push(m_idx);
        specs.push(TreeSpec {
            width: machine_w,
            height: MACHINE_H,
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
                edges_meta.push((p_idx, t_idx, edge_active));
            }

            let mp_active = page_has_active || page.is_current;
            edges_meta.push((m_idx, p_idx, mp_active));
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
        .map(|(p_idx, c_idx, highlighted)| {
            let (color, width) = if highlighted {
                (ui.accent.alpha(0.75), 1.8)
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

    let content_w = layout.width;
    let header_h = 28.;
    let content_h = header_h + 6. + layout.height + 8.;
    let extra_x = ((viewport_w - content_w) * 0.5).max(0.);
    let extra_y = ((viewport_h - content_h) * 0.5).max(0.);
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
                    .child(terminal_card(ui, leaf, active == leaf.nav_idx, target))
            }
        };
        graph = graph.child(node_el);
    }

    let canvas = col()
        .key("overview-tree-canvas")
        .w(content_w)
        .shrink_by(0.)
        .gap(6.)
        .pb(8.)
        .child(
            row()
                .key("overview-tree-headers")
                .w(content_w)
                .h(header_h)
                .px(pad_x)
                .pt(10.)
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
        .child(graph);
    col().shrink_by(0.).pl(extra_x).pt(extra_y).child(canvas)
}
