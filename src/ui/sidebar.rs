//! Frequent destinations stay one click away. Management lives in contextual menus
//! and Settings. Inactive hosts remain searchable, even while their section is folded.
use super::*;
use crate::config::{Machine, WorkPage};
use retty_net::forward::Mapping;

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
    row()
        .key(key)
        .role("button")
        .label(title.clone())
        .help(tr!(
            ui,
            "workspace.summary",
            name = &title,
            count = state.terminal_count(&page.id)
        ))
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
        .fill(if active {
            ui.accent.alpha(0.15)
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(move |s: &mut AppState| s.select_page(&id))
        .on_double_press(move |s: &mut AppState, tx: &mut Tx| s.start_rename(&rename_id, tx))
        .child(symbol(
            if active { &FOLDER_OPEN } else { &PAGE },
            16.,
            if active { ui.accent } else { ui.muted },
        ))
        .child(
            text(title)
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .font(label_font(13., if active { 650. } else { 500. }))
                .color(if active { ui.foreground } else { ui.body }),
        )
        .child(more(ui, page.id.clone(), false))
}

fn network_badge(ui: &Ui, state: &AppState, host: &str, mappings: &[Mapping]) -> Option<El> {
    let reverse = state.shared_port(host);
    let mut details = Vec::new();
    if let Some(port) = reverse {
        details.push(tr!(ui, "sidebar.reverse", port = port));
    }
    let mut count = 0;
    for mapping in mappings.iter().filter(|m| m.machine_id == host) {
        count += 1;
        details.push(tr!(
            ui,
            "sidebar.forward",
            local = mapping.local_port,
            remote = mapping.remote_port
        ));
    }
    if details.is_empty() {
        return None;
    }
    let icon = match (reverse.is_some(), count > 0) {
        (true, true) => &ARROW_BOTH,
        (true, false) => &ARROW_BACK,
        _ => &ARROW_FORWARD,
    };
    let label = details.join("\n");
    let id = host.to_owned();
    let mut badge = button(ui, row())
        .key(format!("network-{host}"))
        .role("button")
        .label(format!("{} · {label}", tr!(ui, "sidebar.connections")))
        .help(label)
        .h(22.)
        .min_w(23.)
        .px(4.)
        .gap(2.)
        .center()
        .radius(6.)
        .fill(ui.accent.alpha(0.115))
        .on_press(move |s: &mut AppState| s.machine_tools(&id))
        .child(symbol(icon, 14., ui.accent));
    let channels = count + usize::from(reverse.is_some());
    if channels > 1 {
        badge = badge.child(
            text(channels.to_string())
                .font(label_font(10., 700.))
                .color(ui.accent),
        )
    }
    Some(badge)
}

/// A disconnected host is a destination, not an expanded workspace tree.
/// Enter its current (or first) page directly; connection state will move the
/// host into the active groups above and reveal its pages there.
fn inactive_machine(ui: &Ui, state: &AppState, machine: &Machine) -> El {
    let id = machine.id.clone();
    let name = machine.display_name(ui.messages).to_owned();
    let active = state.config.active_page();
    let page_id = if active.machine_id == id {
        Some(active.id.clone())
    } else {
        state
            .config
            .pages_of(&id)
            .next()
            .map(|page| page.id.clone())
    };
    let selected = active.machine_id == id;
    let open_id = id.clone();
    let row = row()
        .key(format!("machine-open-{id}"))
        .w_full()
        .h(34.)
        .pl(10.)
        .pr(8.)
        .radius(8.)
        .center_y()
        .gap(8.)
        .hover_group()
        .hover(ui.foreground.alpha(0.045))
        .role("button")
        .label(name.clone())
        .cursor(rune::Cursor::Pointer)
        .fill(if selected {
            ui.accent.alpha(0.09)
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(move |s: &mut AppState| {
            if let Some(page_id) = &page_id {
                s.select_page(page_id);
            } else {
                s.new_page(&open_id);
            }
        })
        .child(symbol(
            if machine.is_local() { &LAPTOP } else { &SERVER },
            16.,
            ui.muted,
        ))
        .child(
            text(name)
                .ml(1.)
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .font(label_font(13., 600.))
                .color(if selected { ui.foreground } else { ui.body }),
        )
        .child(more(ui, id.clone(), true))
        .child(symbol(&RIGHT, 13., ui.muted));
    col().key(format!("machine-{id}")).w_full().child(row)
}

fn machine_group(
    ui: &Ui,
    state: &AppState,
    machine: &Machine,
    mappings: &[Mapping],
    active: bool,
) -> El {
    let id = machine.id.clone();
    let name = machine.display_name(ui.messages).to_owned();
    let hidden = state.collapsed.contains(&id);
    let mut header = row()
        .key(format!("machine-toggle-{id}"))
        .w_full()
        .h(34.)
        .pl(10.)
        .pr(8.)
        .radius(8.)
        .center_y()
        .gap(8.)
        .hover_group()
        .hover(ui.foreground.alpha(0.045))
        .role("button")
        .label(name.clone())
        .cursor(rune::Cursor::Pointer)
        .on_press(move |s: &mut AppState| {
            if !s.collapsed.remove(&id) {
                s.collapsed.insert(id.clone());
            }
            s.save();
        })
        .child(symbol(
            if machine.is_local() { &LAPTOP } else { &SERVER },
            16.,
            ui.muted,
        ))
        .child(
            text(name)
                .ml(1.)
                .min_w(0.)
                .shrink()
                .truncate_fade()
                .font(label_font(13., 650.))
                .color(if active { ui.foreground } else { ui.body }),
        );
    if !machine.is_local() && active {
        let pending = state.sessions.iter().any(|s| {
            matches!(s.status(), crate::terminal::SessionStatus::Connecting(_))
                && state
                    .config
                    .page(&s.page_id)
                    .is_some_and(|p| p.machine_id == machine.id)
        });
        header = header.child(dot(if pending { ui.warning } else { ui.online }));
    }
    header = header
        .children(network_badge(ui, state, &machine.id, mappings))
        .child(el().grow(1.))
        .child(more(ui, machine.id.clone(), true))
        .child(symbol(if hidden { &RIGHT } else { &DOWN }, 13., ui.muted));
    let mut group = col()
        .key(format!("machine-{}", machine.id))
        .w_full()
        .gap(2.)
        .child(header);
    if !hidden {
        for page in state.config.pages_of(&machine.id) {
            group = group.child(present(state, page_row(ui, state, page), 0., -3.));
        }
    }
    group
}

fn machine_list(ui: &Ui, state: &AppState) -> El {
    let mut list = col()
        .key("machines")
        .gap(17.)
        .pt(14.)
        .pb(10.)
        .grow(1.)
        .min_h(0.)
        .w_full()
        .scroll(rune::ScrollSpec::default());
    let mut inactive = Vec::new();
    let mappings = state.forwards.list();
    for m in &state.config.machines {
        if m.is_local()
            || state.machine_active(&m.id)
            || state.shared_port(&m.id).is_some()
            || mappings.iter().any(|row| row.machine_id == m.id)
        {
            list = list.child(machine_group(ui, state, m, &mappings, true));
        } else {
            inactive.push(m)
        }
    }
    if !inactive.is_empty() {
        let open = state.inactive_open;
        let label = tr!(ui, "sidebar.inactive");
        let mut section = col()
            .key("inactive")
            .w_full()
            .gap(2.)
            .pt(8.)
            .border_sides([1., 0., 0., 0.], ui.foreground.alpha(0.085))
            .child(
                button(ui, row())
                    .key("toggle-inactive")
                    .role("button")
                    .label(label)
                    .h(32.)
                    .w_full()
                    .px(10.)
                    .center_y()
                    .gap(7.)
                    .radius(7.)
                    .on_press(|s: &mut AppState| s.inactive_open = !s.inactive_open)
                    .child(symbol(if open { &DOWN } else { &RIGHT }, 13., ui.muted))
                    .child(text(label).font(label_font(12., 600.)).color(ui.muted))
                    .child(el().grow(1.))
                    .child(
                        text(inactive.len().to_string())
                            .font(label_font(11., 600.))
                            .color(ui.muted),
                    ),
            );
        if open {
            for m in inactive {
                section = section.child(inactive_machine(ui, state, m));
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
            .px(11.)
            .center_y()
            .gap(11.)
            .radius(8.)
            .on_press(move |s: &mut AppState| handler(s))
            .child(symbol(sym, 17., ui.muted))
            .child(text(label).font(label_font(13., 550.)).color(ui.body))
            .child(el().grow(1.))
    };
    let hint = |mac: &'static str, other: &'static str| {
        text(if cfg!(target_os = "macos") {
            mac
        } else {
            other
        })
        .color(ui.muted)
        .font(label_font(11.5, 550.))
    };
    let inbox = action(
        "inbox",
        tr!(ui, "inbox.title"),
        &INBOX,
        AppState::open_inbox,
    );
    #[cfg(unix)]
    let inbox = {
        let n = state.inbox.unread() + state.inbox.pending();
        if n == 0 {
            inbox
        } else {
            inbox.child(
                row()
                    .key("unread-count")
                    .min_w(19.)
                    .px(5.)
                    .h(19.)
                    .center()
                    .radius(6.)
                    .fill(ui.accent.alpha(0.15))
                    .child(
                        text(n.to_string())
                            .font(label_font(11., 700.))
                            .color(ui.accent),
                    ),
            )
        }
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
                &FIND,
                AppState::open_switcher,
            )
            .mt(9.)
            .child(hint("⌘ K", "Ctrl ⇧ K")),
        )
        .child(inbox)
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
            .child(hint("⌘ ,", "Ctrl ,")),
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
    let item = |key: String,
                title: &'static str,
                icon: &'static rune::Icon,
                act: fn(&mut AppState, &str, &mut Tx)| {
        let id = id.clone();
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
            .on_press(move |s: &mut AppState, tx: &mut Tx| {
                s.close_panel();
                act(s, &id, tx)
            })
            .child(symbol(icon, 16., ui.muted))
            .child(text(title).font(field_font()).color(ui.foreground))
    };
    let mut menu = col()
        .key("context-menu")
        .w(207.)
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
            ));
    } else {
        let page = state.config.page(id)?;
        menu = menu.child(item(
            format!("rename-{id}"),
            tr!(ui, "workspace.rename"),
            &EDIT,
            |s, id, tx| s.start_rename(id, tx),
        ));
        if state.config.pages_of(&page.machine_id).count() > 1 {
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
    }
    Some(present(state, floating(ui, menu, 11.), 0., -3.))
}
