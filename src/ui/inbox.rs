//! Files sent by agents go here. The list belongs to the desktop, independent
//! of the selected device. No receipt opens an application on its own.
use super::*;
mod actions;
use crate::inbox::{Delivery, Dispatch, Entry, Filter, Phase as FilePhase};
use chrono::{DateTime, Local, NaiveDate};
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

fn transfer_actions(ui: &Ui, state: &AppState, entry: &Entry) -> El {
    let file = &entry.record.file;
    let id = file.id;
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
    let cancel_button = || {
        glyph_button(
            ui,
            format!("cancel-file-{id}"),
            tr!(ui, "file.cancel"),
            &TRASH,
            move |s, _| s.inbox.request_remove(id),
        )
        .focusable(true)
        .help(tr!(ui, "file.cancelHelp"))
    };
    match &entry.phase {
        FilePhase::Waiting => buttons
            .child(receive(ui, id, tr!(ui, "file.receive")))
            .child(cancel_button()),
        FilePhase::Paused(_) => buttons
            .child(receive(ui, id, tr!(ui, "file.resume")))
            .child(cancel_button()),
        FilePhase::Receiving(n) if *n > 0 && *n < file.bytes => buttons.child(text_button(
            ui,
            format!("pause-{id}"),
            tr!(ui, "file.pause"),
            false,
            move |s, _| {
                s.inbox.pause(id);
            },
        )),
        FilePhase::Failed(_) => buttons
            .child(receive(ui, id, tr!(ui, "file.retry")))
            .child(cancel_button()),
        FilePhase::Queued => buttons.child(cancel_button()),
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
                        tr!(ui, "file.discard"),
                        false,
                        move |s, _| s.inbox.request_remove(id),
                    )
                    .help(tr!(ui, "file.discardHelp")),
                )
            } else {
                buttons
            }
        }
        _ => buttons,
    }
}

fn file_glyph(ui: &Ui, name: &str) -> El {
    use crate::appearance::Accent;
    let suffix = name
        .rsplit_once('.')
        .map_or(String::new(), |(_, s)| s.to_lowercase());
    let (icon, ink) = match suffix.as_str() {
        "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp" | "tiff" | "avif" | "heic" => {
            (&PHOTO, ui.accent)
        }
        "xlsx" | "xls" | "csv" | "tsv" => (&SHEET, ui.online),
        "gz" | "zip" | "tar" | "zst" | "xz" | "rar" | "7z" => (&ARCHIVE, ui.warning),
        "py" | "sh" | "js" | "ts" | "toml" | "json" | "rs" | "go" | "cpp" | "c" | "html"
        | "css" => (&FILE_CODE, c(Accent::Teal.color(ui.dark))),
        _ => (&DOCUMENT, c(Accent::Blue.color(ui.dark))),
    };
    symbol(icon, 29., ink)
}

fn receipt_time(entry: &Entry) -> Option<DateTime<Local>> {
    let time = i64::try_from(entry.record.received_at?).ok()?;
    DateTime::from_timestamp_secs(time).map(|stamp| stamp.with_timezone(&Local))
}

fn item(ui: &Ui, state: &AppState, entry: &Entry) -> El {
    let file = &entry.record.file;
    let id = file.id;
    let ready = entry.phase == FilePhase::Received && !state.inbox.removing(id);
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
    let mut document = row()
        .key(format!("drag-file-{id}"))
        .size(34., 40.)
        .center()
        .child(file_glyph(ui, &file.name));
    let mut details = col()
        .key(format!("receipt-file-{id}"))
        .grow(1.)
        .min_w(0.)
        .gap(3.);
    let mut title = row().w_full().center_y().gap(7.).child(
        text(file.name.clone())
            .shrink()
            .min_w(0.)
            .truncate_fade()
            .font(label_font(13., 650.))
            .color(ui.foreground)
            .help(if ready {
                tr!(ui, "file.openReceipt", name = file.name)
            } else {
                file.name.clone()
            }),
    );
    if entry.unread {
        title = title.child(dot(ui.accent))
    }
    let meta = format!("{} · {}", entry.record.machine, size(file.bytes));
    details = details.child(title).child(
        text(meta.clone())
            .w_full()
            .truncate_fade()
            .help(meta)
            .font(label_font(11.5, 500.))
            .color(ui.muted),
    );
    if !ready {
        details = details.child(
            text(label.clone())
                .key(format!("transfer-state-{id}"))
                .w_full()
                .truncate_fade()
                .help(label.clone())
                .font(label_font(11.5, 600.))
                .color(ink),
        );
    }
    if ready {
        let path = entry.record.path(&state.inbox.root);
        document = document
            .cursor(rune::Cursor::Grab)
            .help(tr!(ui, "file.drag"))
            .drag_out(move |_: &AppState| Some(rune::DragItem::new().file(&path)));
        details = details
            .role("button")
            .label(tr!(ui, "file.openReceipt", name = file.name))
            .cursor(rune::Cursor::Pointer)
            .on_press(move |s: &mut AppState| s.inbox.request_path(id, rune::PathAction::Open));
    }
    let mut line = row()
        .key(format!("file-row-{id}"))
        .w_full()
        .h(if ready { 62. } else { 74. })
        .px(5.)
        .gap(11.)
        .center_y()
        .radius(8.)
        .hover_group()
        .hover(ui.foreground.alpha(0.05))
        .child(document)
        .child(details);
    if ready {
        // Keep the menu anchored to an identifiable row even when the pointer
        // moves into the popover and the usual hover group loses its hover.
        let selected = state.inbox.actions == Some(id) || state.inbox.confirm_remove == Some(id);
        if selected {
            line = line.fill(ui.foreground.alpha(0.05));
        }
        let stamp = receipt_time(entry).map_or(label, |t| t.format("%H:%M").to_string());
        line = line.child(
            row()
                .w(94.)
                .h(32.)
                .child(
                    row()
                        .absolute(0., 0.)
                        .w(94.)
                        .h(32.)
                        .pr(4.)
                        .center_y()
                        .group_opacity(if selected { 0. } else { 1. }, 0.)
                        .child(el().grow(1.))
                        .child(text(stamp).font(label_font(11., 500.)).color(ui.muted)),
                )
                .child(actions::hover(ui, entry, selected)),
        );
    } else {
        line = line.child(transfer_actions(ui, state, entry))
    }
    let mut card = col().key(format!("file-{id}")).w_full().gap(3.).child(line);
    if let FilePhase::Failed(error) = &entry.phase {
        card = card.help(error.clone());
    }
    if let FilePhase::Receiving(n) | FilePhase::Paused(n) = entry.phase {
        let ratio = (n as f32 / file.bytes.max(1) as f32).clamp(0.0, 1.0);
        card = card.child(
            row()
                .key(format!("file-progress-{id}"))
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
    let mut list = col().w_full().gap(3.);
    let active = &state.config.active_page().machine_id;
    let mut machines: Vec<_> = state
        .config
        .machines
        .iter()
        .filter(|m| m.is_local() || m.remote_daemon)
        .collect();
    machines.sort_by_key(|m| {
        (
            &m.id != active,
            !(m.is_local() || state.hosts.connected(&m.id)),
        )
    });
    for machine in machines {
        let id = machine.id.clone();
        let name = machine.display_name(ui.messages);
        let connected = machine.is_local() || state.hosts.connected(&id);
        let mut entry = row()
            .w_full()
            .h(48.)
            .px(5.)
            .gap(8.)
            .center_y()
            .key(format!("inbox-host-{id}"))
            .child(dot(if connected { ui.online } else { ui.faint }))
            .child(
                text(name.to_owned())
                    .min_w(0.)
                    .grow(1.)
                    .truncate_fade()
                    .font(label_font(13., 600.))
                    .color(ui.foreground),
            );
        if connected {
            if !machine.is_local() && state.inbox_only(&id) {
                let host = id.clone();
                entry = entry.child(glyph_button(
                    ui,
                    format!("stop-inbox-{id}"),
                    tr!(ui, "inbox.disconnect"),
                    &CLOSE,
                    move |s, _| {
                        if s.inbox_only(&host) {
                            s.disconnect_host(&host);
                        }
                    },
                ));
            }
            entry = entry.child(
                text_button(
                    ui,
                    format!("send-to-{id}"),
                    tr!(ui, "upload.select"),
                    false,
                    move |s, tx| s.pick_delivery(&id, tx),
                )
                .h(30.)
                .px(10.),
            );
        } else {
            entry = entry.child(sync_button(
                ui,
                state,
                id.clone(),
                format!("sync-inbox-{id}"),
            ));
        }
        list = list.child(entry);
    }
    list
}

fn sent_row(ui: &Ui, item: &Dispatch) -> El {
    let (label, ink) = match &item.status {
        Delivery::Sending => (tr!(ui, "upload.sending"), ui.accent),
        Delivery::Sent(_) => (tr!(ui, "upload.sent"), ui.muted),
        Delivery::Failed(_) => (tr!(ui, "upload.failedShort"), ui.warning),
    };
    let mut line = row()
        .key(format!("sent-{}", item.id))
        .w_full()
        .h(60.)
        .px(6.)
        .center_y()
        .gap(10.)
        .radius(8.)
        .hover(ui.foreground.alpha(0.05))
        .child(symbol(&SEND, 16., ink))
        .child(
            col()
                .min_w(0.)
                .grow(1.)
                .gap(3.)
                .child(
                    text(item.name.clone())
                        .truncate_fade()
                        .w_full()
                        .font(label_font(13., 650.))
                        .color(ui.foreground),
                )
                .child(
                    text(format!("{}  ·  {label}", item.machine))
                        .w_full()
                        .truncate_fade()
                        .font(label_font(11.5, 500.))
                        .color(ink),
                ),
        );
    let id = item.id;
    match &item.status {
        Delivery::Sent(path) => {
            let path = path.clone();
            line = line
                .child(glyph_button(
                    ui,
                    format!("copy-sent-{id}"),
                    tr!(ui, "upload.copyPath"),
                    &COPY,
                    move |s, tx| {
                        tx.copy(path.clone());
                        s.acknowledge(tr!("file.copiedPath"));
                    },
                ))
                .child(glyph_button(
                    ui,
                    format!("remove-sent-{id}"),
                    tr!(ui, "upload.removeRecord"),
                    &TRASH,
                    move |s, _| {
                        s.inbox.remove_sent(id);
                    },
                ));
        }
        Delivery::Failed(error) => {
            line = line
                .child(symbol(&ALERT, 15., ui.warning))
                .child(glyph_button(
                    ui,
                    format!("remove-sent-{id}"),
                    tr!(ui, "upload.removeRecord"),
                    &TRASH,
                    move |s, _| {
                        s.inbox.remove_sent(id);
                    },
                ))
                .help(error.clone())
        }
        Delivery::Sending => {}
    }
    line
}

fn search(ui: &Ui, state: &AppState) -> El {
    row()
        .key("inbox-search")
        .w_full()
        .h(34.)
        .gap(7.)
        .center_y()
        .pl(10.)
        .pr(3.)
        .fill(ui.field_bg)
        .radius(8.)
        .border(1., ui.accent.alpha(0.6))
        .child(symbol(&FIND, 15., ui.muted))
        .child(
            text_input(&state.inbox.query, field_font())
                .key("inbox-find")
                .label(tr!(ui, "inbox.search"))
                .single_line()
                .grow(1.)
                .min_w(0.)
                .h(30.)
                .py(5.)
                .color(ui.foreground)
                .caret_style(caret_style(ui))
                .placeholder(tr!(ui, "inbox.searchHint"), ui.faint)
                .help(tr!(ui, "inbox.searchEnter"))
                .on_submit(|s: &mut AppState, _: &mut Tx| {
                    let id = s
                        .inbox
                        .matching()
                        .find(|e| e.phase == FilePhase::Received)
                        .map(|e| e.record.file.id);
                    if let Some(id) = id {
                        s.inbox.request_path(id, rune::PathAction::Open)
                    }
                })
                .on_edit(|s: &mut AppState| {
                    s.inbox.clear_confirmations();
                    s.inbox.limit = crate::inbox::PAGE_SIZE;
                    &mut s.inbox.query
                })
                .on_escape(|s: &mut AppState, tx: &mut Tx| {
                    if s.inbox.query.text.is_empty() {
                        s.inbox.search_open = false;
                    } else {
                        s.inbox.clear_search();
                        tx.focus("inbox-find", false);
                    }
                }),
        )
        .child(
            glyph_button(
                ui,
                "clear-inbox-find",
                tr!(ui, "inbox.clearSearch"),
                &CLOSE,
                |s, tx| {
                    if s.inbox.query.text.is_empty() {
                        s.inbox.search_open = false;
                    } else {
                        s.inbox.clear_search();
                        tx.focus("inbox-find", false);
                    }
                },
            )
            .size(25., 25.),
        )
}

fn filters(ui: &Ui, state: &AppState) -> El {
    let inbox = &state.inbox;
    let mut group = row()
        .w_full()
        .h(36.)
        .center_y()
        .gap(2.)
        .px(3.)
        .fill(ui.field_bg)
        .radius(9.);
    for (id, label, choice) in [
        (
            "inbox-all",
            tr!(ui, "inbox.everything").to_owned(),
            Filter::All,
        ),
        ("inbox-sent", tr!(ui, "inbox.sent").to_owned(), Filter::Sent),
        (
            "inbox-unread",
            if inbox.unread() == 0 {
                tr!(ui, "inbox.unreadLabel").to_owned()
            } else {
                tr!(ui, "inbox.unread", count = inbox.unread())
            },
            Filter::Unread,
        ),
        (
            "inbox-pending",
            if inbox.pending() == 0 {
                tr!(ui, "inbox.queue").to_owned()
            } else {
                tr!(ui, "inbox.transfers", count = inbox.pending())
            },
            Filter::Pending,
        ),
    ] {
        let selected = inbox.filter == choice;
        let mut tab = button(ui, row())
            .key(id)
            .role("button")
            .label(label.clone())
            .checked(selected)
            .h(30.)
            .flex_basis(0.)
            .grow(1.)
            .min_w(0.)
            .center()
            .radius(7.)
            .fill(if selected && ui.reduce_motion {
                ui.raised
            } else {
                rune::Color::TRANSPARENT
            })
            .on_press(move |s: &mut AppState| s.inbox.select(choice));
        if selected && !ui.reduce_motion {
            tab = tab.child(
                el().key(format!("{id}-pill"))
                    .inert()
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .radius(7.)
                    .fill(ui.raised)
                    .matched("inbox-filter-pill")
                    .matched_in_place()
                    .matched_motion(Spring::snappy(0.22, 0.04)),
            );
        }
        group = group.child(
            tab.child(
                text(label)
                    .key(format!("{id}-label"))
                    .font(label_font(12., if selected { 650. } else { 500. }))
                    .color(if selected { ui.foreground } else { ui.muted })
                    .truncate_fade(),
            ),
        );
    }
    group
}

fn send_header(ui: &Ui) -> El {
    row()
        .key("send-heading")
        .h(30.)
        .w_full()
        .gap(7.)
        .center_y()
        .child(glyph_button(
            ui,
            "send-back",
            tr!(ui, "inbox.back"),
            &BACK,
            |s, _| s.back(),
        ))
        .child(
            text(tr!(ui, "inbox.send"))
                .font(label_font(14., 650.))
                .color(ui.foreground),
        )
}

fn send_help(ui: &Ui, state: &AppState) -> El {
    col()
        .w_full()
        .gap(13.)
        .child(
            row()
                .w_full()
                .h(44.)
                .center_y()
                .px(10.)
                .gap(8.)
                .radius(8.)
                .fill(ui.field_bg)
                .child(symbol(&PROMPT, 16., ui.accent))
                .child(
                    text("retty send ./report.pdf")
                        .font(field_font().mono())
                        .color(ui.foreground)
                        .truncate_fade()
                        .min_w(0.)
                        .grow(1.),
                )
                .child(glyph_button(
                    ui,
                    "copy-send",
                    tr!(ui, "inbox.command"),
                    &COPY,
                    |s, tx| {
                        tx.copy("retty send ./report.pdf".to_owned());
                        s.acknowledge(tr!("inbox.copiedCommand"));
                    },
                )),
        )
        .child(row().child(text_button(
            ui,
            "copy-agent",
            tr!(ui, "inbox.agent"),
            false,
            |s, tx| {
                tx.copy(tr!("inbox.agentInstruction").to_owned());
                s.acknowledge(tr!("inbox.copiedAgent"));
            },
        )))
        .child(el().w_full().h(1.).fill(ui.border))
        .child(servers(ui, state))
        .child(row().child(text_button(
            ui,
            "inbox-manage",
            tr!(ui, "inbox.manage"),
            false,
            |s, _| s.open_servers_settings(),
        )))
}

fn day_title(ui: &Ui, day: Option<NaiveDate>, today: NaiveDate) -> El {
    let name = match day {
        Some(t) if t == today => tr!(ui, "inbox.today").to_owned(),
        Some(t) if today.pred_opt() == Some(t) => tr!(ui, "inbox.yesterday").to_owned(),
        Some(t) => t.format("%Y-%m-%d").to_string(),
        None => tr!(ui, "inbox.servers").to_owned(),
    };
    row()
        .w_full()
        .h(32.)
        .pt(10.)
        .pl(4.)
        .child(text(name).font(label_font(11., 650.)).color(ui.muted))
}

fn list(ui: &Ui, state: &AppState) -> El {
    let inbox = &state.inbox;
    let mut list = col()
        .key(match inbox.filter {
            Filter::All => "inbox-list",
            Filter::Unread => "unread-list",
            Filter::Pending => "pending-list",
            Filter::Sent => "sent-list",
            Filter::Servers => "server-list",
        })
        .w_full()
        .grow(1.)
        .min_h(0.)
        .pb(9.)
        .gap(3.)
        .scroll(rune::ScrollSpec::default());
    let mut matches = inbox.matching().peekable();
    if inbox.filter == Filter::Servers {
        return list.child(send_help(ui, state));
    }
    let mut show_sent = false;
    if matches!(inbox.filter, Filter::Sent | Filter::Pending) {
        let mut outgoing = inbox.matching_sent();
        let mut last = None;
        let today = Local::now().date_naive();
        for item in outgoing.by_ref().take(inbox.limit) {
            show_sent = true;
            let day = DateTime::from_timestamp_secs(item.time as i64)
                .map(|stamp| stamp.with_timezone(&Local).date_naive());
            if day != last {
                list = list.child(day_title(ui, day, today));
                last = day;
            }
            list = list.child(sent_row(ui, item));
        }
        if outgoing.next().is_some() {
            list = list.child(text_button(
                ui,
                "sent-more",
                tr!(ui, "list.more"),
                false,
                |s, _| s.inbox.limit += crate::inbox::PAGE_SIZE,
            ));
        }
    }
    if !show_sent && matches.peek().is_none() {
        let (title, help) = if inbox.loading() {
            (tr!(ui, "inbox.loading"), "")
        } else if !inbox.query.text.trim().is_empty() {
            (tr!(ui, "inbox.noMatches"), tr!(ui, "inbox.noMatchesHint"))
        } else if inbox.filter == Filter::Pending {
            (tr!(ui, "inbox.noPending"), tr!(ui, "inbox.noPendingHint"))
        } else if inbox.filter == Filter::Sent {
            (tr!(ui, "inbox.noSent"), tr!(ui, "inbox.sendHint"))
        } else if inbox.filter == Filter::Unread {
            (tr!(ui, "inbox.noUnread"), tr!(ui, "inbox.noUnreadHint"))
        } else {
            (tr!(ui, "inbox.empty"), tr!(ui, "inbox.emptyHint"))
        };
        return list.child(
            col()
                .w_full()
                .gap(13.)
                .px(12.)
                .center()
                .pt(if ui.panel.short { 8. } else { 86. })
                .child(symbol(
                    if inbox.filter == Filter::Unread {
                        &CHECK_CIRCLE
                    } else {
                        &TRAY
                    },
                    36.,
                    ui.accent,
                ))
                .child(text(title).font(label_font(15., 650.)).color(ui.foreground))
                .child(
                    text(help)
                        .font(field_font())
                        .color(ui.muted)
                        .wrap_anywhere()
                        .w_full(),
                ),
        );
    }
    let today = Local::now().date_naive();
    let mut last = None;
    for entry in matches.by_ref().take(inbox.limit) {
        let day = receipt_time(entry).map(|t| t.date_naive());
        if day != last && day.is_some() {
            list = list.child(day_title(ui, day, today));
        }
        last = day;
        list = list.child(item(ui, state, entry));
    }
    if matches.next().is_some() {
        list = list.child(row().w_full().center().child(text_button(
            ui,
            "inbox-more",
            tr!(ui, "list.more"),
            false,
            |s, _| s.inbox.limit += crate::inbox::PAGE_SIZE,
        )));
    }
    list
}

pub(super) fn body(ui: &Ui, state: &AppState, overlays: &mut Vec<El>) -> El {
    let inbox = &state.inbox;
    if let Some(menu) = confirm::file(ui, state).or_else(|| actions::menu(ui, state)) {
        overlays.push(menu);
    }
    let sending = inbox.filter == Filter::Servers;
    let mut page = col()
        .key("inbox-body")
        .w_full()
        .min_h(0.)
        .grow(1.)
        .px(18.)
        .gap(if ui.panel.short { 8. } else { 12. });
    if sending {
        page = page.child(send_header(ui));
    } else {
        if inbox.search_open {
            page = page.child(search(ui, state))
        }
        page = page.child(filters(ui, state));
    }
    let mut body = col()
        .key("inbox-panel")
        .w_full()
        .min_h(0.)
        .grow(1.)
        .child(page.child(list(ui, state)));
    if !sending {
        if inbox.fetch_open {
            let mut fetch_bar = col()
                .key("inbox-fetch-bar")
                .w_full()
                .px(14.)
                .py(10.)
                .gap(7.)
                .fill(ui.field_bg)
                .border_sides([1., 0., 0., 0.], ui.foreground.alpha(0.08))
                .child(
                    row()
                        .w_full()
                        .gap(6.)
                        .center_y()
                        .child(
                            text_input(&inbox.fetch_path, field_font().mono())
                                .key("inbox-fetch-input")
                                .label(tr!(ui, "inbox.fetch"))
                                .placeholder(tr!(ui, "inbox.fetchHint"), ui.faint)
                                .single_line()
                                .min_w(0.)
                                .grow(1.)
                                .h(32.)
                                .px(9.)
                                .py(6.)
                                .radius(6.)
                                .fill(ui.raised)
                                .border(1., ui.border)
                                .color(ui.foreground)
                                .on_edit(|s: &mut AppState| &mut s.inbox.fetch_path)
                                .on_submit(|s: &mut AppState, _: &mut Tx| {
                                    s.submit_inbox_fetch();
                                })
                                .on_escape(|s: &mut AppState, _: &mut Tx| {
                                    s.inbox.fetch_open = false;
                                    s.inbox.fetch_error = None;
                                }),
                        )
                        .child(
                            text_button(
                                ui,
                                "inbox-fetch-submit",
                                tr!(ui, "inbox.fetchSubmit"),
                                true,
                                |s, _| {
                                    s.submit_inbox_fetch();
                                },
                            )
                            .h(32.)
                            .px(10.),
                        ),
                );
            if let Some(err) = &inbox.fetch_error {
                fetch_bar = fetch_bar.child(
                    text(err.clone())
                        .key("inbox-fetch-error")
                        .font(label_font(11.5, 500.))
                        .color(ui.warning)
                        .w_full()
                        .wrap_anywhere(),
                );
            }
            body = body.child(fetch_bar);
        }
        let mut footer = row()
            .h(if ui.panel.short { 48. } else { 58. })
            .w_full()
            .px(14.)
            .center_y()
            .gap(6.)
            .border_sides([1., 0., 0., 0.], ui.foreground.alpha(0.075))
            .fill(ui.raised)
            .child(
                button(ui, row())
                    .key("inbox-servers")
                    .role("button")
                    .label(tr!(ui, "inbox.send"))
                    .px(8.)
                    .h(34.)
                    .gap(7.)
                    .center_y()
                    .radius(7.)
                    .on_press(|s: &mut AppState| s.inbox.select(Filter::Servers))
                    .child(symbol(&SEND, 15., ui.muted))
                    .child(
                        text(tr!(ui, "inbox.send"))
                            .color(ui.body)
                            .font(label_font(12., 600.)),
                    ),
            )
            .child(
                glyph_button(
                    ui,
                    "inbox-fetch-toggle",
                    tr!(ui, "inbox.fetch"),
                    &IMPORT,
                    |s, tx| {
                        s.inbox.fetch_open = !s.inbox.fetch_open;
                        s.inbox.fetch_error = None;
                        if s.inbox.fetch_open {
                            tx.focus("inbox-fetch-input", false);
                        }
                    },
                )
                .size(30., 30.),
            )
            .child(el().grow(1.));
        type ClearAction = (&'static str, fn(&mut AppState));
        let clear_action: Option<ClearAction> = match inbox.filter {
            Filter::All | Filter::Unread if inbox.clearable_received() > 0 => {
                Some((tr!(ui, "inbox.clear"), |s| s.inbox.request_clear_received()))
            }
            Filter::Sent if inbox.clearable_sent() > 0 => {
                Some((tr!(ui, "inbox.clearSent"), |s| s.inbox.request_clear_sent()))
            }
            Filter::Pending if inbox.clearable_pending() > 0 => {
                Some((tr!(ui, "inbox.clear"), |s| s.inbox.request_clear_pending()))
            }
            _ => None,
        };
        if let Some((label, action)) = clear_action {
            footer = footer.child(
                button(ui, row())
                    .key("inbox-clear")
                    .role("button")
                    .label(label)
                    .focusable(true)
                    .preserve_focus_on_press(false)
                    .h(34.)
                    .px(9.)
                    .gap(6.)
                    .center_y()
                    .radius(8.)
                    .on_press(move |s: &mut AppState| action(s))
                    .child(symbol(&TRASH, 15., ui.muted))
                    .child(text(label).font(label_font(12., 600.)).color(ui.body)),
            );
        }
        if inbox.unread() > 0 && inbox.filter != Filter::Sent {
            footer = footer.child(
                button(ui, row())
                    .key("inbox-read")
                    .role("button")
                    .label(tr!(ui, "inbox.readAll"))
                    .h(34.)
                    .px(10.)
                    .gap(7.)
                    .center_y()
                    .radius(8.)
                    .fill(ui.accent.alpha(0.14))
                    .on_press(|s: &mut AppState| s.inbox.mark_all_read())
                    .child(symbol(&READ_ALL, 16., ui.accent))
                    .child(
                        text(tr!(ui, "inbox.readAll"))
                            .font(label_font(12., 650.))
                            .color(ui.accent),
                    ),
            );
        }
        body = body.child(footer);
    }
    body
}
