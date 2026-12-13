//! File-specific commands are only offered for a receipt the desktop finished writing.
use super::*;

fn reveal_label(ui: &Ui) -> &'static str {
    if cfg!(target_os = "macos") {
        tr!(ui, "file.revealMac")
    } else {
        tr!(ui, "file.reveal")
    }
}

pub(super) fn more(ui: &Ui, id: TransferId) -> El {
    glyph_button(
        ui,
        format!("more-file-{id}"),
        tr!(ui, "file.menu"),
        &MORE,
        move |s, _| {
            s.inbox.confirm_remove = None;
            s.inbox.actions = Some(id);
        },
    )
}

pub(super) fn hover(ui: &Ui, entry: &Entry, selected: bool) -> El {
    let id = entry.record.file.id;
    row()
        .h(32.)
        .w(62.)
        .gap(2.)
        .center()
        .group_opacity(if selected { 1. } else { 0. }, 1.)
        .child(glyph_button(
            ui,
            format!("show-file-{id}"),
            reveal_label(ui),
            &FOLDER_OPEN,
            move |s, _| s.inbox.request_path(id, rune::PathAction::Reveal),
        ))
        .child(more(ui, id))
}

pub(super) fn footer(ui: &Ui, entry: &Entry) -> El {
    let id = entry.record.file.id;
    row()
        .w_full()
        .h(if ui.panel.short { 48. } else { 60. })
        .px(15.)
        .gap(7.)
        .center_y()
        .fill(ui.raised)
        .border_sides([1., 0., 0., 0.], ui.foreground.alpha(0.08))
        .child(more(ui, id))
        .child(
            text_button(
                ui,
                format!("show-file-{id}"),
                reveal_label(ui),
                false,
                move |s, _| s.inbox.request_path(id, rune::PathAction::Reveal),
            )
            .px(6.),
        )
        .child(el().grow(1.))
        .child(
            text_button(
                ui,
                format!("open-with-{id}"),
                tr!(ui, "file.openWith"),
                false,
                move |s, tx| s.inbox.choose_application(id, tx),
            )
            .px(6.),
        )
        .child(text_button(
            ui,
            format!("open-file-{id}"),
            tr!(ui, "file.open"),
            true,
            move |s, _| s.inbox.request_path(id, rune::PathAction::Open),
        ))
}

fn item(
    ui: &Ui,
    key: String,
    label: &'static str,
    icon: &'static rune::Icon,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    button(ui, row())
        .key(key)
        .role("button")
        .label(label)
        .w_full()
        .h(33.)
        .px(10.)
        .center_y()
        .gap(10.)
        .radius(6.)
        .on_press(move |s: &mut AppState, tx: &mut Tx| {
            s.inbox.actions = None;
            s.inbox.confirm_remove = None;
            action(s, tx)
        })
        .child(symbol(icon, 15., ui.muted))
        .child(text(label).font(field_font()).color(ui.foreground))
}

pub(super) fn menu(ui: &Ui, state: &AppState) -> Option<El> {
    let id = state.inbox.actions?;
    let entry = state.inbox.entries.iter().find(|e| {
        e.record.file.id == id && e.phase == FilePhase::Received && !state.inbox.removing(id)
    })?;
    let path = entry.record.path(&state.inbox.root);
    let copy = path.clone();
    let name = entry.record.file.name.clone();
    let mut body = col()
        .key("file-menu")
        .w(211.)
        .px(5.)
        .py(5.)
        .gap(2.)
        .anchored_fit(
            format!("more-file-{id}"),
            rune::Side::Bottom,
            rune::Align::End,
            4.,
        )
        .modal(true, |s: &mut AppState| {
            s.inbox.actions = None;
            s.inbox.confirm_remove = None
        });
    if state.inbox.preview.is_none() {
        body = body
            .child(item(
                ui,
                format!("open-file-{id}"),
                tr!(ui, "file.open"),
                &OPEN,
                move |s, _| s.inbox.request_path(id, rune::PathAction::Open),
            ))
            .child(item(
                ui,
                format!("open-with-{id}"),
                tr!(ui, "file.openWith"),
                &DOCUMENT,
                move |s, tx| s.inbox.choose_application(id, tx),
            ))
            .child(item(
                ui,
                format!("reveal-file-{id}"),
                reveal_label(ui),
                &FOLDER_OPEN,
                move |s, _| s.inbox.request_path(id, rune::PathAction::Reveal),
            ))
            .child(el().h(1.).w_full().my(2.).fill(ui.border));
    }
    body = body
        .child(item(
            ui,
            format!("copy-file-{id}"),
            tr!(ui, "file.copyPath"),
            &COPY,
            move |s, tx| {
                tx.copy(copy.to_string_lossy().into_owned());
                s.inbox.mark_read(id);
                s.acknowledge(tr!("file.copiedPath"));
            },
        ))
        .child(item(
            ui,
            format!("export-file-{id}"),
            tr!(ui, "file.saveAs"),
            &IMPORT,
            move |_, tx| {
                let source = path.clone();
                let opts = rune::FileDialogOptions {
                    title: tr!("file.saveDialog").into(),
                    file_name: Some(name.clone()),
                    ..Default::default()
                };
                tx.save_file(opts, move |s: &mut AppState, result, _| match result {
                    Ok(Some(target)) => s.inbox.export(id, source, target),
                    Ok(None) => {}
                    Err(e) => {
                        s.notice = Some(tr!("file.dialogError", error = format_args!("{e:?}")))
                    }
                });
            },
        ));
    if state.inbox.preview.is_none() {
        let confirming = state.inbox.confirm_remove == Some(id);
        let label = if confirming {
            tr!(ui, "file.confirmRemove")
        } else {
            tr!(ui, "file.removeLocal")
        };
        body = body
            .child(el().h(1.).w_full().my(2.).fill(ui.border))
            .child(
                button(ui, row())
                    .key(format!("remove-file-{id}"))
                    .role("button")
                    .label(label)
                    .h(33.)
                    .w_full()
                    .px(10.)
                    .radius(6.)
                    .center_y()
                    .gap(10.)
                    .on_press(move |s: &mut AppState| {
                        s.inbox.remove(id);
                        if confirming {
                            s.inbox.actions = None;
                        }
                    })
                    .child(symbol(&CLOSE, 15., ui.warning))
                    .child(text(label).font(field_font()).color(ui.warning)),
            );
    }
    Some(present(state, floating(ui, body, 11.), 0., -3.))
}
