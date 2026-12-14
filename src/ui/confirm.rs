//! Confirm a specific action without duplicating the controls of its parent.
use super::*;

struct Prompt {
    title: String,
    message: &'static str,
    action: &'static str,
}

fn removal(ui: &Ui, state: &AppState) -> Option<Prompt> {
    let delete = tr!(ui, "form.delete");
    match &state.panel {
        Panel::Page(form) if state.confirm_delete => {
            let page = state.config.page(&form.page_id)?;
            Some(Prompt {
                title: tr!(ui, "form.deletePage", name = page.display_name(ui.messages)),
                message: tr!(ui, "form.deleteHelp"),
                action: delete,
            })
        }
        Panel::Machine(form) if state.confirm_delete => {
            let host = state.config.machine(form.id.as_deref()?)?;
            Some(Prompt {
                title: tr!(
                    ui,
                    "form.deleteMachine",
                    name = host.display_name(ui.messages)
                ),
                message: tr!(ui, "form.deleteMachineHelp"),
                action: delete,
            })
        }
        _ => None,
    }
}

fn cancel(s: &mut AppState) {
    if s.pending_paste.is_some() {
        s.finish_paste(false);
    } else if s.confirming_removal() {
        s.back();
    }
}

fn card(ui: &Ui, prompt: Prompt, preview: Option<El>) -> El {
    let pasting = preview.is_some();
    let (key, cancel_key, accept_key) = if pasting {
        ("paste-prompt", "paste-cancel", "paste-confirm")
    } else {
        ("remove-prompt", "confirm-cancel", "confirm-remove")
    };
    let accept = text_button(ui, accept_key, prompt.action, true, move |s, _| {
        if pasting {
            s.finish_paste(true);
        } else {
            s.confirm_removal();
        }
    });
    let accept = if pasting {
        accept
    } else {
        accept.fill(ui.danger)
    };
    let buttons = row()
        .w_full()
        .center_y()
        .gap(8.)
        .pt(5.)
        .child(el().grow(1.))
        .child(
            text_button(ui, cancel_key, tr!(ui, "form.cancel"), false, |s, _| {
                cancel(s)
            })
            .min_w(72.)
            .focusable(true),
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
    let id = state.inbox.confirm_remove?;
    let entry = state
        .inbox
        .entries
        .iter()
        .find(|e| e.record.file.id == id)?;
    let name = &entry.record.file.name;
    let (anchor, prompt) = if entry.phase == crate::inbox::Phase::Received {
        (
            format!("more-file-{id}"),
            Prompt {
                title: tr!(ui, "file.confirmRemove", name = name),
                message: tr!(ui, "file.removeHelp"),
                action: tr!(ui, "form.delete"),
            },
        )
    } else {
        (
            format!("discard-{id}"),
            Prompt {
                title: tr!(ui, "file.confirmDiscard", name = name),
                message: tr!(ui, "file.discardHelp"),
                action: tr!(ui, "file.discard"),
            },
        )
    };
    let body = card(ui, prompt, None).w(326.).anchored_fit(
        anchor,
        rune::Side::Bottom,
        rune::Align::End,
        5.,
    );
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
            message: tr!(ui, "paste.warning"),
            action: if cfg!(target_os = "macos") {
                tr!(ui, "paste.confirmMac")
            } else {
                tr!(ui, "paste.confirm")
            },
        };
        card(ui, prompt, Some(preview)).w(440.)
    } else {
        card(ui, removal(ui, state)?, None).w(384.)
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
