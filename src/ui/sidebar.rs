//! Only connected machines live in the sidebar. Saved destinations stay in
//! the connection picker and Settings until the user explicitly opens them.
use super::*;
use crate::config::{Machine, WorkPage};

fn more(ui: &Ui, id: String, machine: bool) -> El {
    let key = if machine {
        format!("menu-machine-{id}")
    } else {
        format!("menu-page-{id}")
    };
    let label = if machine {
        tr!(ui, "machine.actions")
    } else {
        tr!(ui, "workspace.actions")
    };
    glyph_button(ui, key, label, &MORE, move |s, _| {
        s.begin_panel();
        s.focus_form = false;
        s.panel = if machine {
            Panel::MachineMenu(id.clone())
        } else {
            Panel::PageMenu(id.clone())
        };
    })
    .size(24., 24.)
    .group_opacity(0., 1.)
}

/// Shows a row's tab count at rest and swaps it for the overflow menu on hover.
fn count_or_more(ui: &Ui, id: String, machine: bool, count: Option<usize>, active: bool) -> El {
    let menu = more(ui, id.clone(), machine);
    let Some(count) = count else {
        return menu;
    };
    let badge_key = if machine {
        format!("machine-count-{id}")
    } else {
        format!("page-count-{id}")
    };
    let badge = row()
        .key(badge_key)
        .inert()
        .min_w(19.)
        .h(19.)
        .px(5.)
        .center()
        .radius(6.)
        .fill(if count == 0 {
            rune::Color::TRANSPARENT
        } else if active {
            ui.accent.alpha(0.16)
        } else {
            ui.foreground.alpha(0.07)
        })
        .group_opacity(1., 0.)
        .child(
            text(count.to_string())
                .font(label_font(
                    11.,
                    if active && count > 0 { 700. } else { 600. },
                ))
                .color(if count == 0 {
                    ui.faint
                } else if active {
                    ui.accent
                } else {
                    ui.muted
                }),
        );
    row()
        .min_w(24.)
        .h(24.)
        .center()
        .child(badge)
        .child(menu.absolute(0., 0.))
}

fn page_row(ui: &Ui, state: &AppState, page: &WorkPage) -> El {
    let active = page.id == state.config.active_page_id;
    let key = format!("page-{}", page.id);
    if let Some((renaming, field)) = &state.renaming
        && *renaming == page.id
    {
        return row().key(key).h(34.).pl(32.).pr(6.).center_y().child(
            text_input(field, field_font())
                .key(RENAME_FIELD)
                .label(tr!(ui, "workspace.rename"))
                .single_line()
                .grow(1.)
                .h(28.)
                .px(6.)
                .py(4.)
                .radius(5.)
                .fill(ui.field_bg)
                .border(1., ui.accent)
                .color(ui.foreground)
                .on_edit(|s: &mut AppState| s.rename_field())
                .on_submit(|s: &mut AppState, _: &mut Tx| s.commit_rename())
                .on_escape(|s: &mut AppState, _: &mut Tx| s.cancel_rename()),
        );
    }
    let id = page.id.clone();
    let rename_id = id.clone();
    let title = page.display_name(ui.messages).to_owned();
    let count = state.terminal_count(&page.id);
    let mut line = row()
        .key(key)
        .role("button")
        .label(title.clone())
        .help(tr!(ui, "workspace.summary", name = &title, count = count))
        .w_full()
        .h(34.)
        .pl(32.)
        .pr(6.)
        .gap(9.)
        .center_y()
        .hover_group()
        .hover(ui.foreground.alpha(0.052))
        .cursor(rune::Cursor::Pointer)
        .radius(8.)
        .fill(if active && ui.reduce_motion {
            ui.accent.alpha(0.15)
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(move |s: &mut AppState| s.select_page(&id))
        .on_double_press(move |s: &mut AppState, tx: &mut Tx| s.start_rename(&rename_id, tx));
    if active && !ui.reduce_motion {
        line = line.child(
            el().key(format!("page-active-bg-{}", page.id))
                .inert()
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .radius(8.)
                .fill(ui.accent.alpha(0.15))
                .matched("sidebar-active-pill")
                .matched_in_place()
                .matched_motion(Spring::snappy(0.24, 0.03))
                .child(
                    el().absolute(0., 7.)
                        .size(2.5, 20.)
                        .radius(1.25)
                        .fill(ui.accent),
                ),
        );
    }
    line.child(
        symbol(
            if active { &FOLDER_OPEN } else { &PAGE },
            16.,
            if active { ui.accent } else { ui.muted },
        )
        .key(format!("page-icon-{}", page.id)),
    )
    .child(
        text(title)
            .key(format!("page-title-{}", page.id))
            .min_w(0.)
            .grow(1.)
            .truncate_fade()
            .font(label_font(13., if active { 650. } else { 500. }))
            .color(if active { ui.foreground } else { ui.body }),
    )
    .children(
        (!active)
            .then(|| {
                tabs::signal(
                    ui,
                    state,
                    state
                        .pages
                        .get(&page.id)
                        .into_iter()
                        .flat_map(|v| v.tabs.iter().copied()),
                    format!("page-signal-{}", page.id),
                )
            })
            .flatten(),
    )
    .child(count_or_more(
        ui,
        page.id.clone(),
        false,
        Some(count),
        active,
    ))
}

fn machine_health_summary(
    ui: &Ui,
    state: &AppState,
    machine: &Machine,
    endpoint: Option<&crate::latency::Endpoint>,
    route_label: Option<&str>,
    alive: bool,
    pending: bool,
) -> (rune::Color, Option<String>) {
    use crate::latency::{Reading, Service};

    let mut color = if alive {
        ui.online
    } else if pending {
        ui.warning
    } else {
        ui.faint
    };
    let mut rtt = None;
    if let Some(target) = endpoint
        && let Some(reading) = state.probes.get(target)
    {
        let service = state.probes.service(target);
        match reading {
            Reading::Timed(d) => {
                rtt = Some(latency_duration(d));
                if service == Service::Other || d.as_millis() >= 200 {
                    color = ui.warning;
                } else if alive {
                    color = ui.online;
                }
            }
            Reading::TimedOut => {
                color = ui.danger;
                rtt = Some(tr!(ui, "latency.timeout").to_owned());
            }
            Reading::Unreachable => {
                color = ui.danger;
                rtt = Some(tr!(ui, "latency.unreachable").to_owned());
            }
            Reading::Pending | Reading::Unknown => {}
        }
    }
    let mut parts = Vec::new();
    if let Some(route) = route_label {
        parts.push(route.to_owned());
    }
    if let Some(rtt) = rtt {
        parts.push(rtt);
    }
    if parts.is_empty() && !machine.is_local() && pending {
        parts.push(tr!(ui, "session.connecting").to_owned());
    }
    let detail = (!parts.is_empty()).then(|| parts.join(" · "));
    (color, detail)
}

fn machine_group(ui: &Ui, state: &AppState, machine: &Machine) -> El {
    let id = machine.id.clone();
    let name = machine.display_name(ui.messages).to_owned();
    let hidden = state.collapsed.contains(&id);
    let current = state.config.active_page();
    let selected = current.machine_id == id && (current.is_root() || hidden);
    let mut pages = state
        .config
        .pages_of(&machine.id)
        .filter(|page| !page.is_root())
        .peekable();
    let has_pages = pages.peek().is_some();
    let root_count = state
        .config
        .pages_of(&machine.id)
        .find(|page| page.is_root())
        .map_or(0, |page| state.terminal_count(&page.id));
    let total_count: usize = state
        .config
        .pages_of(&machine.id)
        .map(|page| state.terminal_count(&page.id))
        .sum();
    let display_count = if hidden && has_pages {
        total_count
    } else {
        root_count
    };
    let pending = state.sessions.iter().any(|s| {
        matches!(s.status(), crate::terminal::SessionStatus::Connecting(_))
            && state
                .config
                .page(&s.page_id)
                .is_some_and(|p| p.machine_id == machine.id)
    });
    let alive = state.sessions.iter().any(|s| {
        s.alive()
            && state
                .config
                .page(&s.page_id)
                .is_some_and(|p| p.machine_id == machine.id)
    });
    let endpoint = state.machine_endpoint(machine);
    #[cfg(unix)]
    let route_label = if !machine.is_local() {
        state
            .hosts
            .route_id(&machine.id)
            .and_then(|rid| machine.route_by_id(&rid))
            .filter(|r| machine.has_multiple_routes() || !r.label.trim().is_empty())
            .map(|r| r.display_label(ui.messages))
            .or_else(|| {
                machine
                    .has_multiple_routes()
                    .then(|| state.hosts.route_label(&machine.id))
                    .flatten()
            })
    } else {
        None
    };
    #[cfg(not(unix))]
    let route_label: Option<String> = None;

    let (mut status_color, mut health_detail) = machine_health_summary(
        ui,
        state,
        machine,
        endpoint.as_ref(),
        route_label.as_deref(),
        alive,
        pending,
    );
    let detached = !machine.is_local()
        && state.host_phase(&machine.id) == crate::core::host_lifecycle::HostPhase::Detached;
    if detached {
        status_color = ui.accent;
        let phase_label = tr!(ui, "host.phaseDetached");
        health_detail = Some(match health_detail {
            Some(detail) => format!("{phase_label} · {detail}"),
            None => phase_label.to_owned(),
        });
    }

    let menu_id = id.clone();
    let mut header = button(ui, row())
        .key(format!("machine-open-{id}"))
        .role("button")
        .label(name.clone())
        .h(34.)
        .w_full()
        .pl(10.)
        .pr(5.)
        .gap(7.)
        .center_y()
        .radius(8.)
        .hover_group()
        .fill(if selected && ui.reduce_motion {
            ui.accent.alpha(0.12)
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(move |s: &mut AppState| s.connect_machine(&id))
        .on_secondary_press(move |s: &mut AppState, _, _| {
            s.begin_panel();
            s.focus_form = false;
            s.panel = Panel::MachineMenu(menu_id.clone());
        });
    let mut tooltip_lines = Vec::new();
    if display_count > 0 {
        tooltip_lines.push(tr!(
            ui,
            "workspace.summary",
            name = &name,
            count = display_count
        ));
    } else if health_detail.is_some() {
        tooltip_lines.push(name.clone());
    }
    if let Some(detail) = &health_detail {
        tooltip_lines.push(detail.clone());
    }
    if !tooltip_lines.is_empty() {
        header = header.help(tooltip_lines.join("\n"));
    }
    if selected && !ui.reduce_motion {
        header = header.child(
            el().key(format!("machine-active-bg-{}", machine.id))
                .inert()
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .radius(8.)
                .fill(ui.accent.alpha(0.12))
                .matched("sidebar-active-pill")
                .matched_in_place()
                .matched_motion(Spring::snappy(0.24, 0.03))
                .child(
                    el().absolute(0., 7.)
                        .size(2.5, 20.)
                        .radius(1.25)
                        .fill(ui.accent),
                ),
        );
    }
    if !machine.is_local() {
        let mut indicator = dot(status_color).key(if pending {
            format!("machine-connecting-{}", machine.id)
        } else {
            format!("machine-dot-{}", machine.id)
        });
        if let Some(detail) = &health_detail {
            indicator = indicator.help(detail.clone());
        }
        if pending && !ui.reduce_motion {
            indicator = indicator.cycle(BREATHE_CYCLE);
        }
        header = header.child(indicator);
    }
    header = header.child(
        text(name)
            .key(format!("machine-name-{}", machine.id))
            .min_w(0.)
            .shrink()
            .truncate_fade()
            .font(label_font(13., 650.))
            .color(ui.foreground),
    );
    let background = state
        .config
        .pages_of(&machine.id)
        .filter(|page| (hidden || page.is_root()) && page.id != current.id)
        .filter_map(|page| state.pages.get(&page.id))
        .flat_map(|view| view.tabs.iter().copied());
    if let Some(signal) = tabs::signal(
        ui,
        state,
        background,
        format!("machine-signal-{}", machine.id),
    ) {
        header = header.child(signal);
    } else if pending && machine.is_local() {
        let mut connecting = dot(ui.warning)
            .key(format!("machine-connecting-{}", machine.id))
            .help(tr!(ui, "session.connecting"));
        if !ui.reduce_motion {
            connecting = connecting.cycle(BREATHE_CYCLE);
        }
        header = header.child(connecting);
    }
    header = header
        .child(el().key(format!("machine-spacer-{}", machine.id)).grow(1.))
        .child(count_or_more(
            ui,
            machine.id.clone(),
            true,
            (display_count > 0).then_some(display_count),
            selected,
        ))
        .children(tools::network_badges(ui, state, &machine.id, true));
    if has_pages {
        let id = machine.id.clone();
        header = header.child(
            button(ui, row())
                .key(format!("machine-toggle-{id}"))
                .role("button")
                .label(if hidden {
                    tr!(ui, "sidebar.showPages")
                } else {
                    tr!(ui, "sidebar.hidePages")
                })
                .size(22., 24.)
                .center()
                .radius(5.)
                .on_press(move |s: &mut AppState| {
                    if !s.collapsed.remove(&id) {
                        s.collapsed.insert(id.clone());
                    }
                    s.save();
                })
                .child(symbol(&RIGHT, 14., ui.muted).icon_rotation(if hidden {
                    0.0
                } else {
                    std::f32::consts::FRAC_PI_2
                })),
        );
    }
    let mut group = col()
        .key(format!("machine-{}", machine.id))
        .w_full()
        .gap(2.)
        .child(header);
    if !hidden {
        for (index, page) in pages.enumerate() {
            let mut row_el = present(state, page_row(ui, state, page), 0., -3.);
            if !ui.reduce_motion {
                row_el = row_el.enter_delay((index as f32 * 0.022).min(0.12));
            }
            group = group.child(row_el);
        }
    }
    group
}

fn machine_list(ui: &Ui, state: &AppState) -> El {
    let mut list = col()
        .key("machines")
        .gap(10.)
        .pt(14.)
        .pb(10.)
        .grow(1.)
        .min_h(0.)
        .w_full()
        .scroll(rune::ScrollSpec::default())
        .scroll_fade(rune::ScrollFade::feather(14.0));
    let heading = row()
        .key("machines-heading")
        .w_full()
        .h(30.)
        .px(10.)
        .center_y()
        .child(
            text(tr!(ui, "sidebar.machines"))
                .font(label_font(12., 650.))
                .color(ui.muted),
        )
        .child(el().grow(1.))
        .child(glyph_button(
            ui,
            "connect-machine",
            tr!(ui, "sidebar.connectMachine"),
            &PLUS,
            |s, _| s.open_connection_picker(),
        ));
    list = list.child(heading);
    let mut offline = Vec::new();
    for m in &state.config.machines {
        let detached = !m.is_local()
            && state.host_phase(&m.id) == crate::core::host_lifecycle::HostPhase::Detached;
        if m.is_local()
            || state.machine_active(&m.id)
            || detached
            || state.shared_port(&m.id).is_some()
            || ui.mappings.iter().any(|row| row.machine_id == m.id)
        {
            list = list.child(machine_group(ui, state, m));
        } else {
            offline.push(m);
        }
    }
    if !offline.is_empty() {
        let label = tr!(ui, "sidebar.savedOffline", count = offline.len());
        let expanded = state.saved_machines_open;
        let mut section = col().key("saved-machines").w_full().gap(2.).pt(4.).child(
            button(ui, row())
                .key("saved-machines-toggle")
                .role("button")
                .checked(expanded)
                .label(label.clone())
                .w_full()
                .h(26.)
                .px(10.)
                .gap(6.)
                .center_y()
                .radius(6.)
                .on_press(|s: &mut AppState| s.saved_machines_open = !s.saved_machines_open)
                .child(symbol(&RIGHT, 12., ui.muted).icon_rotation(if expanded {
                    std::f32::consts::FRAC_PI_2
                } else {
                    0.0
                }))
                .child(
                    text(label)
                        .font(label_font(11.5, 600.))
                        .color(ui.muted)
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade(),
                ),
        );
        if expanded {
            for m in offline {
                let id = m.id.clone();
                let menu_id = id.clone();
                let more_id = id.clone();
                let name = m.display_name(ui.messages).to_owned();
                let help = m.destination().unwrap_or_else(|| name.clone());
                section = section.child(
                    button(ui, row())
                        .key(format!("saved-machine-{id}"))
                        .role("button")
                        .label(name.clone())
                        .help(help)
                        .w_full()
                        .h(30.)
                        .pl(24.)
                        .pr(6.)
                        .gap(7.)
                        .center_y()
                        .radius(7.)
                        .hover_group()
                        .on_press(move |s: &mut AppState| s.connect_machine(&id))
                        .on_secondary_press(move |s: &mut AppState, _, _| {
                            s.begin_panel();
                            s.focus_form = false;
                            s.panel = Panel::MachineMenu(menu_id.clone());
                        })
                        .child(dot(ui.faint))
                        .child(
                            text(name)
                                .font(label_font(12.5, 500.))
                                .color(ui.body)
                                .min_w(0.)
                                .grow(1.)
                                .truncate_fade(),
                        )
                        .child(more(ui, more_id, true)),
                );
            }
        }
        list = list.child(section);
    }
    list
}

pub(super) fn sidebar(ui: &Ui, state: &AppState) -> El {
    let action = |key: &'static str,
                  label: &'static str,
                  sym: &'static rune::Icon,
                  handler: fn(&mut AppState)| {
        button(ui, row())
            .key(key)
            .role("button")
            .label(label)
            .w_full()
            .h(36.)
            .px(10.)
            .center_y()
            .gap(8.)
            .radius(8.)
            .on_press(move |s: &mut AppState| handler(s))
            .child(symbol(sym, 17., ui.muted).shrink_by(0.))
            .child(
                text(label)
                    .font(label_font(13., 550.))
                    .color(ui.body)
                    .min_w(0.)
                    .grow(1.)
                    .single_line()
                    .truncate_fade(),
            )
    };
    let hint = |label: String| {
        text(label)
            .color(ui.muted)
            .font(label_font(11.5, 550.))
            .single_line()
            .shrink_by(0.)
    };
    let mut bar = col()
        .key("sidebar")
        .w(sidebar_width(ui.panel.width))
        .h_full()
        .pl(12.)
        .pr(12.)
        .pb(13.)
        .fill(ui.sidebar_bg)
        .border_sides([0., 1., 0., 0.], ui.border);
    if ui.sidebar_bg == c(0x25263b) {
        bar = bar.linear_gradient(
            std::f32::consts::PI,
            [
                (0., c(0x28283e)),
                (0.34, c(0x353045)),
                (0.64, c(0x202136)),
                (1., c(0x202032)),
            ],
        );
    }
    bar = bar
        .child(
            row()
                .key("sidebar-titlebar")
                .h(TITLEBAR_HEIGHT)
                .w_full()
                .pr(1.)
                .center_y()
                .window_drag()
                .preserve_focus_on_press(true)
                .child(el().grow(1.))
                .child(glyph_button(
                    ui,
                    "collapse-sidebar",
                    tr!(ui, "sidebar.collapse"),
                    &SIDE,
                    |s, _| {
                        s.sidebar_open = false;
                        s.save()
                    },
                )),
        )
        .child(
            action(
                "quick-switch",
                tr!(ui, "switch.title"),
                &GRID,
                AppState::open_switcher,
            )
            .mt(9.)
            .child(hint(
                state.shortcut_label(crate::shortcuts::ShortcutAction::QuickSwitch),
            )),
        )
        .child(el().w_full().h(1.).mt(16.).fill(ui.foreground.alpha(0.09)))
        .child(machine_list(ui, state))
        .child(el().w_full().h(1.).mb(7.).fill(ui.foreground.alpha(0.09)))
        .child(
            action(
                "settings",
                tr!(ui, "settings.title"),
                &SETTINGS,
                AppState::open_settings,
            )
            .child(hint(
                state.shortcut_label(crate::shortcuts::ShortcutAction::OpenSettings),
            )),
        );
    present(state, bar, -12., 0.)
}

pub(super) fn menu(ui: &Ui, state: &AppState) -> Option<El> {
    let (id, machine) = match &state.panel {
        Panel::MachineMenu(id) => (id, true),
        Panel::PageMenu(id) => (id, false),
        _ => return None,
    };
    let anchor = if machine {
        format!("menu-machine-{id}")
    } else {
        format!("menu-page-{id}")
    };
    let menu_row = |key: String, title: &'static str| {
        button(ui, row())
            .key(key)
            .role("button")
            .label(title)
            .h(34.)
            .px(9.)
            .w_full()
            .radius(6.)
            .gap(10.)
            .center_y()
    };
    let item = |key: String,
                title: &'static str,
                icon: &'static rune::Icon,
                act: fn(&mut AppState, &str, &mut Tx)| {
        let id = id.clone();
        menu_row(key, title)
            .on_press(move |s: &mut AppState, tx: &mut Tx| {
                s.close_panel();
                act(s, &id, tx)
            })
            .child(symbol(icon, 16., ui.muted))
            .child(text(title).font(field_font()).color(ui.foreground))
    };
    let mut menu = col()
        .key("context-menu")
        .w(232.)
        .px(5.)
        .py(5.)
        .gap(2.)
        .anchored_fit(anchor, rune::Side::Bottom, rune::Align::Start, 4.)
        .modal(true, |s: &mut AppState| s.close_panel());
    if machine {
        let m = state.config.machine(id)?;
        menu = menu
            .child(item(
                format!("new-page-{id}"),
                tr!(ui, "workspace.add"),
                &ADD_PAGE,
                |s, id, _| s.new_page(id),
            ))
            .child(item(
                format!("machine-tools-{id}"),
                tr!(ui, "tools.title"),
                &LINK,
                |s, id, _| s.machine_tools(id),
            ))
            .child(item(
                format!("machine-settings-{id}"),
                if m.is_local() {
                    tr!(ui, "machine.localSettings")
                } else {
                    tr!(ui, "machine.settings")
                },
                &SLIDERS,
                |s, id, _| s.open_machine_form(Some(id)),
            ))
            .child(item(
                format!("machine-freeze-{id}"),
                tr!(ui, "freeze.hostAction"),
                &RESTORE_TAB,
                |s, id, _| s.begin_host_freeze(id),
            ));
        #[cfg(unix)]
        if !m.is_local() && m.remote_daemon {
            use crate::core::host_lifecycle::HostPhase;
            let phase = state.host_phase(id);
            if phase == HostPhase::Attached {
                let kill_id = id.clone();
                let kill_title = tr!(ui, "host.kill");
                menu = menu
                    .child(el().w_full().h(1.).my(2.).fill(ui.hairline))
                    .child(
                        item(
                            format!("machine-disconnect-{id}"),
                            tr!(ui, "host.detach"),
                            &UNPLUG,
                            |s, id, _| s.detach_host(id),
                        )
                        .help(tr!(ui, "host.detachHelp")),
                    )
                    .child(el().w_full().h(1.).my(2.).fill(ui.hairline))
                    .child(
                        menu_row(format!("machine-kill-{id}"), kill_title)
                            .help(tr!(ui, "host.killHelp"))
                            .on_press(move |s: &mut AppState| s.request_kill_host(&kill_id))
                            .child(symbol(&TRASH, 16., ui.danger))
                            .child(text(kill_title).font(field_font()).color(ui.danger)),
                    );
            } else if phase == HostPhase::Detached {
                let kill_id = id.clone();
                let kill_title = tr!(ui, "host.kill");
                menu = menu
                    .child(el().w_full().h(1.).my(2.).fill(ui.hairline))
                    .child(item(
                        format!("machine-attach-{id}"),
                        tr!(ui, "host.reattach"),
                        &LINK,
                        |s, id, _| s.connect_machine(id),
                    ))
                    .child(el().w_full().h(1.).my(2.).fill(ui.hairline))
                    .child(
                        menu_row(format!("machine-kill-{id}"), kill_title)
                            .help(tr!(ui, "host.killHelp"))
                            .on_press(move |s: &mut AppState| s.request_kill_host(&kill_id))
                            .child(symbol(&TRASH, 16., ui.danger))
                            .child(text(kill_title).font(field_font()).color(ui.danger)),
                    );
            }
        }
    } else {
        let page = state.config.page(id)?;
        menu = menu.child(item(
            format!("rename-{id}"),
            tr!(ui, "workspace.rename"),
            &EDIT,
            |s, id, tx| s.start_rename(id, tx),
        ));
        if state
            .config
            .pages_of(&page.machine_id)
            .filter(|page| !page.is_root())
            .count()
            > 1
        {
            menu = menu
                .child(item(
                    format!("page-up-{id}"),
                    tr!(ui, "workspace.up"),
                    &UP,
                    |s, id, _| s.move_page(id, -1),
                ))
                .child(item(
                    format!("page-down-{id}"),
                    tr!(ui, "workspace.down"),
                    &DOWN,
                    |s, id, _| s.move_page(id, 1),
                ));
        }
        menu = menu.child(item(
            format!("page-settings-{id}"),
            tr!(ui, "workspace.settings"),
            &SLIDERS,
            |s, id, _| s.open_page_settings(id),
        ));
        if state.config.pages.len() > 1 {
            let title = tr!(ui, "workspace.delete");
            menu = menu
                .child(el().w_full().h(1.).my(2.).fill(ui.hairline))
                .child(
                    menu_row(format!("page-delete-{id}"), title)
                        .on_press(|s: &mut AppState| s.request_delete())
                        .child(symbol(&TRASH, 16., ui.danger))
                        .child(text(title).font(field_font()).color(ui.danger)),
                );
        }
    }
    Some(present(state, floating(ui, menu, 11.), 0., -3.))
}
