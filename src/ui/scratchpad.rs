//! Right-drawer Markdown Scratchpad UI built on official `rune_kit_core` components
//! (`Markdown`, `Note`, `TextArea`, `SegmentedControl`, `ImageZoom`/`Preview`).

use super::*;
use crate::scratchpad::{AttachmentStatus, Mode};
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

fn toggle_task_checkbox(source: &str, offset: usize, checked: bool) -> Option<String> {
    let bytes = source.as_bytes();
    if bytes.get(offset) != Some(&b'[') || bytes.get(offset + 2) != Some(&b']') {
        return None;
    }
    let mark = if checked { "x" } else { " " };
    let mut updated = String::with_capacity(source.len());
    updated.push_str(&source[..offset + 1]);
    updated.push_str(mark);
    updated.push_str(&source[offset + 2..]);
    Some(updated)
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

fn collect_preview_images(state: &AppState) -> HashMap<String, rune::Image> {
    let mut resolved = HashMap::new();
    let src = &state.scratchpad.edit.text;
    #[cfg(unix)]
    for img_src in retty_daemon::notes::extract_local_images(src) {
        if let Some(img) = state.scratchpad.resolve_image(&img_src) {
            resolved.insert(img_src, img);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = src;
    }
    for att in &state.scratchpad.attachments {
        if !att.is_image {
            continue;
        }
        if let Some(source) = att.source_path.to_str()
            && let Some(img) = state.scratchpad.resolve_image(source)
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

fn toolbar(ui: &Ui, state: &AppState, k: &rune_kit_core::Kit) -> El {
    let selected = match state.scratchpad.mode {
        Mode::Preview => 0,
        Mode::Edit => 1,
    };
    let mode_switch = SegmentedControl::new(
        &[tr!(ui, "scratchpad.preview"), tr!(ui, "scratchpad.edit")],
        Some(selected),
    )
    .fit()
    .on_pick(|s: &mut AppState, idx, _| {
        s.scratchpad.mode = if idx == 0 { Mode::Preview } else { Mode::Edit };
        if s.scratchpad.mode == Mode::Preview {
            s.scratchpad.prefetch_active_note_images();
        }
    })
    .build(k)
    .key("scratchpad-mode");

    let copy_text = state.scratchpad.edit.text.clone();
    let setup_active = state.scratchpad.setup_open;

    row()
        .key("scratchpad-toolbar")
        .w_full()
        .px(18.)
        .gap(6.)
        .center_y()
        .child(mode_switch)
        .child(el().grow(1.))
        .child(
            button(ui, row())
                .key("scratchpad-setup-toggle")
                .role("button")
                .label(tr!(ui, "scratchpad.setupAgent"))
                .help(tr!(ui, "scratchpad.setupAgentHelp"))
                .h(28.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(7.)
                .fill(if setup_active {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .on_press(|s: &mut AppState| s.scratchpad.setup_open = !s.scratchpad.setup_open)
                .child(symbol(
                    &PROMPT,
                    13.5,
                    if setup_active { ui.accent } else { ui.muted },
                ))
                .child(
                    text(tr!(ui, "scratchpad.setupAgent"))
                        .font(label_font(11.5, 600.))
                        .color(if setup_active {
                            ui.accent
                        } else {
                            ui.foreground
                        }),
                ),
        )
        .child(glyph_button(
            ui,
            "scratchpad-new",
            tr!(ui, "scratchpad.newDraft"),
            &PLUS,
            |s, _| s.scratchpad.new_draft(),
        ))
        .child(glyph_button(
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
        ))
}

fn setup_card(ui: &Ui) -> El {
    let prompt_copy = crate::scratchpad::agent_onboarding_prompt(ui.messages);
    #[cfg(unix)]
    let skill_copy = retty_daemon::skill::SKILL_MD.to_owned();
    let mut actions = row()
        .w_full()
        .gap(6.)
        .center_y()
        .flex_wrap()
        .child(
            text_button(
                ui,
                "scratchpad-setup-inject",
                tr!(ui, "scratchpad.setupInject"),
                true,
                |s, _| s.inject_agent_setup_prompt(),
            )
            .h(28.)
            .px(10.),
        )
        .child(
            text_button(
                ui,
                "scratchpad-setup-copy",
                tr!(ui, "scratchpad.setupCopy"),
                false,
                move |s, tx| {
                    tx.copy(prompt_copy.clone());
                    s.acknowledge(tr!("scratchpad.setupCopied"));
                },
            )
            .h(28.)
            .px(10.),
        );
    #[cfg(unix)]
    {
        actions = actions.child(
            text_button(
                ui,
                "scratchpad-copy-skill",
                tr!(ui, "scratchpad.copySkill"),
                false,
                move |s, tx| {
                    tx.copy(skill_copy.clone());
                    s.acknowledge(tr!("scratchpad.skillCopied"));
                },
            )
            .h(28.)
            .px(10.),
        );
    }
    col()
        .key("scratchpad-setup-card")
        .mx(18.)
        .px(12.)
        .py(10.)
        .gap(8.)
        .radius(9.)
        .fill(ui.raised)
        .border(1., ui.accent.alpha(0.28))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(6.)
                .child(symbol(&PROMPT, 14., ui.accent))
                .child(
                    text(tr!(ui, "scratchpad.setupTitle"))
                        .font(label_font(12.5, 650.))
                        .color(ui.foreground)
                        .grow(1.),
                )
                .child(
                    glyph_button(
                        ui,
                        "scratchpad-setup-close",
                        tr!(ui, "form.close"),
                        &CLOSE,
                        |s, _| s.scratchpad.setup_open = false,
                    )
                    .size(22., 22.),
                ),
        )
        .child(
            text(tr!(ui, "scratchpad.setupBody"))
                .font(label_font(12., 450.))
                .color(ui.muted),
        )
        .child(actions)
}

fn notes_strip(ui: &Ui, state: &AppState) -> Option<El> {
    if state.scratchpad.notes.is_empty() {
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
    for (idx, note) in state.scratchpad.notes.iter().enumerate() {
        let selected = state.scratchpad.active_note.as_deref() == Some(note.id.as_str());
        let id = note.id.clone();
        let delete_id = note.id.clone();
        let mut chip = button(ui, row())
            .key(format!("scratchpad-note-{idx}"))
            .role("button")
            .label(note.title.clone())
            .help(format!("{} · {}", note.machine, note.title))
            .h(26.)
            .max_w(190.)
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
            .on_press(move |s: &mut AppState| s.scratchpad.select_note(&id));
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
                    .on_press(move |s: &mut AppState| s.scratchpad.delete_note(&delete_id))
                    .child(symbol(&CLOSE, 11., ui.muted)),
            );
        strip = strip.child(chip);
    }
    Some(
        row()
            .w_full()
            .px(18.)
            .gap(6.)
            .center_y()
            .child(strip)
            .child(
                glyph_button(
                    ui,
                    "scratchpad-clear-notes",
                    tr!(ui, "scratchpad.clearNotes"),
                    &TRASH,
                    |s, _| s.scratchpad.clear_notes(),
                )
                .size(26., 26.),
            ),
    )
}

fn preview_pane(ui: &Ui, state: &AppState, k: &rune_kit_core::Kit, overlays: &mut Vec<El>) -> El {
    let source = state.scratchpad.edit.text.trim();
    if source.is_empty() {
        return col()
            .key("scratchpad-empty")
            .w_full()
            .grow(1.)
            .min_h(0.)
            .px(24.)
            .center()
            .gap(10.)
            .child(symbol(&DOCUMENT, 28., ui.faint))
            .child(
                text(tr!(ui, "scratchpad.emptyTitle"))
                    .font(label_font(14., 650.))
                    .color(ui.foreground),
            )
            .child(
                text(tr!(ui, "scratchpad.emptyBody"))
                    .font(label_font(12.5, 450.))
                    .color(ui.muted),
            )
            .child(
                row()
                    .mt(4.)
                    .gap(8.)
                    .center()
                    .child(
                        text_button(
                            ui,
                            "scratchpad-start-edit",
                            tr!(ui, "scratchpad.startWriting"),
                            true,
                            |s, _| s.scratchpad.mode = Mode::Edit,
                        )
                        .h(30.)
                        .px(12.),
                    )
                    .child(
                        text_button(
                            ui,
                            "scratchpad-empty-setup",
                            tr!(ui, "scratchpad.setupAgent"),
                            false,
                            |s, _| s.scratchpad.setup_open = true,
                        )
                        .h(30.)
                        .px(12.),
                    ),
            );
    }

    let images = collect_preview_images(state);
    let raw = state.scratchpad.edit.text.as_str();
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
            .on_task(|s: &mut AppState, _block, offset, checked| {
                if let Some(updated) =
                    toggle_task_checkbox(&s.scratchpad.edit.text, offset, checked)
                {
                    s.scratchpad.edit = TextEdit::new(&updated);
                }
            })
            .build(k)
    };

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

    let mut content = col().w_full().px(18.).py(10.).gap(8.);
    if let Some(note) = state.scratchpad.active_note_ref() {
        let mut meta = row().w_full().gap(8.).center_y();
        let source_session = note.session_id.as_deref().and_then(|sid| {
            state
                .sessions
                .iter()
                .find(|s| s.daemon_id().map(|id| id.to_string()).as_deref() == Some(sid))
        });
        let source_badge = if let Some(sess) = source_session {
            let sess_id = sess.id;
            let page_id = sess.page_id.clone();
            let label = ui
                .titles
                .get(&sess_id)
                .map(|t| format!("{} · {t}", note.machine))
                .unwrap_or_else(|| note.machine.clone());
            button(ui, row())
                .key("scratchpad-source-session")
                .role("button")
                .label(label.clone())
                .px(6.)
                .h(20.)
                .center()
                .radius(5.)
                .fill(ui.raised)
                .on_press(move |s: &mut AppState| {
                    s.select_page(&page_id);
                    s.activate_terminal(sess_id);
                })
                .child(text(label).font(label_font(10.5, 550.)).color(ui.muted))
        } else {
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
                )
        };
        meta = meta
            .child(
                text(note.title.clone())
                    .font(label_font(12., 600.))
                    .color(ui.muted)
                    .min_w(0.)
                    .grow(1.)
                    .truncate_fade(),
            )
            .child(source_badge);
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
        content = content
            .child(meta)
            .child(el().w_full().h(1.).fill(ui.hairline));
    }

    col()
        .key("scratchpad-preview")
        .w_full()
        .flex_basis(0.)
        .grow(1.)
        .min_h(0.)
        .scroll(rune::ScrollSpec::default())
        .child(content.child(rendered))
}

fn editor_pane(ui: &Ui, state: &AppState, k: &rune_kit_core::Kit) -> El {
    let mut chrome_reserve = 250.;
    if state.scratchpad.setup_open {
        chrome_reserve += 120.;
    }
    if !state.scratchpad.notes.is_empty() {
        chrome_reserve += 36.;
    }
    if !state.scratchpad.attachments.is_empty() {
        chrome_reserve += 44.;
    }
    let max_h = (ui.panel.height - chrome_reserve).max(96.);
    let area = TextArea::new(&state.scratchpad.edit)
        .plain()
        .width(None)
        .rows(4)
        .max_height(max_h)
        .scroll_bar(true)
        .return_inserts_newline(true)
        .label(tr!(ui, "scratchpad.title"))
        .placeholder(tr!(ui, "scratchpad.placeholder"))
        .on_edit(|s: &mut AppState| &mut s.scratchpad.edit)
        .on_submit(|s: &mut AppState, _| s.inject_scratchpad())
        .build(k)
        .key("scratchpad-editor");

    col()
        .key("scratchpad-editor-wrap")
        .w_full()
        .flex_basis(0.)
        .grow(1.)
        .min_h(0.)
        .px(18.)
        .py(6.)
        .child(
            col()
                .w_full()
                .flex_basis(0.)
                .grow(1.)
                .min_h(0.)
                .px(4.)
                .py(4.)
                .radius(9.)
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

fn attachments_bar(ui: &Ui, state: &AppState) -> Option<El> {
    if state.scratchpad.attachments.is_empty() {
        return None;
    }
    let mut bar = row()
        .key("scratchpad-attachments")
        .w_full()
        .px(18.)
        .gap(6.)
        .flex_wrap()
        .center_y();
    let active_host = &state.config.active_page().machine_id;
    for att in &state.scratchpad.attachments {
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
            .on_press(move |s: &mut AppState| s.scratchpad.insert_attachment_into_draft(id))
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

fn footer(ui: &Ui, state: &AppState) -> El {
    let auto_file = state.scratchpad.edit.text.len() > crate::scratchpad::LONG_DRAFT_BYTES;
    let as_file = state.scratchpad.effective_as_file();
    let shortcut = if cfg!(target_os = "macos") {
        "⌘↵"
    } else {
        "Ctrl+↵"
    };
    let mut bar = row()
        .key("scratchpad-footer")
        .w_full()
        .px(18.)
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
                .on_press(|s: &mut AppState| {
                    s.scratchpad.deliver_as_file = !s.scratchpad.deliver_as_file;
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
        )
        .child(el().grow(1.));
    if state.scratchpad.wide {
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

pub(super) fn body(ui: &Ui, state: &AppState, overlays: &mut Vec<El>) -> El {
    let k = ui_kit(ui);
    let mut root = col()
        .key("scratchpad-body")
        .w_full()
        .flex_basis(0.)
        .grow(1.)
        .min_h(0.)
        .gap(8.)
        .accepts_drag(|s: &AppState, paths| s.accepts_scratchpad_drop(paths))
        .on_drop_hover(|s: &mut AppState, over, _: &mut Tx| s.scratchpad.drop_hover = over)
        .on_drop_files(|s: &mut AppState, files, _: &mut Tx| {
            s.drop_scratchpad_files(files.to_vec())
        })
        .child(toolbar(ui, state, &k));
    if state.scratchpad.setup_open {
        root = root.child(setup_card(ui));
    }
    if let Some(strip) = notes_strip(ui, state) {
        root = root.child(strip);
    }
    if state.scratchpad.drop_hover {
        root = root.child(
            row()
                .key("scratchpad-drop-banner")
                .mx(18.)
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
    root = root.child(match state.scratchpad.mode {
        Mode::Preview => preview_pane(ui, state, &k, overlays),
        Mode::Edit => editor_pane(ui, state, &k),
    });
    if let Some(att_bar) = attachments_bar(ui, state) {
        root = root.child(att_bar);
    }
    root.child(footer(ui, state))
}
