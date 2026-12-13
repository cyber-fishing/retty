//! Files sent by agents go here. The list belongs to the desktop, independent
//! of the selected device. No receipt opens an application on its own.
use super::*;
mod preview;
use crate::inbox::{Entry, Filter, Phase as FilePhase};
use retty_daemon::TransferId;

pub(super) fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.2} GiB", bytes as f64 / 1_073_741_824.0),
    }
}

fn receive(ui: &Ui, id: TransferId, label: &'static str) -> El {
    text_button(ui, format!("receive-{id}"), label, true, move |s, _| {
        s.inbox.accept(id);
    })
}

fn actions(ui: &Ui, state: &AppState, entry: &Entry) -> El {
    let file = &entry.record.file;
    let id = file.id;
    let path = entry.record.path(&state.inbox.root);
    let copy = path.clone();
    let open = path.clone();
    let reveal = path.clone();
    let name = file.name.clone();
    let buttons = row()
        .key(format!("actions-{id}"))
        .gap(6.0)
        .center_y()
        .flex_wrap();
    if state.inbox.removing(id) {
        return buttons.child(
            text(tr!(ui, "file.removing"))
                .color(ui.muted)
                .font(type_::LABEL),
        );
    }
    match &entry.phase {
        FilePhase::Waiting => buttons.child(receive(ui, id, tr!(ui, "file.receive"))),
        FilePhase::Paused(_) => buttons.child(receive(ui, id, tr!(ui, "file.resume"))),
        FilePhase::Receiving(n) if *n > 0 && *n < file.bytes => buttons.child(text_button(
            ui,
            format!("pause-{id}"),
            tr!(ui, "file.pause"),
            false,
            move |s, _| {
                s.inbox.pause(id);
            },
        )),
        FilePhase::Failed(_) => buttons.child(receive(ui, id, tr!(ui, "file.retry"))),
        FilePhase::Offline => {
            let host = entry.record.host.clone();
            let buttons = if state.config.machine(&host).is_some_and(|m| m.remote_daemon) {
                buttons.child(sync_button(ui, state, host, format!("inbox-connect-{id}")))
            } else {
                buttons.child(
                    text(tr!(ui, "file.offline"))
                        .font(type_::LABEL)
                        .color(ui.muted),
                )
            };
            if entry.record.received_at.is_none() {
                buttons.child(
                    text_button(
                        ui,
                        format!("discard-{id}"),
                        if state.inbox.confirm_remove == Some(id) {
                            tr!(ui, "file.confirmDiscard")
                        } else {
                            tr!(ui, "file.discard")
                        },
                        false,
                        move |s, _| s.inbox.remove(id),
                    )
                    .help(tr!(ui, "file.discardHelp")),
                )
            } else {
                buttons
            }
        }
        FilePhase::Received => {
            let buttons = buttons
                .child(icon_button(
                    ui,
                    format!("copy-file-{id}"),
                    tr!(ui, "file.copyPath"),
                    "copy",
                    move |s, tx| {
                        tx.copy(copy.to_string_lossy().into_owned());
                        s.inbox.mark_read(id);
                        s.notice = Some(tr!("file.copiedPath").into());
                    },
                ))
                .child(
                    text_button(
                        ui,
                        format!("open-file-{id}"),
                        tr!(ui, "file.open"),
                        false,
                        move |s, tx| match tx.open_path(&open) {
                            Ok(()) => s.inbox.mark_read(id),
                            Err(e) => {
                                s.notice =
                                    Some(tr!("file.openError", error = format_args!("{e:?}")))
                            }
                        },
                    )
                    .px(10.0),
                )
                .child(
                    text_button(
                        ui,
                        format!("export-file-{id}"),
                        tr!(ui, "file.saveAs"),
                        false,
                        move |_, tx| {
                            let source = path.clone();
                            let options = rune::FileDialogOptions {
                                title: tr!("file.saveDialog").into(),
                                file_name: Some(name.clone()),
                                ..Default::default()
                            };
                            tx.save_file(
                                options,
                                move |s: &mut AppState, result, _| match result {
                                    Ok(Some(target)) => s.inbox.export(id, source, target),
                                    Ok(None) => {}
                                    Err(e) => {
                                        s.notice = Some(tr!(
                                            "file.dialogError",
                                            error = format_args!("{e:?}")
                                        ))
                                    }
                                },
                            );
                        },
                    )
                    .px(10.0),
                )
                .child(
                    text_button(
                        ui,
                        format!("show-file-{id}"),
                        tr!(ui, "file.reveal"),
                        false,
                        move |s, tx| match tx.reveal_path(&reveal) {
                            Ok(()) => s.inbox.mark_read(id),
                            Err(e) => {
                                s.notice =
                                    Some(tr!("file.revealError", error = format_args!("{e:?}")))
                            }
                        },
                    )
                    .px(10.0),
                );
            if state.inbox.preview.is_some() {
                return buttons;
            }
            buttons.child(
                text_button(
                    ui,
                    format!("remove-file-{id}"),
                    if state.inbox.confirm_remove == Some(id) {
                        tr!(ui, "file.confirmRemove")
                    } else {
                        tr!(ui, "form.delete")
                    },
                    false,
                    move |s, _| {
                        s.inbox.remove(id);
                    },
                )
                .px(10.0),
            )
        }
        _ => buttons,
    }
}

fn item(ui: &Ui, state: &AppState, entry: &Entry) -> El {
    let file = &entry.record.file;
    let (label, ink) = match &entry.phase {
        FilePhase::Received => (
            entry.record.age(),
            if entry.unread { ui.online } else { ui.muted },
        ),
        FilePhase::Waiting => (tr!(ui, "file.waiting").into(), ui.accent),
        FilePhase::Queued => (tr!(ui, "file.queued").into(), ui.muted),
        FilePhase::Offline => (tr!(ui, "file.reconnect").into(), ui.warning),
        FilePhase::Paused(n) => (
            tr!(ui, "file.paused", percent = 100 * n / file.bytes.max(1)),
            ui.muted,
        ),
        FilePhase::Receiving(n) if *n == file.bytes => {
            (tr!(ui, "file.verifying").into(), ui.accent)
        }
        FilePhase::Receiving(n) => {
            let mut progress = tr!(ui, "file.receiving", percent = 100 * n / file.bytes.max(1));
            if let Some(rate) = state.inbox.speed(&entry.record) {
                progress.push_str(&format!("   ·   {}/s", size(rate)));
            }
            (progress, ui.accent)
        }
        FilePhase::Failed(_) => (tr!(ui, "file.failed").into(), ui.warning),
    };
    let name = entry.record.machine.clone();
    let mut details = col()
        .key(format!("preview-file-{}", file.id))
        .min_w(0.0)
        .grow(1.0)
        .gap(4.0)
        .child(
            text(file.name.clone())
                .font(TextStyle::new(14.0, 500.0))
                .color(ui.foreground)
                .w_full()
                .truncate_fade()
                .help(if entry.phase == FilePhase::Received {
                    tr!(ui, "file.previewHint", name = file.name)
                } else {
                    file.name.clone()
                }),
        )
        .child(
            text(format!("{name}   ·   {}   ·   {label}", size(file.bytes)))
                .font(type_::LABEL)
                .color(ink)
                .w_full()
                .truncate_fade(),
        );
    let mut document = el()
        .key(format!("drag-file-{}", file.id))
        .size(35.0, 39.0)
        .radius(7.0)
        .center()
        .fill(ui.selected_bg)
        .child(symbol(
            &DOCUMENT,
            20.0,
            if entry.unread { ui.accent } else { ui.muted },
        ));
    if entry.phase == FilePhase::Received && !state.inbox.removing(file.id) {
        let id = file.id;
        let path = entry.record.path(&state.inbox.root);
        document = document
            .cursor(rune::Cursor::Grab)
            .help(tr!(ui, "file.drag"))
            .drag_out(move |_: &AppState| Some(rune::DragItem::new().file(&path)));
        details = details
            .role("button")
            .label(tr!(ui, "file.preview", name = file.name))
            .cursor(rune::Cursor::Pointer)
            .radius(5.0)
            .hover(ui.foreground.alpha(0.05))
            .on_press(move |s: &mut AppState| s.inbox.preview(id));
    }
    let mut header = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(document)
        .child(details);
    let mut card = col()
        .key(format!("file-{}", file.id))
        .w_full()
        .py(14.0)
        .gap(9.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], ui.border);
    if state.main_width >= 650.0 {
        header = header.child(actions(ui, state, entry));
        card = card.child(header);
    } else {
        card = card.child(header).child(actions(ui, state, entry));
    }
    if let FilePhase::Failed(error) = &entry.phase {
        card = card.child(
            text(error.clone())
                .font(type_::LABEL)
                .color(ui.warning)
                .w_full()
                .wrap_anywhere(),
        );
    }
    if let FilePhase::Receiving(n) | FilePhase::Paused(n) = entry.phase {
        let ratio = (n as f32 / file.bytes.max(1) as f32).clamp(0.0, 1.0);
        card = card.child(
            row()
                .h(3.0)
                .w_full()
                .fill(ui.selected_bg)
                .radius(1.5)
                .child(el().flex_basis(0.0).grow(ratio).h_full().fill(ink))
                .child(el().flex_basis(0.0).grow(1.0 - ratio)),
        );
    }
    card
}

fn sync_button(ui: &Ui, state: &AppState, host: String, key: String) -> El {
    if state.hosts.syncing(&host) {
        text(tr!(ui, "inbox.connecting"))
            .font(type_::LABEL)
            .color(ui.accent)
    } else {
        text_button(ui, key, tr!(ui, "inbox.connect"), false, move |s, _| {
            s.sync_inbox(&host)
        })
    }
}

fn servers(ui: &Ui, state: &AppState) -> El {
    let mut list = col().w_full().py(8.0).gap(10.0).child(
        text(tr!(ui, "inbox.serversHint"))
            .font(field_font())
            .color(ui.muted)
            .wrap_anywhere(),
    );
    let mut empty = true;
    for machine in state
        .config
        .machines
        .iter()
        .filter(|m| !m.is_local() && m.remote_daemon)
    {
        empty = false;
        let host = machine.id.clone();
        let connected = state.inbox.watching(&host);
        let mut server = row()
            .key(format!("inbox-host-{host}"))
            .w_full()
            .center_y()
            .gap(12.0)
            .py(12.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], ui.border)
            .child(dot(if connected { ui.online } else { ui.faint }))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(4.0)
                    .child(
                        text(machine.name.clone())
                            .color(ui.foreground)
                            .font(TextStyle::new(14.0, 500.0))
                            .truncate_fade(),
                    )
                    .child(
                        text(machine.target().display_name())
                            .color(ui.muted)
                            .font(type_::LABEL)
                            .truncate_fade(),
                    ),
            );
        if connected {
            server = server.child(
                text(tr!(ui, "inbox.connected"))
                    .color(ui.online)
                    .font(type_::LABEL),
            );
            if state.inbox_only(&host) {
                server = server.child(text_button(
                    ui,
                    format!("stop-inbox-{host}"),
                    tr!(ui, "inbox.disconnect"),
                    false,
                    move |s, _| {
                        if s.inbox_only(&host) {
                            s.disconnect_host(&host);
                        }
                    },
                ));
            }
        } else {
            server = server.child(sync_button(
                ui,
                state,
                host.clone(),
                format!("sync-inbox-{host}"),
            ));
        }
        list = list.child(server);
    }
    if empty {
        list = list.child(
            col()
                .w_full()
                .py(24.0)
                .center()
                .gap(14.0)
                .child(
                    text(tr!(ui, "inbox.noServers"))
                        .font(field_font())
                        .color(ui.foreground),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(text_button(
                            ui,
                            "inbox-add",
                            tr!(ui, "machine.add"),
                            false,
                            |s, _| s.open_machine_form(None),
                        ))
                        .child(text_button(
                            ui,
                            "inbox-import",
                            tr!(ui, "import.title"),
                            false,
                            |s, _| s.open_import(),
                        )),
                ),
        );
    }
    list
}

fn filter(ui: &Ui, state: &AppState, id: &'static str, label: String, choice: Filter) -> El {
    text_button(ui, id, label, state.inbox.filter == choice, move |s, _| {
        s.inbox.select(choice);
    })
    .px(11.0)
}

const INBOX_WIDTH: f32 = 780.0;

fn header(ui: &Ui, state: &AppState) -> El {
    let mut row = ui
        .panel
        .heading(INBOX_WIDTH)
        .gap(10.0)
        .child(
            text(tr!(ui, "inbox.title"))
                .font(TextStyle::new(21.0, 600.0))
                .color(ui.foreground),
        )
        .child(el().grow(1.0));
    if !state.inbox.entries.is_empty() && state.inbox.filter != Filter::Servers {
        row = row.child(
            text_input(&state.inbox.query, field_font())
                .key("inbox-find")
                .label(tr!(ui, "inbox.search"))
                .single_line()
                .w(215.0)
                .min_w(94.0)
                .shrink()
                .h(30.0)
                .px(10.0)
                .py(5.0)
                .radius(7.0)
                .fill(ui.field_bg)
                .border(1.0, ui.border)
                .hover_border(ui.faint)
                .color(ui.foreground)
                .placeholder(tr!(ui, "inbox.searchHint"), ui.faint)
                .help(tr!(ui, "inbox.searchEnter"))
                .on_submit(|s: &mut AppState, _: &mut Tx| {
                    let id = s
                        .inbox
                        .matching()
                        .find(|e| e.phase == FilePhase::Received)
                        .map(|e| e.record.file.id);
                    if let Some(id) = id {
                        s.inbox.preview(id);
                    }
                })
                .on_edit(|s: &mut AppState| {
                    s.inbox.confirm_remove = None;
                    s.inbox.limit = crate::inbox::PAGE_SIZE;
                    &mut s.inbox.query
                })
                .on_escape(|s: &mut AppState, tx: &mut Tx| {
                    if s.inbox.confirm_remove.take().is_some() {
                        tx.focus("inbox-find", false);
                    } else if s.inbox.query.text.is_empty() {
                        s.close_panel();
                    } else {
                        s.inbox.clear_search();
                        tx.focus("inbox-find", false);
                    }
                }),
        );
        if !state.inbox.query.text.is_empty() {
            row = row.child(icon_button(
                ui,
                "clear-inbox-find".into(),
                tr!(ui, "inbox.clearSearch"),
                "×",
                |s, tx| {
                    s.inbox.clear_search();
                    tx.focus("inbox-find", false);
                },
            ));
        }
    }
    row.child(icon_button(
        ui,
        "inbox-settings".into(),
        tr!(ui, "inbox.settings"),
        "⚙",
        |s, _| s.open_settings(),
    ))
    .child(icon_button(
        ui,
        "close-panel".into(),
        tr!(ui, "form.close"),
        "×",
        |s, _| s.close_panel(),
    ))
}

pub(super) fn view(ui: &Ui, state: &AppState) -> El {
    let inbox = &state.inbox;
    if let Some(view) = &inbox.preview
        && let Some(entry) = inbox
            .entries
            .iter()
            .find(|e| e.record.file.id == view.id && e.phase == FilePhase::Received)
    {
        return preview::view(ui, state, entry, &view.content);
    }
    let pending = inbox.pending();
    let count = inbox.entries.len();
    let unread = inbox.unread();
    let online = state
        .config
        .machines
        .iter()
        .filter(|m| !m.is_local() && m.remote_daemon && inbox.watching(&m.id))
        .count();
    let mut filters = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(filter(
            ui,
            state,
            "inbox-all",
            tr!(ui, "inbox.all", count = count),
            Filter::All,
        ))
        .child(filter(
            ui,
            state,
            "inbox-pending",
            tr!(ui, "inbox.pending", pending = pending),
            Filter::Pending,
        ))
        .child(filter(
            ui,
            state,
            "inbox-servers",
            if online == 0 {
                tr!(ui, "inbox.servers").into()
            } else {
                tr!(ui, "inbox.online", online = online)
            },
            Filter::Servers,
        ))
        .child(el().grow(1.0));
    if unread > 0 && inbox.filter == Filter::All && inbox.query.text.is_empty() {
        filters = filters.child(text_button(
            ui,
            "inbox-read",
            tr!(ui, "inbox.readAll"),
            false,
            |s, _| {
                s.inbox.mark_all_read();
            },
        ));
    }
    let mut list = col()
        .key(match inbox.filter {
            Filter::All => "inbox-list",
            Filter::Pending => "pending-list",
            Filter::Servers => "server-list",
        })
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default());
    let mut matching = inbox.matching().peekable();
    if inbox.filter == Filter::Servers {
        list = list.child(servers(ui, state));
    } else if matching.peek().is_none() {
        let (label, hint) = if inbox.loading() {
            (tr!(ui, "inbox.loading"), "")
        } else if !inbox.query.text.trim().is_empty() {
            (tr!(ui, "inbox.noMatches"), tr!(ui, "inbox.noMatchesHint"))
        } else if inbox.filter == Filter::Pending {
            (tr!(ui, "inbox.noPending"), tr!(ui, "inbox.noPendingHint"))
        } else {
            (tr!(ui, "inbox.empty"), tr!(ui, "inbox.emptyHint"))
        };
        list = list.child(
            col()
                .w_full()
                .gap(10.0)
                .center()
                .py(if ui.panel.short { 8.0 } else { 36.0 })
                .child(symbol(&INBOX, 32.0, ui.muted))
                .child(
                    text(label)
                        .font(TextStyle::new(15.0, 500.0))
                        .color(ui.foreground),
                )
                .child(
                    text(hint)
                        .font(field_font())
                        .color(ui.muted)
                        .wrap_anywhere(),
                ),
        );
    } else {
        // A large archive should not build thousands of rows on each
        // progress event. Search still covers the complete collection.
        for entry in matching.by_ref().take(inbox.limit) {
            list = list.child(item(ui, state, entry));
        }
        if matching.next().is_some() {
            list = list.child(col().w_full().py(14.0).center().child(text_button(
                ui,
                "inbox-more",
                tr!(ui, "list.more"),
                false,
                |s, _| s.inbox.limit += crate::inbox::PAGE_SIZE,
            )));
        }
    }
    let help = if state.config.auto_receive {
        tr!(ui, "inbox.autoHint")
    } else {
        tr!(ui, "inbox.manualHint")
    };
    let content = ui
        .panel
        .column(INBOX_WIDTH, 14.0)
        .child(header(ui, state))
        .child(
            col()
                .w_full()
                .gap(8.0)
                .px(14.0)
                .py(11.0)
                .fill(ui.sidebar_bg)
                .radius(8.0)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(10.0)
                        .child(symbol(&PROMPT, 16.0, ui.accent))
                        .child(
                            text("retty send ./report.pdf")
                                .font(field_font().mono())
                                .color(ui.foreground)
                                .truncate_fade()
                                .shrink(),
                        )
                        .child(icon_button(
                            ui,
                            "copy-send".into(),
                            tr!(ui, "inbox.command"),
                            "copy",
                            |s, tx| {
                                tx.copy("retty send ./report.pdf".to_owned());
                                s.notice = Some(tr!("inbox.copiedCommand").into());
                            },
                        ))
                        .child(el().grow(1.0))
                        .child(
                            text_button(
                                ui,
                                "copy-agent",
                                tr!(ui, "inbox.agent"),
                                false,
                                |s, tx| {
                                    tx.copy(tr!("inbox.agentInstruction").to_owned());
                                    s.notice = Some(tr!("inbox.copiedAgent").into());
                                },
                            )
                            .h(28.0)
                            .px(10.0),
                        ),
                )
                .child(
                    text(help)
                        .font(type_::LABEL)
                        .color(ui.muted)
                        .w_full()
                        .wrap_anywhere(),
                ),
        )
        .child(filters)
        .child(list);
    present(
        state,
        col()
            .key("inbox-panel")
            .grow(1.0)
            .w_full()
            .min_h(0.0)
            .center()
            .child(content),
        0.0,
        8.0,
    )
}
