//! Horizontal tree renderer for Page Overview:
//! `Machine (root) → WorkPage Config → Terminal (by computed tab title)`.

use super::Target;
use super::*;
use crate::terminal::SessionStatus;
use crate::ui::graph_canvas::{self, CurveEdge, LayoutParams, TreeSpec};
use std::path::Path;

pub(super) const OVERVIEW_INIT_MARKER: &str = "__overview_init__";

const MACHINE_W: f32 = 172.;
const MACHINE_H: f32 = 52.;
const PAGE_W: f32 = 176.;
const PAGE_H: f32 = 52.;
const TERMINAL_W: f32 = 244.;
const TERMINAL_TWO_LINE_H: f32 = 48.;
const TERMINAL_ONE_LINE_H: f32 = 34.;
const COL_GAP: f32 = 42.;
const ROW_GAP: f32 = 8.;
const TREE_GAP: f32 = 16.;
const PAD_X: f32 = 16.;
const PAD_Y: f32 = 8.;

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
    empty_nav_idx: Option<usize>,
}

struct MachineBranch {
    nav_idx: usize,
    id: String,
    name: String,
    is_local: bool,
    online: bool,
    connecting: bool,
    route_count: usize,
    total_terminals: usize,
    pages: Vec<PageBranch>,
}

pub(super) struct TreeModel {
    branches: Vec<MachineBranch>,
    pub nav: Vec<NavNode>,
    pub default_selected: usize,
    pub estimated_rows: usize,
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
    let mut estimated_rows = 0usize;

    for machine in &state.config.machines {
        let online = machine.is_local() || state.machine_active(&machine.id);
        let mut pages_list: Vec<_> = state
            .config
            .pages_of(&machine.id)
            .filter(|page| !page.is_root() || state.terminal_count(&page.id) > 0)
            .collect();
        if pages_list.is_empty()
            && (machine.is_local() || online)
            && let Some(root) = state
                .config
                .pages_of(&machine.id)
                .find(|page| page.is_root())
        {
            pages_list.push(root);
        }
        if pages_list.is_empty() {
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

        let machine_target = if !online {
            Target::Machine(machine.id.clone())
        } else if let Some(root) = state
            .config
            .pages_of(&machine.id)
            .find(|page| page.is_root())
        {
            Target::Page(root.id.clone())
        } else {
            Target::Page(pages_list[0].id.clone())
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

        let mut page_branches = Vec::new();
        let mut total_terminals = 0usize;
        let mut first_page_nav = None;

        for page in pages_list {
            let p_nav_idx = nav.len();
            let page_target = if !online && state.terminal_count(&page.id) == 0 {
                Target::Machine(machine.id.clone())
            } else {
                Target::Page(page.id.clone())
            };
            nav.push(NavNode {
                target: page_target.clone(),
                parent: Some(m_nav_idx),
                first_child: None,
                prev_same_level: None,
                next_same_level: None,
            });
            if first_page_nav.is_none() {
                first_page_nav = Some(p_nav_idx);
            }
            page_nav_indices.push(p_nav_idx);
            let is_current = &page.id == active_page_id;
            if is_current {
                active_page_nav = Some(p_nav_idx);
            }

            let mut terminals = Vec::new();
            let mut first_leaf_nav = None;
            if let Some(view) = state.pages.get(&page.id) {
                let entries: Vec<_> = view
                    .tabs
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

                for &sid in &view.tabs {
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
                    let subtitle = if let Some(agent) = agent_name {
                        Some(agent)
                    } else if matches!(status, SessionStatus::Dormant) {
                        Some(tr!(ui, "switch.treeDormant").to_owned())
                    } else {
                        let cwd_label = shorten_cwd(session.display_cwd(), &home);
                        (cwd_label != title && cwd_label != "~").then_some(cwd_label)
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
                    if first_leaf_nav.is_none() {
                        first_leaf_nav = Some(t_nav_idx);
                    }
                    leaf_nav_indices.push(t_nav_idx);
                    if focused {
                        default_selected = Some(t_nav_idx);
                    }
                    terminals.push(TerminalLeaf {
                        nav_idx: t_nav_idx,
                        session_id: sid,
                        title,
                        subtitle,
                        status,
                        focused,
                    });
                }
            }

            let term_count = terminals.len();
            total_terminals += term_count;
            let empty_nav_idx = if terminals.is_empty() {
                let e_nav_idx = nav.len();
                nav.push(NavNode {
                    target: page_target,
                    parent: Some(p_nav_idx),
                    first_child: None,
                    prev_same_level: None,
                    next_same_level: None,
                });
                first_leaf_nav = Some(e_nav_idx);
                leaf_nav_indices.push(e_nav_idx);
                Some(e_nav_idx)
            } else {
                None
            };
            nav[p_nav_idx].first_child = first_leaf_nav;
            estimated_rows += term_count.max(1);

            page_branches.push(PageBranch {
                nav_idx: p_nav_idx,
                id: page.id.clone(),
                title: page.display_name(ui.messages).to_owned(),
                cwd: shorten_cwd(&page.cwd, &home),
                is_current,
                terminal_count: term_count,
                terminals,
                empty_nav_idx,
            });
        }

        nav[m_nav_idx].first_child = first_page_nav;
        let route_count = if machine.is_local() {
            0
        } else {
            machine.all_routes().len()
        };

        branches.push(MachineBranch {
            nav_idx: m_nav_idx,
            id: machine.id.clone(),
            name: machine.display_name(ui.messages).to_owned(),
            is_local: machine.is_local(),
            online,
            connecting,
            route_count,
            total_terminals,
            pages: page_branches,
        });
    }

    link_siblings(&mut nav, &machine_nav_indices);
    link_siblings(&mut nav, &page_nav_indices);
    link_siblings(&mut nav, &leaf_nav_indices);

    let default_selected = default_selected.or(active_page_nav).unwrap_or(0);
    TreeModel {
        branches,
        nav,
        default_selected,
        estimated_rows,
    }
}

fn machine_card(ui: &Ui, branch: &MachineBranch, selected: bool, target: Target) -> El {
    let status_dot_color = if branch.connecting {
        ui.warning
    } else if branch.online {
        ui.online
    } else {
        ui.faint
    };
    let mut summary = tr!(
        ui,
        "switch.treeSummary",
        pages = branch.pages.len(),
        terminals = branch.total_terminals
    );
    if branch.route_count > 1 {
        summary.push_str(" · ");
        summary.push_str(&tr!(ui, "switch.treeRoutes", count = branch.route_count));
    }
    let mut header = row().w_full().center_y().gap(6.);
    if branch.is_local {
        header = header.child(symbol(&PROMPT, 13., ui.accent).shrink_by(0.));
    } else {
        header = header.child(dot(status_dot_color).shrink_by(0.));
    }
    header = header.child(
        text(branch.name.clone())
            .min_w(0.)
            .grow(1.)
            .truncate_fade()
            .font(label_font(12.5, 650.))
            .color(ui.foreground)
            .help(branch.name.clone()),
    );
    button(ui, col())
        .key(format!("switch-item-{}", branch.nav_idx))
        .role("button")
        .label(format!("{} {}", branch.name, summary))
        .w_full()
        .h_full()
        .center_y()
        .px(10.)
        .py(5.)
        .gap(2.)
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
    let meta = if page.terminal_count > 0 {
        format!("{} · {}", page.cwd, page.terminal_count)
    } else {
        page.cwd.clone()
    };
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
    header = header.child(
        text(leaf.title.clone())
            .min_w(0.)
            .grow(1.)
            .truncate_fade()
            .font(label_font(12., if leaf.focused { 650. } else { 550. }))
            .color(ui.foreground)
            .help(leaf.title.clone()),
    );
    let mut card = button(ui, col())
        .key(format!("switch-item-{}", leaf.nav_idx))
        .role("button")
        .checked(leaf.focused)
        .label(match &leaf.subtitle {
            Some(sub) => format!("{} {sub}", leaf.title),
            None => leaf.title.clone(),
        })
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
                .color(ui.muted)
                .help(sub.clone()),
        );
    }
    card
}

fn empty_terminal_card(
    ui: &Ui,
    page_id: &str,
    online: bool,
    nav_idx: usize,
    selected: bool,
    target: Target,
) -> El {
    let label = if online {
        tr!(ui, "switch.treeEmptyOnline")
    } else {
        tr!(ui, "switch.treeEmptyOffline")
    };
    button(ui, row())
        .key(format!("switch-item-{nav_idx}"))
        .role("button")
        .label(label)
        .w_full()
        .h_full()
        .px(10.)
        .center_y()
        .gap(6.)
        .radius(8.)
        .fill(if selected {
            ui.accent.alpha(0.12)
        } else {
            rune::Color::TRANSPARENT
        })
        .border(
            1.,
            if selected {
                ui.accent.alpha(0.75)
            } else {
                ui.border
            },
        )
        .hover_border(ui.accent.alpha(0.6))
        .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
        .child(
            text(label)
                .key(format!("overview-page-empty-{page_id}"))
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .font(label_font(11., 500.))
                .color(ui.faint),
        )
}

enum PlacedNode<'a> {
    Machine(&'a MachineBranch),
    Page(&'a PageBranch),
    Terminal(&'a TerminalLeaf),
    Empty {
        page_id: &'a str,
        online: bool,
        nav_idx: usize,
    },
}

pub(super) fn view(ui: &Ui, state: &AppState, model: &TreeModel, active: usize) -> El {
    let mut specs = Vec::new();
    let mut placed = Vec::new();
    let mut roots = Vec::new();
    let mut edges_meta: Vec<(usize, usize, bool, bool)> = Vec::new();

    for branch in &model.branches {
        let m_idx = specs.len();
        roots.push(m_idx);
        specs.push(TreeSpec {
            width: MACHINE_W,
            height: MACHINE_H,
            children: Vec::new(),
        });
        placed.push(PlacedNode::Machine(branch));

        for page in &branch.pages {
            let p_idx = specs.len();
            specs.push(TreeSpec {
                width: PAGE_W,
                height: PAGE_H,
                children: Vec::new(),
            });
            placed.push(PlacedNode::Page(page));
            specs[m_idx].children.push(p_idx);

            let mut page_has_active = active == page.nav_idx || active == branch.nav_idx;
            if page.terminals.is_empty() {
                if let Some(empty_idx) = page.empty_nav_idx {
                    let t_idx = specs.len();
                    specs.push(TreeSpec {
                        width: TERMINAL_W,
                        height: TERMINAL_ONE_LINE_H,
                        children: Vec::new(),
                    });
                    placed.push(PlacedNode::Empty {
                        page_id: &page.id,
                        online: branch.online,
                        nav_idx: empty_idx,
                    });
                    specs[p_idx].children.push(t_idx);
                    let edge_active = active == empty_idx || active == page.nav_idx;
                    page_has_active |= active == empty_idx;
                    edges_meta.push((p_idx, t_idx, branch.online, edge_active));
                }
            } else {
                for leaf in &page.terminals {
                    let t_idx = specs.len();
                    let h = if leaf.subtitle.is_some() {
                        TERMINAL_TWO_LINE_H
                    } else {
                        TERMINAL_ONE_LINE_H
                    };
                    specs.push(TreeSpec {
                        width: TERMINAL_W,
                        height: h,
                        children: Vec::new(),
                    });
                    placed.push(PlacedNode::Terminal(leaf));
                    specs[p_idx].children.push(t_idx);
                    let edge_active =
                        active == leaf.nav_idx || leaf.focused || active == page.nav_idx;
                    page_has_active |= active == leaf.nav_idx;
                    edges_meta.push((p_idx, t_idx, branch.online, edge_active));
                }
            }

            let mp_active = page_has_active || (branch.online && page.is_current);
            edges_meta.push((m_idx, p_idx, branch.online, mp_active));
        }
    }

    let layout = graph_canvas::layout_forest(
        &specs,
        &roots,
        LayoutParams {
            col_gap: COL_GAP,
            row_gap: ROW_GAP,
            tree_gap: TREE_GAP,
            pad_x: PAD_X,
            pad_y: PAD_Y,
        },
    );
    let edges: Vec<CurveEdge> = edges_meta
        .into_iter()
        .map(|(p_idx, c_idx, online, highlighted)| {
            let (color, width) = if highlighted {
                (ui.accent.alpha(0.72), 1.8)
            } else if online {
                (ui.foreground.alpha(0.24), 1.5)
            } else {
                (ui.foreground.alpha(0.14), 1.5)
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

    let header_w =
        (PAD_X * 2. + MACHINE_W + COL_GAP + PAGE_W + COL_GAP + TERMINAL_W).max(layout.width);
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
            PlacedNode::Empty {
                page_id,
                online,
                nav_idx,
            } => {
                let target = model.nav[nav_idx].target.clone();
                empty_terminal_card(ui, page_id, online, nav_idx, active == nav_idx, target)
                    .absolute(b.x, b.y)
                    .size(b.w, b.h)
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
                .px(PAD_X)
                .pt(10.)
                .center_y()
                .child(
                    text(tr!(ui, "switch.treeMachine"))
                        .w(MACHINE_W)
                        .shrink_by(0.)
                        .px(4.)
                        .truncate_fade()
                        .font(label_font(10.5, 650.))
                        .color(ui.faint),
                )
                .child(el().w(COL_GAP).shrink_by(0.))
                .child(
                    text(tr!(ui, "switch.treeConfig"))
                        .w(PAGE_W)
                        .shrink_by(0.)
                        .px(4.)
                        .truncate_fade()
                        .font(label_font(10.5, 650.))
                        .color(ui.faint),
                )
                .child(el().w(COL_GAP).shrink_by(0.))
                .child(
                    text(tr!(ui, "switch.treeTerminal"))
                        .w(TERMINAL_W)
                        .shrink_by(0.)
                        .px(4.)
                        .truncate_fade()
                        .font(label_font(10.5, 650.))
                        .color(ui.faint),
                ),
        )
        .child(graph)
}
