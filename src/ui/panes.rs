use super::*;

pub(super) fn paste_prompt(ui: &Ui, state: &AppState, paste: &crate::app::PendingPaste) -> El {
    let confirm = if cfg!(target_os = "macos") {
        tr!(ui, "paste.confirmMac")
    } else {
        tr!(ui, "paste.confirm")
    };
    let body = col()
        .key("paste-prompt")
        .w_full()
        .px(14.0)
        .py(9.0)
        .gap(6.0)
        .fill(ui.selected_bg)
        .child(
            text(tr!(ui, "paste.warning", count = paste.lines))
                .color(ui.warning)
                .font(type_::LABEL)
                .w_full()
                .wrap_anywhere(),
        )
        .child(
            text(paste.preview.clone())
                .font(field_font().mono())
                .color(ui.muted)
                .w_full()
                .truncate_fade(),
        )
        .child(
            row()
                .gap(8.0)
                .child(text_button(
                    ui,
                    "paste-cancel",
                    tr!(ui, "paste.cancel"),
                    false,
                    |s, _| s.finish_paste(false),
                ))
                .child(text_button(ui, "paste-confirm", confirm, true, |s, _| {
                    s.finish_paste(true)
                })),
        );
    present(state, body, 0.0, -4.0)
}

pub(super) fn search_bar(ui: &Ui, state: &AppState) -> Option<El> {
    let search = state.search.as_ref()?;
    let counter = match (search.current, search.matches.len()) {
        (_, 0) if search.indexed.is_some() => tr!(ui, "search.none").to_owned(),
        (Some(i), n) => format!("{}/{n}", i + 1),
        (None, n) if n > 0 => tr!(ui, "search.matches", n = n),
        _ => tr!(ui, "search.enter").to_owned(),
    };
    Some(
        row()
            .key("search-bar")
            .h(38.0)
            .px(12.0)
            .center_y()
            .gap(8.0)
            .fill(ui.sidebar_bg)
            .border_sides([0.0, 0.0, 1.0, 0.0], ui.border)
            .child(
                text(tr!(ui, "search.title"))
                    .font(type_::LABEL)
                    .color(ui.muted),
            )
            .child(
                text_input(&search.edit, field_font())
                    .key(SEARCH_FIELD)
                    .label(tr!(ui, "search.label"))
                    .single_line()
                    .grow(1.0)
                    .min_w(0.0)
                    .max_w(340.0)
                    .h(26.0)
                    .px(8.0)
                    .py(3.0)
                    .radius(5.0)
                    .fill(ui.field_bg)
                    .border(1.0, ui.border)
                    .color(ui.foreground)
                    .placeholder(tr!(ui, "search.hint"), ui.faint)
                    .on_edit(|s: &mut AppState| -> &mut TextEdit {
                        match &mut s.search {
                            Some(search) => &mut search.edit,
                            None => &mut s.scratch,
                        }
                    })
                    .on_submit(|s: &mut AppState, _: &mut Tx| s.search_step(true))
                    .on_escape(|s: &mut AppState, _: &mut Tx| s.close_search()),
            )
            .child(text(counter).font(type_::MONO_CAPTION).color(ui.faint))
            .child(icon_button(
                ui,
                "search-older".into(),
                tr!(ui, "search.previous"),
                "↑",
                |s: &mut AppState, _: &mut Tx| s.search_step(true),
            ))
            .child(icon_button(
                ui,
                "search-newer".into(),
                tr!(ui, "search.next"),
                "↓",
                |s: &mut AppState, _: &mut Tx| s.search_step(false),
            ))
            .child(el().grow(1.0))
            .child(icon_button(
                ui,
                "search-close".into(),
                tr!(ui, "search.close"),
                "×",
                |s: &mut AppState, _: &mut Tx| s.close_search(),
            )),
    )
}

// ---- panes ---------------------------------------------------------------------------------

pub(super) fn pane(ui: &Ui, state: &AppState, slot: usize, id: usize, split: bool) -> El {
    let key = if slot == 0 {
        PRIMARY_PANE
    } else {
        SECONDARY_PANE
    };
    let Some(session) = state.session(id) else {
        return el().key(key).grow(1.0);
    };
    let focused = state.focused_id() == Some(id);
    let overlay = Overlay {
        cursor: focused,
        preedit: if focused { state.preedit.as_str() } else { "" },
        selection: state.selection_in_view(id),
        search: state.search_query(id),
    };
    let rendered = session.render(&ui.terminal, overlay);
    let (cursor_row, cursor_col) = session.screen().cursor_position();
    let cell = state.cell_width;
    let line_height = state.line_height();

    // Zero-height rows that take no space: one measures the font's cell advance, the other
    // anchors the input method's candidate window at the cursor.
    let probe = row().key(format!("cell-probe-{slot}")).h(0.0).child(
        text("M".repeat(PROBE_CELLS))
            .font(terminal_font(state))
            .color(rune::Color::srgba(0))
            .on_layout(|s: &mut AppState, rect| {
                s.set_cell_width(rect[2] / PROBE_CELLS as f32);
            }),
    );
    let mut caret = el()
        .key(format!("ime-anchor-{slot}"))
        .size(cell.max(1.0), line_height)
        .ml(f32::from(cursor_col) * cell)
        .mt(f32::from(cursor_row) * line_height);
    if focused && session.alive() && session.scroll_offset() == 0 && state.search.is_none() {
        caret = caret.ime_cursor().ime_purpose(ImePurpose::Terminal);
    }

    let mut body = col()
        .motion(Spring::NONE)
        .min_w(0.0)
        .min_h(0.0)
        .key(key)
        .flex_basis(0.0)
        .grow(if split {
            let percent = f32::from(state.active_view().split_percent.unwrap_or(50));
            if slot == 0 { percent } else { 100.0 - percent }
        } else {
            1.0
        })
        .h_full()
        .px(PANE_PAD_X)
        .py(PANE_PAD_Y)
        .fill(c(ui.terminal.background))
        .focusable(true)
        .cursor(rune::Cursor::Text)
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| s.pane_drag(slot, drag, tx))
        .on_wheel(move |s: &mut AppState, event: WheelEvent, _: &mut Tx| s.pane_wheel(slot, &event))
        .on_key(move |s: &mut AppState, event: &KeyEvent, _| s.pane_key(slot, event))
        .on_layout(move |s: &mut AppState, rect| s.pane_layout(slot, rect))
        .child(probe)
        .child(row().h(0.0).child(caret));
    let blank = rendered.text.trim().is_empty();
    if !blank || session.alive() {
        body = body.child(
            col().w_full().min_h(0.0).shrink().clip_rounded(0.0).child(
                text(rendered.text)
                    .key(format!("terminal-output-{slot}"))
                    .spans(rendered.spans)
                    .font(terminal_font(state))
                    .nowrap()
                    .color(ui.foreground),
            ),
        );
    }
    if split && focused {
        body = body.border_sides([2.0, 0.0, 0.0, 0.0], ui.accent);
    }
    if let Some(label) = AppState::status_label(session) {
        use crate::terminal::SessionStatus;
        if session.hosted_remote && !matches!(session.status(), SessionStatus::Exited(_)) {
            let busy = matches!(session.status(), SessionStatus::Connecting(_));
            let host = state.config.active_page().machine_id.clone();
            let mut buttons = row().gap(8.0).flex_wrap();
            if !busy {
                buttons = buttons
                    .child(text_button(
                        ui,
                        format!("restart-{slot}"),
                        tr!(ui, "terminal.reconnect"),
                        true,
                        move |s, _| s.restart_terminal(id),
                    ))
                    .child(text_button(
                        ui,
                        format!("plain-{slot}"),
                        tr!(ui, "terminal.ssh"),
                        false,
                        |s, _| s.plain_ssh(),
                    ))
                    .child(icon_button(
                        ui,
                        format!("edit-host-{slot}"),
                        tr!(ui, "machine.settings"),
                        "⚙",
                        move |s, _| s.open_machine_form(Some(&host)),
                    ));
            }
            let details = col()
                .key(format!("connection-{slot}"))
                .w_full()
                .max_w(460.0)
                .gap(11.0)
                .px(16.0)
                .py(16.0)
                .radius(10.0)
                .fill(ui.sidebar_bg)
                .child(
                    row()
                        .center_y()
                        .gap(9.0)
                        .child(dot(if busy { ui.accent } else { ui.warning }))
                        .child(
                            text(session.shell_name.clone())
                                .font(type_::TITLE)
                                .color(ui.foreground)
                                .truncate_fade()
                                .shrink(),
                        ),
                )
                .child(
                    text(label)
                        .font(field_font())
                        .color(ui.muted)
                        .w_full()
                        .wrap_anywhere(),
                )
                .child(buttons);
            let wrap = if blank {
                col().grow(1.0).center()
            } else {
                col()
            };
            return body.child(wrap.w_full().child(details));
        }
        body = body.child(el().grow(1.0)).child(
            row()
                .key(format!("exit-banner-{slot}"))
                .h(32.0)
                .px(10.0)
                .center_y()
                .gap(8.0)
                .radius(6.0)
                .fill(ui.selected_bg)
                .child(dot(ui.warning))
                .child(
                    text(label)
                        .font(type_::LABEL)
                        .color(ui.foreground)
                        .truncate_fade()
                        .shrink(),
                )
                .child(el().grow(1.0))
                .child(text_button(
                    ui,
                    format!("restart-{slot}"),
                    tr!(ui, "terminal.restart"),
                    false,
                    move |s: &mut AppState, _: &mut Tx| s.restart_terminal(id),
                ))
                .child(text_button(
                    ui,
                    format!("close-exited-{slot}"),
                    tr!(ui, "terminal.dismiss"),
                    false,
                    move |s: &mut AppState, _: &mut Tx| s.close_terminal(id),
                )),
        );
    } else if session.scroll_offset() > 0 {
        body = body.child(el().grow(1.0)).child(
            row()
                .key(format!("scroll-banner-{slot}"))
                .h(26.0)
                .px(10.0)
                .center_y()
                .radius(6.0)
                .fill(ui.selected_bg)
                .child(
                    text(tr!(ui, "terminal.scroll", lines = session.scroll_offset()))
                        .font(type_::LABEL)
                        .color(ui.muted),
                ),
        );
    }
    body
}

pub(super) fn empty_page(ui: &Ui) -> El {
    col()
        .key(PRIMARY_PANE)
        .grow(1.0)
        .center()
        .gap(12.0)
        .fill(c(ui.terminal.background))
        .focusable(true)
        .child(
            text(tr!(ui, "terminal.empty"))
                .font(type_::LABEL)
                .color(ui.muted),
        )
        .child(text_button(
            ui,
            "empty-new-terminal",
            tr!(ui, "terminal.add"),
            true,
            |s: &mut AppState, _: &mut Tx| s.add_terminal(),
        ))
}
