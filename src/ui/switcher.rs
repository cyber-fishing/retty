//! Page overview and saved-machine picker. Browsing never logs in or starts a shell.
mod tree;

use super::*;
use crate::app::SwitchMode;
use rune::Key;

#[derive(Clone)]
enum Target {
    Page(String),
    Session {
        page_id: String,
        session_id: usize,
    },
    Machine(String),
    OpenUrl(String),
    NetworkTools(String),
    #[cfg(unix)]
    Disconnect(String),
    #[cfg(unix)]
    KillHost(String),
    Action(fn(&mut AppState, &mut Tx)),
}

impl Target {
    fn open(&self, state: &mut AppState, tx: &mut Tx) {
        match self {
            Self::Page(id) if state.config.page(id).is_some() => {
                state.sidebar_open = true;
                state.select_page(id);
            }
            Self::Session {
                page_id,
                session_id,
            } => {
                state.close_panel();
                if state.config.page(page_id).is_some() {
                    state.sidebar_open = true;
                    state.select_page(page_id);
                }
                if state.session(*session_id).is_some() {
                    state.activate_terminal(*session_id);
                }
            }
            Self::Machine(id) => state.connect_machine(id),
            Self::OpenUrl(url) => {
                state.close_panel();
                if let Err(e) = tx.open_url(url) {
                    state.warn(tr!("tools.openError", error = format_args!("{e:?}")));
                }
            }
            Self::NetworkTools(id) => state.machine_tools(id),
            #[cfg(unix)]
            Self::Disconnect(id) => {
                state.close_panel();
                state.detach_host(id);
            }
            #[cfg(unix)]
            Self::KillHost(id) => {
                state.request_kill_host(id);
            }
            Self::Action(run) => {
                state.close_panel();
                run(state, tx);
            }
            _ => {}
        }
    }
}

struct Choice {
    title: String,
    detail: String,
    icon: &'static rune::Icon,
    target: Target,
}

fn choices(ui: &Ui, state: &AppState, connect: bool, query: &str) -> Vec<Choice> {
    if connect {
        return state
            .connection_options(query)
            .map(|machine| {
                let name = machine.display_name(ui.messages);
                let address = machine.destination().unwrap_or_default();
                Choice {
                    title: name.into(),
                    detail: if name == address {
                        String::new()
                    } else {
                        address
                    },
                    icon: &LINK,
                    target: Target::Machine(machine.id.clone()),
                }
            })
            .collect();
    }
    let terms = query.to_lowercase();
    let matches = |label: &str, hint: &str| {
        let searchable = format!("{label} {hint}").to_lowercase();
        terms
            .split_whitespace()
            .all(|word| searchable.contains(word))
    };
    let mut list = Vec::new();
    for machine in &state.config.machines {
        let name = machine.display_name(ui.messages);
        let address = machine.destination().unwrap_or_default();
        let keywords = format!("{name} {address}");
        for page in state.config.pages_of(&machine.id) {
            // The machine row represents its ungrouped tabs. Never show empty placeholders.
            if page.is_root() && state.terminal_count(&page.id) == 0 {
                continue;
            }
            let title = if page.is_root() {
                name
            } else {
                page.display_name(ui.messages)
            };
            if matches(title, &keywords) {
                list.push(Choice {
                    title: title.into(),
                    detail: if page.is_root() {
                        String::new()
                    } else {
                        name.into()
                    },
                    icon: if page.is_root() { &PROMPT } else { &PAGE },
                    target: Target::Page(page.id.clone()),
                });
            }
        }
    }
    if query.is_empty() {
        return list;
    }

    // 2. Individual live terminal tabs & bound Agents across all pages.
    let home = crate::config::home_dir();
    for machine in &state.config.machines {
        let machine_name = machine.display_name(ui.messages);
        for page in state.config.pages_of(&machine.id) {
            let Some(view) = state.pages.get(&page.id) else {
                continue;
            };
            let page_name = if page.is_root() {
                machine_name
            } else {
                page.display_name(ui.messages)
            };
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
                let tab_title = short_titles
                    .get(&sid)
                    .cloned()
                    .unwrap_or_else(|| session.shell_name.clone());
                let agent_name = state
                    .session_scope(sid)
                    .and_then(|scope| state.scratchpad.agent_for_scope(&scope))
                    .map(|a| a.name.clone());
                let cwd = session.display_cwd().to_string_lossy();
                let program = session.program_title().unwrap_or("");
                let activity_tag = match state.session_activity(sid) {
                    crate::core::notify::SessionActivity::Blocked => {
                        Some(tr!(ui, "program.blocked"))
                    }
                    crate::core::notify::SessionActivity::Error => Some(tr!(ui, "program.error")),
                    crate::core::notify::SessionActivity::Done => Some(tr!(ui, "program.done")),
                    _ => None,
                };
                let title = match &agent_name {
                    Some(agent) => format!("{agent} · {tab_title}"),
                    None => tab_title.clone(),
                };
                let mut detail_parts = vec![page_name.to_owned()];
                if !page.is_root() {
                    detail_parts.push(machine_name.to_owned());
                }
                if let Some(tag) = activity_tag {
                    detail_parts.push(tag.to_owned());
                }
                let detail = detail_parts.join(" · ");
                let keywords = format!(
                    "{title} {detail} {cwd} {program} {}",
                    agent_name.as_deref().unwrap_or("")
                );
                // Avoid duplicating a lone root-page tab unless the query specifically matches
                // its tab title / cwd / agent / program beyond just the machine name.
                let lone_identical = view.tabs.len() == 1
                    && page.is_root()
                    && agent_name.is_none()
                    && matches(page_name, machine_name)
                    && !matches(&tab_title, &format!("{cwd} {program}"));
                if !lone_identical && matches(&title, &keywords) {
                    list.push(Choice {
                        title,
                        detail,
                        icon: if agent_name.is_some() {
                            &DOCUMENT
                        } else {
                            &PROMPT
                        },
                        target: Target::Session {
                            page_id: page.id.clone(),
                            session_id: sid,
                        },
                    });
                }
            }
        }
    }

    // 3. Saved-but-disconnected SSH servers (browsing never starts SSH; Enter connects).
    for machine in &state.config.machines {
        if machine.is_local() || state.machine_active(&machine.id) {
            continue;
        }
        let name = machine.display_name(ui.messages);
        let address = machine.destination().unwrap_or_default();
        let keywords = format!("{name} {address} ssh connect 连接");
        if matches(name, &keywords) {
            let detail = if address.is_empty() || address == name {
                tr!(ui, "switch.connectServer").to_owned()
            } else {
                tr!(ui, "switch.connectDetail", address = address)
            };
            list.push(Choice {
                title: name.to_owned(),
                detail,
                icon: &LINK,
                target: Target::Machine(machine.id.clone()),
            });
        }
    }

    // 4. All workspace commands & customizable shortcuts with live bindings.
    use crate::shortcuts::ShortcutAction;
    type ActionSpec = (
        &'static rune::Icon,
        ShortcutAction,
        fn(&mut AppState, &mut Tx),
    );
    let action_items: &[ActionSpec] = &[
        (&PLUS, ShortcutAction::AddTerminal, |s, _| s.add_terminal()),
        (&CLOSE, ShortcutAction::CloseTerminal, |s, _| {
            s.close_focused()
        }),
        (&ADD_PAGE, ShortcutAction::NewPage, |s, _| {
            let machine = s.config.active_page().machine_id.clone();
            s.new_page(&machine);
        }),
        (&SPLIT, ShortcutAction::SplitRight, |s, _| s.split_right()),
        (&SPLIT, ShortcutAction::SplitDown, |s, _| s.split_down()),
        (&SPLIT, ShortcutAction::OpenSplit, |s, _| s.open_split()),
        (&BELL, ShortcutAction::NextAttention, |s, _| {
            s.jump_next_attention();
        }),
        (&BELL, ShortcutAction::OpenNotifications, |s, _| {
            s.open_notifications()
        }),
        #[cfg(unix)]
        (&INBOX, ShortcutAction::OpenInbox, |s, _| s.open_inbox()),
        (&PANEL_RIGHT, ShortcutAction::ToggleTools, |s, _| {
            s.toggle_tools()
        }),
        (&SIDE, ShortcutAction::ToggleSidebar, |s, _| {
            s.sidebar_open = !s.sidebar_open;
            s.save();
        }),
        (&FIND, ShortcutAction::Find, |s, tx| s.open_search(tx)),
        (&TRASH, ShortcutAction::ClearHistory, |s, _| {
            s.clear_history()
        }),
        (&LEFT, ShortcutAction::PrevTerminal, |s, _| {
            s.cycle_terminal(-1)
        }),
        (&RIGHT, ShortcutAction::NextTerminal, |s, _| {
            s.cycle_terminal(1)
        }),
        (&PLUS, ShortcutAction::ZoomIn, |s, _| s.zoom(1.0)),
        (&MINUS, ShortcutAction::ZoomOut, |s, _| s.zoom(-1.0)),
        (&RESTORE_TAB, ShortcutAction::ZoomReset, |s, _| s.zoom(0.0)),
        (&SETTINGS, ShortcutAction::OpenSettings, |s, _| {
            s.open_settings()
        }),
    ];

    if state.freeze_core.phase() == crate::core::freeze::FreezePhase::Frozen {
        let title = tr!(ui, "freeze.thawAction");
        if matches(title, "Thaw 解冻") {
            list.push(Choice {
                icon: &RESTORE_TAB,
                title: title.into(),
                detail: "Thaw".into(),
                target: Target::Action(|s, _| s.thaw_workspace()),
            });
        }
    }
    if state.scratchpad_available() {
        let title = if state.scratchpad_open() {
            tr!(ui, "scratchpad.terminalView")
        } else {
            tr!(ui, "scratchpad.title")
        };
        let detail = state.shortcut_label(ShortcutAction::ToggleScratchpad);
        if matches(title, &detail) {
            list.push(Choice {
                icon: &DOCUMENT,
                title: title.into(),
                detail,
                target: Target::Action(|s, _| s.toggle_scratchpad()),
            });
        }
        let dock_title = tr!(ui, "scratchpad.dockToggleHelp");
        let dock_detail = state.shortcut_label(ShortcutAction::ToggleScratchpadDock);
        if matches(dock_title, &format!("{dock_detail} dock split 双栏")) {
            list.push(Choice {
                icon: &SPLIT,
                title: dock_title.into(),
                detail: dock_detail,
                target: Target::Action(|s, _| s.toggle_scratchpad_dock()),
            });
        }
    }
    for &(icon, action, run) in action_items {
        let title = action.label(ui.messages);
        let hint = state.shortcut_label(action);
        if matches(title, &format!("{hint} {}", action.id())) {
            list.push(Choice {
                icon,
                title: title.into(),
                detail: hint,
                target: Target::Action(run),
            });
        }
    }
    for &(icon, title, detail, run) in &[
        (
            &LINK,
            tr!(ui, "sidebar.connectMachine"),
            "SSH",
            (|s, _| s.open_connection_picker()) as fn(&mut AppState, &mut Tx),
        ),
        (
            &RESTORE_TAB,
            tr!(ui, "freeze.command"),
            "Freeze",
            (|s, _| s.begin_workspace_freeze()) as fn(&mut AppState, &mut Tx),
        ),
    ] {
        if matches(title, detail) {
            list.push(Choice {
                icon,
                title: title.into(),
                detail: detail.into(),
                target: Target::Action(run),
            });
        }
    }
    #[cfg(unix)]
    if let Some(machine) = state
        .config
        .machine(&state.config.active_page().machine_id)
        .filter(|m| {
            !m.is_local()
                && m.remote_daemon
                && state.host_phase(&m.id) != crate::core::host_lifecycle::HostPhase::Idle
        })
    {
        let name = machine.display_name(ui.messages);
        let detail = machine.destination().unwrap_or_default();
        if state.host_phase(&machine.id) == crate::core::host_lifecycle::HostPhase::Attached {
            let detach_title = tr!(ui, "switch.detach", name = name);
            if matches(&detach_title, &detail) {
                list.push(Choice {
                    icon: &UNPLUG,
                    title: detach_title,
                    detail: detail.clone(),
                    target: Target::Disconnect(machine.id.clone()),
                });
            }
        }
        let kill_title = tr!(ui, "switch.kill", name = name);
        if matches(&kill_title, &detail) {
            list.push(Choice {
                icon: &TRASH,
                title: kill_title,
                detail,
                target: Target::KillHost(machine.id.clone()),
            });
        }
    }
    list
}

fn option(ui: &Ui, state: &AppState, item: &Choice, index: usize, selected: bool) -> El {
    let target = item.target.clone();
    let item_row = button(ui, row())
        .key(format!("switch-item-{index}"))
        .role("button")
        .label(format!("{} {}", item.title, item.detail))
        .w_full()
        .h(42.)
        .px(11.)
        .radius(8.)
        .center_y()
        .gap(10.)
        .fill(if selected {
            ui.accent.alpha(0.12)
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
        .child(symbol(
            item.icon,
            16.,
            if selected { ui.accent } else { ui.muted },
        ))
        .child(
            text(item.title.clone())
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .color(ui.foreground)
                .font(field_font()),
        )
        .child(
            text(item.detail.clone())
                .max_w(210.)
                .truncate_fade()
                .color(ui.muted)
                .font(label_font(12., 500.)),
        );
    let Target::Machine(id) = &item.target else {
        return item_row;
    };
    let endpoint = state
        .config
        .machine(id)
        .and_then(crate::latency::Endpoint::machine);
    let id = id.clone();
    item_row
        .children(latency(
            ui,
            state,
            endpoint,
            format!("switch-latency-{index}"),
        ))
        .on_hover_change(move |s: &mut AppState, inside, _: &mut Tx| {
            if inside {
                s.probe_hover = Some(id.clone())
            } else if s.probe_hover.as_ref() == Some(&id) {
                s.probe_hover = None
            }
        })
}

pub(super) fn view(ui: &Ui, state: &AppState) -> El {
    let Panel::Switcher {
        query,
        selected,
        selected_for,
        mode,
    } = &state.panel
    else {
        unreachable!()
    };
    let connect = matches!(mode, SwitchMode::Connect);
    let overview = !connect && query.text.trim().is_empty();
    let available = ui.panel.width - 48.;

    let (items, count, active, choice, width, height, tree_nav_moves, overview_stats) = if overview
    {
        let model = tree::build(ui, state);
        let stats = model.stats;
        let count = model.nav.len();
        let active = if selected_for == tree::OVERVIEW_INIT_MARKER {
            model.default_selected.min(count.saturating_sub(1))
        } else if selected_for == &query.text {
            (*selected).min(count.saturating_sub(1))
        } else {
            0
        };
        let choice = model.nav.get(active).map(|n| n.target.clone());
        let moves: Vec<tree::NavMoves> = model.nav.iter().map(tree::NavNode::moves).collect();
        let mut scroller = col()
            .w_full()
            .min_h(0.)
            .grow(1.)
            .scroll_xy()
            .key("quick-list");
        if count == 0 {
            scroller = scroller.child(
                row().key("switch-empty").w_full().h(68.).center().child(
                    text(tr!(ui, "switch.noActiveConnections"))
                        .font(field_font())
                        .color(ui.muted),
                ),
            );
        } else {
            scroller = scroller.child(tree::view(ui, state, &model, active));
        }
        (
            scroller,
            count,
            active,
            choice,
            0.,
            0.,
            Some(moves),
            Some(stats),
        )
    } else {
        let results = choices(ui, state, connect, query.text.trim());
        let count = results.len();
        let active = if selected_for == &query.text {
            (*selected).min(count.saturating_sub(1))
        } else {
            0
        };
        let choice = results.get(active).map(|c| c.target.clone());
        let width = f32::min(490., available);
        let mut scroller = col()
            .w_full()
            .gap(2.)
            .px(if connect { 14. } else { 20. })
            .py(if connect { 10. } else { 12. })
            .min_h(0.)
            .grow(1.)
            .scroll(rune::ScrollSpec::default())
            .key("quick-list");
        for (i, item) in results.iter().enumerate() {
            scroller = scroller.child(option(ui, state, item, i, active == i));
        }
        if count == 0 {
            let label = if connect && query.text.is_empty() {
                tr!(ui, "switch.noMachines")
            } else {
                tr!(ui, "switch.none")
            };
            scroller = scroller.child(
                row()
                    .key("switch-empty")
                    .w_full()
                    .h(68.)
                    .center()
                    .child(text(label).font(field_font()).color(ui.muted)),
            );
        }
        let height = (126. + 44. * count as f32)
            .clamp(192., 475.)
            .min(ui.panel.height - 52.);
        (scroller, count, active, choice, width, height, None, None)
    };
    let title = if connect {
        tr!(ui, "sidebar.connectMachine")
    } else {
        tr!(ui, "switch.title")
    };
    let hint = if connect {
        tr!(ui, "switch.machines")
    } else {
        tr!(ui, "switch.hint")
    };
    let field = text_input(query, label_font(14., 500.))
        .key("quick-query")
        .label(title)
        .placeholder(hint, ui.faint)
        .single_line()
        .min_w(0.)
        .grow(1.)
        .h(35.)
        .py(6.)
        .color(ui.foreground)
        .on_edit(|s: &mut AppState| s.form_field(0))
        .on_input_key(move |s: &mut AppState, e: &KeyEvent, tx: &mut Tx| {
            if count == 0 {
                return false;
            }
            let next = if let Some(moves) = &tree_nav_moves {
                let m = moves[active];
                match e.key {
                    Key::Down => m.next.unwrap_or_else(|| (active + 1).min(count - 1)),
                    Key::Up => m.prev.unwrap_or_else(|| active.saturating_sub(1)),
                    Key::Left => m.parent.unwrap_or(active),
                    Key::Right => m.first_child.unwrap_or(active),
                    _ => return false,
                }
            } else {
                match e.key {
                    Key::Down => (active + 1).min(count - 1),
                    Key::Up => active.saturating_sub(1),
                    _ => return false,
                }
            };
            if let Panel::Switcher {
                selected,
                selected_for,
                query,
                ..
            } = &mut s.panel
            {
                selected_for.clone_from(&query.text);
                *selected = next;
                tx.scroll_into_view(format!("switch-item-{next}"));
            }
            true
        })
        .on_submit(move |s: &mut AppState, tx: &mut Tx| {
            if let Some(item) = &choice {
                item.open(s, tx)
            }
        })
        .on_escape(|s: &mut AppState, _: &mut Tx| s.close_panel());
    let header = if connect {
        row()
            .w_full()
            .h(55.)
            .px(17.)
            .gap(11.)
            .center_y()
            .border_sides([0., 0., 1., 0.], ui.hairline)
    } else {
        row()
            .w_full()
            .h(56.)
            .pl(20. + ui.panel.chrome.leading)
            .pr(20. + ui.panel.chrome.trailing)
            .gap(12.)
            .center_y()
            .border_sides([0., 0., 1., 0.], ui.hairline)
    };
    let mut body = col()
        .key("quick-switcher")
        .label(title)
        .w_full()
        .h_full()
        .child(
            header
                .child(symbol(if connect { &LINK } else { &GRID }, 17., ui.accent))
                .child(field)
                .child(glyph_button(
                    ui,
                    "close-panel",
                    tr!(ui, "form.close"),
                    &CLOSE,
                    |s, _| s.close_panel(),
                )),
        );
    if !connect
        && let Some(stats) = overview_stats
        && count > 0
    {
        let stat_pill = |label: String, color: rune::Color, fill_alpha: f32| {
            row()
                .shrink_by(0.)
                .h(22.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(6.)
                .fill(color.alpha(fill_alpha))
                .border(1., color.alpha((fill_alpha * 1.8).min(0.5)))
                .child(dot(color).shrink_by(0.))
                .child(
                    text(label)
                        .font(label_font(11., 600.))
                        .color(color)
                        .nowrap(),
                )
        };
        let mut strip = row()
            .key("overview-status-strip")
            .w_full()
            .min_h(36.)
            .px(20.)
            .py(6.)
            .gap(10.)
            .center_y()
            .flex_wrap()
            .fill(ui.field_bg.alpha(0.55))
            .border_sides([0., 0., 1., 0.], ui.hairline)
            .child(stat_pill(
                tr!(ui, "switch.treeStatOnline", count = stats.machines),
                ui.online,
                0.12,
            ))
            .child(stat_pill(
                tr!(ui, "switch.treeStatWorking", count = stats.working),
                if stats.working > 0 {
                    ui.accent
                } else {
                    ui.muted
                },
                if stats.working > 0 { 0.14 } else { 0.08 },
            ));
        if stats.attention > 0 {
            strip = strip.child(stat_pill(
                tr!(ui, "switch.treeStatAttention", count = stats.attention),
                ui.warning,
                0.15,
            ));
        }
        strip = strip.child(stat_pill(
            tr!(ui, "switch.treeStatIdle", count = stats.idle),
            ui.muted,
            0.08,
        ));
        if stats.shared_links > 0 {
            strip = strip.child(stat_pill(
                tr!(ui, "switch.treeForwardsCount", count = stats.shared_links),
                ui.online,
                0.12,
            ));
        }
        body = body.child(strip);
    }
    body = body.child(items);
    if connect {
        body = body.child(
            row()
                .h(50.)
                .px(12.)
                .center_y()
                .w_full()
                .border_sides([1., 0., 0., 0.], ui.hairline)
                .child(text_button(
                    ui,
                    "manage-servers",
                    tr!(ui, "switch.manage"),
                    false,
                    |s, _| s.open_servers_settings(),
                )),
        );
        dialog(ui, state, body, width, height)
    } else {
        full_overlay(ui, state, body)
    }
}
