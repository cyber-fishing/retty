use super::*;

/// One label per session across tabs, pane headers and the split picker. Show a
/// suffix only for repeated titles, independent of which panes are currently visible.
pub(super) fn titles(state: &AppState) -> std::collections::HashMap<usize, String> {
    let mut counts = std::collections::HashMap::new();
    let home = crate::config::home_dir();
    state
        .sessions
        .iter()
        .filter(|s| s.page_id == state.config.active_page_id)
        .map(|s| {
            let base = s.short_title(&home);
            let count = counts.entry(base).or_insert(0usize);
            *count += 1;
            let title = if *count == 1 {
                base.to_owned()
            } else {
                format!("{base} · {count}")
            };
            (s.id, title)
        })
        .collect()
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
        let (icon, color, label) = match status {
            State::Blocked => (&INFO, ui.warning, tr!(ui, "program.blocked")),
            State::Error => (&ALERT, ui.warning, tr!(ui, "program.error")),
            State::Done => (&CHECK, ui.online, tr!(ui, "program.done")),
            State::Working => (&ACTIVITY, ui.muted, tr!(ui, "program.working")),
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
            Some(format!(
                "{}   ·   {}",
                ui.titles.get(id)?,
                state.session(*id)?.display_cwd().display()
            ))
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
        } else if label.ends_with("top") {
            &ACTIVITY
        } else if label.ends_with(".py") {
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
        .pr(12.)
        .gap(4.)
        .center_y()
        .radius(9.)
        .hover_group()
        .hover(ui.foreground.alpha(0.05))
        .cursor(rune::Cursor::Pointer)
        .fill(if active {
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
        .on_drag(move |s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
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
                        s.activate_terminal(id)
                    }
                }
            }
        })
        .child(leading);
    if grouped {
        tab = tab.child(symbol(&SPLIT, 14., ui.accent).mr(2.))
    }
    tab = tab.child(
        text(label)
            .help(help)
            .shrink()
            .min_w(0.)
            .truncate_fade()
            .font(label_font(13., 600.))
            .color(if active { ui.foreground } else { ui.muted }),
    );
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
        tab = tab.child(indicator);
    } else if members.iter().any(|&member| state.tab_has_bell(member)) {
        tab = tab.child(dot(ui.online));
    } else if !session.alive()
        && !matches!(
            session.status(),
            crate::terminal::SessionStatus::Connecting(_)
        )
    {
        tab = tab.child(dot(ui.warning));
    }
    Some(tab)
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
                ),
        )
        .children(network)
        .child(el().grow(1.));
    if let Some(session) = state.focused_session() {
        #[cfg(unix)]
        if state.uploading.contains(&session.id) {
            bar = bar.child(
                symbol(&SEND, 14., ui.accent)
                    .key("paste-progress")
                    .help(tr!(ui, "paste.uploading")),
            );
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
