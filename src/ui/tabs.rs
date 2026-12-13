use super::*;

fn tab(state: &AppState, id: usize) -> Option<El> {
    let view = state.active_view();
    let session = state.session(id)?;
    let is_focused = state.focused_id() == Some(id);
    let visible = view.active == Some(id) || (view.secondary == Some(id) && state.split_visible());
    let on_right = view.secondary == Some(id);
    let label = session.title();
    let indicator = if !session.alive() {
        warning()
    } else if state.tab_has_bell(id) {
        online()
    } else if is_focused {
        accent()
    } else {
        faint()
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
            .hover(foreground().alpha(0.05))
            .cursor(rune::Cursor::Pointer)
            .pl(4.0)
            .pr(10.0)
            .center_y()
            .gap(5.0)
            .radius(6.0)
            .opacity(if dragging { 0.5 } else { 1.0 })
            .fill(if is_focused {
                selected_bg()
            } else if visible {
                sidebar_bg()
            } else {
                bg()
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
                format!("close-tab-{id}"),
                "关闭终端",
                "×",
                move |s: &mut AppState, _: &mut Tx| s.close_terminal(id),
            ))
            .child(
                text(label.clone())
                    .help(label)
                    .min_w(0.0)
                    .shrink()
                    .font(type_::LABEL)
                    .color(if visible { foreground() } else { muted() })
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
        .fill(bg())
        .border_sides([0.0, 0.0, 1.0, 0.0], border());
    if !sidebar_visible {
        bar = bar.child(icon_button(
            "expand-sidebar".into(),
            "展开侧栏",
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
        let mut inbox = button(row())
            .key("quick-inbox")
            .h(25.0)
            .px(5.0)
            .center()
            .gap(5.0)
            .radius(6.0)
            .role("button")
            .label("收件箱")
            .help("收件箱")
            .on_press(|s: &mut AppState, _: &mut Tx| s.open_inbox())
            .child(symbol(
                &INBOX,
                16.0,
                if count > 0 { accent() } else { muted() },
            ));
        if count > 0 {
            inbox = inbox.child(
                text(count.to_string())
                    .font(type_::MONO_CAPTION)
                    .color(accent()),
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
        if let Some(tab) = tab(state, *id) {
            strip = strip.child(present(state, tab, 0.0, -5.0));
        }
    }
    // With a single child Rune stretches the tab to the scroll viewport.
    // Keep tabs compact and let the empty trailing area absorb extra width.
    strip = strip.child(el().min_w(0.0).grow(1.0));
    let add = icon_button("add-terminal".into(), "新建终端", "+", |s, _| {
        s.add_terminal()
    });
    // Keep the new-tab action reachable when the strip scrolls horizontally.
    bar = bar.child(strip).child(add);
    if width - chrome.leading - chrome.trailing > 420.0 {
        bar = bar.child(icon_button("find".into(), "查找", "?", |s, tx| {
            s.open_search(tx)
        }));
    }
    bar.child(
        icon_button(
            "toggle-right".into(),
            if view.secondary.is_some() {
                "收起右侧终端"
            } else {
                "在右侧打开"
            },
            "◫",
            |s, _| s.toggle_right(),
        )
        .fill(if view.secondary.is_some() {
            selected_bg()
        } else {
            bg()
        }),
    )
    .child(
        icon_button("toggle-tools".into(), "连接与转发", "☷", |s, _| {
            s.tools_open = !s.tools_open;
            s.save();
        })
        .fill(if state.tools_open {
            selected_bg()
        } else {
            bg()
        }),
    )
}

pub(super) fn status_bar(state: &AppState) -> El {
    let page = state.config.active_page();
    let machine = state.config.machine(&page.machine_id).unwrap();
    let mut bar = row()
        .key("status-bar")
        .w_full()
        .h(28.0)
        .px(13.0)
        .center_y()
        .gap(9.0)
        .fill(bg())
        .border_sides([1.0, 0.0, 0.0, 0.0], border())
        .child(symbol(
            if machine.is_local() { &PROMPT } else { &LINK },
            14.0,
            accent(),
        ))
        .child(
            text(format!("{}  /  {}", machine.name, page.name))
                .font(type_::LABEL)
                .color(muted())
                .max_w((state.main_width * 0.42).max(80.0))
                .truncate_fade(),
        );
    if let Some(session) = state.focused_session() {
        let (rows, cols) = session.size();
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
            text(path)
                .min_w(0.0)
                .grow(1.0)
                .truncate_fade()
                .font(type_::MONO_CAPTION)
                .color(faint()),
        );
        if state.main_width > 470.0 {
            bar = bar.child(
                text(session.shell_name.clone())
                    .max_w(state.main_width * 0.28)
                    .truncate_fade()
                    .font(type_::MONO_CAPTION)
                    .color(muted()),
            );
        }
        bar = bar.child(
            text(format!("{cols} × {rows}"))
                .font(type_::MONO_CAPTION)
                .color(faint()),
        );
    }
    bar
}
