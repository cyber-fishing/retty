use super::*;

fn tab(ui: &Ui, state: &AppState, id: usize) -> Option<El> {
    let view = state.active_view();
    let session = state.session(id)?;
    let is_focused = state.focused_id() == Some(id);
    let visible = view.active == Some(id) || (view.secondary == Some(id) && state.split_visible());
    let on_right = view.secondary == Some(id);
    let label = session.title();
    let indicator = if !session.alive() {
        ui.warning
    } else if state.tab_has_bell(id) {
        ui.online
    } else if is_focused {
        ui.accent
    } else {
        ui.faint
    };
    let dragging = state
        .tab_drag
        .as_ref()
        .is_some_and(|drag| drag.terminal == id);
    Some(
        row()
            .key(format!("terminal-tab-{id}"))
            .role("tab")
            .label(label.clone())
            .h(32.0)
            .max_w(196.0)
            .hover(ui.foreground.alpha(0.05))
            .cursor(rune::Cursor::Pointer)
            .pl(4.0)
            .pr(10.0)
            .center_y()
            .gap(5.0)
            .radius(6.0)
            .opacity(if dragging { 0.5 } else { 1.0 })
            .fill(if is_focused {
                ui.selected_bg
            } else if visible {
                ui.sidebar_bg
            } else {
                ui.bg
            })
            .on_press(move |s: &mut AppState, _: &mut Tx| s.activate_terminal(id))
            .on_drag(move |s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
                let [window_x, _] = drag.window_point();
                match drag.phase {
                    Phase::Down => {
                        s.tab_drag = Some(TabDrag {
                            terminal: id,
                            window_x,
                            dy: 0.0,
                        })
                    }
                    Phase::Move => {
                        if let Some(tab) = s.tab_drag.as_mut() {
                            tab.window_x = window_x;
                            tab.dy = drag.dy;
                        }
                    }
                    Phase::Up => {
                        let dropped = s.tab_drag.take();
                        if !drag.cancelled()
                            && let Some(tab) = dropped
                            && tab.dy > TAB_DROP_DISTANCE
                        {
                            s.drop_tab(id, window_x);
                        } else if drag.dx.abs() < 4.0 && drag.dy.abs() < 4.0 {
                            s.activate_terminal(id);
                        }
                    }
                }
            })
            .child(icon_button(
                ui,
                format!("close-tab-{id}"),
                tr!(ui, "terminal.close"),
                "×",
                move |s: &mut AppState, _: &mut Tx| s.close_terminal(id),
            ))
            .child(
                text(label.clone())
                    .help(label)
                    .min_w(0.0)
                    .shrink()
                    .font(type_::LABEL)
                    .color(if visible { ui.foreground } else { ui.muted })
                    .truncate_fade(),
            )
            .child(if on_right {
                symbol(&SPLIT, 13.0, indicator)
            } else {
                dot(indicator)
            }),
    )
}

pub(super) fn tab_bar(
    ui: &Ui,
    state: &AppState,
    sidebar_visible: bool,
    chrome: rune::ChromeInsets,
    width: f32,
) -> El {
    let view = state.active_view();
    let mut bar = row()
        .key("terminal-tabs")
        .w_full()
        .h(TITLEBAR_HEIGHT)
        .window_drag()
        .preserve_focus_on_press(true)
        .pl(10.0 + chrome.leading)
        .pr(10.0 + chrome.trailing)
        .center_y()
        .gap(5.0)
        .fill(ui.bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], ui.border);
    if !sidebar_visible {
        bar = bar.child(icon_button(
            ui,
            "expand-sidebar".into(),
            tr!(ui, "sidebar.expand"),
            "☰",
            |s, _| {
                s.sidebar_open = true;
                if s.window_width < 900.0 {
                    s.tools_open = false;
                }
                s.save();
            },
        ));
    }
    #[cfg(unix)]
    if !sidebar_visible {
        let count = state.inbox.unread() + state.inbox.pending();
        let mut inbox = button(ui, row())
            .key("quick-inbox")
            .h(25.0)
            .px(5.0)
            .center()
            .gap(5.0)
            .radius(6.0)
            .role("button")
            .label(tr!(ui, "inbox.title"))
            .help(tr!(ui, "inbox.title"))
            .on_press(|s: &mut AppState, _: &mut Tx| s.open_inbox())
            .child(symbol(
                &INBOX,
                16.0,
                if count > 0 { ui.accent } else { ui.muted },
            ));
        if count > 0 {
            inbox = inbox.child(
                text(count.to_string())
                    .font(type_::MONO_CAPTION)
                    .color(ui.accent),
            );
        }
        bar = bar.child(inbox);
    }
    let mut strip = row()
        .key("tab-strip")
        .scroll_x()
        .min_w(0.0)
        .grow(1.0)
        .h(38.0)
        .gap(4.0)
        .center_y();
    for id in &view.tabs {
        if let Some(tab) = tab(ui, state, *id) {
            strip = strip.child(present(state, tab, 0.0, -5.0));
        }
    }
    // With a single child Rune stretches the tab to the scroll viewport.
    // Keep tabs compact and let the empty trailing area absorb extra width.
    strip = strip.child(el().min_w(0.0).grow(1.0));
    let add = icon_button(
        ui,
        "add-terminal".into(),
        tr!(ui, "terminal.add"),
        "+",
        |s, _| s.add_terminal(),
    );
    // Keep the new-tab action reachable when the strip scrolls horizontally.
    bar = bar.child(strip).child(add);
    if width - chrome.leading - chrome.trailing > 420.0 {
        bar = bar.child(icon_button(
            ui,
            "find".into(),
            tr!(ui, "search.title"),
            "?",
            |s, tx| s.open_search(tx),
        ));
    }
    bar.child(
        icon_button(
            ui,
            "toggle-right".into(),
            if view.secondary.is_some() {
                tr!(ui, "terminal.hideRight")
            } else {
                tr!(ui, "terminal.openRight")
            },
            "◫",
            |s, _| s.toggle_right(),
        )
        .fill(if view.secondary.is_some() {
            ui.selected_bg
        } else {
            ui.bg
        }),
    )
    .child(
        icon_button(
            ui,
            "toggle-tools".into(),
            tr!(ui, "tools.toggle"),
            "☷",
            |s, _| {
                s.tools_open = !s.tools_open;
                s.save();
            },
        )
        .fill(if state.tools_open {
            ui.selected_bg
        } else {
            ui.bg
        }),
    )
}

pub(super) fn status_bar(ui: &Ui, state: &AppState) -> El {
    let page = state.config.active_page();
    let machine = state.config.machine(&page.machine_id).unwrap();
    let breadcrumb = format!(
        "{}  /  {}",
        machine.display_name(ui.messages),
        page.display_name(ui.messages),
    );
    let compact = state.main_width < 360.0;
    let mut context = text(breadcrumb.clone())
        .key("status-context")
        .help(breadcrumb)
        .font(type_::LABEL)
        .color(ui.muted)
        .min_w(0.0)
        .truncate_fade();
    context = if compact {
        context.grow(1.0)
    } else {
        context.max_w(state.main_width * 0.44)
    };
    let mut bar = row()
        .key("status-bar")
        .w_full()
        .h(28.0)
        .px(13.0)
        .center_y()
        .gap(9.0)
        .fill(ui.bg)
        .border_sides([1.0, 0.0, 0.0, 0.0], ui.border)
        .child(symbol(
            if machine.is_local() { &PROMPT } else { &LINK },
            14.0,
            ui.accent,
        ))
        .child(context);
    if let Some(session) = state.focused_session() {
        let (rows, cols) = session.size();
        if !compact {
            let cwd = session.display_cwd();
            let path = if !session.is_remote()
                && let Ok(rest) = cwd.strip_prefix(crate::config::home_dir())
            {
                if rest.as_os_str().is_empty() {
                    "~".into()
                } else {
                    format!("~/{}", rest.display())
                }
            } else {
                cwd.display().to_string()
            };
            bar = bar.child(
                text(path.clone())
                    .key("status-path")
                    .help(path)
                    .min_w(0.0)
                    .grow(1.0)
                    .truncate_fade()
                    .font(type_::MONO_CAPTION)
                    .color(ui.faint),
            );
        }
        if state.main_width > 470.0 {
            bar = bar.child(
                text(session.shell_name.clone())
                    .max_w(state.main_width * 0.28)
                    .truncate_fade()
                    .font(type_::MONO_CAPTION)
                    .color(ui.muted),
            );
        }
        if state.main_width >= 260.0 {
            bar = bar.child(
                text(format!("{cols} × {rows}"))
                    .key("status-size")
                    .font(type_::MONO_CAPTION)
                    .color(ui.faint),
            );
        }
    }
    bar
}
