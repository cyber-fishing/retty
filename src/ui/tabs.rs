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
    let mut leading = button(ui, row())
        .key(format!("close-tab-{id}"))
        .role("button")
        .label(close)
        .help(close)
        .size(22., 22.)
        .center()
        .radius(6.)
        .on_press(move |s: &mut AppState| {
            if grouped {
                s.dissolve(id)
            } else {
                s.request_close(id)
            }
        });
    if active {
        leading = leading.child(symbol(&CLOSE, 14., ui.body));
    } else {
        let icon = if grouped {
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
        leading = leading
            .child(symbol(icon, 15., ui.muted).group_opacity(1., 0.))
            .child(
                symbol(&CLOSE, 14., ui.body)
                    .absolute(4., 4.)
                    .group_opacity(0., 1.),
            );
    }
    let mut tab = row()
        .key(format!("terminal-tab-{id}"))
        .role("tab")
        .label(help.clone())
        .h(34.)
        .min_w(94.)
        .max_w(194.)
        .pl(5.)
        .pr(10.)
        .gap(4.)
        .center_y()
        .radius(9.)
        .hover_group()
        .hover(ui.foreground.alpha(0.05))
        .cursor(rune::Cursor::Pointer)
        .fill(if active && ui.reduce_motion {
            ui.selected_bg
        } else {
            rune::Color::TRANSPARENT
        })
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
    if active && !ui.reduce_motion {
        tab = tab.child(
            el().key(format!("tab-active-bg-{id}"))
                .inert()
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .radius(9.)
                .fill(ui.selected_bg)
                .border(1., ui.foreground.alpha(0.06))
                .matched("active-tab-pill")
                .matched_in_place()
                .matched_motion(Spring::snappy(0.24, 0.04)),
        );
    }
    tab = tab.child(leading);
    if grouped {
        tab = tab.child(
            symbol(&SPLIT, 14., ui.accent)
                .key(format!("tab-split-{id}"))
                .mr(2.),
        )
    }
    tab = tab.child(
        text(label)
            .key(format!("tab-label-{id}"))
            .help(help)
            .shrink()
            .min_w(0.)
            .truncate_fade()
            .font(label_font(13., 600.))
            .color(if active { ui.foreground } else { ui.muted }),
    );
    if state.tab_group_pinned(id) {
        let pinned = tr!(ui, "tools.isPinned");
        tab = tab.child(
            symbol(&PIN, 12., ui.accent)
                .key(format!("tab-pin-{id}"))
                .label(pinned)
                .help(pinned),
        );
    }
    if grouped {
        tab = tab.child(
            text(format!("+{}", members.len() - 1))
                .font(label_font(11., 700.))
                .color(ui.accent),
        );
    }
    if let Some(indicator) = signal(
        ui,
        state,
        members.iter().copied(),
        format!("tab-signal-{id}"),
    ) {
        tab = tab.child(indicator.ml(3.));
    } else if members.iter().any(|&member| state.tab_has_bell(member)) {
        let mut bell = dot(ui.online).key(format!("tab-bell-{id}")).ml(3.);
        if !ui.reduce_motion {
            bell = bell.cycle(BREATHE_CYCLE);
        }
        tab = tab.child(bell);
    } else if !session.alive()
        && !matches!(
            session.status(),
            crate::terminal::SessionStatus::Connecting(_)
        )
    {
        tab = tab.child(dot(ui.warning).key(format!("tab-status-{id}")).ml(3.));
    }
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
        #[cfg(unix)]
        if state.inbox.unread() + state.inbox.pending() > 0 {
            bar = bar.child(
                glyph_button(ui, "quick-inbox", tr!(ui, "inbox.title"), &INBOX, |s, _| {
                    s.open_inbox()
                })
                .fill(ui.accent.alpha(0.12)),
            );
        }
    }
    let mut strip = row()
        .key("tab-strip")
        .scroll_x()
        .scroll_fade(rune::ScrollFade::feather(18.0))
        .min_w(0.)
        .shrink()
        .h(38.)
        .gap(4.)
        .center_y();
    if let Some(view) = state.current_view() {
        for id in view.units() {
            strip = strip.children(tab(ui, state, id));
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
    .child(
        glyph_button(
            ui,
            "toggle-tools",
            tr!(ui, "tools.toggle"),
            &TOOLS,
            |s, _| s.toggle_tools(),
        )
        .fill(if state.tools_open {
            ui.selected_bg
        } else {
            rune::Color::TRANSPARENT
        }),
    )
}

pub(super) fn status_bar(ui: &Ui, state: &AppState) -> El {
    let page = state.config.active_page();
    let machine = state.config.machine(&page.machine_id).unwrap();
    let name = machine.display_name(ui.messages);
    let name = machine
        .user
        .as_ref()
        .map_or_else(|| name.to_owned(), |user| format!("{user}@{name}"));
    let mut breadcrumb = if page.is_root() {
        name.clone()
    } else {
        format!("{}  /  {}", name, page.display_name(ui.messages))
    };
    let mut color = ui.faint;
    if let Some(s) = state.focused_session() {
        let cwd = s.display_cwd();
        color = match s.status() {
            crate::terminal::SessionStatus::Running => ui.online,
            crate::terminal::SessionStatus::Connecting(_) => ui.warning,
            _ => ui.faint,
        };
        breadcrumb.push_str(&format!("\n{}", cwd.display()));
    }
    if let Some(notice) = state.notice.as_ref().filter(|n| n.warning) {
        breadcrumb.push('\n');
        breadcrumb.push_str(&notice.message);
    }
    let network = if state.sidebar_open {
        None
    } else {
        tools::network_badges(ui, state, &machine.id, false)
    };
    let endpoint = state.status_endpoint();
    match endpoint.as_ref().and_then(|key| state.probes.get(key)) {
        Some(crate::latency::Reading::Unreachable | crate::latency::Reading::TimedOut) => {
            color = ui.danger
        }
        Some(crate::latency::Reading::Timed(_))
            if endpoint
                .as_ref()
                .is_some_and(|key| state.probes.service(key) == crate::latency::Service::Other) =>
        {
            color = ui.warning;
        }
        _ => {}
    }
    let mut bar = row()
        .key("status-bar")
        .w_full()
        .h(32.)
        .pl(16.)
        .pr(19.)
        .center_y()
        .gap(15.)
        .fill(ui.bg)
        .border_sides([1., 0., 0., 0.], ui.hairline)
        .child(
            button(ui, row())
                .key("status-context")
                .role("button")
                .label(breadcrumb.clone())
                .help(breadcrumb)
                .min_w(0.)
                .shrink()
                .px(7.)
                .h(24.)
                .radius(6.)
                .center_y()
                .gap(8.)
                .on_press(|s: &mut AppState| s.toggle_tools())
                .child(dot(color))
                .child(
                    text(name)
                        .shrink()
                        .min_w(0.)
                        .truncate_fade()
                        .font(label_font(11.5, 550.))
                        .color(ui.muted),
                )
                .children(latency(ui, state, endpoint, "status-latency")),
        )
        .children(network)
        .child(el().grow(1.));
    if let Some(preview) = state.link_preview() {
        bar = bar.child(
            text(preview.to_owned())
                .key("link-preview")
                .max_w((state.main_width * 0.32).clamp(120., 360.))
                .min_w(0.)
                .shrink()
                .truncate_fade()
                .font(label_font(11., 500.).mono())
                .color(ui.muted),
        );
    }
    if let Some(session) = state.focused_session() {
        #[cfg(unix)]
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
        #[cfg(unix)]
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
        let (rows, cols) = session.size();
        if state.main_width > 410. {
            bar = bar.child(
                text(session.shell_name.clone())
                    .max_w(state.main_width * 0.28)
                    .truncate_fade()
                    .font(label_font(11.5, 550.))
                    .color(ui.muted),
            );
        }
        bar = bar.child(
            text(format!("{cols} × {rows}"))
                .key("status-size")
                .font(label_font(11., 500.).mono())
                .color(ui.muted),
        );
    }
    bar
}
