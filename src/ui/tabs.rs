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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum SignalBadge {
    Working,
    Done,
    Network,
    Error,
    Blocked,
}

pub(crate) fn signal_badge_for(
    state: &AppState,
    ids: impl Iterator<Item = usize>,
) -> Option<SignalBadge> {
    ids.filter_map(|id| {
        let mut best: Option<SignalBadge> = None;
        #[cfg(unix)]
        if let Some((seq, status)) = state.session(id)?.program_signal() {
            use retty_daemon::program::State;
            let seen = state.signals_seen.get(&id) == Some(&seq);
            let badge = match status {
                State::Done if seen => None,
                State::Error if seen => None,
                State::Working if state.focused_id() == Some(id) => None,
                State::Working => Some(SignalBadge::Working),
                State::Done => Some(SignalBadge::Done),
                State::Error => Some(SignalBadge::Error),
                State::Blocked => Some(SignalBadge::Blocked),
            };
            best = best.max(badge);
        }
        if let Some(run_state) = state.agent_run_state(id) {
            use crate::scratchpad::AgentRunState;
            let badge = match run_state {
                AgentRunState::Blocked => Some(SignalBadge::Blocked),
                AgentRunState::Working if state.focused_id() != Some(id) => {
                    Some(SignalBadge::Working)
                }
                AgentRunState::Done
                    if state.focused_id() != Some(id)
                        && state
                            .notify_core
                            .active_alerts()
                            .iter()
                            .any(|a| a.session_id == id) =>
                {
                    Some(SignalBadge::Done)
                }
                _ => None,
            };
            best = best.max(badge);
        }
        if state.focused_id() != Some(id)
            && state
                .notify_core
                .active_alerts()
                .iter()
                .any(|a| a.session_id == id && a.kind == crate::core::notify::AlertKind::Error)
        {
            best = best.max(Some(SignalBadge::Error));
        }
        if state.tab_has_network_anomaly(id) {
            best = best.max(Some(SignalBadge::Network));
        }
        best
    })
    .max()
}

fn signal_visuals(
    ui: &Ui,
    status: SignalBadge,
) -> (&'static rune::Icon, rune::Color, &'static str) {
    match status {
        SignalBadge::Blocked => (&CIRCLE_HELP, ui.warning, tr!(ui, "program.blocked")),
        SignalBadge::Error => (&ALERT, ui.danger, tr!(ui, "program.error")),
        SignalBadge::Network => (&UNPLUG, ui.warning, tr!(ui, "program.networkAnomaly")),
        SignalBadge::Done => (&CHECK, ui.online, tr!(ui, "program.done")),
        SignalBadge::Working => unreachable!(),
    }
}

// One small cue per destination, including grouped tabs. The program chooses
// its state, but all icon shapes and wording are owned by the desktop.
pub(super) fn signal(
    ui: &Ui,
    state: &AppState,
    ids: impl Iterator<Item = usize>,
    key: String,
) -> Option<El> {
    let status = signal_badge_for(state, ids)?;
    if status == SignalBadge::Working {
        return Some(
            spinner(ui, 13., ui.accent)
                .key(key)
                .label(tr!(ui, "program.working"))
                .help(tr!(ui, "program.working")),
        );
    }
    let (icon, color, label) = signal_visuals(ui, status);
    Some(symbol(icon, 13., color).key(key).label(label).help(label))
}

fn tab(ui: &Ui, state: &AppState, id: usize, max_w: f32) -> Option<El> {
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
        let mut bell = dot(ui.accent).key(format!("tab-bell-{id}"));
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
        .max_w(max_w)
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
                .is_some_and(|d| d.terminal == id && !d.reordered && d.dy > TAB_DROP_DISTANCE)
            {
                0.55
            } else {
                1.
            },
        )
        .on_press(move |s: &mut AppState| s.activate_terminal(id))
        .on_secondary_press(move |s: &mut AppState, _, _| s.open_terminal_menu(id))
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            const TAB_REORDER_STEP: f32 = 56.;
            let [window_x, _] = drag.window_point();
            match drag.phase {
                Phase::Down => {
                    s.tab_drag = Some(TabDrag {
                        terminal: id,
                        anchor_x: window_x,
                        window_x,
                        dy: 0.,
                        reordered: false,
                    });
                }
                Phase::Move => {
                    let mut step = 0isize;
                    if let Some(d) = s.tab_drag.as_mut() {
                        d.window_x = window_x;
                        d.dy = drag.dy;
                        if d.dy.abs() <= TAB_DROP_DISTANCE {
                            let dx = window_x - d.anchor_x;
                            if dx >= TAB_REORDER_STEP {
                                step = 1;
                            } else if dx <= -TAB_REORDER_STEP {
                                step = -1;
                            }
                        }
                    }
                    if step != 0
                        && s.move_tab_unit(id, step)
                        && let Some(d) = s.tab_drag.as_mut()
                    {
                        d.anchor_x = window_x;
                        d.reordered = true;
                    }
                }
                Phase::Up => {
                    let dropped = s.tab_drag.take();
                    if drag.cancelled() {
                        return;
                    }
                    if dropped.as_ref().is_some_and(|d| d.reordered) {
                        tx.animated();
                        s.activate_terminal(id);
                        s.save();
                    } else if dropped.is_some_and(|d| d.dy > TAB_DROP_DISTANCE) {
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
    // The active session already shows its unread count in the mode switch.
    if scratch_unread > 0 && (!active || grouped) {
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
    if active {
        let label = tr!(ui, "terminal.options");
        tab = tab.child(
            button(ui, row())
                .key(format!("tab-options-{id}"))
                .role("button")
                .label(label)
                .help(label)
                .size(20., 20.)
                .center()
                .radius(5.)
                .on_press(move |s: &mut AppState| s.open_terminal_menu(id))
                .child(symbol(&DOWN, 12., ui.muted)),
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
            "find".into(),
            tr!(ui, "search.title"),
            &FIND,
            |s, id, tx| {
                s.activate_terminal(id);
                if s.scratchpad_open() {
                    s.close_scratchpad();
                }
                s.open_search(tx);
            },
        ))
        .child(menu_item(
            ui,
            id,
            "tab-menu-split-right".into(),
            tr!(ui, "split.right"),
            &SPLIT,
            |s, id, _| {
                s.activate_terminal(id);
                s.split_right();
            },
        ))
        .child(menu_item(
            ui,
            id,
            "tab-menu-split-down".into(),
            tr!(ui, "split.down"),
            &SPLIT,
            |s, id, _| {
                s.activate_terminal(id);
                s.split_down();
            },
        ))
        .child(menu_item(
            ui,
            id,
            "toggle-right".into(),
            if grouped {
                tr!(ui, "split.edit")
            } else {
                tr!(ui, "split.create")
            },
            &SPLIT,
            |s, id, _| {
                s.activate_terminal(id);
                if s.scratchpad_open() {
                    s.close_scratchpad();
                }
                s.open_split();
            },
        ))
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
    let tab_max_w = (width - chrome.leading - chrome.trailing - 170.).clamp(112., 260.);
    if let Some(view) = state.current_view() {
        let units = view.units();
        let focused = state.focused_id();
        for (idx, id) in units.iter().copied().enumerate() {
            if let Some(item) = tab(ui, state, id, tab_max_w) {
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
        if state.is_uploading(session.id) {
            let id = session.id;
            let cancelling = state.is_cancelling_upload(id);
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
        if state.has_deferred_paste(session.id) {
            let id = session.id;
            bar = bar.child(
                glyph_button(
                    ui,
                    "insert-path",
                    tr!(ui, "paste.insert"),
                    &SEND,
                    move |s, _| s.take_deferred_paste(id),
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
    let avail_w = width - chrome.leading - chrome.trailing;
    let attention = state.attention_candidates();
    let notify_unread = state.notify_center.unread_count();
    if let Some(&(priority, _, _)) = attention.first()
        && avail_w > 600.
    {
        let count = attention.len();
        let tint = match priority {
            0 => ui.warning,
            1 => ui.danger,
            _ => ui.accent,
        };
        let label = tr!(ui, "notify.attentionJump", count = count);
        bar = bar.child(
            button(ui, row())
                .key("top-attention-jump")
                .role("button")
                .label(label.clone())
                .help(tr!(ui, "notify.attentionJumpHelp"))
                .h(26.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(7.)
                .fill(tint.alpha(0.14))
                .border(1., tint.alpha(0.32))
                .on_press(|s: &mut AppState| {
                    s.jump_next_attention();
                })
                .child(dot(tint))
                .child(
                    text(label)
                        .font(label_font(11.5, 650.))
                        .color(tint)
                        .nowrap(),
                ),
        );
    }
    if state.scratchpad_available() {
        bar = bar.child(tab_view_switch(ui, state, avail_w > 640., avail_w >= 680.));
    }
    if avail_w > 560. || notify_unread > 0 || !attention.is_empty() {
        bar = bar.child(notifications_toggle_button(ui, state, notify_unread));
    }
    bar.child(tools_toggle_button(ui, state))
}

fn tab_view_switch(ui: &Ui, state: &AppState, show_labels: bool, show_dock: bool) -> El {
    let sp_open = state.scratchpad_open();
    let dock_open = !sp_open && state.scratchpad_dock_visible();
    let term_active = !sp_open && !dock_open;
    let unread = state
        .focused_scratchpad_scope()
        .map_or(0, |scope| state.scratchpad.unread_for(&scope));

    let mut term_btn = button(ui, row())
        .key("tab-view-terminal")
        .role("tab")
        .checked(term_active)
        .label(tr!(ui, "scratchpad.terminalView"))
        .help(tr!(ui, "scratchpad.terminalView"))
        .h(24.)
        .px(if show_labels { 8. } else { 6. })
        .gap(4.)
        .center_y()
        .radius(6.)
        .fill(if term_active {
            ui.raised
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(|s: &mut AppState| s.close_scratchpad())
        .child(symbol(
            &PROMPT,
            12.5,
            if term_active { ui.accent } else { ui.muted },
        ));
    if show_labels {
        term_btn = term_btn.child(
            text(tr!(ui, "scratchpad.terminalView"))
                .font(label_font(11.5, if term_active { 650. } else { 500. }))
                .color(if term_active { ui.foreground } else { ui.muted }),
        );
    }

    let dock_btn = show_dock.then(|| {
        let mut btn = button(ui, row())
            .key("tab-view-dock")
            .role("tab")
            .checked(dock_open)
            .label(tr!(ui, "scratchpad.dockView"))
            .help(tr!(ui, "scratchpad.dockToggleHelp"))
            .h(24.)
            .px(if show_labels { 7. } else { 6. })
            .gap(4.)
            .center_y()
            .radius(6.)
            .fill(if dock_open {
                ui.raised
            } else {
                rune::Color::TRANSPARENT
            })
            .on_press(|s: &mut AppState| s.open_scratchpad_dock())
            .child(symbol(
                &SPLIT,
                12.5,
                if dock_open { ui.accent } else { ui.muted },
            ));
        if show_labels {
            btn = btn.child(
                text(tr!(ui, "scratchpad.dockView"))
                    .font(label_font(11.5, if dock_open { 650. } else { 500. }))
                    .color(if dock_open { ui.foreground } else { ui.muted }),
            );
        }
        btn
    });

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
        .children(dock_btn)
        .child(sp_btn)
}

fn notifications_toggle_button(ui: &Ui, state: &AppState, unread: usize) -> El {
    let active = state.notifications_open();
    let ink = if active || unread > 0 {
        ui.accent
    } else {
        ui.body
    };
    let label = if unread > 0 {
        format!("{} · {unread}", tr!(ui, "notify.openDrawer"))
    } else {
        tr!(ui, "notify.openDrawer").to_owned()
    };
    let badge = (unread > 0).then(|| {
        row()
            .key("notifications-badge")
            .inert()
            .min_w(16.)
            .px(4.)
            .h(16.)
            .center()
            .radius(5.5)
            .fill(ui.accent.alpha(0.18))
            .child(
                text(unread.to_string())
                    .font(label_font(10., 700.))
                    .color(ui.accent),
            )
    });
    button(ui, row())
        .key("toggle-notifications")
        .role("button")
        .label(label)
        .help(tr!(ui, "notify.openDrawer"))
        .h(28.)
        .min_w(28.)
        .px(if unread > 0 { 6. } else { 5. })
        .gap(4.)
        .center()
        .radius(7.)
        .fill(if active {
            ui.selected_bg
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(|s: &mut AppState| {
            if s.notifications_open() {
                s.close_drawer();
            } else {
                s.open_notifications();
            }
        })
        .child(symbol(&BELL, 15., ink))
        .children(badge)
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
    let label = if inbox_count > 0 {
        format!("{toggle_label} · {inbox_count}")
    } else {
        toggle_label.to_owned()
    };
    let active = state.tools_open && !state.notifications_open();
    let ink = if active { ui.accent } else { ui.body };
    button(ui, row())
        .key("toggle-tools")
        .role("button")
        .label(label)
        .help(toggle_label)
        .h(28.)
        .px(8.)
        .gap(6.)
        .center_y()
        .radius(7.)
        .fill(if active {
            ui.selected_bg
        } else {
            rune::Color::TRANSPARENT
        })
        .on_press(|s: &mut AppState| s.toggle_tools())
        .child(symbol(&TOOLS, 15., ink))
        .child(
            text(tr!(ui, "tools.button"))
                .font(label_font(12., 550.))
                .color(ink),
        )
        .children(badge)
}

pub(super) fn link_preview(ui: &Ui, state: &AppState) -> Option<El> {
    let preview = state.link_preview()?;
    let has_net_footer = state
        .visible_ids()
        .iter()
        .any(|&vid| state.show_network_badge_for_pane(vid));
    let max_w = (state.main_width - 24.).clamp(96., 420.);
    let bottom =
        (ui.panel.height - TITLEBAR_HEIGHT - if has_net_footer { 64. } else { 34. }).max(8.);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_badges_have_clear_precedence_and_distinct_visuals() {
        assert!(SignalBadge::Blocked > SignalBadge::Error);
        assert!(SignalBadge::Error > SignalBadge::Network);
        assert!(SignalBadge::Network > SignalBadge::Done);
        assert!(SignalBadge::Done > SignalBadge::Working);

        let state = AppState::with_config(crate::config::AppConfig::default());
        let panel = PanelLayout {
            chrome: rune::ChromeInsets::default(),
            width: 1280.0,
            height: 800.0,
            short: false,
        };
        for dark in [true, false] {
            let ui = Ui::new(&state, dark, panel);
            let (blk_icon, blk_color, blk_label) = signal_visuals(&ui, SignalBadge::Blocked);
            let (err_icon, err_color, err_label) = signal_visuals(&ui, SignalBadge::Error);
            let (net_icon, net_color, net_label) = signal_visuals(&ui, SignalBadge::Network);
            let (done_icon, done_color, done_label) = signal_visuals(&ui, SignalBadge::Done);

            assert_eq!(blk_icon.name, CIRCLE_HELP.name);
            assert_eq!(err_icon.name, ALERT.name);
            assert_eq!(net_icon.name, UNPLUG.name);
            assert_eq!(done_icon.name, CHECK.name);

            assert_eq!(blk_color, ui.warning);
            assert_eq!(err_color, ui.danger);
            assert_eq!(net_color, ui.warning);
            assert_eq!(done_color, ui.online);
            assert_ne!(blk_color, err_color);

            assert_ne!(blk_label, err_label);
            assert_ne!(err_label, net_label);
            assert_ne!(net_label, done_label);
        }
    }

    #[cfg(unix)]
    #[test]
    fn signal_badge_for_separates_network_from_error_and_respects_precedence() {
        use crate::core::network_mode::NetworkShareMode;
        use crate::core::notify::{NotifyEvent, SessionActivity, SessionSignalSnapshot};
        use crate::network_state::{
            CachedTerminalNet, HelperDeployStatus, TerminalNetCapability, TerminalNetDriver,
            TerminalNetHealth, TerminalNetRequested, TerminalNetworkInfo,
        };

        let mut cfg = crate::config::AppConfig::default();
        let mut machine = crate::config::Machine::ssh("gpu-box", "gpu-box.invalid");
        machine.share_network = true;
        machine.network_share_mode = NetworkShareMode::Auto;
        let host = machine.id.clone();
        let page = crate::config::WorkPage::new("work", &machine);
        let page_id = page.id.clone();
        cfg.active_page_id = page_id.clone();
        cfg.upsert_machine(machine);
        cfg.pages.push(page);

        let mut state = AppState::with_config(cfg);
        let s1 = crate::terminal::TerminalSession::pending(
            1,
            page_id.clone(),
            "/tmp".into(),
            "ssh".into(),
            None,
        );
        let s2 = crate::terminal::TerminalSession::pending(
            2,
            page_id.clone(),
            "/tmp".into(),
            "ssh".into(),
            None,
        );
        state.sessions.push(s1);
        state.sessions.push(s2);
        let view = state.pages.entry(page_id.clone()).or_default();
        view.tabs = vec![1, 2];
        view.active = Some(1);

        // Background tab 2 has stale upstream network anomaly -> Network badge (not Error).
        state.net_ui.session_meta.insert(
            2,
            CachedTerminalNet {
                info: TerminalNetworkInfo {
                    requested: TerminalNetRequested::EnvOnly,
                    actual_driver: TerminalNetDriver::Env,
                    health: TerminalNetHealth::Working,
                    capability: TerminalNetCapability::DualStack,
                    reason: None,
                    upstream_port: Some(21000),
                    upstream_generation: 1,
                    cgroup_id: None,
                },
                helper_generation: 0,
            },
        );
        state.net_ui.helper.entry(host).or_default().status = HelperDeployStatus::Missing;
        assert_eq!(
            signal_badge_for(&state, [2].into_iter()),
            Some(SignalBadge::Network)
        );

        // Seed baseline then transition unfocused tab 2 to Error -> Error outranks Network.
        state.notify_core.step(
            NotifyEvent::FocusChanged {
                window_focused: true,
                focused_session: Some(1),
            },
            1.0,
        );
        state.notify_core.step(
            NotifyEvent::SessionObserved(SessionSignalSnapshot {
                session_id: 2,
                page_id: page_id.clone(),
                machine_name: "gpu-box".into(),
                tab_title: "ssh".into(),
                agent_name: None,
                activity: SessionActivity::Working,
                bell_count: 0,
            }),
            1.5,
        );
        state.notify_core.step(
            NotifyEvent::SessionObserved(SessionSignalSnapshot {
                session_id: 2,
                page_id,
                machine_name: "gpu-box".into(),
                tab_title: "ssh".into(),
                agent_name: None,
                activity: SessionActivity::Error,
                bell_count: 0,
            }),
            2.0,
        );
        assert_eq!(
            signal_badge_for(&state, [2].into_iter()),
            Some(SignalBadge::Error)
        );
    }
}
