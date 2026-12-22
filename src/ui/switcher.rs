//! Page overview and saved-machine picker. Browsing never logs in or starts a shell.
use super::*;
use crate::app::SwitchMode;
use rune::Key;

#[derive(Clone)]
enum Target {
    Page(String),
    Machine(String),
    #[cfg(unix)]
    Disconnect(String),
    Action(fn(&mut AppState)),
}

impl Target {
    fn open(&self, state: &mut AppState) {
        match self {
            Self::Page(id) if state.config.page(id).is_some() => {
                state.sidebar_open = true;
                state.select_page(id);
            }
            Self::Machine(id) => state.connect_machine(id),
            #[cfg(unix)]
            Self::Disconnect(id) => {
                state.close_panel();
                state.disconnect_host(id);
            }
            Self::Action(run) => {
                state.close_panel();
                run(state)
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
    type Action = (
        &'static rune::Icon,
        &'static str,
        &'static str,
        &'static str,
        fn(&mut AppState),
    );
    let actions: &[Action] = &[
        (
            &PLUS,
            tr!(ui, "terminal.add"),
            "⌘ T",
            "Ctrl Shift T",
            AppState::add_terminal,
        ),
        (
            &SPLIT,
            tr!(ui, "terminal.toggleSplit"),
            "⌘ D",
            "Ctrl Shift D",
            AppState::open_split,
        ),
        #[cfg(unix)]
        (
            &INBOX,
            tr!(ui, "inbox.title"),
            "⇧ ⌘ I",
            "Ctrl Shift I",
            AppState::open_inbox,
        ),
        (
            &LINK,
            tr!(ui, "sidebar.connectMachine"),
            "SSH",
            "SSH",
            AppState::open_connection_picker,
        ),
        (
            &SETTINGS,
            tr!(ui, "settings.title"),
            "⌘ ,",
            "Ctrl ,",
            AppState::open_settings,
        ),
        (
            &TOOLS,
            tr!(ui, "tools.title"),
            "⇧ ⌘ B",
            "Ctrl Shift Alt B",
            AppState::toggle_tools,
        ),
        (
            &RESTORE_TAB,
            tr!(ui, "freeze.command"),
            "Freeze",
            "Freeze",
            AppState::begin_workspace_freeze,
        ),
    ];
    if state.freeze_core.phase() == crate::core::freeze::FreezePhase::Frozen {
        let title = tr!(ui, "freeze.thawAction");
        if matches(title, "Thaw") {
            list.push(Choice {
                icon: &RESTORE_TAB,
                title: title.into(),
                detail: "Thaw".into(),
                target: Target::Action(AppState::thaw_workspace),
            });
        }
    }
    if state.scratchpad_available() {
        let title = if state.scratchpad_open() {
            tr!(ui, "scratchpad.terminalView")
        } else {
            tr!(ui, "scratchpad.title")
        };
        let detail = if cfg!(target_os = "macos") {
            "⇧ ⌘ E"
        } else {
            "Ctrl Shift E"
        };
        if matches(title, detail) {
            list.push(Choice {
                icon: &DOCUMENT,
                title: title.into(),
                detail: detail.into(),
                target: Target::Action(AppState::toggle_scratchpad),
            });
        }
    }
    for &(icon, title, mac, other, run) in actions {
        let hint = if cfg!(target_os = "macos") {
            mac
        } else {
            other
        };
        if matches(title, hint) {
            list.push(Choice {
                icon,
                title: title.into(),
                detail: hint.into(),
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
        .on_press(move |s: &mut AppState| target.open(s))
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
        .on_press(move |s: &mut AppState| target.open(s))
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
        .on_submit(move |s: &mut AppState, _: &mut Tx| {
            if let Some(item) = &choice {
                item.open(s)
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
