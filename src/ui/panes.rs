use super::*;

pub(super) fn search_bar(ui: &Ui, state: &AppState) -> Option<El> {
    let search = state.search.as_ref()?;
    let counter = match (search.current, search.matches.len()) {
        (_, 0) if search.indexed.is_some() => tr!(ui, "search.none").to_owned(),
        (Some(i), n) => format!("{}/{n}", i + 1),
        (None, n) if n > 0 => tr!(ui, "search.matches", n = n),
        _ => tr!(ui, "search.enter").to_owned(),
    };
    let main_width = (ui.panel.width
        - if state.sidebar_open {
            sidebar_width(ui.panel.width)
        } else {
            0.
        })
    .max(0.);
    let width = (main_width - 32.)
        .clamp(210., 400.)
        .min((main_width - 10.).max(1.));
    let bar = row()
        .key("search-bar")
        .absolute((main_width - width - 16.).max(5.), 10.)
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
                .caret_style(caret_style(ui))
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
    let focused = state.focused_id() == Some(id) && state.terminal_active();
    let cursor_style = session.screen().cursor_style();
    let steady_inline = session.steady_inline_cursor();
    let cursor_on = steady_inline || state.cursor_visible(cursor_style);
    let animate_cursor = !ui.reduce_motion && !steady_inline;
    let command_flash = state.command_flash_in_view(id);
    let active_preedit = if focused { state.preedit.as_str() } else { "" };
    let overlay = Overlay {
        cursor: focused && (animate_cursor || cursor_on),
        cursor_layer: animate_cursor,
        cursor_invert: cursor_on,
        cursor_style,
        preedit: active_preedit,
        preedit_cursor: state.preedit_cursor,
        selection: state.selection_in_view(id),
        command: if ui.reduce_motion {
            command_flash
        } else {
            None
        },
        search: state.search_query(id),
        wide_letter_spacing: state.wide_letter_spacing(),
        cell_width: state.cell_width,
    };
    let font = terminal_font(state);
    let effective_overlay = Overlay {
        cursor: overlay.cursor && session.alive() && session.scroll_offset() == 0,
        preedit: if session.alive() && session.scroll_offset() == 0 {
            overlay.preedit
        } else {
            ""
        },
        cursor_style: session.screen().cursor_style(),
        ..overlay
    };
    let rendered = {
        let mut caches = state.grid_caches.borrow_mut();
        let cache = caches.entry(id).or_default();
        crate::render::render_grid(
            session.screen(),
            &ui.terminal,
            font,
            effective_overlay,
            cache,
        )
    };
    let composing = rendered.preedit_caret.is_some();
    let (cursor_row, cursor_col) = rendered
        .preedit_caret
        .unwrap_or_else(|| crate::render::cursor_cell(session.screen()));
    let cols = session.screen().size().1.get();
    let cell = state.cell_width;
    let line_height = state.line_height();
    let session_grid = session.size();
    let scroll_offset = session.scroll_offset();
    let input_version = session.input_version();

    let animated_cursor = if animate_cursor {
        let mut tracks = state.cursor_tracks.borrow_mut();
        if let Some(cursor) = rendered.cursor {
            let target = cursor.rect(cell, line_height);
            let target_opacity = if cursor_on { 1.0 } else { 0.14 };
            let track = tracks
                .entry(slot)
                .or_insert_with(|| crate::app::CursorTrack {
                    rect: rune::Live::new(target),
                    opacity: rune::Live::new(target_opacity),
                    session_id: id,
                    grid: session_grid,
                    scroll: scroll_offset,
                    last_input_version: input_version,
                    last_rect: target,
                    last_opacity: target_opacity,
                    was_visible: false,
                });
            let same_context = track.was_visible
                && track.session_id == id
                && track.grid == session_grid
                && track.scroll == scroll_offset;
            let moved_position = track.last_rect[0] != target[0] || track.last_rect[1] != target[1];
            // Input can stay pending across unrelated SSH frames. Only animate
            // a single local edit (including a two-cell glyph), never a jump
            // across the line or a return from a status row.
            let should_glide = same_context
                && moved_position
                && track.last_input_version != input_version
                && target[1] == track.last_rect[1]
                && (target[0] - track.last_rect[0]).abs() <= cell * 2.0 + 0.01;
            if !same_context {
                track.rect.snap(target);
                track.opacity.snap(target_opacity);
            } else {
                if track.last_rect != target {
                    if should_glide {
                        track.rect.set(target);
                    } else {
                        track.rect.snap(target);
                    }
                }
                if (track.last_opacity - target_opacity).abs() > f32::EPSILON {
                    track.opacity.set(target_opacity);
                }
            }
            track.session_id = id;
            track.grid = session_grid;
            track.scroll = scroll_offset;
            if !same_context || moved_position {
                track.last_input_version = input_version;
            }
            track.last_rect = target;
            track.last_opacity = target_opacity;
            track.was_visible = true;
            Some((
                cursor.shape(),
                target,
                track.rect.clone(),
                track.opacity.clone(),
            ))
        } else {
            if let Some(track) = tracks.get_mut(&slot) {
                track.was_visible = false;
                track.last_input_version = input_version;
            }
            None
        }
    } else {
        if let Some(track) = state.cursor_tracks.borrow_mut().get_mut(&slot) {
            track.was_visible = false;
            track.last_input_version = input_version;
        }
        None
    };

    // Zero-height rows that take no space: two measure ASCII and CJK cell advances so wide
    // glyphs stay pinned to 2× cell_width, and the third anchors the IME candidate window.
    const CELL_PROBE_TEXT: &str = "MMMMMMMMMMMMMMMMMMMM";
    const WIDE_PROBE_TEXT: &str = "中中中中中中中中中中中中中中中中中中中中";
    debug_assert_eq!(CELL_PROBE_TEXT.len(), PROBE_CELLS);
    debug_assert_eq!(WIDE_PROBE_TEXT.chars().count(), PROBE_CELLS);
    let probe = row().key(format!("cell-probe-{slot}")).h(0.0).child(
        text(CELL_PROBE_TEXT)
            .font(font)
            .nowrap()
            .color(rune::Color::srgba(0))
            .on_layout(|s: &mut AppState, rect| {
                s.set_cell_width(rect[2] / PROBE_CELLS as f32);
            }),
    );
    let wide_probe = row().key(format!("wide-probe-{slot}")).h(0.0).child(
        text(WIDE_PROBE_TEXT)
            .font(font)
            .nowrap()
            .color(rune::Color::srgba(0))
            .on_layout(|s: &mut AppState, rect| {
                s.set_wide_width(rect[2] / PROBE_CELLS as f32);
            }),
    );
    let mut caret = el()
        .key(format!("ime-anchor-{slot}"))
        .motion(Spring::NONE)
        .size(cell.max(1.0), line_height)
        .ml(f32::from(cursor_col.min(cols - 1)) * cell)
        .mt(f32::from(cursor_row) * line_height);
    if state.ime_reset_pending {
        state.ime_reset_shown.set(true);
    } else if focused && session.alive() && session.scroll_offset() == 0 && state.search.is_none() {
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
        // The terminal caret and split heading carry focus, not AppKit's full-grid blue ring.
        .no_focus_ring()
        .cursor(rune::Cursor::Text)
        .on_pointer_move_local(move |s: &mut AppState, event, tx: &mut Tx| {
            if !s.ime_owns_pointer(id, tx) {
                s.pane_hover(slot, &event, tx.mods());
            }
        })
        .on_hover_change(move |s: &mut AppState, inside, _: &mut Tx| {
            if !inside {
                s.pane_hover_leave(slot);
            }
        })
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| {
            if !s.ime_owns_pointer(id, tx) {
                s.pane_drag(slot, drag, tx);
            }
        })
        .on_wheel(move |s: &mut AppState, event: WheelEvent, _: &mut Tx| s.pane_wheel(slot, &event))
        .on_layout(move |s: &mut AppState, rect| {
            s.pane_layout(slot, rect);
            s.prune_link_cache();
        })
        .on_key(move |s: &mut AppState, event: &KeyEvent, tx: &mut Tx| s.pane_key(event, tx))
        .on_secondary_press(move |s: &mut AppState, press, tx: &mut Tx| {
            if s.ime_owns_pointer(id, tx) {
                return;
            }
            s.focus_slot(slot);
            tx.focus(crate::app::pane_name(slot), false);
            s.open_command_menu(id, press.x, press.y);
        })
        .child(probe)
        .child(wide_probe)
        .child(row().h(0.0).child(caret));
    if !rendered.blank || session.alive() {
        let (_, cols) = session.screen().size();
        let mut output = col()
            .motion(Spring::NONE)
            .w_full()
            .min_h(0.0)
            .shrink()
            .clip_rounded(0.0);
        if let Some((shape, target, rect_live, op_live)) = animated_cursor {
            let is_block = shape == crate::render::CursorShape::Block;
            output = output.child(
                el().key(format!("terminal-cursor-{slot}"))
                    .motion(Spring::NONE)
                    .inert()
                    .absolute(target[0], target[1])
                    .size(target[2], target[3])
                    .radius(if is_block { 2.5 } else { 1.0 })
                    .fill(c(ui.terminal.cursor))
                    .box_shadow(rune::Shadow {
                        blur: if is_block { 8.0 } else { 6.0 },
                        color: c(ui.terminal.cursor).alpha(0.32),
                        ..Default::default()
                    })
                    .live_rect(rect_live.smooth(Spring::snappy(0.08, 0.0)))
                    .live_opacity(
                        op_live.smooth_with(rune::Curve::tween(0.18, rune::Easing::EASE_IN_OUT)),
                    )
                    .motion_blur(
                        rune::MotionBlur::auto()
                            .with_shutter_angle(120.0)
                            .with_max_radius(8.0)
                            .with_smooth_shutter(true),
                    ),
            );
        }
        let mut grid_el = rune::grid(cols.get(), cell, line_height, rendered.rows)
            .key(format!("terminal-output-{slot}"))
            .motion(Spring::NONE)
            .color(ui.foreground)
            .on_secondary_press(move |s: &mut AppState, press, tx: &mut Tx| {
                if s.ime_owns_pointer(id, tx) {
                    return;
                }
                s.focus_slot(slot);
                tx.focus(crate::app::pane_name(slot), false);
                s.open_command_menu(id, press.x, press.y);
            });
        if !composing && let Some(cursor) = rendered.cursor {
            grid_el = grid_el.grid_caret(cursor.col, cursor.row);
        }
        body = body.child(output.child(grid_el));
    }
    #[cfg(unix)]
    {
        body = session.display_pictures(body, cell, line_height, rendered.row_shift);
    }
    if composing {
        // Keep the insertion point separate from the animated shell cursor.
        let x = (f32::from(cursor_col) * cell).min(f32::from(cols) * cell - 1.5);
        body = body.child(
            el().key(format!("preedit-caret-{slot}"))
                .motion(Spring::NONE)
                .transition(Transition::none())
                .inert()
                .absolute(x.max(0.), f32::from(cursor_row) * line_height)
                .size(1.5, line_height)
                .fill(c(ui.terminal.preedit)),
        );
    }
    if !composing && let Some(hit) = state.link_hover.as_ref().filter(|h| h.id == id) {
        let active = state
            .pressed_link
            .as_ref()
            .is_some_and(|(pressed, _)| *pressed == id)
            || hit.flash_until.is_some();
        let underlined = hit.cols.clone().any(|col| {
            session
                .screen()
                .cell(hit.row, col)
                .is_some_and(|cell| cell.underline())
        });
        let underline = if underlined { 0. } else { 1. };
        let mut feedback = el()
            .key(format!("link-feedback-{slot}"))
            .motion(Spring::NONE)
            .transition(Transition::none())
            .absolute(
                f32::from(hit.cols.start) * cell,
                f32::from(hit.row) * line_height,
            )
            .size(f32::from(hit.cols.end - hit.cols.start) * cell, line_height)
            .radius(3.)
            .fill(ui.accent.alpha(if active { 0.27 } else { 0.10 }))
            .border_sides([0., 0., underline, 0.], ui.accent);
        if hit.flash_until.is_some() && !ui.reduce_motion {
            feedback = feedback
                .box_shadow(rune::Shadow {
                    blur: 10.,
                    color: ui.accent.alpha(0.35),
                    ..Default::default()
                })
                .sequence(rune::Sequence::new(LINK_FLASH));
        }
        body = body.cursor(rune::Cursor::Pointer).child(feedback);
    }
    if ui.reduce_motion
        && let Some(cursor) = rendered.cursor
        && cursor.shape() != crate::render::CursorShape::Block
    {
        let [x, y, width, height] = cursor.rect(cell, line_height);
        body = body.child(
            el().key(format!("terminal-cursor-{slot}"))
                .motion(Spring::NONE)
                .absolute(x, y)
                .size(width, height)
                .fill(c(ui.terminal.cursor)),
        );
    }
    if !ui.reduce_motion
        && rendered.row_shift == 0
        && let Some((start, end)) = command_flash
    {
        let rows = i32::from(session_grid.0);
        let top = start.0.clamp(0, rows.saturating_sub(1));
        let bottom = end.0.clamp(top, rows.saturating_sub(1));
        let span_rows = (bottom - top + 1) as f32;
        let flash_key = state
            .command_flash
            .map_or(0u64, |f| (f.until * 1000.0) as u64);
        body = body.child(
            el().key(format!("command-flash-{id}-{top}-{bottom}-{flash_key}"))
                .inert()
                .absolute(0., top as f32 * line_height)
                .h(span_rows * line_height)
                .w_full()
                .radius(3.)
                .fill(ui.accent.alpha(0.12))
                .border_sides([0., 0., 0., 2.5], ui.accent)
                .sequence(rune::Sequence::new(COMMAND_PULSE)),
        );
    }
    if !ui.reduce_motion
        && let Some(&(bells, _)) = state.bell_flash.get(&id)
    {
        body = body.child(
            el().key(format!("bell-pulse-{id}-{bells}"))
                .inert()
                .absolute(0., 0.)
                .w_full()
                .h_full()
                .box_shadow(rune::Shadow {
                    inset: true,
                    blur: 24.,
                    spread: 1.,
                    color: ui.accent.alpha(0.28),
                    ..Default::default()
                })
                .sequence(rune::Sequence::new(BELL_PULSE)),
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
    let (w, h) = state.pane_size(slot);
    if let Some(label) = AppState::status_label(session) {
        use crate::terminal::SessionStatus;
        let connecting = matches!(session.status(), SessionStatus::Connecting(_));
        let remote = session.hosted_remote && !matches!(session.status(), SessionStatus::Exited(_));
        let host = state.config.active_page().machine_id.clone();
        #[cfg(unix)]
        let needs_login = matches!(session.status(),SessionStatus::Lost(reason) if crate::deploy::needs_login(reason));
        #[cfg(not(unix))]
        let needs_login = false;
        let short = if remote && needs_login {
            tr!(ui, "host.login")
        } else if remote
            && matches!(
                session.status(),
                SessionStatus::Lost(_) | SessionStatus::Dormant
            )
        {
            tr!(ui, "session.disconnected")
        } else {
            &label
        };
        let mut status = row()
            .key(format!("session-status-{slot}"))
            .absolute(6., (h - 40.).max(0.))
            .h(34.)
            .max_w((w - 12.).max(80.))
            .px(7.)
            .gap(5.)
            .center_y()
            .radius(8.)
            .fill(ui.raised)
            .help(label.clone())
            .child(if connecting {
                spinner(ui, 14., ui.accent)
            } else {
                symbol(&INFO, 14., ui.warning)
            })
            .child(
                text(short.to_owned())
                    .font(label_font(12., 550.))
                    .color(ui.body)
                    .max_w(260.)
                    .min_w(0.)
                    .shrink()
                    .truncate_fade(),
            );
        if !connecting {
            let missing = matches!(session.status(), SessionStatus::Missing);
            let restart = if missing {
                tr!(ui, "terminal.rebuild")
            } else if remote {
                tr!(ui, "terminal.reconnect")
            } else {
                tr!(ui, "terminal.restart")
            };
            status = status.child(
                text_button(
                    ui,
                    format!("restart-{slot}"),
                    restart,
                    false,
                    move |s, _| {
                        if missing {
                            let _ = s.rebuild_missing_remote_terminal(id, true);
                        } else {
                            s.restart_terminal(id);
                        }
                    },
                )
                .px(6.)
                .h(25.),
            );
            if remote {
                let plain_btn = if needs_login {
                    text_button(
                        ui,
                        format!("plain-{slot}"),
                        tr!(ui, "terminal.interactiveLogin"),
                        true,
                        |s, _| s.plain_ssh(),
                    )
                    .px(8.)
                    .h(25.)
                } else {
                    glyph_button(
                        ui,
                        format!("plain-{slot}"),
                        tr!(ui, "terminal.ssh"),
                        &PROMPT,
                        |s, _| s.plain_ssh(),
                    )
                    .size(24., 24.)
                };
                status = status.child(plain_btn).child(
                    glyph_button(
                        ui,
                        format!("edit-host-{slot}"),
                        tr!(ui, "machine.settings"),
                        &EDIT,
                        move |s, _| s.open_machine_form(Some(&host)),
                    )
                    .size(24., 24.),
                );
            } else {
                status = status.child(
                    glyph_button(
                        ui,
                        format!("close-exited-{slot}"),
                        tr!(ui, "terminal.dismiss"),
                        &CLOSE,
                        move |s, _| s.close_terminal(id),
                    )
                    .size(24., 24.),
                );
            }
        }
        body = body.child(present(state, status, 0., 3.));
    } else if session.scroll_offset() > 0 && state.search.is_none() {
        let offset = session.scroll_offset();
        let hint = tr!(ui, "terminal.scroll", lines = offset);
        let width = 33. + 7. * offset.to_string().len() as f32;
        let mut pill = button(ui, row())
            .key(format!("scroll-bottom-{slot}"))
            .absolute((w - width - 7.).max(0.), 7.)
            .size(width, 24.)
            .gap(4.)
            .radius(7.)
            .fill(if ui.reduce_motion {
                ui.raised
            } else {
                ui.raised.alpha(0.88)
            })
            .border(1., ui.foreground.alpha(0.08))
            .center()
            .role("button")
            .label(hint.clone())
            .help(hint)
            .on_press(move |s: &mut AppState| {
                if let Some(session) = s.session_mut(id) {
                    session.scroll_to(0);
                }
                s.activate_terminal(id);
            })
            .child(symbol(&DOWN, 13., ui.accent))
            .child(
                text(offset.to_string())
                    .color(ui.muted)
                    .font(label_font(11., 550.)),
            );
        if !ui.reduce_motion {
            pill = pill.backdrop_blur(rune::BackdropBlur::new(10.0).saturate(1.25));
        }
        body = body.child(present(state, pill, 0., -8.));
    }
    if AppState::status_label(session).is_none()
        && session.alive()
        && let Some(resume) = state.pending_resumes.get(&id)
    {
        let summary = match resume.label.as_deref() {
            Some(name) => tr!(
                ui,
                "terminal.resumeLabel",
                name = name,
                cmd = resume.command.as_str()
            ),
            None => tr!(ui, "terminal.resumePrompt", cmd = resume.command.as_str()),
        };
        let bar = row()
            .key(format!("session-resume-{slot}"))
            .absolute(6., (h - 40.).max(0.))
            .h(34.)
            .max_w((w - 12.).max(120.))
            .px(7.)
            .gap(6.)
            .center_y()
            .radius(8.)
            .fill(ui.raised)
            .border(1., ui.foreground.alpha(0.1))
            .help(resume.command.clone())
            .child(symbol(&RESTORE_TAB, 14., ui.accent))
            .child(
                text(summary)
                    .font(label_font(12., 550.))
                    .color(ui.body)
                    .max_w(280.)
                    .min_w(0.)
                    .shrink()
                    .truncate_fade(),
            )
            .child(
                text_button(
                    ui,
                    format!("resume-session-{slot}"),
                    tr!(ui, "terminal.resumeAction"),
                    true,
                    move |s, _| {
                        let _ = s.run_pending_resume(id);
                    },
                )
                .px(8.)
                .h(24.),
            )
            .child(
                glyph_button(
                    ui,
                    format!("dismiss-resume-{slot}"),
                    tr!(ui, "terminal.resumeDismiss"),
                    &CLOSE,
                    move |s, _| s.dismiss_pending_resume(id),
                )
                .size(24., 24.),
            );
        body = body.child(present(state, bar, 0., 3.));
    } else if AppState::status_label(session).is_none()
        && session.alive()
        && let Some((msg, _)) = state.restored_notice.get(&id)
    {
        let pill = row()
            .key(format!("session-restored-{slot}"))
            .absolute(6., (h - 38.).max(0.))
            .h(30.)
            .max_w((w - 12.).max(120.))
            .px(8.)
            .gap(6.)
            .center_y()
            .radius(8.)
            .fill(ui.raised)
            .border(1., ui.online.alpha(0.32))
            .child(symbol(&CHECK, 13., ui.online))
            .child(
                text(msg.clone())
                    .font(label_font(11.5, 550.))
                    .color(ui.body)
                    .max_w(280.)
                    .min_w(0.)
                    .shrink()
                    .truncate_fade(),
            )
            .child(
                glyph_button(
                    ui,
                    format!("dismiss-restored-{slot}"),
                    tr!(ui, "freeze.dismissAction"),
                    &CLOSE,
                    move |s, _| s.dismiss_restored_notice(id),
                )
                .size(22., 22.),
            );
        body = body.child(present(state, pill, 0., 3.));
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
const COMMAND_PULSE: &[rune::Beat] = &[
    rune::Beat::new(0.).opacity(0.0),
    rune::Beat::new(0.09).opacity(1.0),
    rune::Beat::new(0.32).opacity(0.85),
    rune::Beat::new(0.66).opacity(0.0),
];
const BELL_PULSE: &[rune::Beat] = &[
    rune::Beat::new(0.).opacity(0.0),
    rune::Beat::new(0.07).opacity(1.0),
    rune::Beat::new(0.45).opacity(0.0),
];
const LINK_FLASH: &[rune::Beat] = &[
    rune::Beat::new(0.).opacity(1.0),
    rune::Beat::new(0.10).scale(1.03).opacity(1.0),
    rune::Beat::new(0.28).scale(1.0).opacity(0.85),
];
const FOCUS: &[rune::Beat] = &[
    rune::Beat::new(0.).scale(0.65).opacity(0.5),
    rune::Beat::new(0.11).scale(1.13),
    rune::Beat::new(0.21),
];

fn pane(ui: &Ui, state: &AppState, slot: usize, id: usize) -> El {
    let mut wrap = col()
        .key(format!("surface-{id}"))
        .min_h(0.)
        .min_w(0.)
        .flex_basis(0.)
        .grow(1.)
        .clip_rounded(0.)
        .motion(Spring::NONE)
        .fill(c(ui.terminal.background));
    #[cfg(unix)]
    {
        wrap = wrap
            .accepts_drag(move |s: &AppState, paths| s.accepts_file_drop(id, paths))
            .on_drop_hover(move |s: &mut AppState, over, _: &mut Tx| s.file_drop_hover(id, over))
            .on_drop_files(move |s: &mut AppState, files, _: &mut Tx| s.drop_files(id, files))
            .drop_feedback(|_: &AppState, _| rune::DropFeedback::copy());
    }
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
            .border_sides(
                [0., 0., 1., 0.],
                if focused { ui.accent } else { ui.hairline },
            )
            .on_press(move |s: &mut AppState| {
                s.focus_terminal_from_dock();
                s.activate_terminal(id);
            })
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
            let visible_len = state.visible_ids().len();
            let cols = group.layout.columns(visible_len).max(1) as f32;
            let approx_pane_w = state.main_width / cols;
            if !group.zoomed && visible_len > 1 && approx_pane_w >= 210. {
                header = header.child(
                    glyph_button(
                        ui,
                        format!("pane-unsplit-{id}"),
                        tr!(ui, "split.removePane"),
                        &OPEN,
                        move |s, _| s.remove_from_split(id),
                    )
                    .size(24., 24.),
                );
            }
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
            if !group.zoomed && visible_len > 1 {
                header = header.child(
                    glyph_button(
                        ui,
                        format!("pane-close-{id}"),
                        tr!(ui, "terminal.close"),
                        &CLOSE,
                        move |s, _| s.request_close(id),
                    )
                    .size(24., 24.),
                );
            }
        }
        if focused && !ui.reduce_motion {
            header = header
                .child(
                    el().key(format!("pane-focus-bar-{id}"))
                        .inert()
                        .absolute(0., 32.)
                        .h(2.)
                        .w_full()
                        .fill(ui.accent)
                        .matched("pane-focus-bar")
                        .matched_in_place()
                        .matched_motion(Spring::snappy(0.22, 0.04)),
                )
                .child(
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
    // A fixed gutter keeps the first cell and caret clear of the divider.
    // The VT grid consumes all remaining space, including on wide screens.
    #[cfg(unix)]
    if state.drop_hover_target() == Some(id) {
        let mut drop_ring = el()
            .key(format!("file-drop-{id}"))
            .motion(Spring::NONE)
            .transition(Transition::none())
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(ui.accent.alpha(0.06))
            .border(2., ui.accent)
            .border_dash(8., 5.);
        if !ui.reduce_motion {
            drop_ring = drop_ring.looping(rune::LoopSpec::dash_phase(0.75));
        }
        wrap = wrap.child(drop_ring);
    }
    wrap.child(
        col()
            .key(format!("pane-margin-{slot}"))
            .w_full()
            .min_h(0.)
            .grow(1.)
            .px(6.)
            .py(4.)
            .motion(Spring::NONE)
            .on_press(move |s: &mut AppState| {
                s.focus_terminal_from_dock();
                s.focus_slot(slot);
            })
            .child(grid(ui, state, slot, id))
            .children(super::net_badge::pane_network_footer(ui, state, slot, id)),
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

pub(super) fn workspace(ui: &Ui, state: &AppState) -> El {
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
        let cols = g.layout.columns(visible.len());
        let avail_w = (ui.panel.width
            - if state.sidebar_open {
                sidebar_width(ui.panel.width)
            } else {
                0.
            }
            - cols.saturating_sub(1) as f32)
            .max(0.);
        let col_min_w = if cols > 1 {
            crate::split::MIN_WIDTH.min((avail_w / cols as f32).floor().max(0.))
        } else {
            0.
        };
        let avail_h = (ui.panel.height - TITLEBAR_HEIGHT).max(0.);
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
                .min_w(col_min_w)
                .h_full()
                .flex_basis(0.)
                .grow(g.sizes.weight(Axis::Columns, i) as f32);
            let rows = range.len();
            let row_avail_h = (avail_h - rows.saturating_sub(1) as f32).max(0.);
            let min_height = if rows > 1 {
                crate::split::MIN_HEIGHT.min((row_avail_h / rows as f32).floor().max(0.))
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
                    pane(ui, state, slot, visible[slot])
                        .min_h(min_height)
                        .grow(g.sizes.weight(Axis::Rows(i), j) as f32),
                );
            }
            panes = panes.child(column);
        }
        panes
    } else if let Some(&id) = visible.first() {
        panes.child(pane(ui, state, 0, id))
    } else {
        panes.child(empty_page(ui))
    }
}
