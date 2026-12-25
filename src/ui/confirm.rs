//! Confirm a specific action without duplicating the controls of its parent.
use super::*;

struct Prompt {
    title: String,
    message: String,
    action: &'static str,
}

fn removal(ui: &Ui, state: &AppState) -> Option<Prompt> {
    let delete = tr!(ui, "form.delete");
    if let Some(request) = &state.closing {
        if !request.valid(state) {
            return None;
        }
        let id = request.id;
        let session = state.session(id)?;
        return Some(Prompt {
            title: tr!(
                ui,
                "terminal.endTitle",
                name = ui.titles.get(&id).unwrap_or(&session.shell_name)
            ),
            message: tr!(ui, "terminal.endHelp").into(),
            action: tr!(ui, "terminal.end"),
        });
    }
    let target = state.confirm_delete.as_ref()?;
    if !target.valid(state) {
        return None;
    }
    let count = state
        .sessions
        .iter()
        .filter(|s| {
            let match_status = match target {
                crate::manage::DeleteTarget::KillHost(_) => {
                    s.alive() || matches!(s.status(), crate::terminal::SessionStatus::Dormant)
                }
                _ => s.alive(),
            };
            match_status
                && match target {
                    crate::manage::DeleteTarget::Page(page_id) => s.page_id == *page_id,
                    crate::manage::DeleteTarget::Machine(machine_id)
                    | crate::manage::DeleteTarget::KillHost(machine_id) => state
                        .config
                        .page(&s.page_id)
                        .is_some_and(|p| p.machine_id == *machine_id),
                }
        })
        .count();
    match target {
        crate::manage::DeleteTarget::Page(id) => {
            let page = state.config.page(id)?;
            Some(Prompt {
                title: tr!(ui, "form.deletePage", name = page.display_name(ui.messages)),
                message: plural!(ui, "form.endPage", count),
                action: delete,
            })
        }
        crate::manage::DeleteTarget::Machine(id) => {
            let host = state.config.machine(id)?;
            Some(Prompt {
                title: tr!(
                    ui,
                    "form.deleteMachine",
                    name = host.display_name(ui.messages)
                ),
                message: plural!(ui, "form.endMachine", count),
                action: delete,
            })
        }
        crate::manage::DeleteTarget::KillHost(id) => {
            let host = state.config.machine(id)?;
            Some(Prompt {
                title: tr!(ui, "host.killTitle", name = host.display_name(ui.messages)),
                message: tr!(ui, "host.killPrompt", count = count),
                action: tr!(ui, "host.killConfirm"),
            })
        }
    }
}

fn cancel(s: &mut AppState) {
    if s.pending_paste.is_some() {
        s.finish_paste(false);
    } else if s.pending_file_send.is_some() {
        s.finish_file_send(false);
    } else if s.confirming_removal() {
        s.back();
    }
}

fn explicit_activation(event: &rune::KeyEvent) -> bool {
    event.mods == rune::Mods::NONE
        && (event.key == rune::Key::Enter
            || matches!(&event.key, rune::Key::Text(text) if text == " "))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfirmKind {
    Paste,
    FileSend,
    Removal,
}

fn card(ui: &Ui, kind: ConfirmKind, prompt: Prompt, preview: Option<El>, keep: bool) -> El {
    let (key, cancel_key, accept_key) = match kind {
        ConfirmKind::Paste => ("paste-prompt", "paste-cancel", "paste-confirm"),
        ConfirmKind::FileSend => ("file-send-prompt", "file-send-cancel", "file-send-confirm"),
        ConfirmKind::Removal => ("remove-prompt", "confirm-cancel", "confirm-remove"),
    };
    let accept = text_button(
        ui,
        accept_key,
        prompt.action,
        true,
        move |s, _| match kind {
            ConfirmKind::Paste => s.finish_paste(true),
            ConfirmKind::FileSend => s.finish_file_send(true),
            ConfirmKind::Removal => s.confirm_removal(),
        },
    );
    let accept = match kind {
        ConfirmKind::Paste => accept,
        ConfirmKind::FileSend => accept.on_key(|s: &mut AppState, event, _| {
            if explicit_activation(event) {
                s.finish_file_send(true);
                true
            } else {
                false
            }
        }),
        ConfirmKind::Removal => accept.fill(ui.danger).on_key(|s: &mut AppState, event, _| {
            if explicit_activation(event) {
                s.confirm_removal();
                true
            } else {
                false
            }
        }),
    };
    let buttons = row()
        .w_full()
        .center_y()
        .gap(8.)
        .pt(5.)
        .children(keep.then(|| {
            text_button(
                ui,
                "keep-terminal",
                tr!(ui, "terminal.keep"),
                false,
                |s, _| s.keep_terminal(),
            )
            .focusable(true)
            .on_key(|s: &mut AppState, event, _| {
                if explicit_activation(event) {
                    s.keep_terminal();
                    true
                } else {
                    false
                }
            })
        }))
        .child(el().grow(1.))
        .child(
            text_button(ui, cancel_key, tr!(ui, "form.cancel"), false, |s, _| {
                cancel(s)
            })
            .min_w(72.)
            .focusable(true)
            // Enter must never default to the destructive action. The app-level
            // confirmation guard still consumes that Enter without cancelling.
            .autofocus(),
        )
        .child(accept.min_w(72.).focusable(true));
    let heading = col()
        .w_full()
        .gap(6.)
        .child(
            text(prompt.title.clone())
                .font(label_font(16., 650.))
                .color(ui.foreground)
                .w_full()
                .wrap_anywhere(),
        )
        .child(
            text(prompt.message)
                .font(label_font(13., 450.))
                .color(ui.body)
                .w_full()
                .wrap_anywhere(),
        );
    let body = col()
        .key(key)
        .role("alertdialog")
        .label(prompt.title)
        .modal(true, cancel)
        .px(21.)
        .py(19.)
        .gap(15.)
        // Very long file and page names must not push the actions offscreen.
        .child(
            col()
                .max_h(120.)
                .w_full()
                .scroll(rune::ScrollSpec::default())
                .child(heading),
        )
        .children(preview)
        .child(buttons);
    floating(ui, body, 14.)
}

/// A file action stays anchored to its row, including at the bottom of the drawer.
#[cfg(unix)]
pub(super) fn file(ui: &Ui, state: &AppState) -> Option<El> {
    if let Some(clear) = &state.inbox.confirm_clear {
        let count = clear.len();
        let prompt = match clear {
            crate::inbox::ClearRequest::Received(_) => Prompt {
                title: plural!(ui, "inbox.confirmClearReceived", count),
                message: tr!(ui, "inbox.clearReceivedHelp").into(),
                action: tr!(ui, "inbox.clear"),
            },
            crate::inbox::ClearRequest::Sent(_) => Prompt {
                title: plural!(ui, "inbox.confirmClearSent", count),
                message: tr!(ui, "inbox.clearSentHelp").into(),
                action: tr!(ui, "inbox.clearSent"),
            },
            crate::inbox::ClearRequest::Pending(_) => Prompt {
                title: plural!(ui, "inbox.confirmClearPending", count),
                message: tr!(ui, "inbox.clearPendingHelp").into(),
                action: tr!(ui, "inbox.clear"),
            },
        };
        let body = card(ui, ConfirmKind::Removal, prompt, None, false)
            .w(326.)
            .anchored_fit("inbox-clear", rune::Side::Top, rune::Align::End, 5.);
        return Some(present(state, body, 0., 3.));
    }
    let id = state.inbox.confirm_remove?;
    let entry = state
        .inbox
        .entries
        .iter()
        .find(|e| e.record.file.id == id)?;
    let name = &entry.record.file.name;
    let (anchor, prompt) = match entry.phase {
        crate::inbox::Phase::Received => (
            format!("more-file-{id}"),
            Prompt {
                title: tr!(ui, "file.confirmRemove", name = name),
                message: tr!(ui, "file.removeHelp").into(),
                action: tr!(ui, "form.delete"),
            },
        ),
        crate::inbox::Phase::Offline => (
            format!("discard-{id}"),
            Prompt {
                title: tr!(ui, "file.confirmDiscard", name = name),
                message: tr!(ui, "file.discardHelp").into(),
                action: tr!(ui, "file.discard"),
            },
        ),
        _ => (
            format!("cancel-file-{id}"),
            Prompt {
                title: tr!(ui, "file.confirmCancel", name = name),
                message: tr!(ui, "file.cancelHelp").into(),
                action: tr!(ui, "file.cancel"),
            },
        ),
    };
    let body = card(ui, ConfirmKind::Removal, prompt, None, false)
        .w(326.)
        .anchored_fit(anchor, rune::Side::Bottom, rune::Align::End, 5.);
    Some(present(state, body, 0., -3.))
}

pub(super) fn view(ui: &Ui, state: &AppState) -> Option<El> {
    let body = if let Some(paste) = &state.pending_paste {
        let mut preview = col()
            .key("paste-preview")
            .w_full()
            .px(12.)
            .py(10.)
            .gap(2.)
            .radius(8.)
            .fill(ui.field_bg);
        for line in &paste.preview {
            preview = preview.child(
                text(line.clone())
                    .font(label_font(12., 450.).mono())
                    .w_full()
                    .h(18.)
                    .truncate_fade()
                    .color(ui.body),
            );
        }
        if paste.lines > paste.preview.len() {
            preview = preview.child(text("…").font(type_::MONO_CAPTION).color(ui.muted));
        }
        let prompt = Prompt {
            title: plural!(ui, "paste.title", paste.lines),
            message: tr!(ui, "paste.warning").into(),
            action: if cfg!(target_os = "macos") {
                tr!(ui, "paste.confirmMac")
            } else {
                tr!(ui, "paste.confirm")
            },
        };
        card(ui, ConfirmKind::Paste, prompt, Some(preview), false).w(440.)
    } else if let Some(send) = &state.pending_file_send {
        let mut preview = col()
            .key("file-send-preview")
            .w_full()
            .max_h(100.)
            .scroll(rune::ScrollSpec::default())
            .px(12.)
            .py(10.)
            .gap(4.)
            .radius(8.)
            .fill(ui.field_bg)
            .child(
                text(send.path.clone())
                    .font(label_font(12., 450.).mono())
                    .w_full()
                    .wrap_anywhere()
                    .color(ui.body),
            );
        if let Some(location) = &send.location {
            preview = preview.child(
                text(format!("{}{location}", send.file_name))
                    .font(type_::MONO_CAPTION)
                    .w_full()
                    .truncate_fade()
                    .color(ui.muted),
            );
        }
        let message = if send.remote {
            tr!(
                ui,
                "links.fileRemoteMessage",
                machine = send.machine_name,
                name = send.file_name
            )
        } else {
            tr!(ui, "links.fileLocalMessage", name = send.file_name)
        };
        let prompt = Prompt {
            title: tr!(ui, "links.fileTitle").into(),
            message,
            action: if cfg!(target_os = "macos") {
                tr!(ui, "links.fileConfirmMac")
            } else {
                tr!(ui, "links.fileConfirm")
            },
        };
        card(ui, ConfirmKind::FileSend, prompt, Some(preview), false).w(440.)
    } else {
        card(
            ui,
            ConfirmKind::Removal,
            removal(ui, state)?,
            None,
            state
                .closing
                .as_ref()
                .and_then(|request| state.session(request.id))
                .is_some_and(|s| s.daemon_id().is_some()),
        )
        .w(384.)
    };
    Some(
        col()
            .key("confirmation")
            .absolute(0., ui.panel.chrome.top)
            .size(ui.panel.width, ui.panel.height)
            .center()
            .fill(c(0x050615).alpha(if ui.dark { 0.44 } else { 0.23 }))
            .child(present(state, body, 0., 5.)),
    )
}
