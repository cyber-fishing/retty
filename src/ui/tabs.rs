use super::*;

/// One label per session across tabs, pane headers and the split picker.
/// Manual names win; automatic duplicates gain only the shortest useful path.
pub(super) fn titles(state: &AppState) -> std::collections::HashMap<usize, String> {
    let home = crate::config::home_dir();
    let entries = state
        .sessions
        .iter()
        .filter(|s| s.page_id == state.config.active_page_id)
        .map(|session| {
            let custom = state
                .current_view()
                .and_then(|view| view.tab_meta.get(&session.id))
                .and_then(|meta| meta.title.as_deref());
            crate::tab_title::entry(
                session.id,
                crate::tab_title::TitleInput {
                    shell: &session.shell_name,
                    program: session.program_title(),
                    cwd: session.display_cwd(),
                    home: &home,
                },
                custom,
            )
        })
        .collect::<Vec<_>>();
    crate::tab_title::titles(&entries)
}

// One small cue per destination, including grouped tabs. The program chooses
// its state, but all icon shapes and wording are owned by the desktop.
pub(super) fn signal(
    ui: &Ui,
    state: &AppState,
    ids: impl Iterator<Item = usize>,
    key: String,
) -> Option<El> {
    #[cfg(unix)]
    {
        use retty_daemon::program::State;
        let status = ids
            .filter_map(|id| {
                let (seq, status) = state.session(id)?.program_signal()?;
                let seen = state.signals_seen.get(&id) == Some(&seq);
                match status {
                    State::Done | State::Error if seen => None,
                    State::Working if state.focused_id() == Some(id) => None,
                    _ => Some(status),
                }
            })
            .max()?;
        if status == State::Working {
            return Some(
                spinner(ui, 13., ui.accent)
                    .key(key)
                    .label(tr!(ui, "program.working"))
                    .help(tr!(ui, "program.working")),
            );
        }
        let (icon, color, label) = match status {
            State::Blocked => (&INFO, ui.warning, tr!(ui, "program.blocked")),
            State::Error => (&ALERT, ui.warning, tr!(ui, "program.error")),
            State::Done => (&CHECK, ui.online, tr!(ui, "program.done")),
            State::Working => unreachable!(),
        };
        Some(symbol(icon, 13., color).key(key).label(label).help(label))
    }
    #[cfg(not(unix))]
    {
        let _ = (ui, state, ids, key);
        None
    }
}

fn tab(ui: &Ui, state: &AppState, id: usize) -> Option<El> {
    let view = state.current_view()?;
    let session = state.session(id)?;
    let group = view.group_of(id);
    let members = group.map_or(std::slice::from_ref(&id), |g| g.members.as_slice());
    let grouped = group.is_some();
    let active = state.focused_id() == Some(id);
    let label = ui.titles.get(&members[0])?.clone();
    let help = members
        .iter()
        .filter_map(|id| {
            let session = state.session(*id)?;
            let title = ui.titles.get(id)?;
            let full = crate::tab_title::full_title(crate::tab_title::TitleInput {
                shell: &session.shell_name,
                program: session.program_title(),
                cwd: session.display_cwd(),
                home: &crate::config::home_dir(),
            });
            Some(format!("{title}\n{full}"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let close = if grouped {
        tr!(ui, "split.keep")
    } else {
        tr!(ui, "terminal.close")
    };
    let program_icon = if grouped {
        &SPLIT
    } else if label
        .split(" · ")
        .next()
        .is_some_and(|name| name.ends_with("top"))
    {
        &ACTIVITY
    } else if label
        .split(" · ")
        .next()
        .is_some_and(|name| name.ends_with(".py"))
    {
        &FILE_CODE
    } else {
        &PROMPT
    };
    let leading_child = if let Some(indicator) = signal(
        ui,
        state,
        members.iter().copied(),
        format!("tab-signal-{id}"),
    ) {
        indicator
    } else if members.iter().any(|&member| state.tab_has_bell(member)) {
        let mut bell = dot(ui.online).key(format!("tab-bell-{id}"));
        if !ui.reduce_motion {
            bell = bell.cycle(BREATHE_CYCLE);
        }
        bell
    } else if !session.alive()
        && !matches!(
            session.status(),
            crate::terminal::SessionStatus::Connecting(_)
        )
    {
        dot(ui.warning).key(format!("tab-status-{id}"))
    } else {
        symbol(
            program_icon,
            14.5,
            if grouped {
                ui.accent
            } else if active {
                ui.body
            } else {
                ui.faint
            },
        )
    };
    let leading = row()
        .key(format!("tab-leading-{id}"))
        .size(15., 15.)
        .center()
        .child(leading_child);
    let close_button = button(ui, row())
        .key(format!("close-tab-{id}"))
        .role("button")
        .label(close)
        .help(close)
        .size(20., 20.)
        .center()
        .radius(5.)
        .group_opacity(0., 1.)
        .on_press(move |s: &mut AppState| {
            if grouped {
                s.dissolve(id)
            } else {
                s.request_close(id)
            }
        })
        .child(symbol(&CLOSE, 12.5, ui.muted));
    let mut tab = row()
        .key(format!("terminal-tab-{id}"))
        .role("tab")
        .label(help.clone())
        .h(32.)
        .min_w(88.)
        .max_w(260.)
        .pl(10.)
        .pr(5.)
        .gap(6.)
        .center_y()
        .radius(7.)
        .hover_group()
        .hover(ui.foreground.alpha(0.055))
        .cursor(rune::Cursor::Pointer)
        .fill(rune::Color::TRANSPARENT)
        .opacity(
            if state
                .tab_drag
                .as_ref()
                .is_some_and(|d| d.terminal == id && d.dy > TAB_DROP_DISTANCE)
            {
                0.55
            } else {
                1.
            },
        )
        .on_press(move |s: &mut AppState| s.activate_terminal(id))
        .on_secondary_press(move |s: &mut AppState, _, _| s.open_terminal_menu(id))
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            let [window_x, _] = drag.window_point();
            match drag.phase {
                Phase::Down => {
                    s.tab_drag = Some(TabDrag {
                        terminal: id,
                        window_x,
                        dy: 0.,
                    })
                }
                Phase::Move => {
                    if let Some(d) = s.tab_drag.as_mut() {
                        d.window_x = window_x;
                        d.dy = drag.dy
                    }
                }
                Phase::Up => {
                    let dropped = s.tab_drag.take();
                    if drag.cancelled() {
                        return;
                    }
                    if dropped.is_some_and(|d| d.dy > TAB_DROP_DISTANCE) {
                        s.drop_tab(id, window_x)
                    } else if drag.dx.abs() < 4. && drag.dy.abs() < 4. {
                        tx.animated();
                        s.activate_terminal(id)
                    }
                }
            }
        });
    if active {
        let mut active_bg = col()
            .key(format!("tab-active-bg-{id}"))
            .inert()
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .radius(7.)
            .fill(ui.raised)
            .child(el().grow(1.))
            .child(
                row()
                    .w_full()
                    .px(10.)
                    .child(el().w_full().h(2.).radius(1.).fill(ui.accent.alpha(0.85))),
            );
        if !ui.reduce_motion {
            active_bg = active_bg
                .matched("active-tab-pill")
                .matched_in_place()
                .matched_motion(Spring::snappy(0.24, 0.04));
        }
        tab = tab.child(active_bg);
    }
    let mut title = text(label.clone())
        .key(format!("tab-label-{id}"))
        .help(help)
        .shrink()
        .min_w(0.)
        .truncate_fade()
        .font(label_font(12.5, if active { 600. } else { 500. }))
        .color(if active { ui.foreground } else { ui.body });
    if let Some(sep) = label.find(" · ") {
        let sep_end = sep + " · ".len();
        if sep > 0 && sep_end < label.len() {
            title = title.spans([
                rune::Span::new(0, sep).color(if active { ui.muted } else { ui.faint }),
                rune::Span::new(sep, sep_end).color(ui.faint),
            ]);
        }
    }
    tab = tab.child(leading).child(title);
    if state.tab_group_pinned(id) {
        let pinned = tr!(ui, "tools.isPinned");
        tab = tab.child(
            symbol(&PIN, 11.5, ui.accent)
                .key(format!("tab-pin-{id}"))
                .label(pinned)
                .help(pinned),
        );
    }
    if grouped {
        tab = tab.child(
            text(format!("+{}", members.len() - 1))
                .key(format!("tab-split-{id}"))
                .font(label_font(11., 700.))
                .color(ui.accent),
        );
    }
    let scratch_unread = state.scratchpad_unread_for_tab(id);
    if scratch_unread > 0 {
        tab = tab.child(
            row()
                .key(format!("tab-scratchpad-unread-{id}"))
                .inert()
                .min_w(16.)
                .h(16.)
                .px(4.)
                .center()
                .radius(5.)
                .fill(ui.accent.alpha(0.18))
                .child(
                    text(scratch_unread.to_string())
                        .font(label_font(10., 700.))
                        .color(ui.accent),
                ),
        );
    }
    tab = tab.child(close_button);
    Some(tab)
}

fn menu_item(
    ui: &Ui,
    id: usize,
    key: String,
    title: &'static str,
    icon: &'static rune::Icon,
    action: impl Fn(&mut AppState, usize, &mut Tx) + 'static,
) -> El {
    button(ui, row())
        .key(key)
        .role("menuitem")
        .label(title)
        .h(34.)
        .px(9.)
        .w_full()
        .radius(6.)
        .gap(10.)
        .center_y()
        .on_press(move |state: &mut AppState, tx: &mut Tx| {
            state.close_panel();
            action(state, id, tx);
        })
        .child(symbol(icon, 16., ui.muted))
        .child(text(title).font(field_font()).color(ui.foreground))
}

/// Mouse and keyboard context-menu entry points both resolve to this one target.
/// Actions keep their captured id even when the source tab was inactive.
pub(super) fn menu(ui: &Ui, state: &AppState) -> Option<El> {
    let Panel::TerminalMenu(id) = &state.panel else {
        return None;
    };
    let id = *id;
    state.session(id)?;
    if !state
        .current_view()
        .is_some_and(|view| view.tabs.contains(&id))
    {
        return None;
    }
    let grouped = state
        .current_view()
        .and_then(|view| view.group_of(id))
        .is_some();
    let mut menu = col()
        .key("tab-context-menu")
        .role("menu")
        .w(224.)
        .px(5.)
        .py(5.)
        .gap(2.)
        .anchored_fit(
            format!("terminal-tab-{id}"),
            rune::Side::Bottom,
            rune::Align::Start,
            4.,
        )
        .modal(true, |state: &mut AppState| state.close_panel())
        .child(menu_item(
            ui,
            id,
            format!("rename-tab-{id}"),
            tr!(ui, "terminal.rename"),
            &EDIT,
            |state, id, tx| state.start_terminal_rename(id, tx),
        ))
        .child(menu_item(
            ui,
            id,
            format!("duplicate-tab-{id}"),
            tr!(ui, "terminal.duplicate"),
            &COPY,
            |state, id, _| state.duplicate_terminal(id),
        ))
        .child(menu_item(
            ui,
            id,
            format!("pin-tab-{id}"),
            if state.tab_group_pinned(id) {
                tr!(ui, "terminal.unpin")
            } else {
                tr!(ui, "terminal.pin")
            },
            &PIN,
            |state, id, _| state.toggle_terminal_pin(id),
        ));
    if state.custom_tab_title(id).is_some() {
        menu = menu.child(menu_item(
            ui,
            id,
            format!("auto-title-tab-{id}"),
            tr!(ui, "terminal.autoTitle"),
            &RESTORE_TAB,
            |state, id, _| state.restore_terminal_title(id),
        ));
    }
    menu = menu.child(menu_item(
        ui,
        id,
        format!("close-menu-tab-{id}"),
        if grouped {
            tr!(ui, "split.keep")
        } else {
            tr!(ui, "terminal.close")
        },
        if grouped { &SPLIT } else { &CLOSE },
        move |state, id, _| {
            if grouped {
                state.dissolve(id);
            } else {
                state.request_close(id);
            }
        },
    ));
    Some(present(state, floating(ui, menu, 11.), 0., -3.))
}

pub(super) fn tab_bar(
    ui: &Ui,
    state: &AppState,
    sidebar: bool,
    chrome: rune::ChromeInsets,
    width: f32,
) -> El {
    let mut bar = row()
        .key("terminal-tabs")
        .w_full()
        .h(TITLEBAR_HEIGHT)
        .window_drag()
        .preserve_focus_on_press(true)
        .pl(12. + chrome.leading)
        .pr(14. + chrome.trailing)
        .center_y()
        .gap(5.)
        .fill(ui.bg)
        .border_sides([0., 0., 1., 0.], ui.border);
    if !sidebar {
        bar = bar.child(glyph_button(
            ui,
            "expand-sidebar",
            tr!(ui, "sidebar.expand"),
            &SIDE,
            |s, _| {
                s.sidebar_open = true;
                s.save()
            },
        ));
        let active_machine_id = &state.config.active_page().machine_id;
        bar = bar.children(tools::network_badges(ui, state, active_machine_id, false));
    }
    let mut strip = row()
        .key("tab-strip")
        .scroll_x()
        .scroll_fade(rune::ScrollFade::feather(18.0))
        .min_w(0.)
        .shrink()
        .h(36.)
        .gap(2.)
        .center_y();
    if let Some(view) = state.current_view() {
        let units = view.units();
        let focused = state.focused_id();
        for (idx, id) in units.iter().copied().enumerate() {
            if let Some(item) = tab(ui, state, id) {
                strip = strip.child(item);
                let current_active = focused == Some(id);
                let next_active = units
                    .get(idx + 1)
                    .is_some_and(|&next| focused == Some(next));
                if !current_active && !next_active {
                    strip = strip.child(
                        el().key(format!("tab-divider-{id}"))
                            .inert()
                            .w(1.)
                            .h(14.)
                            .radius(0.5)
                            .fill(ui.foreground.alpha(0.09)),
                    );
                }
            }
        }
    }
    bar = bar
        .child(strip)
        .child(glyph_button(
            ui,
            "add-terminal",
            tr!(ui, "terminal.add"),
            &PLUS,
            |s, _| s.add_terminal(),
        ))
        .child(el().grow(1.));
    #[cfg(unix)]
    if let Some(session) = state.focused_session() {
        if state.uploading.contains(&session.id) {
            let id = session.id;
            let cancelling = state
                .upload_jobs
                .get(&id)
                .is_some_and(|active| active.cancelled);
            let help = if cancelling {
                tr!(ui, "upload.cancelling")
            } else {
                tr!(ui, "paste.uploading")
            };
            let mut progress = row()
                .key("paste-progress")
                .gap(4.)
                .center_y()
                .help(help)
                .child(spinner(ui, 14., ui.accent));
            if !cancelling {
                progress = progress.child(
                    glyph_button(
                        ui,
                        "cancel-upload",
                        tr!(ui, "upload.cancel"),
                        &CLOSE,
                        move |s, _| s.cancel_upload(id),
                    )
                    .size(22., 22.),
                );
            }
            bar = bar.child(progress);
        }
        if state.deferred.contains_key(&session.id) {
            let id = session.id;
            bar = bar.child(
                glyph_button(
                    ui,
                    "insert-path",
                    tr!(ui, "paste.insert"),
                    &SEND,
                    move |s, _| {
                        if s.can_paste(id)
                            && s.preedit.is_empty()
                            && let Some(text) = s.deferred.remove(&id)
                        {
                            s.paste_for(id, &text);
                        }
                    },
                )
                .size(24., 24.),
            );
        }
    }
    if let Some(update) = state.updater.available() {
        let label = format!("v{}", update.version);
        let hint = tr!(ui, "update.badge", version = update.version);
        bar = bar.child(
            button(ui, row())
                .key("update-available")
                .role("button")
                .label(hint.clone())
                .help(hint)
                .h(26.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(7.)
                .fill(ui.accent.alpha(0.14))
                .on_press(|s: &mut AppState| s.open_update_settings())
                .child(symbol(&IMPORT, 13., ui.accent))
                .child(text(label).font(label_font(11.5, 600.)).color(ui.accent)),
        );
    }
    if let Some(id) = state.last_parked() {
        bar = bar.child(glyph_button(
            ui,
            "restore-tab",
            tr!(ui, "terminal.restore"),
            &RESTORE_TAB,
            move |s, _| s.restore_tab(id),
        ));
    }
    if width - chrome.leading - chrome.trailing > 404. {
        bar = bar.child(glyph_button(
            ui,
            "find",
            tr!(ui, "search.title"),
            &FIND,
            |s, tx| s.open_search(tx),
        ));
    }
    if state.focused_id().is_some() {
        bar = bar.child(tab_view_switch(
            ui,
            state,
            width - chrome.leading - chrome.trailing > 640.,
        ));
    }
    let group = state.active_group().is_some();
    bar.child(
        glyph_button(
            ui,
            "toggle-right",
            if group {
                tr!(ui, "split.edit")
            } else {
                tr!(ui, "split.create")
            },
            &SPLIT,
            |s, _| s.open_split(),
        )
        .fill(if group {
            ui.accent.alpha(0.12)
        } else {
            rune::Color::TRANSPARENT
        }),
    )
    .child(el().h(16.).w(1.).mx(4.).fill(ui.border))
    .child(tools_toggle_button(ui, state))
}

fn tab_view_switch(ui: &Ui, state: &AppState, show_labels: bool) -> El {
    let sp_open = state.scratchpad_open();
    let unread = state
        .focused_scratchpad_scope()
        .map_or(0, |scope| state.scratchpad.unread_for(&scope));

    let mut term_btn = button(ui, row())
        .key("tab-view-terminal")
        .role("tab")
        .checked(!sp_open)
        .label(tr!(ui, "scratchpad.terminalView"))
        .help(tr!(ui, "scratchpad.terminalView"))
        .h(24.)
        .px(if show_labels { 8. } else { 6. })
        .gap(4.)
        .center_y()
        .radius(6.)
        .fill(if !sp_open {
            ui.raised
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(|s: &mut AppState| s.close_scratchpad())
        .child(symbol(
            &PROMPT,
            12.5,
            if !sp_open { ui.accent } else { ui.muted },
        ));
    if show_labels {
        term_btn = term_btn.child(
            text(tr!(ui, "scratchpad.terminalView"))
                .font(label_font(11.5, if !sp_open { 650. } else { 500. }))
                .color(if !sp_open { ui.foreground } else { ui.muted }),
        );
    }

    let mut sp_btn = button(ui, row())
        .key("tab-view-scratchpad")
        .role("tab")
        .checked(sp_open)
        .label(tr!(ui, "scratchpad.title"))
        .help(tr!(ui, "scratchpad.tabToggleHelp"))
        .h(24.)
        .px(if show_labels { 8. } else { 6. })
        .gap(4.)
        .center_y()
        .radius(6.)
        .fill(if sp_open {
            ui.raised
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(|s: &mut AppState| s.open_scratchpad())
        .child(symbol(
            &DOCUMENT,
            12.5,
            if sp_open { ui.accent } else { ui.muted },
        ));
    if show_labels {
        sp_btn = sp_btn.child(
            text(tr!(ui, "scratchpad.title"))
                .font(label_font(11.5, if sp_open { 650. } else { 500. }))
                .color(if sp_open { ui.foreground } else { ui.muted }),
        );
    }
    if unread > 0 {
        sp_btn = sp_btn.child(
            row()
                .key("tab-view-scratchpad-count")
                .inert()
                .min_w(16.)
                .h(16.)
                .px(4.)
                .center()
                .radius(5.)
                .fill(ui.accent.alpha(0.18))
                .child(
                    text(unread.to_string())
                        .font(label_font(10., 700.))
                        .color(ui.accent),
                ),
        );
    }

    row()
        .key("tab-view-switch")
        .h(28.)
        .px(2.)
        .gap(2.)
        .center_y()
        .radius(8.)
        .fill(ui.field_bg)
        .border(1., ui.hairline)
        .child(term_btn)
        .child(sp_btn)
}

struct TopLatency {
    display: String,
    dot_color: rune::Color,
    text_color: rune::Color,
    help: String,
}

fn tools_toggle_button(ui: &Ui, state: &AppState) -> El {
    let toggle_label = if cfg!(unix) {
        tr!(ui, "tools.toggleDrawer")
    } else {
        tr!(ui, "tools.toggle")
    };
    #[cfg(unix)]
    let inbox_count = state.inbox.unread() + state.inbox.pending();
    #[cfg(not(unix))]
    let inbox_count = 0usize;
    let badge = (inbox_count > 0).then(|| {
        row()
            .key("unread-count")
            .inert()
            .min_w(17.)
            .px(4.5)
            .h(17.)
            .center()
            .radius(5.5)
            .fill(ui.accent.alpha(0.18))
            .child(
                text(inbox_count.to_string())
                    .font(label_font(10.5, 700.))
                    .color(ui.accent),
            )
    });
    let (label, help, indicator) = if let Some(latency) = top_latency_info(ui, state) {
        let label = format!("{toggle_label} · {}", latency.display);
        let help = format!("{toggle_label}\n{}", latency.help);
        let indicator = row()
            .key("tools-latency")
            .inert()
            .gap(5.)
            .center_y()
            .child(dot(latency.dot_color))
            .child(
                text(latency.display)
                    .font(label_font(11.5, 550.).mono())
                    .color(latency.text_color),
            );
        (label, help, indicator)
    } else {
        let local_label = tr!(ui, "tools.localShort");
        let label = if inbox_count > 0 {
            format!("{toggle_label} · {local_label} · {inbox_count}")
        } else {
            format!("{toggle_label} · {local_label}")
        };
        let dot_color = if state.focused_session().is_some_and(|s| s.alive()) {
            ui.online
        } else {
            ui.faint
        };
        let indicator = row()
            .key("tools-local")
            .inert()
            .gap(5.)
            .center_y()
            .child(dot(dot_color))
            .child(
                text(local_label)
                    .font(label_font(11.5, 550.))
                    .color(if state.tools_open {
                        ui.foreground
                    } else {
                        ui.muted
                    }),
            );
        (label, toggle_label.to_owned(), indicator)
    };
    button(ui, row())
        .key("toggle-tools")
        .role("button")
        .label(label)
        .help(help)
        .h(28.)
        .px(8.)
        .gap(6.)
        .center_y()
        .radius(7.)
        .fill(if state.tools_open {
            ui.selected_bg
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(|s: &mut AppState| s.toggle_tools())
        .child(indicator)
        .children(badge)
}

fn top_latency_info(ui: &Ui, state: &AppState) -> Option<TopLatency> {
    use crate::latency::{Endpoint, Reading, Service};

    let page = state.config.active_page();
    let machine = state.config.machine(&page.machine_id)?;
    if machine.is_local() {
        return None;
    }
    let endpoint = state.status_endpoint();
    #[cfg(unix)]
    let route_label = if machine.has_multiple_routes() {
        state.hosts.route_label(&machine.id)
    } else {
        None
    };
    #[cfg(not(unix))]
    let route_label: Option<String> = None;

    let mut dot_color = if state.focused_session().is_some_and(|s| s.alive()) {
        ui.online
    } else {
        ui.faint
    };
    let (rtt_text, text_color, mut help) = if let Some(target) = endpoint.as_ref()
        && let Some(reading) = state.probes.get(target)
    {
        let service = state.probes.service(target);
        let mut help = match target {
            Endpoint::Ssh(..) => tr!(ui, "latency.tcp").to_owned(),
            #[cfg(unix)]
            Endpoint::Tunnel(_) => tr!(ui, "latency.tunnel").to_owned(),
            Endpoint::Relay { .. } => tr!(ui, "latency.relay").to_owned(),
        };
        if matches!(target, Endpoint::Ssh(..)) {
            help.push_str(&format!("\n{}", tr!(ui, "latency.auth")));
        }
        let (label, color) = match reading {
            Reading::Timed(d) => {
                if service == Service::Other || d.as_millis() >= 200 {
                    dot_color = ui.warning;
                    (latency_duration(d), ui.warning)
                } else {
                    (latency_duration(d), ui.muted)
                }
            }
            Reading::Pending => ("…".into(), ui.faint),
            Reading::Unknown => (tr!(ui, "latency.unknown").to_owned(), ui.faint),
            Reading::TimedOut => {
                dot_color = ui.danger;
                (tr!(ui, "latency.timeout").to_owned(), ui.danger)
            }
            Reading::Unreachable => {
                dot_color = ui.danger;
                (tr!(ui, "latency.unreachable").to_owned(), ui.danger)
            }
        };
        (Some(label), color, help)
    } else {
        (None, ui.muted, String::new())
    };

    let display = match (&route_label, &rtt_text) {
        (Some(route), Some(rtt)) => format!("{route} · {rtt}"),
        (Some(route), None) => route.clone(),
        (None, Some(rtt)) => rtt.clone(),
        (None, None) => return None,
    };
    let machine_name = machine.display_name(ui.messages);
    if !help.is_empty() {
        help = format!("{machine_name} · {display}\n{help}");
    } else {
        help = format!("{machine_name} · {display}");
    }
    Some(TopLatency {
        display,
        dot_color,
        text_color,
        help,
    })
}

pub(super) fn link_preview(ui: &Ui, state: &AppState) -> Option<El> {
    let preview = state.link_preview()?;
    let max_w = (state.main_width * 0.45).clamp(140., 420.);
    let bottom = (ui.panel.height - TITLEBAR_HEIGHT - 34.).max(8.);
    Some(
        row()
            .key("link-preview-pill")
            .inert()
            .absolute(12., bottom)
            .h(24.)
            .max_w(max_w)
            .px(9.)
            .center_y()
            .radius(7.)
            .fill(ui.raised.alpha(if ui.dark { 0.94 } else { 0.96 }))
            .border(1., ui.foreground.alpha(0.1))
            .box_shadow(rune::Shadow {
                y: 2.,
                blur: 8.,
                color: c(0x050615).alpha(0.16),
                ..Default::default()
            })
            .child(
                text(preview.to_owned())
                    .key("link-preview")
                    .min_w(0.)
                    .shrink()
                    .truncate_fade()
                    .font(label_font(11., 500.).mono())
                    .color(ui.muted),
            ),
    )
}
