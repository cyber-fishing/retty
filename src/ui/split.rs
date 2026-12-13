use super::*;
use crate::split::{Choice, Draft, Layout};

fn name(ui: &Ui, state: &AppState, choice: Choice) -> (String, String) {
    if let Choice::Tab(id) = choice
        && let Some(session) = state.session(id)
    {
        return (
            ui.titles
                .get(&id)
                .cloned()
                .unwrap_or_else(|| tr!(ui, "terminal.number", id = id)),
            session.display_cwd().display().to_string(),
        );
    }
    (
        state
            .focused_session()
            .map_or_else(|| tr!(ui, "split.add").into(), |s| s.shell_name.clone()),
        tr!(ui, "split.added").into(),
    )
}

fn options(ui: &Ui, state: &AppState, draft: &Draft, short: bool) -> El {
    let hint = match draft.selected.len() {
        0 => tr!(ui, "split.minimum").to_owned(),
        1 => tr!(ui, "split.another").to_owned(),
        n => tr!(ui, "split.selected", count = n),
    };
    let mut list = col()
        .key("pick-list")
        .min_h(0.)
        .grow(1.)
        .w_full()
        .gap(4.)
        .scroll(rune::ScrollSpec::default());
    for &choice in &draft.options {
        let (title, cwd) = name(ui, state, choice);
        let key = choice.picker_key();
        let order = draft.selected.iter().position(|&v| v == choice);
        let mut number = row().size(18., 18.).radius(6.).center();
        number = if let Some(index) = order {
            number.fill(ui.accent).child(
                text((index + 1).to_string())
                    .font(label_font(11., 750.))
                    .color(ui.accent_text),
            )
        } else {
            number.border(1., ui.foreground.alpha(0.26))
        };
        list = list.child(
            button(ui, row())
                .key(key)
                .role("button")
                .label(title.clone())
                .w_full()
                .h(if short { 45. } else { 50. })
                .px(10.)
                .gap(10.)
                .center_y()
                .radius(9.)
                .fill(if order.is_some() {
                    ui.accent.alpha(0.135)
                } else {
                    rune::Color::TRANSPARENT
                })
                .on_press(move |s: &mut AppState| {
                    if let Some(d) = s.split_draft() {
                        d.toggle(choice)
                    }
                })
                .child(number)
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(1.)
                        .child(
                            text(title)
                                .font(label_font(13., 650.))
                                .color(ui.foreground)
                                .truncate_fade(),
                        )
                        .child(
                            text(cwd.clone())
                                .font(label_font(11., 500.))
                                .color(ui.muted)
                                .truncate_fade()
                                .help(cwd),
                        ),
                ),
        );
    }
    col()
        .w(if ui.panel.width < 650. { 178. } else { 226. })
        .h_full()
        .gap(7.)
        .child(text(hint).font(label_font(12., 600.)).color(ui.muted))
        .child(list)
        .child(
            button(ui, row())
                .key("add-pick")
                .role("button")
                .label(tr!(ui, "split.add"))
                .w_full()
                .h(32.)
                .radius(7.)
                .px(9.)
                .gap(7.)
                .center_y()
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    if let Some(d) = s.split_draft() {
                        let key = format!("pick-new-{}", d.options.len());
                        d.add();
                        tx.scroll_into_view(key);
                    }
                })
                .child(symbol(&PLUS, 15., ui.accent))
                .child(
                    text(tr!(ui, "split.add"))
                        .font(label_font(12.5, 650.))
                        .color(ui.accent),
                ),
        )
}

fn preview(ui: &Ui, state: &AppState, draft: &Draft, short: bool) -> El {
    let mut layouts = row()
        .key("split-layout")
        .w_full()
        .h(34.)
        .px(3.)
        .gap(2.)
        .center_y()
        .radius(9.)
        .fill(ui.field_bg);
    for (key, layout, label) in [
        ("grid", Layout::Grid, tr!(ui, "split.grid")),
        ("columns", Layout::Columns, tr!(ui, "split.columns")),
        ("rows", Layout::Rows, tr!(ui, "split.rows")),
    ] {
        let active = draft.layout == layout;
        let color = if active { ui.foreground } else { ui.muted };
        let mut item = button(ui, row())
            .key(format!("pick-{key}"))
            .role("button")
            .label(label)
            .min_w(0.)
            .flex_basis(0.)
            .grow(1.)
            .h(28.)
            .gap(6.)
            .center()
            .radius(7.)
            .fill(if active {
                ui.raised
            } else {
                rune::Color::TRANSPARENT
            })
            .on_press(move |s: &mut AppState| {
                if let Some(d) = s.split_draft() {
                    d.layout = layout
                }
            });
        if ui.panel.width >= 650.
            || std::ptr::eq(ui.messages, crate::i18n::Language::Chinese.messages())
        {
            item = item.child(
                symbol(
                    if layout == Layout::Grid {
                        &GRID
                    } else {
                        &SPLIT
                    },
                    14.,
                    color,
                )
                .rotate(if layout == Layout::Rows {
                    std::f32::consts::FRAC_PI_2
                } else {
                    0.
                }),
            );
        }
        layouts = layouts.child(
            item.child(
                text(label)
                    .font(label_font(12., 600.))
                    .color(color)
                    .truncate_fade(),
            ),
        );
    }
    let mut map = row()
        .key("split-map")
        .grow(1.)
        .min_h(0.)
        .w_full()
        .gap(5.)
        .px(8.)
        .py(8.)
        .center()
        .radius(11.)
        .fill(ui.field_bg);
    if draft.selected.is_empty() {
        map = map.child(symbol(&SPLIT, 26., ui.faint))
    }
    for (i, range) in draft.layout.ranges(draft.selected.len()).enumerate() {
        let mut column = col()
            .key(format!("map-col-{i}"))
            .min_w(0.)
            .flex_basis(0.)
            .grow(1.)
            .h_full()
            .gap(5.);
        for index in range {
            let choice = draft.selected[index];
            let (title, _) = name(ui, state, choice);
            let cell = col()
                .key(format!("map-{choice:?}"))
                .w_full()
                .min_h(0.)
                .grow(1.)
                .flex_basis(0.)
                .radius(6.)
                .clip_rounded(6.)
                .fill(ui.accent.alpha(0.115))
                .border(1., ui.accent.alpha(0.38))
                .center()
                .gap(2.)
                .px(4.)
                .child(
                    text((index + 1).to_string())
                        .font(label_font(11., 700.))
                        .color(ui.accent),
                )
                .child(
                    text(title)
                        .truncate_fade()
                        .font(label_font(12., 600.))
                        .color(ui.body),
                );
            column = column.child(present(state, cell, 0., 3.));
        }
        map = map.child(column);
    }
    let mut preview = col()
        .grow(1.)
        .min_w(0.)
        .h_full()
        .gap(12.)
        .child(layouts)
        .child(map);
    if !short || draft.error.is_some() {
        preview = preview.child(
            text(
                draft
                    .error
                    .clone()
                    .unwrap_or_else(|| tr!(ui, "split.order").to_owned()),
            )
            .font(label_font(12., 500.))
            .color(if draft.error.is_some() {
                ui.warning
            } else {
                ui.muted
            })
            .wrap_anywhere()
            .w_full(),
        );
    }
    preview
}

pub(super) fn view(ui: &Ui, state: &AppState, draft: &Draft) -> El {
    let title = if draft.editing.is_some() {
        tr!(ui, "split.edit")
    } else {
        tr!(ui, "split.create")
    };
    let apply = if draft.editing.is_some() {
        tr!(ui, "split.update")
    } else {
        tr!(ui, "split.create")
    };
    let short = ui.panel.height < 444.;
    let mut footer = row()
        .w_full()
        .pt(15.)
        .gap(10.)
        .center_y()
        .border_sides([1., 0., 0., 0.], ui.hairline);
    if let Some(id) = draft.editing {
        footer = footer.child(
            text_button(
                ui,
                "ungroup",
                tr!(ui, "split.ungroup"),
                false,
                move |s, _| s.dissolve(id),
            )
            .px(5.)
            .fill(rune::Color::TRANSPARENT),
        );
    }
    footer = footer
        .child(el().grow(1.))
        .child(text_button(
            ui,
            "form-cancel",
            tr!(ui, "form.cancel"),
            false,
            |s, _| s.close_panel(),
        ))
        .child(
            text_button(ui, "apply-split", apply, true, |s, _| s.apply_split())
                .opacity(if draft.selected.len() >= 2 { 1. } else { 0.4 }),
        );
    let body = col()
        .key("split-picker")
        .w_full()
        .h_full()
        .px(23.)
        .pt(16.)
        .pb(18.)
        .gap(if short { 9. } else { 18. })
        .child(panel_heading(ui, title, &SPLIT))
        .child(
            row()
                .grow(1.)
                .min_h(0.)
                .w_full()
                .gap(22.)
                .child(options(ui, state, draft, short))
                .child(preview(ui, state, draft, short)),
        )
        .child(footer);
    dialog(ui, state, body, 614., 390.)
}
