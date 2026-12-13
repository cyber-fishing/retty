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
    let width = (state.main_width - 32.).clamp(210., 400.);
    let bar = row()
        .key("search-bar")
        .absolute((state.main_width - width - 16.).max(5.), 10.)
        .size(width, 42.)
        .pl(12.)
        .pr(5.)
        .center_y()
        .gap(5.)
        .child(symbol(&FIND, 16., ui.muted))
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
        .child(glyph_button(
            ui,
            "search-older",
            tr!(ui, "search.previous"),
            &UP,
            |s: &mut AppState, _: &mut Tx| s.search_step(true),
        ))
        .child(glyph_button(
            ui,
            "search-newer",
            tr!(ui, "search.next"),
            &DOWN,
            |s: &mut AppState, _: &mut Tx| s.search_step(false),
        ))
        .child(glyph_button(
            ui,
            "search-close",
            tr!(ui, "search.close"),
            &CLOSE,
            |s, _| s.close_search(),
        ));
    Some(present(state, floating(ui, bar, 10.), 0., -4.))
}

// ---- panes ---------------------------------------------------------------------------------

fn grid(ui: &Ui, state: &AppState, slot: usize, id: usize) -> El {
    let key = crate::app::pane_name(slot);
    let Some(session) = state.session(id) else {
        return el().key(key).grow(1.0);
    };
    let focused = state.focused_id() == Some(id)
        && matches!(state.panel, Panel::None)
        && !state.tools_open
        && state.renaming.is_none();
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
        .motion(Spring::NONE)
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
        .grow(1.)
        .w_full()
        .fill(c(ui.terminal.background))
        .focusable(true)
        .cursor(rune::Cursor::Text)
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| s.pane_drag(slot, drag, tx))
        .on_wheel(move |s: &mut AppState, event: WheelEvent, _: &mut Tx| s.pane_wheel(slot, &event))
        .on_key(move |s: &mut AppState, event: &KeyEvent, _| s.pane_key(event))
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
    if !ui.reduce_motion
        && let Some(search) = state.search.as_ref().filter(|s| s.terminal == id)
        && let Some(index) = search.current
        && let Some(&line) = search.matches.get(index)
        && let Some(r) = line.checked_sub(session.top_line())
        && r < usize::from(session.size().0)
        && search.indexed.as_deref() == Some(&search.edit.text.to_lowercase())
    {
        let glow = el()
            .key(format!("find-location-{id}-{line}"))
            .absolute(0., r as f32 * line_height)
            .h(line_height)
            .w_full()
            .radius(2.)
            .fill(ui.accent.alpha(0.14));
        body = body.child(glow.sequence(rune::Sequence::new(LOCATE)));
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
                    .child(glyph_button(
                        ui,
                        format!("edit-host-{slot}"),
                        tr!(ui, "machine.settings"),
                        &SETTINGS,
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
    } else if session.scroll_offset() > 0 && state.search.is_none() {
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

// These short, finite sequences only paint non-interactive decorations. The terminal
// grid, hit targets, IME anchor and dividers never interpolate between positions.
const LOCATE: &[rune::Beat] = &[
    rune::Beat::new(0.).opacity(0.95),
    rune::Beat::new(0.26).opacity(0.),
];
const FOCUS: &[rune::Beat] = &[
    rune::Beat::new(0.).scale(0.65).opacity(0.5),
    rune::Beat::new(0.11).scale(1.13),
    rune::Beat::new(0.21),
];

fn pane(ui: &Ui, state: &AppState, slot: usize, id: usize, width: f32) -> El {
    let mut wrap = col()
        .key(format!("surface-{id}"))
        .min_h(0.)
        .min_w(0.)
        .flex_basis(0.)
        .grow(1.)
        .clip_rounded(0.)
        .motion(Spring::NONE)
        .fill(c(ui.terminal.background));
    let group = state.active_group();
    if let Some(group) = group {
        let focused = group.focus == id;
        let color = if focused { ui.accent } else { ui.muted };
        let mut header = row()
            .key(format!("pane-heading-{id}"))
            .h(34.)
            .w_full()
            .center_y()
            .gap(8.)
            .pl(16.)
            .pr(10.)
            .fill(ui.foreground.alpha(0.032))
            .border_sides([0., 0., 1., 0.], ui.hairline)
            .on_press(move |s: &mut AppState| s.activate_terminal(id))
            .on_double_press(move |s: &mut AppState| s.toggle_zoom(id));
        if focused {
            let indicator = dot(ui.accent).key(format!("pane-focus-{id}"));
            header = header.child(if ui.reduce_motion {
                indicator
            } else {
                indicator.sequence(rune::Sequence::new(FOCUS))
            });
        }
        if let Some(title) = ui.titles.get(&id) {
            header = header.child(
                text(title.clone())
                    .min_w(0.)
                    .grow(1.)
                    .truncate_fade()
                    .font(label_font(12., 600.))
                    .color(color),
            );
        }
        if state.visible_ids().len() == 1 {
            let index = group.members.iter().position(|&m| m == id).unwrap_or(0);
            let n = group.members.len();
            let prev = group.members[(index + n - 1) % n];
            let next = group.members[(index + 1) % n];
            header = header
                .child(
                    glyph_button(
                        ui,
                        "previous-pane",
                        tr!(ui, "split.previous"),
                        &LEFT,
                        move |s, _| s.activate_terminal(prev),
                    )
                    .size(24., 24.),
                )
                .child(
                    text(format!("{}/{n}", index + 1))
                        .font(label_font(11., 600.))
                        .color(ui.muted),
                )
                .child(
                    glyph_button(
                        ui,
                        "next-pane",
                        tr!(ui, "split.next"),
                        &RIGHT,
                        move |s, _| s.activate_terminal(next),
                    )
                    .size(24., 24.),
                );
        }
        if group.zoomed || state.visible_ids().len() > 1 {
            header = header.child(
                glyph_button(
                    ui,
                    format!("pane-zoom-{id}"),
                    if group.zoomed {
                        tr!(ui, "split.restore")
                    } else {
                        tr!(ui, "split.zoom")
                    },
                    if group.zoomed { &SHRINK } else { &EXPAND },
                    move |s, _| s.toggle_zoom(id),
                )
                .size(24., 24.),
            );
        }
        if focused && !ui.reduce_motion {
            header = header.child(
                el().key(format!("split-location-{id}-{}", group.members.len()))
                    .absolute(0., 0.)
                    .h_full()
                    .w_full()
                    .fill(ui.accent.alpha(0.10))
                    .sequence(rune::Sequence::new(LOCATE)),
            );
        }
        wrap = wrap.child(header);
    }
    let (x, y, bottom) = if group.is_some() {
        (17., 16., 12.)
    } else {
        (
            (width * 0.035).clamp(17., 40.),
            (width * 0.032).clamp(18., 36.),
            24.,
        )
    };
    wrap.child(
        col()
            .key(format!("pane-margin-{slot}"))
            .w_full()
            .min_h(0.)
            .grow(1.)
            .px(x)
            .pt(y)
            .pb(bottom)
            .motion(Spring::NONE)
            .on_press(move |s: &mut AppState| s.focus_slot(slot))
            .child(grid(ui, state, slot, id)),
    )
}

use crate::split::{Axis, Divider};

fn divider(ui: &Ui, divider: Divider) -> El {
    let vertical = divider.vertical();
    let area = if vertical {
        el().w(9.).mx(-4.).h_full()
    } else {
        el().h(9.).my(-4.).w_full()
    };
    let rule = if vertical {
        el().w(1.).h_full()
    } else {
        el().h(1.).w_full()
    };
    area.key(divider.key())
        .motion(Spring::NONE)
        .center()
        .hover(ui.accent.alpha(0.16))
        .press(ui.accent.alpha(0.22))
        .cursor(if vertical {
            rune::Cursor::ResizeColumn
        } else {
            rune::Cursor::ResizeRow
        })
        .preserve_focus_on_press(true)
        .help(tr!(ui, "split.resize"))
        .on_drag(move |s: &mut AppState, drag: &mut Drag, _: &mut Tx| s.resize_split(divider, drag))
        .child(rule.fill(ui.border))
}

pub(super) fn workspace(ui: &Ui, state: &AppState, width: f32) -> El {
    let mut panes = row()
        .key("panes")
        .motion(Spring::NONE)
        .flex_basis(0.)
        .min_h(0.)
        .grow(1.)
        .w_full()
        .on_layout(|s: &mut AppState, r| {
            let before = s.focused_slot();
            s.main_width = r[2];
            s.main_height = r[3];
            if s.focused_slot() != before {
                s.focus_requested = true;
            }
        });
    let visible = state.visible_ids();
    if let Some(g) = state.active_group().filter(|_| visible.len() > 1) {
        for (i, range) in g.layout.ranges(visible.len()).enumerate() {
            if i > 0 {
                panes = panes.child(divider(
                    ui,
                    Divider {
                        axis: Axis::Columns,
                        index: i - 1,
                    },
                ))
            }
            let mut column = col()
                .key(format!("column-{i}"))
                .motion(Spring::NONE)
                .min_w(if g.layout.columns(visible.len()) > 1 {
                    crate::split::MIN_WIDTH
                } else {
                    0.
                })
                .h_full()
                .flex_basis(0.)
                .grow(g.sizes.weight(Axis::Columns, i) as f32);
            let min_height = if range.len() > 1 {
                crate::split::MIN_HEIGHT
            } else {
                0.
            };
            for (j, slot) in range.enumerate() {
                if j > 0 {
                    column = column.child(divider(
                        ui,
                        Divider {
                            axis: Axis::Rows(i),
                            index: j - 1,
                        },
                    ))
                }
                column = column.child(
                    pane(ui, state, slot, visible[slot], width)
                        .min_h(min_height)
                        .grow(g.sizes.weight(Axis::Rows(i), j) as f32),
                );
            }
            panes = panes.child(column);
        }
        panes
    } else if let Some(&id) = visible.first() {
        panes.child(pane(ui, state, 0, id, width))
    } else {
        panes.child(empty_page(ui))
    }
}
