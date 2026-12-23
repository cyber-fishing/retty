//! Page overview and saved-machine picker. Browsing never logs in or starts a shell.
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
    #[cfg(unix)]
    Disconnect(String),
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
            #[cfg(unix)]
            Self::Disconnect(id) => {
                state.close_panel();
                state.disconnect_host(id);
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
        (&SQUARE_ACTIVITY, ShortcutAction::ToggleTools, |s, _| {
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
        .filter(|m| !m.is_local() && m.remote_daemon && state.machine_active(&m.id))
    {
        let name = machine.display_name(ui.messages);
        let title = tr!(ui, "switch.disconnect", name = name);
        let detail = machine.destination().unwrap_or_default();
        if matches(&title, &detail) {
            list.push(Choice {
                icon: &UNPLUG,
                title,
                detail,
                target: Target::Disconnect(machine.id.clone()),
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

fn card(
    ui: &Ui,
    state: &AppState,
    item: &Choice,
    index: usize,
    selected: bool,
    lines: &[String],
) -> El {
    let Target::Page(id) = &item.target else {
        unreachable!()
    };
    let current = *id == state.config.active_page_id;
    let count = state.terminal_count(id);
    let target = item.target.clone();
    let mut preview = col()
        .w_full()
        .grow(1.)
        .min_h(0.)
        .clip_rounded(6.)
        .px(10.)
        .py(7.)
        .gap(1.)
        .fill(c(ui.terminal.background));
    if lines.is_empty() {
        preview = preview.center().child(
            text(tr!(ui, "switch.noPreview"))
                .font(label_font(11., 500.))
                .color(ui.faint),
        );
    } else {
        for line in lines {
            preview = preview.child(
                text(line.clone())
                    .w_full()
                    .truncate_fade()
                    .font(label_font(10., 400.).mono())
                    .color(ui.body),
            );
        }
    }
    let mut title = row().w_full().h(22.).gap(6.).center_y();
    if current {
        title = title.child(
            dot(ui.accent)
                .key(format!("overview-current-{id}"))
                .help(tr!(ui, "switch.current")),
        );
    }
    title = title.child(
        text(item.title.clone())
            .key(format!("overview-title-{id}"))
            .min_w(0.)
            .grow(1.)
            .truncate_fade()
            .font(label_font(13., 650.))
            .color(ui.foreground),
    );
    if let Some(view) = state.pages.get(id) {
        title = title.children(tabs::signal(
            ui,
            state,
            view.tabs.iter().copied(),
            format!("overview-signal-{id}"),
        ));
    }
    if count > 1 {
        title = title.child(symbol(&PROMPT, 13., ui.muted)).child(
            text(count.to_string())
                .font(label_font(11., 550.))
                .color(ui.muted),
        );
    }
    if !item.detail.is_empty() {
        title = title.child(
            text(item.detail.clone())
                .max_w(102.)
                .truncate_fade()
                .font(label_font(11., 500.))
                .color(ui.muted),
        );
    }
    let card = button(ui, col())
        .key(format!("switch-item-{index}"))
        .role("button")
        .label(format!("{} {}", item.title, item.detail))
        .checked(current)
        .flex_basis(0.)
        .min_w(0.)
        .grow(1.)
        .h(148.)
        .px(9.)
        .py(9.)
        .gap(7.)
        .radius(12.)
        .fill(if selected {
            ui.accent.alpha(0.105)
        } else {
            ui.raised
        })
        .border(
            1.,
            if selected {
                ui.accent.alpha(0.72)
            } else {
                ui.border
            },
        )
        .hover_border(ui.accent.alpha(0.65))
        .on_press(move |s: &mut AppState, tx: &mut Tx| target.open(s, tx))
        .child(preview)
        .child(title);
    present(state, card, 0., 5.)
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
    let results = choices(ui, state, connect, query.text.trim());
    let count = results.len();
    let active = if selected_for == &query.text {
        (*selected).min(count.saturating_sub(1))
    } else {
        0
    };
    let choice = results.get(active).map(|c| c.target.clone());
    let available = ui.panel.width - 48.;
    let columns = if overview {
        (((available - 16.) / 244.).floor().clamp(1., 4.) as usize).min(count.max(1))
    } else {
        1
    };
    let width = f32::min(
        if connect {
            490.
        } else if !overview {
            560.
        } else {
            match columns {
                1 => 492.,
                2 => 684.,
                3 => 944.,
                _ => 1136.,
            }
        },
        available,
    );
    let mut items = col()
        .w_full()
        .gap(if overview { 12. } else { 2. })
        .px(14.)
        .py(10.)
        .min_h(0.)
        .grow(1.)
        .scroll(rune::ScrollSpec::default())
        .key("quick-list");
    if let SwitchMode::Pages(snapshots) = mode
        && overview
    {
        for (r, group) in results.chunks(columns).enumerate() {
            let mut cards = row()
                .key(format!("page-overview-row-{r}"))
                .w_full()
                .gap(12.);
            for (i, item) in group.iter().enumerate() {
                let index = r * columns + i;
                let Target::Page(id) = &item.target else {
                    continue;
                };
                let lines = snapshots.get(id).map_or(&[][..], Vec::as_slice);
                cards = cards.child(card(ui, state, item, index, index == active, lines));
            }
            for _ in group.len()..columns {
                cards = cards.child(el().flex_basis(0.).grow(1.));
            }
            items = items.child(cards);
        }
    } else {
        for (i, item) in results.iter().enumerate() {
            items = items.child(option(ui, state, item, i, active == i));
        }
    }
    if count == 0 {
        let label = if connect && query.text.is_empty() {
            tr!(ui, "switch.noMachines")
        } else if overview {
            tr!(ui, "switch.noPages")
        } else {
            tr!(ui, "switch.none")
        };
        items = items.child(
            row()
                .key("switch-empty")
                .w_full()
                .h(68.)
                .center()
                .child(text(label).font(field_font()).color(ui.muted)),
        );
    }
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
            let next = match e.key {
                Key::Down => (active + columns).min(count - 1),
                Key::Up => active.saturating_sub(columns),
                Key::Left if overview => active.saturating_sub(1),
                Key::Right if overview => (active + 1).min(count - 1),
                _ => return false,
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
    let mut body = col()
        .key("quick-switcher")
        .label(title)
        .w_full()
        .h_full()
        .child(
            row()
                .w_full()
                .h(55.)
                .px(17.)
                .gap(11.)
                .center_y()
                .border_sides([0., 0., 1., 0.], ui.hairline)
                .child(symbol(if connect { &LINK } else { &GRID }, 17., ui.accent))
                .child(field)
                .child(glyph_button(
                    ui,
                    "close-panel",
                    tr!(ui, "form.close"),
                    &CLOSE,
                    |s, _| s.close_panel(),
                )),
        )
        .child(items);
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
    }
    let height = if connect {
        (126. + 44. * count as f32).clamp(192., 475.)
    } else if overview {
        64. + 160. * count.max(1).div_ceil(columns) as f32
    } else {
        (75. + 44. * count as f32).clamp(150., 472.)
    }
    .min(ui.panel.height - 52.);
    dialog(ui, state, body, width, height)
}
