//! Tab-owned Markdown Scratchpad workspace embedded natively below the tab bar.
//! Built on official `rune_kit_core` components (`Markdown`, `Note`, `TextArea`,
//! `SegmentedControl`, `ImageZoom`/`Preview`).
//!
//! Each terminal session owns its own read-only `AI 消息` stream (routed via
//! `RETTY_SESSION`), multi-tab `我的草稿` Notepads, attachments, and 3-mode layout
//! (`仅 AI` | `左右双栏` + draggable divider | `仅草稿`). Injecting always targets
//! the owning tab's terminal and flips back to the Terminal view ready for Enter.

use super::*;
use crate::scratchpad::{
    AttachmentStatus, Draft, Mode, Pane, SPLIT_MIN_WIDTH, SessionPad, SessionScope, StoredNote,
    WideLayout,
};
use rune_kit_core::{Markdown, Note, Preview, SegmentedControl, TextArea};
use std::collections::HashMap;

fn has_note_blocks(src: &str) -> bool {
    src.lines().any(|line| {
        let t = line.trim_start();
        t.starts_with("```facts")
            || t.starts_with("```compare")
            || t.starts_with("```steps")
            || t.starts_with("```size")
            || t.starts_with("> [!note]")
            || t.starts_with("> [!NOTE]")
    })
}

fn has_markdown_images(src: &str) -> bool {
    src.contains("![")
}

fn open_safe_link(url: &str, tx: &mut Tx) {
    let trimmed = url.trim();
    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("mailto:")
    {
        let _ = tx.open_url(trimmed);
    }
}

fn collect_note_images(state: &AppState, note: &StoredNote) -> HashMap<String, rune::Image> {
    #[cfg(unix)]
    {
        let mut resolved = HashMap::new();
        for img in &note.images {
            if let Some(pic) = state.scratchpad.resolve_note_image(note, &img.src) {
                resolved.insert(img.src.clone(), pic);
            }
        }
        for img_src in retty_daemon::notes::extract_local_images(&note.body) {
            if let Some(pic) = state.scratchpad.resolve_note_image(note, &img_src) {
                resolved.insert(img_src, pic);
            }
        }
        resolved
    }
    #[cfg(not(unix))]
    {
        let _ = (state, note);
        HashMap::new()
    }
}

fn collect_draft_images(state: &AppState, draft: &Draft) -> HashMap<String, rune::Image> {
    let mut resolved = HashMap::new();
    #[cfg(unix)]
    for img_src in retty_daemon::notes::extract_local_images(&draft.edit.text) {
        if let Some(pic) = state.scratchpad.resolve_draft_image(draft, &img_src) {
            resolved.insert(img_src, pic);
        }
    }
    for att in &draft.attachments {
        if !att.is_image {
            continue;
        }
        if let Some(source) = att.source_path.to_str()
            && let Some(img) = state.scratchpad.resolve_draft_image(draft, source)
        {
            resolved.insert(source.to_owned(), img.clone());
            resolved.insert(att.name.clone(), img.clone());
            if let AttachmentStatus::Ready(ready) = &att.status {
                resolved.insert(ready.clone(), img);
            }
        }
    }
    resolved
}

fn push_zoom_overlay(ui: &Ui, state: &AppState, k: &rune_kit_core::Kit, overlays: &mut Vec<El>) {
    if let Some(target) = &state.scratchpad.zoom_target {
        let natural = target
            .image
            .intrinsic_size()
            .or_else(|| target.image.size().map(|[w, h]| [w as f32, h as f32]))
            .unwrap_or([320.0, 240.0]);
        let window = [ui.panel.width, ui.panel.height + ui.panel.chrome.top];
        let zoom_overlay = Preview::new(
            |s: &mut AppState| &mut s.scratchpad.zoom,
            natural,
            el().pixels(target.image.pixels()),
        )
        .label(if target.alt.is_empty() {
            target.src.clone()
        } else {
            target.alt.clone()
        })
        .on_close(|s: &mut AppState, _| s.scratchpad.close_zoom())
        .build(&state.scratchpad.zoom, k, window, ui.reduce_motion);
        overlays.push(zoom_overlay);
    }
}

fn session_label(ui: &Ui, state: &AppState, sess_id: usize) -> Option<String> {
    let sess = state.session(sess_id)?;
    let title = ui
        .titles
        .get(&sess_id)
        .cloned()
        .unwrap_or_else(|| sess.shell_name.clone());
    let machine = state
        .config
        .page(&sess.page_id)
        .and_then(|p| state.config.machine(&p.machine_id))
        .filter(|m| !m.is_local())
        .map(|m| m.display_name(ui.messages).to_owned());
    Some(match machine {
        Some(m) => format!("{m} · {title}"),
        None => title,
    })
}

fn workspace_bar(
    ui: &Ui,
    state: &AppState,
    scope: &SessionScope,
    notes_count: usize,
    unread: usize,
    split_capable: bool,
    k: &rune_kit_core::Kit,
) -> El {
    let pad = state.scratchpad.pad(scope.session_id);
    let drafts_total = pad.drafts.len();
    let scope_for_switch = scope.clone();

    let switcher = if split_capable {
        let only_ai = if unread > 0 {
            format!("{} ({unread})", tr!(ui, "scratchpad.layoutMessages"))
        } else if notes_count > 0 {
            format!("{} ({notes_count})", tr!(ui, "scratchpad.layoutMessages"))
        } else {
            tr!(ui, "scratchpad.layoutMessages").to_owned()
        };
        let split = tr!(ui, "scratchpad.layoutSplit").to_owned();
        let only_drafts = if drafts_total > 1 {
            format!("{} ({drafts_total})", tr!(ui, "scratchpad.layoutDrafts"))
        } else {
            tr!(ui, "scratchpad.layoutDrafts").to_owned()
        };
        let selected = match pad.layout {
            WideLayout::MessagesOnly => 0,
            WideLayout::Split => 1,
            WideLayout::DraftsOnly => 2,
        };
        SegmentedControl::new(
            &[only_ai.as_str(), split.as_str(), only_drafts.as_str()],
            Some(selected),
        )
        .fit()
        .on_pick(move |s: &mut AppState, idx, _| {
            let layout = match idx {
                0 => WideLayout::MessagesOnly,
                2 => WideLayout::DraftsOnly,
                _ => WideLayout::Split,
            };
            s.scratchpad.set_layout(&scope_for_switch, layout);
        })
        .build(k)
        .key("scratchpad-wide-layout")
    } else {
        let messages_label = if unread > 0 {
            format!("{} ({unread})", tr!(ui, "scratchpad.messages"))
        } else if notes_count > 0 {
            format!("{} ({notes_count})", tr!(ui, "scratchpad.messages"))
        } else {
            tr!(ui, "scratchpad.messages").to_owned()
        };
        let drafts_label = if drafts_total > 1 {
            format!("{} ({drafts_total})", tr!(ui, "scratchpad.drafts"))
        } else {
            tr!(ui, "scratchpad.drafts").to_owned()
        };
        let selected = match pad.pane {
            Pane::Messages => 0,
            Pane::Drafts => 1,
        };
        SegmentedControl::new(
            &[messages_label.as_str(), drafts_label.as_str()],
            Some(selected),
        )
        .fit()
        .on_pick(move |s: &mut AppState, idx, _| {
            s.scratchpad.select_pane(
                &scope_for_switch,
                if idx == 0 {
                    Pane::Messages
                } else {
                    Pane::Drafts
                },
            );
        })
        .build(k)
        .key("scratchpad-pane-switch")
    };

    let split_group_pane = state
        .active_group()
        .filter(|g| g.members.len() > 1)
        .and_then(|_| session_label(ui, state, scope.session_id));

    let mut bar = row()
        .key("scratchpad-workspace-bar")
        .w_full()
        .h(40.)
        .px(16.)
        .gap(8.)
        .center_y()
        .border_sides([0., 0., 1., 0.], ui.hairline)
        .child(switcher)
        .child(el().grow(1.));

    if let Some(agent) = state.scratchpad.agent_for_scope(scope) {
        let dot_color = if agent.fail_count() > 0 {
            ui.danger
        } else if agent.warn_count() > 0 {
            ui.warning
        } else {
            ui.online
        };
        let mode_label = match agent.hook_mode.as_str() {
            "turn-end-hook" => tr!(ui, "scratchpad.agentsHookAuto"),
            "manual-note" => tr!(ui, "scratchpad.agentsHookManual"),
            _ => tr!(ui, "scratchpad.agentsHookNone"),
        };
        let badge_text = format!("{} · {mode_label}", agent.name);
        bar = bar.child(
            button(ui, row())
                .key("scratchpad-agent-badge")
                .role("button")
                .label(badge_text.clone())
                .h(24.)
                .max_w(220.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(6.)
                .fill(ui.raised)
                .border(1., ui.hairline)
                .hover_border(ui.border)
                .on_press(|s: &mut AppState| s.open_update_settings())
                .child(el().size(6.5, 6.5).radius(4.).fill(dot_color))
                .child(
                    text(badge_text)
                        .font(label_font(11., 550.))
                        .color(ui.muted)
                        .min_w(0.)
                        .shrink()
                        .truncate_fade(),
                ),
        );
    }

    if let Some(pane_name) = split_group_pane {
        bar = bar.child(
            row()
                .key("scratchpad-bound-pane")
                .h(24.)
                .max_w(200.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(6.)
                .fill(ui.raised)
                .child(symbol(&SPLIT, 11.5, ui.accent))
                .child(
                    text(pane_name)
                        .font(label_font(11., 600.))
                        .color(ui.muted)
                        .min_w(0.)
                        .shrink()
                        .truncate_fade(),
                ),
        );
    }

    bar.child(
        button(ui, row())
            .key("scratchpad-close")
            .role("button")
            .label(tr!(ui, "scratchpad.backToTerminal"))
            .help(tr!(ui, "scratchpad.backToTerminalHelp"))
            .h(26.)
            .px(9.)
            .gap(5.)
            .center_y()
            .radius(7.)
            .fill(ui.raised)
            .on_press(|s: &mut AppState| s.close_scratchpad())
            .child(symbol(&PROMPT, 12.5, ui.muted))
            .child(
                text(tr!(ui, "scratchpad.backToTerminal"))
                    .font(label_font(11.5, 600.))
                    .color(ui.foreground),
            ),
    )
}

fn notes_strip(
    ui: &Ui,
    scope: &SessionScope,
    notes: &[&StoredNote],
    active_note_id: Option<&str>,
    pad_x: f32,
) -> Option<El> {
    if notes.is_empty() {
        return None;
    }
    let mut strip = row()
        .key("scratchpad-notes-strip")
        .scroll_x()
        .scroll_fade(rune::ScrollFade::feather(14.0))
        .min_w(0.)
        .grow(1.)
        .h(28.)
        .gap(6.)
        .center_y();
    for (idx, note) in notes.iter().enumerate() {
        let selected = active_note_id == Some(note.id.as_str());
        let id = note.id.clone();
        let delete_id = note.id.clone();
        let scope_select = scope.clone();
        let scope_delete = scope.clone();
        let mut chip = button(ui, row())
            .key(format!("scratchpad-note-{idx}"))
            .role("button")
            .label(note.title.clone())
            .help(format!("{} · {}", note.machine, note.title))
            .h(26.)
            .max_w(210.)
            .pl(8.)
            .pr(4.)
            .gap(5.)
            .center_y()
            .radius(7.)
            .hover_group()
            .fill(if selected {
                ui.accent.alpha(0.16)
            } else {
                ui.raised
            })
            .on_press(move |s: &mut AppState| s.scratchpad.select_note(&scope_select, &id));
        if !note.read {
            chip = chip.child(dot(ui.accent));
        }
        chip = chip
            .child(
                text(note.title.clone())
                    .font(label_font(11.5, if selected { 650. } else { 500. }))
                    .color(if selected { ui.foreground } else { ui.body })
                    .min_w(0.)
                    .shrink()
                    .truncate_fade(),
            )
            .child(
                text(note.machine.clone())
                    .font(label_font(10.5, 500.))
                    .color(ui.faint),
            )
            .child(
                button(ui, row())
                    .key(format!("scratchpad-note-delete-{idx}"))
                    .role("button")
                    .label(tr!(ui, "scratchpad.deleteNote"))
                    .size(18., 18.)
                    .center()
                    .radius(4.)
                    .group_opacity(0., 1.)
                    .on_press(move |s: &mut AppState| {
                        s.scratchpad.delete_note(&scope_delete, &delete_id)
                    })
                    .child(symbol(&CLOSE, 11., ui.muted)),
            );
        strip = strip.child(chip);
    }
    let scope_clear = scope.clone();
    Some(
        row()
            .w_full()
            .px(pad_x)
            .gap(6.)
            .center_y()
            .child(strip)
            .child(
                glyph_button(
                    ui,
                    "scratchpad-clear-notes",
                    tr!(ui, "scratchpad.clearNotes"),
                    &TRASH,
                    move |s, _| s.scratchpad.clear_notes_for(&scope_clear),
                )
                .size(26., 26.),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn messages_column(
    ui: &Ui,
    state: &AppState,
    scope: &SessionScope,
    notes: &[&StoredNote],
    active_note: Option<&StoredNote>,
    k: &rune_kit_core::Kit,
    split_capable: bool,
    split_view: bool,
    grow_weight: f32,
) -> El {
    let pad_x = 16.;
    let session_id = scope.session_id;
    let mut column = col()
        .key("scratchpad-messages-pane")
        .flex_basis(0.)
        .grow(grow_weight)
        .min_w(0.)
        .min_h(0.)
        .pt(8.)
        .gap(8.);
    column = if split_view {
        column.h_full()
    } else {
        column.w_full()
    };

    if split_capable {
        let count = notes.len();
        let copy_body = active_note.map(|n| n.body.clone()).unwrap_or_default();
        let mut header = row()
            .key("scratchpad-messages-header")
            .w_full()
            .h(28.)
            .px(pad_x)
            .gap(6.)
            .center_y()
            .child(
                text(tr!(ui, "scratchpad.messages"))
                    .font(label_font(12.5, 650.))
                    .color(ui.foreground),
            );
        if count > 0 {
            header = header.child(
                row()
                    .min_w(18.)
                    .h(18.)
                    .px(5.)
                    .center()
                    .radius(6.)
                    .fill(ui.raised)
                    .child(
                        text(count.to_string())
                            .font(label_font(10.5, 650.))
                            .color(ui.muted),
                    ),
            );
        }
        header = header.child(el().grow(1.));
        if !copy_body.is_empty() {
            header = header.child(
                glyph_button(
                    ui,
                    "scratchpad-note-copy",
                    tr!(ui, "scratchpad.copyMessage"),
                    &COPY,
                    move |s, tx| {
                        tx.copy(copy_body.clone());
                        s.acknowledge(tr!("scratchpad.copied"));
                    },
                )
                .size(26., 26.),
            );
        }
        let scope_layout = scope.clone();
        if split_view {
            header = header.child(
                glyph_button(
                    ui,
                    "scratchpad-focus-messages",
                    tr!(ui, "scratchpad.focusMessages"),
                    &EXPAND,
                    move |s, _| {
                        s.scratchpad
                            .set_layout(&scope_layout, WideLayout::MessagesOnly)
                    },
                )
                .size(26., 26.),
            );
        } else {
            header = header.child(
                glyph_button(
                    ui,
                    "scratchpad-restore-split-from-messages",
                    tr!(ui, "scratchpad.layoutSplit"),
                    &SPLIT,
                    move |s, _| s.scratchpad.set_layout(&scope_layout, WideLayout::Split),
                )
                .size(26., 26.),
            );
        }
        column = column.child(header);
    }

    let active_note_id = active_note.map(|n| n.id.as_str());
    if let Some(strip) = notes_strip(ui, scope, notes, active_note_id, pad_x) {
        column = column.child(strip);
    }

    let Some(note) = active_note else {
        let mut actions = row().mt(4.).gap(8.).center().flex_wrap();
        if !split_view {
            actions = actions.child(
                text_button(
                    ui,
                    "scratchpad-start-edit",
                    tr!(ui, "scratchpad.newDraft"),
                    true,
                    move |s, _| {
                        s.scratchpad.reply_in_new_draft(session_id);
                    },
                )
                .h(30.)
                .px(12.),
            );
        }
        actions = actions.child(
            text_button(
                ui,
                "scratchpad-open-skill-settings",
                tr!(ui, "scratchpad.openSkillSettings"),
                false,
                |s, _| s.open_update_settings(),
            )
            .h(30.)
            .px(12.),
        );
        return column.child(
            col()
                .key("scratchpad-messages-empty")
                .w_full()
                .flex_basis(0.)
                .grow(1.)
                .min_h(0.)
                .px(24.)
                .center()
                .gap(10.)
                .child(symbol(&DOCUMENT, 28., ui.faint))
                .child(
                    text(tr!(ui, "scratchpad.messagesEmptyTitle"))
                        .font(label_font(14., 650.))
                        .color(ui.foreground),
                )
                .child(
                    text(tr!(ui, "scratchpad.messagesEmptyBody"))
                        .font(label_font(12., 450.))
                        .color(ui.muted),
                )
                .child(actions),
        );
    };

    let images = collect_note_images(state, note);
    let raw = note.body.as_str();
    let scope_task = scope.clone();
    let rendered = if has_note_blocks(raw) && !has_markdown_images(raw) {
        Note::new(raw).key("scratchpad-markdown").build(k)
    } else {
        Markdown::new(raw)
            .key("scratchpad-markdown")
            .selectable(true)
            .scroll_wide(true)
            .images(move |src| images.get(src).cloned())
            .image_frame(|img_el, frame| {
                let src = frame.src.to_owned();
                let alt = frame.alt.to_owned();
                let pic = frame.image.clone();
                img_el
                    .image_menu(rune::ImageMenu::new(frame.image).address(frame.src))
                    .on_press(move |s: &mut AppState| {
                        s.scratchpad.open_zoom(&src, &alt, pic.clone());
                    })
            })
            .on_link_tx(|_: &mut AppState, url, tx| open_safe_link(url, tx))
            .on_task(move |s: &mut AppState, _block, offset, checked| {
                s.scratchpad.toggle_note_task(&scope_task, offset, checked);
            })
            .build(k)
    };

    let mut meta = row().w_full().gap(6.).center_y().child(
        text(note.title.clone())
            .font(label_font(12., 600.))
            .color(ui.muted)
            .min_w(0.)
            .grow(1.)
            .truncate_fade(),
    );
    meta = meta.child(
        row()
            .px(6.)
            .h(20.)
            .center()
            .radius(5.)
            .fill(ui.raised)
            .child(
                text(note.machine.clone())
                    .font(label_font(10.5, 550.))
                    .color(ui.muted),
            ),
    );
    #[cfg(unix)]
    if !note.images.is_empty() {
        meta = meta.child(
            row()
                .px(6.)
                .h(20.)
                .gap(4.)
                .center()
                .radius(5.)
                .fill(ui.accent.alpha(0.14))
                .child(symbol(&PHOTO, 11.5, ui.accent))
                .child(
                    text(note.images.len().to_string())
                        .font(label_font(10.5, 650.))
                        .color(ui.accent),
                ),
        );
    }
    if !split_capable {
        let copy_body = note.body.clone();
        meta = meta.child(
            glyph_button(
                ui,
                "scratchpad-note-copy",
                tr!(ui, "scratchpad.copyMessage"),
                &COPY,
                move |s, tx| {
                    tx.copy(copy_body.clone());
                    s.acknowledge(tr!("scratchpad.copied"));
                },
            )
            .size(22., 22.),
        );
    }

    let note_id_for_fork = note.id.clone();
    let preview = col()
        .key("scratchpad-messages-preview")
        .w_full()
        .flex_basis(0.)
        .grow(1.)
        .min_h(0.)
        .scroll(rune::ScrollSpec::default())
        .child(
            col()
                .w_full()
                .px(pad_x)
                .py(8.)
                .gap(8.)
                .child(meta)
                .child(el().w_full().h(1.).fill(ui.hairline))
                .child(rendered),
        );

    let msg_footer = row()
        .key("scratchpad-messages-footer")
        .w_full()
        .px(pad_x)
        .pt(10.)
        .pb(14.)
        .gap(8.)
        .center_y()
        .border_sides([1., 0., 0., 0.], ui.hairline)
        .child(
            button(ui, row())
                .key("scratchpad-fork-note")
                .role("button")
                .label(tr!(ui, "scratchpad.forkToDraft"))
                .help(tr!(ui, "scratchpad.forkToDraftHelp"))
                .h(32.)
                .px(10.)
                .gap(5.)
                .center()
                .radius(8.)
                .fill(ui.raised)
                .on_press(move |s: &mut AppState| {
                    s.scratchpad
                        .fork_note_to_draft(session_id, &note_id_for_fork);
                })
                .child(symbol(&COPY, 13., ui.muted))
                .child(
                    text(tr!(ui, "scratchpad.forkToDraft"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                ),
        )
        .child(el().grow(1.))
        .child(
            button(ui, row())
                .key("scratchpad-reply-new")
                .role("button")
                .label(tr!(ui, "scratchpad.replyNewDraft"))
                .help(tr!(ui, "scratchpad.replyNewDraftHelp"))
                .h(32.)
                .px(12.)
                .gap(6.)
                .center()
                .radius(8.)
                .fill(if split_view {
                    ui.accent.alpha(0.16)
                } else {
                    ui.accent
                })
                .on_press(move |s: &mut AppState| {
                    s.scratchpad.reply_in_new_draft(session_id);
                })
                .child(symbol(
                    &PLUS,
                    13.5,
                    if split_view {
                        ui.accent
                    } else {
                        ui.accent_text
                    },
                ))
                .child(
                    text(tr!(ui, "scratchpad.replyNewDraft"))
                        .font(label_font(12., 650.))
                        .color(if split_view {
                            ui.accent
                        } else {
                            ui.accent_text
                        }),
                ),
        );

    column.child(preview).child(msg_footer)
}

fn drafts_tab_strip(
    ui: &Ui,
    scope: &SessionScope,
    pad: &SessionPad,
    pad_x: f32,
    split_capable: bool,
    split_view: bool,
) -> El {
    let session_id = scope.session_id;
    let fallback = tr!(ui, "scratchpad.draftFallback");
    let mut strip = row()
        .key("scratchpad-drafts-strip")
        .scroll_x()
        .scroll_fade(rune::ScrollFade::feather(14.0))
        .min_w(0.)
        .grow(1.)
        .h(30.)
        .gap(5.)
        .center_y();

    for draft in &pad.drafts {
        let id = draft.id;
        let selected = pad.active_draft == id;
        let title = draft.display_title(fallback);
        let help = if draft.injected_count > 0 {
            format!(
                "{title} · {}",
                tr!(ui, "scratchpad.injectedCount", count = draft.injected_count)
            )
        } else {
            title.clone()
        };
        let mut tab = button(ui, row())
            .key(format!("scratchpad-draft-{id}"))
            .role("button")
            .label(title.clone())
            .help(help)
            .h(28.)
            .max_w(190.)
            .pl(9.)
            .pr(4.)
            .gap(5.)
            .center_y()
            .radius(7.)
            .hover_group()
            .fill(if selected {
                ui.accent.alpha(0.15)
            } else {
                ui.raised
            })
            .border(
                1.,
                if selected {
                    ui.accent.alpha(0.35)
                } else {
                    rune::Color::TRANSPARENT
                },
            )
            .on_press(move |s: &mut AppState| s.scratchpad.select_draft(session_id, id));
        if draft.injected_count > 0 {
            tab = tab.child(symbol(&CHECK, 11.5, ui.accent));
        }
        tab = tab
            .child(
                text(title)
                    .font(label_font(11.5, if selected { 650. } else { 500. }))
                    .color(if selected { ui.foreground } else { ui.body })
                    .min_w(0.)
                    .shrink()
                    .truncate_fade(),
            )
            .child(
                button(ui, row())
                    .key(format!("scratchpad-draft-close-{id}"))
                    .role("button")
                    .label(tr!(ui, "scratchpad.closeDraft"))
                    .size(18., 18.)
                    .center()
                    .radius(4.)
                    .group_opacity(0., 1.)
                    .on_press(move |s: &mut AppState| s.scratchpad.close_draft(session_id, id))
                    .child(symbol(&CLOSE, 11., ui.muted)),
            );
        strip = strip.child(tab);
    }

    let mut bar = row()
        .w_full()
        .px(pad_x)
        .gap(5.)
        .center_y()
        .child(strip)
        .child(
            glyph_button(
                ui,
                "scratchpad-new-draft",
                tr!(ui, "scratchpad.newDraft"),
                &PLUS,
                move |s, _| {
                    s.scratchpad.new_draft(session_id);
                },
            )
            .size(26., 26.),
        );
    if pad.drafts.len() > 1 {
        bar = bar.child(
            glyph_button(
                ui,
                "scratchpad-clear-drafts",
                tr!(ui, "scratchpad.clearDrafts"),
                &TRASH,
                move |s, _| s.scratchpad.clear_drafts(session_id),
            )
            .size(26., 26.),
        );
    }
    if split_capable {
        let scope_layout = scope.clone();
        if split_view {
            bar = bar.child(
                glyph_button(
                    ui,
                    "scratchpad-focus-drafts",
                    tr!(ui, "scratchpad.focusDrafts"),
                    &EXPAND,
                    move |s, _| {
                        s.scratchpad
                            .set_layout(&scope_layout, WideLayout::DraftsOnly)
                    },
                )
                .size(26., 26.),
            );
        } else {
            bar = bar.child(
                glyph_button(
                    ui,
                    "scratchpad-restore-split-from-drafts",
                    tr!(ui, "scratchpad.layoutSplit"),
                    &SPLIT,
                    move |s, _| s.scratchpad.set_layout(&scope_layout, WideLayout::Split),
                )
                .size(26., 26.),
            );
        }
    }
    bar
}

fn md_chip(
    ui: &Ui,
    session_id: usize,
    key: &'static str,
    label: &'static str,
    help: &'static str,
    snippet: &'static str,
) -> El {
    button(ui, row())
        .key(key)
        .role("button")
        .label(help)
        .help(help)
        .h(24.)
        .px(7.)
        .center()
        .radius(6.)
        .fill(ui.raised)
        .on_press(move |s: &mut AppState| s.scratchpad.append_markdown_snippet(session_id, snippet))
        .child(
            text(label)
                .font(label_font(11., 600.).mono())
                .color(ui.muted),
        )
}

fn draft_toolbar(
    ui: &Ui,
    session_id: usize,
    draft: &Draft,
    k: &rune_kit_core::Kit,
    pad_x: f32,
    split_capable: bool,
) -> El {
    let selected = match draft.mode {
        Mode::Edit => 0,
        Mode::Preview => 1,
    };
    let mode_switch = SegmentedControl::new(
        &[tr!(ui, "scratchpad.edit"), tr!(ui, "scratchpad.preview")],
        Some(selected),
    )
    .fit()
    .on_pick(move |s: &mut AppState, idx, _| {
        s.scratchpad.pad_mut(session_id).active_draft_mut().mode =
            if idx == 0 { Mode::Edit } else { Mode::Preview };
    })
    .build(k)
    .key("scratchpad-mode");

    let copy_text = draft.edit.text.clone();
    let mut bar = row()
        .key("scratchpad-toolbar")
        .w_full()
        .px(pad_x)
        .gap(6.)
        .center_y()
        .child(mode_switch);

    if split_capable && draft.mode == Mode::Edit {
        bar = bar
            .child(md_chip(
                ui,
                session_id,
                "scratchpad-md-heading",
                "H",
                tr!(ui, "scratchpad.mdHeading"),
                "## ",
            ))
            .child(md_chip(
                ui,
                session_id,
                "scratchpad-md-code",
                "</>",
                tr!(ui, "scratchpad.mdCode"),
                "```\n\n```",
            ))
            .child(md_chip(
                ui,
                session_id,
                "scratchpad-md-math",
                "$$",
                tr!(ui, "scratchpad.mdMath"),
                "$$\n\n$$",
            ))
            .child(md_chip(
                ui,
                session_id,
                "scratchpad-md-task",
                "[ ]",
                tr!(ui, "scratchpad.mdTask"),
                "- [ ] ",
            ));
    }

    bar.child(el().grow(1.)).child(
        glyph_button(
            ui,
            "scratchpad-copy",
            tr!(ui, "scratchpad.copy"),
            &COPY,
            move |s, tx| {
                if copy_text.is_empty() {
                    s.warn(tr!("scratchpad.empty"));
                } else {
                    tx.copy(copy_text.clone());
                    s.acknowledge(tr!("scratchpad.copied"));
                }
            },
        )
        .size(26., 26.),
    )
}

fn draft_editor_pane(
    ui: &Ui,
    state: &AppState,
    session_id: usize,
    draft: &Draft,
    k: &rune_kit_core::Kit,
    pad_x: f32,
) -> El {
    let mut chrome_reserve = 286.;
    if !draft.attachments.is_empty() {
        chrome_reserve += 44.;
    }
    if state.scratchpad.drop_hover {
        chrome_reserve += 38.;
    }
    let max_h = (ui.panel.height - chrome_reserve).max(96.);
    let area = TextArea::new(&draft.edit)
        .plain()
        .width(None)
        .rows(4)
        .max_height(max_h)
        .scroll_bar(true)
        .return_inserts_newline(true)
        .label(tr!(ui, "scratchpad.drafts"))
        .placeholder(tr!(ui, "scratchpad.placeholder"))
        .on_edit(move |s: &mut AppState| {
            &mut s.scratchpad.pad_mut(session_id).active_draft_mut().edit
        })
        .on_submit(|s: &mut AppState, _| s.inject_scratchpad())
        .build(k)
        .key("scratchpad-editor");

    col()
        .key("scratchpad-editor-wrap")
        .w_full()
        .flex_basis(0.)
        .grow(1.)
        .min_h(0.)
        .px(pad_x)
        .py(4.)
        .child(
            col()
                .w_full()
                .flex_basis(0.)
                .grow(1.)
                .min_h(0.)
                .px(6.)
                .py(6.)
                .radius(9.)
                .clip_rounded(9.)
                .fill(ui.field_bg)
                .border(
                    1.,
                    if state.scratchpad.drop_hover {
                        ui.accent
                    } else {
                        ui.border
                    },
                )
                .child(area),
        )
}

fn draft_preview_pane(
    ui: &Ui,
    state: &AppState,
    session_id: usize,
    draft: &Draft,
    k: &rune_kit_core::Kit,
    pad_x: f32,
) -> El {
    let raw = draft.edit.text.as_str();
    if raw.trim().is_empty() {
        return col()
            .key("scratchpad-draft-empty")
            .w_full()
            .flex_basis(0.)
            .grow(1.)
            .min_h(0.)
            .px(24.)
            .center()
            .gap(10.)
            .child(symbol(&DOCUMENT, 26., ui.faint))
            .child(
                text(tr!(ui, "scratchpad.draftEmptyTitle"))
                    .font(label_font(13.5, 650.))
                    .color(ui.foreground),
            )
            .child(
                text(tr!(ui, "scratchpad.draftEmptyBody"))
                    .font(label_font(12., 450.))
                    .color(ui.muted),
            )
            .child(
                text_button(
                    ui,
                    "scratchpad-draft-back-edit",
                    tr!(ui, "scratchpad.startWriting"),
                    true,
                    move |s, _| {
                        s.scratchpad.pad_mut(session_id).active_draft_mut().mode = Mode::Edit;
                    },
                )
                .h(30.)
                .px(12.),
            );
    }

    let images = collect_draft_images(state, draft);
    let rendered = if has_note_blocks(raw) && !has_markdown_images(raw) {
        Note::new(raw).key("scratchpad-draft-markdown").build(k)
    } else {
        Markdown::new(raw)
            .key("scratchpad-draft-markdown")
            .selectable(true)
            .scroll_wide(true)
            .images(move |src| images.get(src).cloned())
            .image_frame(|img_el, frame| {
                let src = frame.src.to_owned();
                let alt = frame.alt.to_owned();
                let pic = frame.image.clone();
                img_el
                    .image_menu(rune::ImageMenu::new(frame.image).address(frame.src))
                    .on_press(move |s: &mut AppState| {
                        s.scratchpad.open_zoom(&src, &alt, pic.clone());
                    })
            })
            .on_link_tx(|_: &mut AppState, url, tx| open_safe_link(url, tx))
            .on_task(move |s: &mut AppState, _block, offset, checked| {
                s.scratchpad
                    .toggle_active_draft_task(session_id, offset, checked);
            })
            .build(k)
    };

    col()
        .key("scratchpad-draft-preview")
        .w_full()
        .flex_basis(0.)
        .grow(1.)
        .min_h(0.)
        .scroll(rune::ScrollSpec::default())
        .child(col().w_full().px(pad_x).py(8.).child(rendered))
}

fn attachments_bar(
    ui: &Ui,
    state: &AppState,
    session_id: usize,
    draft: &Draft,
    pad_x: f32,
) -> Option<El> {
    if draft.attachments.is_empty() {
        return None;
    }
    let mut bar = row()
        .key("scratchpad-attachments")
        .w_full()
        .px(pad_x)
        .gap(6.)
        .flex_wrap()
        .center_y();
    let active_host = &state.config.active_page().machine_id;
    for att in &draft.attachments {
        let id = att.id;
        let remove_id = att.id;
        let host_mismatch = &att.target_host != active_host;
        let (status_node, help_text) = match &att.status {
            AttachmentStatus::Uploading => (
                spinner(ui, 12., ui.accent),
                tr!(ui, "paste.uploading").to_owned(),
            ),
            AttachmentStatus::Ready(path) => (
                dot(if host_mismatch { ui.warning } else { ui.online }),
                format!(
                    "{} ({})\n{}",
                    path,
                    att.target_host,
                    tr!(ui, "scratchpad.clickToInsertPath")
                ),
            ),
            AttachmentStatus::Failed(err) => (dot(ui.danger), err.clone()),
        };
        let chip = button(ui, row())
            .key(format!("scratchpad-att-{id}"))
            .role("button")
            .label(att.name.clone())
            .help(help_text)
            .h(26.)
            .max_w(220.)
            .pl(8.)
            .pr(4.)
            .gap(5.)
            .center_y()
            .radius(7.)
            .fill(ui.raised)
            .border(
                1.,
                if matches!(att.status, AttachmentStatus::Failed(_)) {
                    ui.danger.alpha(0.45)
                } else {
                    ui.border
                },
            )
            .on_press(move |s: &mut AppState| {
                s.scratchpad.insert_attachment_into_draft(session_id, id)
            })
            .child(symbol(
                if att.is_image { &PHOTO } else { &DOCUMENT },
                13.,
                ui.muted,
            ))
            .child(status_node)
            .child(
                text(att.name.clone())
                    .font(label_font(11.5, 550.))
                    .color(ui.foreground)
                    .min_w(0.)
                    .shrink()
                    .truncate_fade(),
            )
            .child(
                button(ui, row())
                    .key(format!("scratchpad-att-remove-{remove_id}"))
                    .role("button")
                    .label(tr!(ui, "scratchpad.removeAttachment"))
                    .size(18., 18.)
                    .center()
                    .radius(4.)
                    .on_press(move |s: &mut AppState| s.scratchpad.remove_attachment(remove_id))
                    .child(symbol(&CLOSE, 11., ui.muted)),
            );
        bar = bar.child(chip);
    }
    Some(bar)
}

fn draft_footer(
    ui: &Ui,
    state: &AppState,
    session_id: usize,
    draft: &Draft,
    pad_x: f32,
    split_capable: bool,
) -> El {
    let auto_file = draft.edit.text.len() > crate::scratchpad::LONG_DRAFT_BYTES;
    let as_file = draft.effective_as_file();
    let shortcut = if cfg!(target_os = "macos") {
        "⌘↵"
    } else {
        "Ctrl+↵"
    };
    let target_label = session_label(ui, state, session_id);

    let mut bar = row()
        .key("scratchpad-footer")
        .w_full()
        .px(pad_x)
        .pt(10.)
        .pb(14.)
        .gap(8.)
        .center_y()
        .border_sides([1., 0., 0., 0.], ui.hairline)
        .child(
            button(ui, row())
                .key("scratchpad-as-file")
                .role("checkbox")
                .checked(as_file)
                .label(tr!(ui, "scratchpad.asFile"))
                .help(if auto_file {
                    tr!(ui, "scratchpad.asFileAutoHelp")
                } else {
                    tr!(ui, "scratchpad.asFileHelp")
                })
                .h(28.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(7.)
                .fill(if as_file {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .on_press(move |s: &mut AppState| {
                    let d = s.scratchpad.pad_mut(session_id).active_draft_mut();
                    d.deliver_as_file = !d.deliver_as_file;
                })
                .child(symbol(
                    &DOCUMENT,
                    13.,
                    if as_file { ui.accent } else { ui.muted },
                ))
                .child(
                    text(tr!(ui, "scratchpad.asFile"))
                        .font(label_font(11.5, 550.))
                        .color(if as_file { ui.accent } else { ui.muted }),
                ),
        );
    if split_capable && let Some(target_name) = target_label {
        bar = bar.child(
            row()
                .key("scratchpad-inject-target")
                .h(26.)
                .max_w(210.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(7.)
                .fill(ui.raised)
                .help(tr!(ui, "scratchpad.targetHelp", target = target_name))
                .child(symbol(&PROMPT, 11.5, ui.muted))
                .child(
                    text(format!("→ {target_name}"))
                        .font(label_font(11., 550.))
                        .color(ui.muted)
                        .min_w(0.)
                        .shrink()
                        .truncate_fade(),
                ),
        );
    }
    bar = bar.child(el().grow(1.));
    if draft.injected_count > 0 {
        bar = bar.child(
            text(tr!(
                ui,
                "scratchpad.injectedCount",
                count = draft.injected_count
            ))
            .font(label_font(11., 550.))
            .color(ui.muted)
            .min_w(0.)
            .shrink()
            .truncate_fade(),
        );
    } else if split_capable {
        bar = bar.child(
            text(tr!(ui, "scratchpad.injectHint", shortcut = shortcut))
                .font(label_font(11., 500.))
                .color(ui.faint)
                .min_w(0.)
                .shrink()
                .truncate_fade(),
        );
    }
    bar.child(
        button(ui, row())
            .key("scratchpad-inject")
            .role("button")
            .label(tr!(ui, "scratchpad.inject"))
            .help(tr!(ui, "scratchpad.injectHelp"))
            .h(32.)
            .px(12.)
            .gap(6.)
            .center()
            .radius(8.)
            .fill(ui.accent)
            .on_press(|s: &mut AppState| s.inject_scratchpad())
            .child(symbol(&SEND, 13.5, ui.accent_text))
            .child(
                text(tr!(ui, "scratchpad.inject"))
                    .font(label_font(12.5, 650.))
                    .color(ui.accent_text),
            )
            .child(
                text(shortcut)
                    .font(label_font(10.5, 600.).mono())
                    .color(ui.accent_text.alpha(0.72)),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn drafts_column(
    ui: &Ui,
    state: &AppState,
    scope: &SessionScope,
    pad: &SessionPad,
    k: &rune_kit_core::Kit,
    split_capable: bool,
    split_view: bool,
    grow_weight: f32,
) -> El {
    let pad_x = 16.;
    let session_id = scope.session_id;
    let draft = pad.active_draft();
    let mut column = col()
        .key("scratchpad-drafts-pane")
        .flex_basis(0.)
        .grow(grow_weight)
        .min_w(0.)
        .min_h(0.)
        .pt(8.)
        .gap(8.);
    column = if split_view {
        column.h_full()
    } else {
        column.w_full()
    };
    column = column
        .child(drafts_tab_strip(
            ui,
            scope,
            pad,
            pad_x,
            split_capable,
            split_view,
        ))
        .child(draft_toolbar(
            ui,
            session_id,
            draft,
            k,
            pad_x,
            split_capable,
        ));

    if state.scratchpad.drop_hover {
        column = column.child(
            row()
                .key("scratchpad-drop-banner")
                .mx(pad_x)
                .px(12.)
                .h(30.)
                .gap(6.)
                .center_y()
                .radius(7.)
                .fill(ui.accent.alpha(0.14))
                .border(1., ui.accent.alpha(0.5))
                .child(symbol(&IMPORT, 14., ui.accent))
                .child(
                    text(tr!(ui, "scratchpad.dropHint"))
                        .font(label_font(12., 600.))
                        .color(ui.accent),
                ),
        );
    }

    column = column.child(match draft.mode {
        Mode::Edit => draft_editor_pane(ui, state, session_id, draft, k, pad_x),
        Mode::Preview => draft_preview_pane(ui, state, session_id, draft, k, pad_x),
    });

    if let Some(att_bar) = attachments_bar(ui, state, session_id, draft, pad_x) {
        column = column.child(att_bar);
    }

    column.child(draft_footer(
        ui,
        state,
        session_id,
        draft,
        pad_x,
        split_capable,
    ))
}

fn split_divider(ui: &Ui, session_id: usize) -> El {
    el().key("scratchpad-split-divider")
        .w(9.)
        .mx(-4.)
        .h_full()
        .motion(Spring::NONE)
        .center()
        .hover(ui.accent.alpha(0.16))
        .press(ui.accent.alpha(0.22))
        .cursor(rune::Cursor::ResizeColumn)
        .preserve_focus_on_press(true)
        .help(tr!(ui, "scratchpad.splitResize"))
        .on_drag(move |s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
            s.scratchpad.resize_split(session_id, drag);
        })
        .child(el().w(1.).h_full().fill(ui.hairline))
}

pub(super) fn view(
    ui: &Ui,
    state: &AppState,
    main_width: f32,
    overlays: &mut Vec<El>,
) -> Option<El> {
    let scope = state.focused_scratchpad_scope()?;
    if !state.scratchpad.is_open(scope.session_id) {
        return None;
    }
    let k = ui_kit(ui);
    push_zoom_overlay(ui, state, &k, overlays);

    let pad = state.scratchpad.pad(scope.session_id);
    let notes = state.scratchpad.notes_for(&scope);
    let unread = state.scratchpad.unread_for(&scope);
    let active_note = state.scratchpad.active_note_for(&scope);
    let split_capable = main_width >= SPLIT_MIN_WIDTH;

    let content = if split_capable {
        match pad.layout {
            WideLayout::MessagesOnly => {
                messages_column(ui, state, &scope, &notes, active_note, &k, true, false, 1.0)
            }
            WideLayout::DraftsOnly => drafts_column(ui, state, &scope, pad, &k, true, false, 1.0),
            WideLayout::Split => {
                let left_ratio = pad.split_ratio;
                row()
                    .key("scratchpad-split")
                    .w_full()
                    .flex_basis(0.)
                    .grow(1.)
                    .min_h(0.)
                    .min_w(0.)
                    .on_layout(|s: &mut AppState, r| s.scratchpad.split_width = r[2])
                    .child(messages_column(
                        ui,
                        state,
                        &scope,
                        &notes,
                        active_note,
                        &k,
                        true,
                        true,
                        left_ratio,
                    ))
                    .child(split_divider(ui, scope.session_id))
                    .child(drafts_column(
                        ui,
                        state,
                        &scope,
                        pad,
                        &k,
                        true,
                        true,
                        1.0 - left_ratio,
                    ))
            }
        }
    } else {
        match pad.pane {
            Pane::Messages => messages_column(
                ui,
                state,
                &scope,
                &notes,
                active_note,
                &k,
                false,
                false,
                1.0,
            ),
            Pane::Drafts => drafts_column(ui, state, &scope, pad, &k, false, false, 1.0),
        }
    };

    Some(
        col()
            .key("tab-scratchpad-layer")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(ui.panel_bg)
            .accepts_drag(|s: &AppState, paths| s.accepts_scratchpad_drop(paths))
            .on_drop_hover(|s: &mut AppState, over, _: &mut Tx| s.scratchpad.drop_hover = over)
            .on_drop_files(|s: &mut AppState, files, _: &mut Tx| {
                s.drop_scratchpad_files(files.to_vec())
            })
            .child(workspace_bar(
                ui,
                state,
                &scope,
                notes.len(),
                unread,
                split_capable,
                &k,
            ))
            .child(content),
    )
}
