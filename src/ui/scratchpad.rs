//! Tab-owned Causal Timeline Scratchpad embedded natively below the tab bar.
//! Built on official `rune_kit_core` components (`Markdown`, `Note`, `TextArea`,
//! `SegmentedControl`) paired with an interactive full-viewport Lightbox for
//! zoomable/draggable AI images and Mermaid diagrams.
//!
//! Each terminal tab owns ONE unified chronological Timeline (`#1 → #2 → #3 → ○ #4`)
//! where every turn causally pairs the user's message with the Agent's rendered Markdown
//! reply, navigated via a collapsible left Timeline Spine (with pinning/filtering) and
//! anchored by one clean advancing Composer.

use super::*;
use crate::scratchpad::editor::MarkdownAction;
use crate::scratchpad::{
    AttachmentStatus, Composer, Mode, SPLIT_MIN_WIDTH, SessionPad, SessionScope, StoredNote,
    TimelineLayout, TimelineStep, ZoomContent,
};
use rune_kit_core::{Markdown, MarkdownStyle, Note, SegmentedControl, TextArea};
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

fn has_mermaid_blocks(src: &str) -> bool {
    src.lines()
        .any(|line| line.trim_start().starts_with("```mermaid"))
}

fn mermaid_svg_for(source: &str, k: &rune_kit_core::Kit) -> Option<String> {
    let style = MarkdownStyle::from_kit(k);
    rune_kit_core::mermaid::svg(source, &style)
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

fn collect_composer_images(state: &AppState, composer: &Composer) -> HashMap<String, rune::Image> {
    let mut resolved = HashMap::new();
    #[cfg(unix)]
    for img_src in retty_daemon::notes::extract_local_images(&composer.edit.text) {
        if let Some(pic) = state.scratchpad.resolve_composer_image(composer, &img_src) {
            resolved.insert(img_src, pic);
        }
    }
    for att in &composer.attachments {
        if !att.is_image {
            continue;
        }
        if let Some(source) = att.source_path.to_str()
            && let Some(img) = state.scratchpad.resolve_composer_image(composer, source)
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

fn lightbox_pill_button(
    ui: &Ui,
    key: &'static str,
    label: String,
    active: bool,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let white = rune::Color::srgb_u8(255, 255, 255);
    let fg = if active {
        white
    } else {
        rune::Color::srgb_u8(235, 240, 248).alpha(0.92)
    };
    button(ui, row())
        .key(key)
        .role("button")
        .label(label.clone())
        .h(26.)
        .px(8.)
        .center()
        .radius(13.)
        .fill(if active {
            ui.accent.alpha(0.32)
        } else {
            white.alpha(0.08)
        })
        .hover_fill(white.alpha(0.16))
        .on_press(action)
        .child(text(label).font(label_font(11.5, 620.).mono()).color(fg))
}

fn push_zoom_overlay(ui: &Ui, state: &AppState, k: &rune_kit_core::Kit, overlays: &mut Vec<El>) {
    let Some(target) = &state.scratchpad.zoom_target else {
        return;
    };
    let white = rune::Color::srgb_u8(255, 255, 255);
    let chrome_bg = rune::Color::srgb_u8(18, 21, 27);
    let full_w = ui.panel.width.max(1.0);
    let full_h = (ui.panel.height + ui.panel.chrome.top).max(1.0);
    let natural_opt = match &target.content {
        ZoomContent::Image(img) => img
            .intrinsic_size()
            .or_else(|| img.size().map(|[w, h]| [w as f32, h as f32])),
        ZoomContent::Mermaid { .. } => Some([900.0, 620.0]),
    };
    state
        .scratchpad
        .lightbox
        .sync_metrics([full_w, full_h], natural_opt);
    let natural = natural_opt.unwrap_or([640.0, 480.0]);

    let [x, y, w, h] = state.scratchpad.lightbox.image_rect();
    let pct = state.scratchpad.lightbox.level_percent();
    let dragging = state.scratchpad.lightbox.dragging();
    let fit_pct = (state.scratchpad.lightbox.fit_scale() * 100.0).round() as u32;

    let media_inner = match &target.content {
        ZoomContent::Image(img) => el().w_full().h_full().pixels(img.pixels()),
        ZoomContent::Mermaid { source } => {
            let fenced = format!("```mermaid\n{source}\n```");
            col()
                .w_full()
                .h_full()
                .px(16.)
                .py(16.)
                .center()
                .child(Markdown::new(&fenced).build(k))
        }
    };

    let media_layer = col()
        .key("image-preview-canvas")
        .inert()
        .absolute(x, y)
        .size(w, h)
        .radius(8.)
        .clip_rounded(8.)
        .fill(ui.panel_bg.alpha(0.96))
        .border(1., white.alpha(0.16))
        .child(media_inner);

    let title = if target.alt.is_empty() {
        target.src.as_str()
    } else {
        target.alt.as_str()
    };
    let caption = row()
        .inert()
        .absolute(0., ui.panel.chrome.top.max(10.0))
        .w_full()
        .h(30.)
        .center()
        .child(
            row()
                .h(28.)
                .max_w((full_w - 48.).max(160.))
                .px(12.)
                .gap(8.)
                .center_y()
                .radius(14.)
                .fill(chrome_bg.alpha(0.88))
                .border(1., white.alpha(0.14))
                .child(
                    text(title)
                        .font(label_font(11.5, 600.))
                        .color(rune::Color::srgb_u8(240, 244, 250).alpha(0.94))
                        .min_w(0.)
                        .shrink()
                        .truncate_fade(),
                )
                .child(
                    text(format!("{} × {}", natural[0].round(), natural[1].round()))
                        .font(label_font(10.5, 550.).mono())
                        .color(rune::Color::srgb_u8(186, 196, 212).alpha(0.82)),
                ),
        );

    let mut pill = row()
        .key("image-preview-controls")
        .h(38.)
        .px(10.)
        .gap(5.)
        .center_y()
        .radius(19.)
        .fill(chrome_bg.alpha(0.94))
        .border(1., white.alpha(0.16))
        .on_drag(|_: &mut AppState, _: &mut Drag, _: &mut Tx| {})
        .child(lightbox_pill_button(
            ui,
            "image-preview-zoom-out",
            "−".to_owned(),
            false,
            |s, _| s.scratchpad.lightbox.zoom_out(),
        ))
        .child(lightbox_pill_button(
            ui,
            "image-preview-zoom-level",
            format!("{pct}%"),
            false,
            |s, _| s.scratchpad.lightbox.zoom_fit(),
        ))
        .child(lightbox_pill_button(
            ui,
            "image-preview-zoom-in",
            "+".to_owned(),
            false,
            |s, _| s.scratchpad.lightbox.zoom_in(),
        ))
        .child(el().w(1.).h(16.).mx(2.).fill(white.alpha(0.16)))
        .child(lightbox_pill_button(
            ui,
            "lightbox-fit",
            tr!(ui, "scratchpad.lightboxFit").to_owned(),
            pct.abs_diff(fit_pct) <= 1,
            |s, _| s.scratchpad.lightbox.zoom_fit(),
        ))
        .child(lightbox_pill_button(
            ui,
            "lightbox-actual",
            tr!(ui, "scratchpad.lightboxActual").to_owned(),
            pct == 100,
            |s, _| s.scratchpad.lightbox.zoom_actual(),
        ));

    if full_w >= 720.0 {
        pill = pill
            .child(el().w(1.).h(16.).mx(2.).fill(white.alpha(0.16)))
            .child(
                text(tr!(ui, "scratchpad.lightboxControlsHint"))
                    .font(label_font(10.8, 500.))
                    .color(rune::Color::srgb_u8(196, 206, 220).alpha(0.80))
                    .px(4.),
            );
    }

    pill = pill.child(
        button(ui, row())
            .key("image-preview-close")
            .role("button")
            .label(tr!(ui, "scratchpad.lightboxClose"))
            .size(26., 26.)
            .center()
            .radius(13.)
            .fill(white.alpha(0.10))
            .hover_fill(white.alpha(0.20))
            .on_press(|s: &mut AppState| s.scratchpad.close_zoom())
            .child(symbol(&CLOSE, 13., rune::Color::srgb_u8(245, 248, 252))),
    );

    let bottom_bar = row()
        .absolute(0., (full_h - 60.).max(0.))
        .w_full()
        .h(46.)
        .center()
        .child(pill);

    let overlay = col()
        .key("image-preview")
        .absolute(0., 0.)
        .size(full_w, full_h)
        .clip_rounded(0.)
        .fill(rune::Color::srgb_u8(8, 10, 14).alpha(0.88))
        .focusable(true)
        .cursor(if dragging {
            rune::Cursor::Grabbing
        } else {
            rune::Cursor::Grab
        })
        .on_drag(|s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
            if s.scratchpad.lightbox.on_drag(drag) {
                s.scratchpad.close_zoom();
            }
        })
        .on_wheel(|s: &mut AppState, ev: WheelEvent, _: &mut Tx| {
            s.scratchpad.lightbox.on_wheel(ev);
            true
        })
        .on_magnify(|s: &mut AppState, ev: rune::MagnifyEvent, _: &mut Tx| {
            s.scratchpad.lightbox.on_magnify(ev);
            true
        })
        .on_key(|s: &mut AppState, ev: &KeyEvent, _: &mut Tx| {
            if let Some(close) = s.scratchpad.lightbox.on_key(ev) {
                if close {
                    s.scratchpad.close_zoom();
                }
                return true;
            }
            false
        })
        .child(media_layer)
        .child(caption)
        .child(bottom_bar);

    overlays.push(overlay);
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

#[allow(clippy::too_many_arguments)]
fn workspace_bar(
    ui: &Ui,
    state: &AppState,
    scope: &SessionScope,
    steps: &[TimelineStep],
    unread: usize,
    split_capable: bool,
    docked: bool,
    k: &rune_kit_core::Kit,
) -> El {
    let pad = state.scratchpad.pad(scope.session_id);
    let step_count = steps.len();
    let scope_for_switch = scope.clone();
    let session_id = scope.session_id;

    let mut bar = row()
        .key("scratchpad-workspace-bar")
        .w_full()
        .h(40.)
        .px(14.)
        .gap(8.)
        .center_y()
        .border_sides([0., 0., 1., 0.], ui.hairline);

    if split_capable && pad.layout != TimelineLayout::Split {
        let spine_label = if unread > 0 {
            format!("{} ({unread})", tr!(ui, "scratchpad.timelineTitle"))
        } else if step_count > 0 {
            format!("{} ({step_count})", tr!(ui, "scratchpad.timelineTitle"))
        } else {
            tr!(ui, "scratchpad.timelineTitle").to_owned()
        };
        bar =
            bar.child(
                button(ui, row())
                    .key("scratchpad-toggle-spine")
                    .role("button")
                    .label(tr!(ui, "scratchpad.toggleSpine"))
                    .help(tr!(ui, "scratchpad.toggleSpine"))
                    .h(26.)
                    .px(9.)
                    .gap(5.)
                    .center_y()
                    .radius(7.)
                    .fill(if pad.spine_open {
                        ui.selected_bg
                    } else {
                        ui.raised
                    })
                    .border(
                        1.,
                        if pad.spine_open {
                            ui.accent.alpha(0.35)
                        } else {
                            ui.hairline
                        },
                    )
                    .on_press(move |s: &mut AppState| s.scratchpad.toggle_spine(session_id))
                    .child(el().size(6.5, 6.5).radius(4.).fill(if unread > 0 {
                        ui.accent
                    } else if pad.spine_open {
                        ui.online
                    } else {
                        ui.faint
                    }))
                    .child(text(spine_label).font(label_font(11.5, 600.)).color(
                        if pad.spine_open {
                            ui.foreground
                        } else {
                            ui.muted
                        },
                    )),
            );
    }

    let switcher = if split_capable {
        let advance = tr!(ui, "scratchpad.layoutAdvance");
        let split = tr!(ui, "scratchpad.layoutSplit");
        let stream = tr!(ui, "scratchpad.layoutStream");
        let selected = match pad.layout {
            TimelineLayout::Advance => 0,
            TimelineLayout::Split => 1,
            TimelineLayout::Stream => 2,
        };
        SegmentedControl::new(&[advance, split, stream], Some(selected))
            .fit()
            .on_pick(move |s: &mut AppState, idx, _| {
                let layout = match idx {
                    1 => TimelineLayout::Split,
                    2 => TimelineLayout::Stream,
                    _ => TimelineLayout::Advance,
                };
                s.scratchpad.set_layout(&scope_for_switch, layout);
                s.focus_requested = layout != TimelineLayout::Stream;
            })
            .build(k)
            .key("scratchpad-layout-switch")
    } else {
        let advance = tr!(ui, "scratchpad.layoutAdvance");
        let stream = tr!(ui, "scratchpad.layoutStream");
        let selected = if pad.layout == TimelineLayout::Stream {
            1
        } else {
            0
        };
        SegmentedControl::new(&[advance, stream], Some(selected))
            .fit()
            .on_pick(move |s: &mut AppState, idx, _| {
                let layout = if idx == 1 {
                    TimelineLayout::Stream
                } else {
                    TimelineLayout::Advance
                };
                s.scratchpad.set_layout(&scope_for_switch, layout);
                s.focus_requested = layout != TimelineLayout::Stream;
            })
            .build(k)
            .key("scratchpad-layout-switch")
    };

    bar = bar.child(switcher).child(el().grow(1.));

    if (pad.layout != TimelineLayout::Stream || pad.pinned_only)
        && let Some(step) = steps.iter().rev().find(|step| step.unread)
    {
        let target = scope.clone();
        let key = step.key.clone();
        let label = tr!(ui, "scratchpad.jumpUnread", count = unread);
        bar = bar.child(
            button(ui, row())
                .key("scratchpad-jump-unread")
                .role("button")
                .label(label.clone())
                .h(24.)
                .px(8.)
                .center_y()
                .radius(6.)
                .fill(ui.accent.alpha(0.12))
                .preserve_focus_on_press(true)
                .on_press(move |s: &mut AppState| {
                    let pad = s.scratchpad.pad_mut(target.session_id);
                    if pad.layout == TimelineLayout::Stream {
                        pad.layout = TimelineLayout::Advance;
                        pad.pinned_only = false;
                    }
                    s.scratchpad.select_step(&target, &key);
                })
                .child(text(label).font(label_font(11., 600.)).color(ui.accent)),
        );
    }

    if let Some(agent) = state.scratchpad.agent_for_scope(scope) {
        let dot_color = if agent.checks.is_empty() {
            ui.faint
        } else if agent.fail_count() > 0 {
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
        let badge_text = if split_capable {
            format!("{} · {mode_label}", agent.name)
        } else {
            agent.name.clone()
        };
        bar = bar.child(
            button(ui, row())
                .key("scratchpad-agent-badge")
                .role("button")
                .label(badge_text.clone())
                .h(24.)
                .max_w(if split_capable { 220. } else { 96. })
                .min_w(0.)
                .shrink()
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

    let split_group_pane = state
        .active_group()
        .filter(|g| g.members.len() > 1)
        .and_then(|_| session_label(ui, state, scope.session_id));
    if let Some(pane_name) = split_group_pane {
        bar = bar.child(
            row()
                .key("scratchpad-bound-pane")
                .h(24.)
                .max_w(180.)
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

    let dock_label = if docked {
        tr!(ui, "scratchpad.dockFull")
    } else {
        tr!(ui, "scratchpad.dockSide")
    };
    bar = bar.child(
        glyph_button(
            ui,
            "scratchpad-dock-btn",
            dock_label,
            if docked { &EXPAND } else { &SPLIT },
            move |s, _| {
                if docked {
                    s.open_scratchpad();
                } else {
                    s.open_scratchpad_dock();
                }
            },
        )
        .size(26., 26.),
    );

    bar
}

/// Left vertical Timeline Spine threading `#1 → #2 → #3 → ○ #4` with pinning and instant jump.
fn timeline_spine(
    ui: &Ui,
    scope: &SessionScope,
    pad: &SessionPad,
    steps: &[TimelineStep],
    selected_key: Option<&str>,
) -> El {
    let pinned_count = steps.iter().filter(|s| s.pinned).count();
    let visible: Vec<&TimelineStep> = if pad.pinned_only {
        steps.iter().filter(|s| s.pinned).collect()
    } else {
        steps.iter().collect()
    };

    let mut header = row()
        .w_full()
        .h(34.)
        .px(12.)
        .gap(6.)
        .center_y()
        .border_sides([0., 0., 1., 0.], ui.hairline)
        .child(
            text(if steps.is_empty() {
                tr!(ui, "scratchpad.timelineTitle").to_owned()
            } else {
                tr!(ui, "scratchpad.timelineSteps", count = steps.len())
            })
            .font(label_font(11.5, 650.))
            .color(ui.muted)
            .min_w(0.)
            .grow(1.)
            .truncate_fade(),
        );

    if pinned_count > 0 || pad.pinned_only {
        let filter_scope = scope.clone();
        header = header.child(
            button(ui, row())
                .key("scratchpad-filter-pinned")
                .role("button")
                .label(tr!(ui, "scratchpad.filterPinned"))
                .help(tr!(ui, "scratchpad.filterPinned"))
                .h(22.)
                .px(6.)
                .gap(3.)
                .center_y()
                .radius(5.)
                .fill(if pad.pinned_only {
                    ui.accent.alpha(0.18)
                } else {
                    ui.raised
                })
                .on_press(move |s: &mut AppState| s.scratchpad.toggle_pinned_only(&filter_scope))
                .child(
                    text(format!("★ {pinned_count}"))
                        .font(label_font(10.5, 650.))
                        .color(if pad.pinned_only { ui.accent } else { ui.muted }),
                ),
        );
    }

    if !steps.is_empty() {
        let scope_clear = scope.clone();
        header = header.child(
            glyph_button(
                ui,
                "scratchpad-clear-timeline",
                tr!(ui, "scratchpad.clearTimeline"),
                &CLOSE,
                move |s, _| s.scratchpad.clear_timeline_for(&scope_clear),
            )
            .size(22., 22.),
        );
    }

    let mut rail_list = col().w_full().px(8.).py(8.).gap(2.);

    if pad.pinned_only && visible.is_empty() {
        rail_list = rail_list.child(
            text(tr!(ui, "scratchpad.noPinnedSteps"))
                .font(label_font(11.5, 450.))
                .color(ui.faint)
                .w_full()
                .wrap_anywhere()
                .px(8.)
                .py(12.),
        );
    } else {
        for (pos, step) in visible.iter().enumerate() {
            let is_selected = selected_key == Some(step.key.as_str());
            let has_top = pos > 0;
            let dot_color = if step.unread {
                ui.accent
            } else if step.notes.is_empty() {
                ui.warning
            } else if step.user_text.is_some() {
                ui.online
            } else {
                ui.muted
            };
            let role_meta = if step.notes.is_empty() {
                tr!(ui, "scratchpad.stepWaitingShort").to_owned()
            } else {
                let base = if step.user_text.is_some() {
                    tr!(ui, "scratchpad.stepPairLabel")
                } else {
                    tr!(ui, "scratchpad.stepAgentOnly")
                };
                if step.notes.len() > 1 {
                    format!(
                        "{base} · {}",
                        tr!(ui, "scratchpad.stepSegments", count = step.notes.len())
                    )
                } else {
                    base.to_owned()
                }
            };
            let scope_sel = scope.clone();
            let key_sel = step.key.clone();

            let mut top_row = row().w_full().gap(5.).center_y().child(
                text(format!("#{}", step.index))
                    .font(label_font(10.5, 700.).mono())
                    .color(if is_selected { ui.accent } else { ui.muted }),
            );
            if step.pinned {
                top_row = top_row.child(text("★").font(label_font(10.5, 700.)).color(ui.warning));
            }
            if step.unread {
                top_row = top_row.child(
                    text(tr!(ui, "scratchpad.stepUnreadTag"))
                        .font(label_font(9.5, 700.))
                        .color(ui.accent)
                        .px(4.5)
                        .py(0.5)
                        .radius(4.)
                        .fill(ui.accent.alpha(0.14)),
                );
            }

            let rail = col()
                .w(14.)
                .h_full()
                .center()
                .child(el().w(1.5).h(9.).fill(if has_top {
                    ui.border
                } else {
                    rune::Color::TRANSPARENT
                }))
                .child(el().size(7.5, 7.5).radius(4.).fill(dot_color))
                .child(el().w(1.5).grow(1.).min_h(10.).fill(ui.border));

            rail_list = rail_list.child(
                button(ui, row())
                    .key(format!("scratchpad-step-{}", step.index))
                    .role("button")
                    .label(format!("#{} {}", step.index, step.summary))
                    .w_full()
                    .px(6.)
                    .py(6.)
                    .gap(7.)
                    .radius(7.)
                    .fill(if is_selected {
                        ui.selected_bg
                    } else {
                        rune::Color::TRANSPARENT
                    })
                    .hover_fill(ui.raised)
                    .border(
                        1.,
                        if is_selected {
                            ui.accent.alpha(0.35)
                        } else {
                            rune::Color::TRANSPARENT
                        },
                    )
                    .on_press(move |s: &mut AppState| {
                        s.scratchpad.select_step(&scope_sel, &key_sel)
                    })
                    .child(rail)
                    .child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .gap(2.)
                            .child(top_row)
                            .child(
                                text(step.summary.clone())
                                    .font(label_font(11.8, if is_selected { 620. } else { 520. }))
                                    .color(if is_selected { ui.foreground } else { ui.muted })
                                    .w_full()
                                    .truncate_fade(),
                            )
                            .child(text(role_meta).font(label_font(10., 500.)).color(
                                if step.notes.is_empty() {
                                    ui.warning
                                } else {
                                    ui.faint
                                },
                            )),
                    ),
            );
        }
    }

    // Active frontier node: `○ #(N+1) Next step…`
    let next_num = steps.len() + 1;
    let scope_next = scope.clone();
    let frontier_sub = if pad.composer.is_empty() {
        tr!(ui, "scratchpad.frontierReady")
    } else {
        tr!(ui, "scratchpad.frontierEditing")
    };
    let frontier_rail = col()
        .w(14.)
        .h_full()
        .center()
        .child(el().w(1.5).h(9.).fill(if visible.is_empty() {
            rune::Color::TRANSPARENT
        } else {
            ui.border
        }))
        .child(
            el().size(8., 8.)
                .radius(4.)
                .fill(ui.panel_bg)
                .border(1.5, ui.accent),
        )
        .child(el().grow(1.));

    rail_list = rail_list.child(
        button(ui, row())
            .key("scratchpad-frontier-step")
            .role("button")
            .label(tr!(ui, "scratchpad.frontierTitle", next = next_num))
            .w_full()
            .px(6.)
            .py(7.)
            .gap(7.)
            .radius(7.)
            .hover_fill(ui.raised)
            .on_press(move |s: &mut AppState| {
                if s.scratchpad.pad(scope_next.session_id).layout == TimelineLayout::Stream {
                    s.scratchpad
                        .set_layout(&scope_next, TimelineLayout::Advance);
                }
            })
            .child(frontier_rail)
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(2.)
                    .child(
                        text(tr!(ui, "scratchpad.frontierTitle", next = next_num))
                            .font(label_font(11.5, 620.))
                            .color(ui.accent)
                            .w_full()
                            .truncate_fade(),
                    )
                    .child(
                        text(frontier_sub)
                            .font(label_font(10., 500.))
                            .color(ui.faint),
                    ),
            ),
    );

    col()
        .key("scratchpad-spine")
        .w(232.)
        .h_full()
        .min_h(0.)
        .border_sides([0., 1., 0., 0.], ui.hairline)
        .child(header)
        .child(
            col()
                .w_full()
                .flex_basis(0.)
                .grow(1.)
                .min_h(0.)
                .scroll(rune::ScrollSpec::default())
                .child(rail_list),
        )
}

/// Compact horizontal step selector bar shown when the left Spine is hidden or in Split mode.
fn compact_step_strip(
    ui: &Ui,
    scope: &SessionScope,
    steps: &[TimelineStep],
    selected_key: Option<&str>,
) -> Option<El> {
    if steps.is_empty() {
        return None;
    }
    let mut strip = row()
        .key("scratchpad-step-strip")
        .scroll_x()
        .scroll_fade(rune::ScrollFade::feather(14.0))
        .min_w(0.)
        .grow(1.)
        .h(30.)
        .gap(6.)
        .center_y();
    for step in steps {
        let selected = selected_key == Some(step.key.as_str());
        let scope_sel = scope.clone();
        let key_sel = step.key.clone();
        strip = strip.child(
            button(ui, row())
                .key(format!("scratchpad-step-chip-{}", step.index))
                .role("button")
                .label(format!("#{} {}", step.index, step.summary))
                .h(24.)
                .max_w(190.)
                .px(8.)
                .gap(5.)
                .center_y()
                .radius(6.)
                .fill(if selected { ui.selected_bg } else { ui.raised })
                .border(
                    1.,
                    if selected {
                        ui.accent.alpha(0.4)
                    } else {
                        ui.hairline
                    },
                )
                .on_press(move |s: &mut AppState| s.scratchpad.select_step(&scope_sel, &key_sel))
                .child(
                    text(format!("#{}", step.index))
                        .font(label_font(10.5, 700.).mono())
                        .color(if selected { ui.accent } else { ui.muted }),
                )
                .child(
                    text(step.summary.clone())
                        .font(label_font(11., if selected { 600. } else { 500. }))
                        .color(if selected { ui.foreground } else { ui.muted })
                        .min_w(0.)
                        .shrink()
                        .truncate_fade(),
                ),
        );
    }
    Some(
        row()
            .w_full()
            .px(16.)
            .py(6.)
            .border_sides([0., 0., 1., 0.], ui.hairline)
            .child(strip),
    )
}

/// Renders one complete causal step (`#K`: User message card + Agent rendered Markdown reply).
fn step_detail_card(
    ui: &Ui,
    state: &AppState,
    scope: &SessionScope,
    step: &TimelineStep,
    k: &rune_kit_core::Kit,
    primary_view: bool,
) -> El {
    let session_id = scope.session_id;
    let key_pin = step.key.clone();
    let key_quote = step.key.clone();
    let key_del = step.key.clone();
    let scope_quote = scope.clone();
    let scope_del = scope.clone();
    let copy_text = step
        .combined_body()
        .or_else(|| step.user_text.clone())
        .unwrap_or_default();

    let suffix = if primary_view {
        String::new()
    } else {
        format!("-{}", step.index)
    };

    let mut header = row()
        .w_full()
        .gap(6.)
        .center_y()
        .child(
            text(format!("#{}", step.index))
                .font(label_font(11., 700.).mono())
                .color(ui.accent)
                .px(6.)
                .py(2.)
                .radius(5.)
                .fill(ui.accent.alpha(0.14)),
        )
        .child(
            text(step.summary.clone())
                .font(label_font(13., 650.))
                .color(ui.foreground)
                .min_w(0.)
                .grow(1.)
                .truncate_fade(),
        )
        .child(
            button(ui, row())
                .key(format!("scratchpad-pin-step{suffix}"))
                .role("button")
                .label(tr!(ui, "scratchpad.pinStep"))
                .help(tr!(ui, "scratchpad.pinStep"))
                .h(24.)
                .px(7.)
                .center()
                .radius(6.)
                .fill(if step.pinned {
                    ui.warning.alpha(0.18)
                } else {
                    ui.raised
                })
                .on_press(move |s: &mut AppState| {
                    s.scratchpad.toggle_pin_step(session_id, &key_pin)
                })
                .child(
                    text(if step.pinned { "★" } else { "☆" })
                        .font(label_font(12., 650.))
                        .color(if step.pinned { ui.warning } else { ui.muted }),
                ),
        )
        .child(
            button(ui, row())
                .key(format!("scratchpad-quote-step{suffix}"))
                .role("button")
                .label(tr!(ui, "scratchpad.quoteStep"))
                .help(tr!(ui, "scratchpad.quoteStepHelp"))
                .h(24.)
                .px(8.)
                .gap(4.)
                .center()
                .radius(6.)
                .fill(ui.raised)
                .on_press(move |s: &mut AppState| {
                    s.scratchpad
                        .quote_step_to_composer(&scope_quote, &key_quote);
                })
                .child(
                    text(tr!(ui, "scratchpad.quoteStep"))
                        .font(label_font(11., 600.))
                        .color(ui.foreground),
                ),
        )
        .child(
            glyph_button(
                ui,
                format!("scratchpad-copy-step{suffix}"),
                tr!(ui, "scratchpad.copyMessage"),
                &COPY,
                move |s, tx| {
                    tx.copy(copy_text.clone());
                    s.acknowledge(tr!("scratchpad.copied"));
                },
            )
            .size(24., 24.),
        )
        .child(
            glyph_button(
                ui,
                format!("scratchpad-delete-step{suffix}"),
                tr!(ui, "scratchpad.deleteStep"),
                &CLOSE,
                move |s, _| s.scratchpad.delete_step(&scope_del, &key_del),
            )
            .size(24., 24.),
        );

    let _ = &mut header;

    let mut body = col()
        .key(format!("scratchpad-step-card-{}", step.index))
        .w_full()
        .gap(10.)
        .child(header);

    // Causal Part 1: User's message that initiated this step.
    if let Some(user_text) = &step.user_text {
        let mut user_head = row().w_full().gap(6.).center_y().flex_wrap().child(
            text(tr!(ui, "scratchpad.roleYou"))
                .font(label_font(11., 700.))
                .color(ui.accent),
        );
        for att_name in &step.user_attachments {
            user_head = user_head.child(
                row()
                    .h(20.)
                    .px(6.)
                    .gap(4.)
                    .center_y()
                    .radius(5.)
                    .fill(ui.field_bg)
                    .border(1., ui.hairline)
                    .child(symbol(&DOCUMENT, 10.5, ui.muted))
                    .child(
                        text(att_name.clone())
                            .font(label_font(10.5, 550.))
                            .color(ui.muted),
                    ),
            );
        }
        body = body.child(
            col()
                .key(format!("scratchpad-step-user-{}", step.index))
                .w_full()
                .px(12.)
                .py(9.)
                .gap(5.)
                .radius(9.)
                .fill(ui.raised)
                .border(1., ui.hairline)
                .child(user_head)
                .child(
                    text(user_text.clone())
                        .font(label_font(12.5, 480.))
                        .color(ui.foreground)
                        .w_full()
                        .wrap_anywhere(),
                ),
        );
    }

    // Causal Part 2: Agent's full rendered Markdown reply (merging consecutive segments in one turn).
    if !step.notes.is_empty() {
        let mut agent_meta = row().w_full().gap(6.).center_y().child(
            text(tr!(ui, "scratchpad.roleAgent"))
                .font(label_font(11., 700.))
                .color(ui.online),
        );
        if step.notes.len() > 1 {
            agent_meta = agent_meta.child(
                text(tr!(ui, "scratchpad.stepSegments", count = step.notes.len()))
                    .font(label_font(10.5, 600.))
                    .color(ui.muted)
                    .px(6.)
                    .py(1.5)
                    .radius(5.)
                    .fill(ui.raised),
            );
        }
        if let Some(machine) = step
            .notes
            .last()
            .filter(|n| !n.machine.is_empty() && n.host != "local")
            .map(|n| n.machine.clone())
        {
            agent_meta = agent_meta.child(
                text(machine)
                    .font(label_font(10.5, 550.))
                    .color(ui.muted)
                    .px(6.)
                    .py(1.5)
                    .radius(5.)
                    .fill(ui.raised),
            );
        }
        #[cfg(unix)]
        {
            let total_images: usize = step.notes.iter().map(|n| n.images.len()).sum();
            if total_images > 0 {
                agent_meta = agent_meta.child(
                    row()
                        .px(6.)
                        .h(20.)
                        .gap(4.)
                        .center()
                        .radius(5.)
                        .fill(ui.accent.alpha(0.14))
                        .child(symbol(&PHOTO, 11.5, ui.accent))
                        .child(
                            text(total_images.to_string())
                                .font(label_font(10.5, 650.))
                                .color(ui.accent),
                        ),
                );
            }
        }

        let mut agent_col = col()
            .key(format!("scratchpad-step-agent-{}", step.index))
            .w_full()
            .gap(8.)
            .child(agent_meta);

        for (seg_idx, note) in step.notes.iter().enumerate() {
            if seg_idx > 0 {
                agent_col = agent_col.child(el().w_full().h(1.).fill(ui.hairline));
            }
            let images = collect_note_images(state, note);
            let raw = note.body.as_str();
            let md_key = if primary_view && seg_idx == 0 {
                "scratchpad-markdown".to_owned()
            } else if primary_view {
                format!("scratchpad-markdown-seg-{seg_idx}")
            } else if seg_idx == 0 {
                format!("scratchpad-markdown-{}", step.index)
            } else {
                format!("scratchpad-markdown-{}-{seg_idx}", step.index)
            };
            let note_id_for_task = note.id.clone();
            let zoom_hint_img = tr!(ui, "scratchpad.zoomHint").to_owned();
            let zoom_hint_diag = zoom_hint_img.clone();
            let kit_for_mermaid = k.clone();
            let rendered =
                if has_note_blocks(raw) && !has_markdown_images(raw) && !has_mermaid_blocks(raw) {
                    Note::new(raw).key(&md_key).build(k)
                } else {
                    Markdown::new(raw)
                        .key(&md_key)
                        .selectable(true)
                        .scroll_wide(true)
                        .images(move |src| images.get(src).cloned())
                        .image_frame(move |img_el, frame| {
                            let src = frame.src.to_owned();
                            let alt = frame.alt.to_owned();
                            let pic = frame.image.clone();
                            img_el
                                .cursor(rune::Cursor::ZoomIn)
                                .help(zoom_hint_img.clone())
                                .image_menu(rune::ImageMenu::new(frame.image).address(frame.src))
                                .on_press(move |s: &mut AppState, tx: &mut Tx| {
                                    s.scratchpad.open_zoom(&src, &alt, pic.clone());
                                    tx.focus("image-preview", false);
                                })
                        })
                        .diagram_frame(move |card, frame| {
                            let src = frame.source.to_owned();
                            let svg = mermaid_svg_for(frame.source, &kit_for_mermaid);
                            card.cursor(rune::Cursor::ZoomIn)
                                .help(zoom_hint_diag.clone())
                                .on_press(move |s: &mut AppState, tx: &mut Tx| {
                                    s.scratchpad.open_mermaid_zoom("Mermaid", &src, svg.clone());
                                    tx.focus("image-preview", false);
                                })
                        })
                        .on_link_tx(|_: &mut AppState, url, tx| open_safe_link(url, tx))
                        .on_task(move |s: &mut AppState, _block, offset, checked| {
                            s.scratchpad
                                .toggle_step_note_task(&note_id_for_task, offset, checked);
                        })
                        .build(k)
                };
            agent_col = agent_col.child(rendered);
        }

        body = body.child(agent_col);
    } else {
        body = body.child(
            row()
                .key(format!("scratchpad-step-waiting-{}", step.index))
                .w_full()
                .px(12.)
                .py(9.)
                .gap(8.)
                .center_y()
                .radius(8.)
                .fill(ui.warning.alpha(0.10))
                .border(1., ui.warning.alpha(0.32))
                .child(el().size(7., 7.).radius(4.).fill(ui.warning))
                .child(
                    text(tr!(ui, "scratchpad.stepWaitingDetail"))
                        .font(label_font(12., 500.))
                        .color(ui.warning)
                        .min_w(0.)
                        .grow(1.)
                        .wrap_anywhere(),
                ),
        );
    }

    body
}

/// Properly wrapped empty state (never clips horizontally against any divider or pane edge).
fn empty_timeline_view(ui: &Ui, has_agent: bool) -> El {
    let mut inner = col().w_full().max_w(440.).center().gap(10.);
    if ui.panel.height >= 590. {
        inner = inner.child(symbol(&DOCUMENT, 28., ui.faint)).child(
            text(tr!(ui, "scratchpad.timelineEmptyTitle"))
                .font(label_font(14., 650.))
                .color(ui.foreground),
        );
    }
    inner = inner.child(
        text(if has_agent {
            tr!(ui, "scratchpad.timelineEmptyBody")
        } else {
            tr!(ui, "scratchpad.timelineEmptyLocal")
        })
        .font(label_font(12., 450.))
        .color(ui.muted)
        .w_full()
        .wrap_anywhere(),
    );
    if !has_agent {
        let prompt_copy = crate::scratchpad::agent_onboarding_prompt(ui.messages);
        inner = inner.child(
            row()
                .w_full()
                .center()
                .flex_wrap()
                .gap(8.)
                .child(
                    text_button(
                        ui,
                        "scratchpad-inject-setup",
                        tr!(ui, "scratchpad.setupInject"),
                        true,
                        |s, _| s.inject_agent_setup_prompt(),
                    )
                    .h(30.)
                    .px(12.),
                )
                .child(
                    text_button(
                        ui,
                        "scratchpad-copy-setup",
                        tr!(ui, "scratchpad.setupCopy"),
                        false,
                        move |s, tx| {
                            tx.copy(prompt_copy.clone());
                            s.acknowledge(tr!("scratchpad.setupCopied"));
                        },
                    )
                    .h(30.)
                    .px(10.),
                )
                .child(
                    button(ui, row())
                        .key("scratchpad-open-skill-settings")
                        .role("button")
                        .label(tr!(ui, "scratchpad.openSkillSettings"))
                        .h(30.)
                        .px(10.)
                        .center()
                        .radius(8.)
                        .fill(ui.raised)
                        .border(1., ui.border)
                        .on_press(|s: &mut AppState| s.open_update_settings())
                        .child(
                            text(tr!(ui, "scratchpad.openSkillSettings"))
                                .font(label_font(12., 550.))
                                .color(ui.muted),
                        ),
                ),
        );
    }
    col()
        .key("scratchpad-timeline-empty")
        .w_full()
        .flex_basis(0.)
        .grow(1.)
        .min_h(0.)
        .scroll(rune::ScrollSpec::default())
        .child(col().w_full().grow(1.).px(20.).py(6.).center().child(inner))
}

#[allow(clippy::too_many_arguments)]
fn composer_toolbar(
    ui: &Ui,
    session_id: usize,
    composer: &Composer,
    composer_expanded: bool,
    prev_step_index: Option<usize>,
    k: &rune_kit_core::Kit,
    tall_split: bool,
    compact: bool,
) -> El {
    let bridge_label = match prev_step_index {
        Some(prev) => tr!(ui, "scratchpad.advanceAfter", prev = prev),
        None => tr!(ui, "scratchpad.advanceFirst").to_owned(),
    };
    let mode_switch = SegmentedControl::new(
        &[tr!(ui, "scratchpad.edit"), tr!(ui, "scratchpad.preview")],
        Some(match composer.mode {
            Mode::Edit => 0,
            Mode::Preview => 1,
        }),
    )
    .fit()
    .on_pick(move |s: &mut AppState, idx, _| {
        let preview = idx != 0;
        s.scratchpad.pad_mut(session_id).composer.mode =
            if preview { Mode::Preview } else { Mode::Edit };
        if preview {
            s.scratchpad.prefetch_composer_images(session_id);
        }
        s.focus_requested = !preview;
    })
    .build(k)
    .key("scratchpad-mode-switch");

    let mut bar = row()
        .w_full()
        .px(14.)
        .gap(5.)
        .center_y()
        .child(
            text(bridge_label)
                .font(label_font(11.5, 650.))
                .color(ui.accent)
                .min_w(0.)
                .shrink()
                .truncate_fade(),
        )
        .child(mode_switch)
        .child(
            button(ui, row())
                .key("scratchpad-attach-image")
                .role("button")
                .label(tr!(ui, "scratchpad.attachImage"))
                .help(tr!(ui, "scratchpad.pickImages"))
                .h(24.)
                .px(7.)
                .gap(4.)
                .center()
                .radius(5.)
                .fill(ui.raised)
                .border(1., ui.hairline)
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    s.open_scratchpad_file_picker(true, tx);
                })
                .child(symbol(&PHOTO, 12., ui.accent))
                .child(
                    text(tr!(ui, "scratchpad.attachImage"))
                        .font(label_font(10.5, 600.))
                        .color(ui.foreground),
                ),
        )
        .child(
            button(ui, row())
                .key("scratchpad-attach-file")
                .role("button")
                .label(tr!(ui, "scratchpad.attachFile"))
                .help(tr!(ui, "scratchpad.pickFiles"))
                .h(24.)
                .px(6.)
                .center()
                .radius(5.)
                .fill(ui.raised)
                .border(1., ui.hairline)
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    s.open_scratchpad_file_picker(false, tx);
                })
                .child(symbol(&IMPORT, 12., ui.muted)),
        );

    if composer.mode == Mode::Edit {
        let actions: &[(&'static str, &'static str, &str, MarkdownAction, bool)] = &[
            (
                "scratchpad-md-bold",
                "B",
                tr!(ui, "scratchpad.mdBold"),
                MarkdownAction::Bold,
                false,
            ),
            (
                "scratchpad-md-italic",
                "I",
                tr!(ui, "scratchpad.mdItalic"),
                MarkdownAction::Italic,
                true,
            ),
            (
                "scratchpad-md-inline-code",
                "`",
                tr!(ui, "scratchpad.mdInlineCode"),
                MarkdownAction::InlineCode,
                true,
            ),
            (
                "scratchpad-md-code",
                "</>",
                tr!(ui, "scratchpad.mdCode"),
                MarkdownAction::CodeBlock,
                false,
            ),
            (
                "scratchpad-md-h2",
                "H",
                tr!(ui, "scratchpad.mdHeading"),
                MarkdownAction::Heading,
                false,
            ),
            (
                "scratchpad-md-quote",
                "”",
                tr!(ui, "scratchpad.mdQuote"),
                MarkdownAction::Quote,
                true,
            ),
            (
                "scratchpad-md-bullet",
                "•",
                tr!(ui, "scratchpad.mdBullet"),
                MarkdownAction::BulletList,
                false,
            ),
            (
                "scratchpad-md-task",
                "☑",
                tr!(ui, "scratchpad.mdTask"),
                MarkdownAction::TaskList,
                false,
            ),
            (
                "scratchpad-md-math",
                "∑",
                tr!(ui, "scratchpad.mdMath"),
                MarkdownAction::MathBlock,
                false,
            ),
            (
                "scratchpad-md-link",
                "🔗",
                tr!(ui, "scratchpad.mdLink"),
                MarkdownAction::Link,
                true,
            ),
        ];
        for &(key, label, help_text, action, hide_compact) in actions {
            if compact && hide_compact {
                continue;
            }
            bar = bar.child(
                button(ui, row())
                    .key(key)
                    .role("button")
                    .label(help_text)
                    .help(help_text)
                    .h(24.)
                    .px(6.)
                    .center()
                    .radius(5.)
                    .fill(ui.raised)
                    .on_press(move |s: &mut AppState| {
                        s.scratchpad.apply_markdown_action(session_id, action);
                        s.focus_requested = true;
                    })
                    .child(
                        text(label)
                            .font(label_font(10.5, 650.).mono())
                            .color(ui.muted),
                    ),
            );
        }
    }

    bar = bar.child(el().grow(1.));

    if !composer.is_empty() {
        bar = bar.child(
            button(ui, row())
                .key("scratchpad-clear-draft")
                .role("button")
                .label(tr!(ui, "scratchpad.clearDraft"))
                .help(tr!(ui, "scratchpad.clearDraft"))
                .size(24., 24.)
                .center()
                .radius(5.)
                .fill(ui.raised)
                .on_press(move |s: &mut AppState| {
                    s.scratchpad.clear_composer_draft(session_id);
                    s.focus_requested = true;
                })
                .child(symbol(&TRASH, 11.5, ui.muted)),
        );
    }

    if !compact {
        let as_file = composer.effective_as_file();
        let auto_file = composer.edit.text.len() > crate::scratchpad::LONG_DRAFT_BYTES;
        bar = bar.child(
            button(ui, row())
                .key("scratchpad-as-file")
                .role("button")
                .label(tr!(ui, "scratchpad.asFile"))
                .help(if auto_file {
                    tr!(ui, "scratchpad.asFileAutoHelp")
                } else {
                    tr!(ui, "scratchpad.asFileHelp")
                })
                .h(24.)
                .px(7.)
                .gap(4.)
                .center()
                .radius(5.)
                .fill(if as_file {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .on_press(move |s: &mut AppState| {
                    let c = &mut s.scratchpad.pad_mut(session_id).composer;
                    c.deliver_as_file = !c.deliver_as_file;
                })
                .child(symbol(
                    &DOCUMENT,
                    11.5,
                    if as_file { ui.accent } else { ui.muted },
                ))
                .child(
                    text(tr!(ui, "scratchpad.asFile"))
                        .font(label_font(10.5, 600.))
                        .color(if as_file { ui.accent } else { ui.muted }),
                ),
        );
    }

    if !tall_split {
        let expand_help = if composer_expanded {
            tr!(ui, "scratchpad.collapseComposer")
        } else {
            tr!(ui, "scratchpad.expandComposer")
        };
        bar = bar.child(
            button(ui, row())
                .key("scratchpad-composer-expand")
                .role("button")
                .label(expand_help)
                .help(expand_help)
                .size(24., 24.)
                .center()
                .radius(5.)
                .fill(if composer_expanded {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .on_press(move |s: &mut AppState| {
                    s.scratchpad.toggle_composer_expanded(session_id);
                    s.focus_requested = true;
                })
                .child(symbol(
                    if composer_expanded { &SHRINK } else { &EXPAND },
                    11.5,
                    if composer_expanded {
                        ui.accent
                    } else {
                        ui.muted
                    },
                )),
        );
    }

    if ui.panel.short {
        bar.scroll_x().scroll_fade(rune::ScrollFade::feather(12.))
    } else {
        bar.flex_wrap()
    }
}

fn attachments_bar(
    ui: &Ui,
    state: &AppState,
    session_id: usize,
    composer: &Composer,
) -> Option<El> {
    if composer.attachments.is_empty() {
        return None;
    }
    let mut strip = row()
        .key("scratchpad-attachments")
        .w_full()
        .min_w(0.)
        .px(14.)
        .gap(6.)
        .scroll_x()
        .scroll_fade(rune::ScrollFade::feather(12.))
        .center_y();
    for att in &composer.attachments {
        let id = att.id;
        let (dot_color, help) = match &att.status {
            AttachmentStatus::Uploading => (ui.warning, tr!(ui, "paste.uploading").to_owned()),
            AttachmentStatus::Ready(path) => (
                ui.online,
                format!("{path} · {}", tr!(ui, "scratchpad.clickToInsertPath")),
            ),
            AttachmentStatus::Failed(err) => (ui.danger, err.clone()),
        };

        if att.is_image {
            let thumb = att
                .source_path
                .to_str()
                .and_then(|s| state.scratchpad.resolve_composer_image(composer, s))
                .or_else(|| match &att.status {
                    AttachmentStatus::Ready(p) => {
                        state.scratchpad.resolve_composer_image(composer, p)
                    }
                    _ => None,
                });
            let preview_tile = if let Some(img) = thumb {
                let src = match &att.status {
                    AttachmentStatus::Ready(p) => p.clone(),
                    _ => att.source_path.display().to_string(),
                };
                let alt = att.name.clone();
                let pic = img.clone();
                button(ui, el())
                    .key(format!("scratchpad-att-preview-{id}"))
                    .role("button")
                    .label(att.name.clone())
                    .help(tr!(ui, "scratchpad.clickToPreview"))
                    .size(44., 44.)
                    .radius(6.)
                    .clip_rounded(6.)
                    .cursor(rune::Cursor::ZoomIn)
                    .border(1., ui.hairline)
                    .on_press(move |s: &mut AppState, tx: &mut Tx| {
                        s.scratchpad.open_zoom(&src, &alt, pic.clone());
                        tx.focus("image-preview", false);
                    })
                    .child(el().w_full().h_full().pixels(img.pixels()))
            } else {
                row()
                    .key(format!("scratchpad-att-preview-{id}"))
                    .size(44., 44.)
                    .center()
                    .radius(6.)
                    .fill(ui.field_bg)
                    .border(1., ui.hairline)
                    .child(symbol(&PHOTO, 16., ui.muted))
            };

            let card = row()
                .key(format!("scratchpad-att-{id}"))
                .h(52.)
                .pl(4.)
                .pr(6.)
                .gap(7.)
                .center_y()
                .radius(8.)
                .fill(ui.raised)
                .border(1., ui.hairline)
                .child(preview_tile)
                .child(
                    col()
                        .max_w(132.)
                        .min_w(0.)
                        .gap(3.)
                        .child(
                            row()
                                .gap(4.)
                                .center_y()
                                .child(el().size(6., 6.).radius(3.).fill(dot_color))
                                .child(
                                    text(att.name.clone())
                                        .font(label_font(11., 580.))
                                        .color(ui.foreground)
                                        .min_w(0.)
                                        .shrink()
                                        .truncate_fade(),
                                ),
                        )
                        .child(
                            row()
                                .gap(4.)
                                .center_y()
                                .child(
                                    button(ui, row())
                                        .key(format!("scratchpad-att-insert-{id}"))
                                        .role("button")
                                        .label(tr!(ui, "scratchpad.insertAtCursor"))
                                        .help(help)
                                        .h(20.)
                                        .px(6.)
                                        .gap(3.)
                                        .center()
                                        .radius(4.)
                                        .fill(ui.field_bg)
                                        .border(1., ui.hairline)
                                        .on_press(move |s: &mut AppState| {
                                            s.scratchpad
                                                .insert_attachment_into_composer(session_id, id);
                                            s.focus_requested = true;
                                        })
                                        .child(symbol(&PLUS, 10., ui.accent))
                                        .child(
                                            text(tr!(ui, "scratchpad.insertAtCursor"))
                                                .font(label_font(9.8, 600.))
                                                .color(ui.muted),
                                        ),
                                )
                                .child(
                                    glyph_button(
                                        ui,
                                        format!("scratchpad-att-remove-{id}"),
                                        tr!(ui, "scratchpad.removeAttachment"),
                                        &CLOSE,
                                        move |s, _| s.scratchpad.remove_attachment(id),
                                    )
                                    .size(20., 20.),
                                ),
                        ),
                );
            strip = strip.child(card);
        } else {
            let chip = row()
                .key(format!("scratchpad-att-{id}"))
                .h(26.)
                .px(7.)
                .gap(5.)
                .center_y()
                .radius(6.)
                .fill(ui.raised)
                .border(1., ui.hairline)
                .child(
                    button(ui, row())
                        .key(format!("scratchpad-att-insert-{id}"))
                        .role("button")
                        .label(att.name.clone())
                        .help(help)
                        .gap(5.)
                        .center_y()
                        .on_press(move |s: &mut AppState| {
                            s.scratchpad.insert_attachment_into_composer(session_id, id);
                            s.focus_requested = true;
                        })
                        .child(el().size(6., 6.).radius(3.).fill(dot_color))
                        .child(symbol(&DOCUMENT, 11.5, ui.muted))
                        .child(
                            text(att.name.clone())
                                .font(label_font(11., 550.))
                                .color(ui.foreground),
                        ),
                )
                .child(
                    glyph_button(
                        ui,
                        format!("scratchpad-att-remove-{id}"),
                        tr!(ui, "scratchpad.removeAttachment"),
                        &CLOSE,
                        move |s, _| s.scratchpad.remove_attachment(id),
                    )
                    .size(18., 18.),
                );
            strip = strip.child(chip);
        }
    }
    Some(strip)
}

fn composer_resize_handle(ui: &Ui, session_id: usize) -> El {
    row()
        .key("scratchpad-composer-resize")
        .w_full()
        .h(10.)
        .motion(Spring::NONE)
        .center()
        .hover(ui.accent.alpha(0.14))
        .press(ui.accent.alpha(0.22))
        .cursor(rune::Cursor::ResizeRow)
        .preserve_focus_on_press(true)
        .help(tr!(ui, "scratchpad.resizeComposer"))
        .on_drag(move |s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
            s.scratchpad.resize_composer_height(session_id, drag);
        })
        .child(el().w(38.).h(3.).radius(2.).fill(ui.border))
}

#[allow(clippy::too_many_arguments)]
fn composer_panel(
    ui: &Ui,
    state: &AppState,
    session_id: usize,
    pad: &SessionPad,
    prev_step_index: Option<usize>,
    k: &rune_kit_core::Kit,
    tall_split: bool,
    split_capable: bool,
) -> El {
    let composer = &pad.composer;
    let shortcut = if cfg!(target_os = "macos") {
        "⌘↵"
    } else {
        "Ctrl+↵"
    };
    let bound = state.registered_scope(session_id).is_some();
    let inject_label = if bound {
        tr!(ui, "scratchpad.inject")
    } else {
        tr!(ui, "scratchpad.injectLocal")
    };

    let target_editor_h = if tall_split {
        (ui.panel.height - 210.).max(160.)
    } else {
        // Reserve space for the tab bar, timeline, controls and the optional rows.
        let attachments = if composer.attachments.is_empty() {
            0.
        } else {
            58.
        };
        let drop_hint = if state.scratchpad.drop_hover { 34. } else { 0. };
        let available = (ui.panel.height - 280. - attachments - drop_hint).max(56.);
        let desired = if pad.composer_expanded {
            (ui.panel.height * 0.56).clamp(240., 520.)
        } else {
            pad.composer_height.min(ui.panel.height * 0.62)
        };
        desired.min(available)
    };
    let editor_rows = if tall_split {
        8
    } else if target_editor_h < 100. {
        2
    } else if pad.composer_expanded {
        9
    } else {
        4
    };

    let body = match composer.mode {
        Mode::Edit => {
            let area = TextArea::new(&composer.edit)
                .plain()
                .width(None)
                .rows(editor_rows)
                .max_height((target_editor_h - 14.).max(40.))
                .scroll_bar(true)
                .return_inserts_newline(true)
                .label(tr!(ui, "scratchpad.drafts"))
                .placeholder(tr!(ui, "scratchpad.placeholder"))
                .on_edit(move |s: &mut AppState| {
                    if s.scratchpad_dock_visible() {
                        s.scratchpad.dock.editor_focused = true;
                    }
                    &mut s.scratchpad.pad_mut(session_id).composer.edit
                })
                .on_input_paste(
                    move |s: &mut AppState, content: &rune::ClipboardContent, _| {
                        s.paste_into_scratchpad(session_id, content)
                    },
                )
                .on_key_preview(move |s: &mut AppState, ev: &rune::KeyEvent, _| {
                    if ev.mods.cmd
                        && ev.mods.shift
                        && !ev.mods.alt
                        && ev.key == rune::Key::Enter
                        && let Some(id) = s.focused_id()
                        && s.scratchpad.can_shortcut_inject(id)
                    {
                        if s.registered_scope(id).is_some() {
                            s.inject_scratchpad_only();
                        } else {
                            s.inject_scratchpad();
                        }
                        return true;
                    }
                    if !ev.mods.alt && !ev.mods.shift && ev.is_command('b') {
                        s.scratchpad
                            .apply_markdown_action(session_id, MarkdownAction::Bold);
                        return true;
                    }
                    if !ev.mods.alt && !ev.mods.shift && ev.is_command('i') {
                        s.scratchpad
                            .apply_markdown_action(session_id, MarkdownAction::Italic);
                        return true;
                    }
                    if !ev.mods.alt && !ev.mods.shift && ev.is_command('`') {
                        s.scratchpad
                            .apply_markdown_action(session_id, MarkdownAction::InlineCode);
                        return true;
                    }
                    if ev.key == rune::Key::Tab && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt {
                        return s.scratchpad.indent_composer(session_id, ev.mods.shift);
                    }
                    if ev.key == rune::Key::Enter
                        && ev.mods == rune::Mods::NONE
                        && s.scratchpad
                            .pad(session_id)
                            .composer
                            .edit
                            .preedit()
                            .is_none()
                    {
                        return s.scratchpad.continue_composer_list(session_id);
                    }
                    false
                })
                .on_submit(move |s: &mut AppState, _| {
                    if s.registered_scope(session_id).is_some() {
                        s.inject_scratchpad();
                    } else {
                        s.inject_scratchpad_only();
                    }
                })
                .build(k)
                .key("scratchpad-editor");

            let mut box_el = col()
                .w_full()
                .px(7.)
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
                .on_press(|s: &mut AppState| {
                    if s.scratchpad_dock_visible() {
                        s.scratchpad.dock.editor_focused = true;
                    }
                })
                .child(area);
            if tall_split {
                box_el = box_el.flex_basis(0.).grow(1.).min_h(0.);
            } else {
                box_el = box_el.h(target_editor_h);
            }

            let mut wrap = col()
                .key("scratchpad-editor-wrap")
                .w_full()
                .px(14.)
                .py(2.)
                .child(box_el);
            if tall_split {
                wrap = wrap.flex_basis(0.).grow(1.).min_h(0.);
            }
            wrap
        }
        Mode::Preview => {
            let images = collect_composer_images(state, composer);
            let raw = composer.edit.text.as_str();
            let zoom_hint_img = tr!(ui, "scratchpad.zoomHint").to_owned();
            let zoom_hint_diag = zoom_hint_img.clone();
            let kit_for_mermaid = k.clone();
            let preview_inner = if raw.trim().is_empty() {
                col()
                    .w_full()
                    .px(16.)
                    .py(18.)
                    .center()
                    .gap(6.)
                    .child(
                        text(tr!(ui, "scratchpad.draftEmptyTitle"))
                            .font(label_font(12.5, 600.))
                            .color(ui.muted),
                    )
                    .child(
                        text(tr!(ui, "scratchpad.draftEmptyBody"))
                            .font(label_font(11.5, 450.))
                            .color(ui.faint)
                            .w_full()
                            .max_w(380.)
                            .wrap_anywhere(),
                    )
            } else {
                let rendered = if has_note_blocks(raw)
                    && !has_markdown_images(raw)
                    && !has_mermaid_blocks(raw)
                {
                    Note::new(raw).key("scratchpad-draft-preview").build(k)
                } else {
                    Markdown::new(raw)
                        .key("scratchpad-draft-preview")
                        .selectable(true)
                        .scroll_wide(true)
                        .images(move |src| images.get(src).cloned())
                        .image_frame(move |img_el, frame| {
                            let src = frame.src.to_owned();
                            let alt = frame.alt.to_owned();
                            let pic = frame.image.clone();
                            img_el
                                .cursor(rune::Cursor::ZoomIn)
                                .help(zoom_hint_img.clone())
                                .image_menu(rune::ImageMenu::new(frame.image).address(frame.src))
                                .on_press(move |s: &mut AppState, tx: &mut Tx| {
                                    s.scratchpad.open_zoom(&src, &alt, pic.clone());
                                    tx.focus("image-preview", false);
                                })
                        })
                        .diagram_frame(move |card, frame| {
                            let src = frame.source.to_owned();
                            let svg = mermaid_svg_for(frame.source, &kit_for_mermaid);
                            card.cursor(rune::Cursor::ZoomIn)
                                .help(zoom_hint_diag.clone())
                                .on_press(move |s: &mut AppState, tx: &mut Tx| {
                                    s.scratchpad.open_mermaid_zoom("Mermaid", &src, svg.clone());
                                    tx.focus("image-preview", false);
                                })
                        })
                        .on_link_tx(|_: &mut AppState, url, tx| open_safe_link(url, tx))
                        .on_task(move |s: &mut AppState, _block, offset, checked| {
                            s.scratchpad
                                .toggle_composer_task(session_id, offset, checked);
                        })
                        .build(k)
                };
                col().w_full().px(10.).py(8.).child(rendered)
            };
            let mut inner_box = col()
                .w_full()
                .radius(9.)
                .fill(ui.field_bg)
                .border(1., ui.border)
                .scroll(rune::ScrollSpec::default())
                .child(preview_inner);
            if tall_split {
                inner_box = inner_box.flex_basis(0.).grow(1.).min_h(0.).h_full();
            } else {
                inner_box = inner_box.h(target_editor_h);
            }
            let mut scroller = col().w_full().px(14.).py(2.).child(inner_box);
            if tall_split {
                scroller = scroller.flex_basis(0.).grow(1.).min_h(0.);
            }
            scroller
        }
    };

    let mut inject_help = if bound {
        tr!(ui, "scratchpad.injectHelp").to_owned()
    } else {
        tr!(ui, "scratchpad.injectLocalRunHelp").to_owned()
    };
    let mut insert_help = if bound {
        tr!(ui, "scratchpad.injectHint").to_owned()
    } else {
        tr!(ui, "scratchpad.injectLocalHelp").to_owned()
    };
    if let Some(target) = session_label(ui, state, session_id) {
        let help = if bound {
            tr!(ui, "scratchpad.targetHelp", target = target)
        } else {
            tr!(ui, "scratchpad.targetHelpLocal", target = target)
        };
        inject_help.push('\n');
        inject_help.push_str(&help);
        insert_help.push('\n');
        insert_help.push_str(&help);
    }
    let mut footer = row()
        .key("scratchpad-composer-footer")
        .w_full()
        .px(14.)
        .pt(4.)
        .pb(10.)
        .gap(8.)
        .center_y();

    let compact_footer = !split_capable || tall_split;
    if state.scratchpad.selection_quote(session_id).is_some() {
        footer = footer.child(
            button(ui, row())
                .key("scratchpad-quote-selection")
                .role("button")
                .label(tr!(ui, "scratchpad.quoteSelection"))
                .help(tr!(ui, "scratchpad.quoteSelection"))
                .h(26.)
                .px(8.)
                .radius(6.)
                .center_y()
                .fill(ui.accent.alpha(0.12))
                .on_press(|s: &mut AppState| s.quote_terminal_selection())
                .child(
                    text(if compact_footer {
                        tr!(ui, "scratchpad.quoteShort")
                    } else {
                        tr!(ui, "scratchpad.quoteSelection")
                    })
                    .font(label_font(11.5, 600.))
                    .color(ui.accent),
                ),
        );
    }
    if !composer.edit.text.is_empty() && !compact_footer {
        let lines = composer.edit.text.lines().count().max(1);
        let chars = composer.edit.text.chars().count();
        footer = footer.child(
            text(tr!(ui, "scratchpad.stats", lines = lines, chars = chars))
                .font(label_font(10.5, 500.).mono())
                .color(ui.faint),
        );
    }
    footer = footer.child(el().grow(1.));

    let run_label = if bound {
        inject_label
    } else {
        tr!(ui, "scratchpad.injectLocalRun")
    };

    if state.scratchpad.is_injecting(session_id) {
        footer = footer.child(
            text(tr!(ui, "scratchpad.staging"))
                .font(label_font(11., 550.))
                .color(ui.muted),
        );
    } else if bound {
        footer = footer
            .child(
                button(ui, row())
                    .key("scratchpad-insert-only")
                    .role("button")
                    .label(tr!(ui, "scratchpad.insertOnly"))
                    .help(insert_help)
                    .preserve_focus_on_press(true)
                    .h(30.)
                    .px(9.)
                    .center()
                    .radius(8.)
                    .fill(ui.raised)
                    .border(1., ui.hairline)
                    .on_press(|s: &mut AppState| s.inject_scratchpad_only())
                    .child(
                        text(tr!(ui, "scratchpad.insertOnly"))
                            .font(label_font(11.5, 550.))
                            .color(ui.foreground),
                    ),
            )
            .child(
                button(ui, row())
                    .key("scratchpad-inject")
                    .role("button")
                    .label(run_label)
                    .help(inject_help)
                    .preserve_focus_on_press(true)
                    .h(30.)
                    .px(12.)
                    .gap(6.)
                    .center()
                    .radius(8.)
                    .fill(ui.accent)
                    .on_press(|s: &mut AppState| s.inject_scratchpad())
                    .child(symbol(&SEND, 13., ui.accent_text))
                    .child(
                        text(run_label)
                            .font(label_font(12., 650.))
                            .color(ui.accent_text),
                    )
                    .children((!compact_footer).then(|| {
                        text(shortcut)
                            .font(label_font(10.5, 600.).mono())
                            .color(ui.accent_text.alpha(0.75))
                    })),
            );
    } else {
        // Unbound plain terminal: Insert Only is the safe primary action; Insert & Run is explicit secondary.
        footer = footer
            .child(
                button(ui, row())
                    .key("scratchpad-inject")
                    .role("button")
                    .label(run_label)
                    .help(inject_help)
                    .preserve_focus_on_press(true)
                    .h(30.)
                    .px(9.)
                    .gap(5.)
                    .center()
                    .radius(8.)
                    .fill(ui.raised)
                    .border(1., ui.hairline)
                    .on_press(|s: &mut AppState| s.inject_scratchpad())
                    .child(symbol(&SEND, 12.5, ui.muted))
                    .child(
                        text(run_label)
                            .font(label_font(11.5, 550.))
                            .color(ui.foreground),
                    ),
            )
            .child(
                button(ui, row())
                    .key("scratchpad-insert-only")
                    .role("button")
                    .label(tr!(ui, "scratchpad.insertOnly"))
                    .help(insert_help)
                    .preserve_focus_on_press(true)
                    .h(30.)
                    .px(12.)
                    .gap(6.)
                    .center()
                    .radius(8.)
                    .fill(ui.accent)
                    .on_press(|s: &mut AppState| s.inject_scratchpad_only())
                    .child(
                        text(tr!(ui, "scratchpad.insertOnly"))
                            .font(label_font(12., 650.))
                            .color(ui.accent_text),
                    )
                    .children((!compact_footer).then(|| {
                        text(shortcut)
                            .font(label_font(10.5, 600.).mono())
                            .color(ui.accent_text.alpha(0.75))
                    })),
            );
    }

    let mut panel = col()
        .key("scratchpad-composer")
        .w_full()
        .pt(if tall_split { 8. } else { 0. })
        .gap(6.)
        .border_sides(
            if tall_split {
                [0., 0., 0., 0.]
            } else {
                [1., 0., 0., 0.]
            },
            ui.hairline,
        );

    if !tall_split && !ui.panel.short {
        panel = panel.child(composer_resize_handle(ui, session_id));
    }

    panel = panel.child(composer_toolbar(
        ui,
        session_id,
        composer,
        pad.composer_expanded,
        prev_step_index,
        k,
        tall_split,
        !split_capable,
    ));

    if state.scratchpad.drop_hover {
        panel = panel.child(
            row()
                .key("scratchpad-drop-banner")
                .mx(14.)
                .px(10.)
                .h(28.)
                .gap(6.)
                .center_y()
                .radius(7.)
                .fill(ui.accent.alpha(0.14))
                .border(1., ui.accent.alpha(0.5))
                .child(symbol(&IMPORT, 13.5, ui.accent))
                .child(
                    text(tr!(ui, "scratchpad.dropHint"))
                        .font(label_font(11.5, 600.))
                        .color(ui.accent),
                ),
        );
    }

    panel = panel.child(body);
    if let Some(att_bar) = attachments_bar(ui, state, session_id, composer) {
        panel = panel.child(att_bar);
    }
    panel = panel.child(footer);

    if tall_split {
        panel.flex_basis(0.).grow(1.).min_h(0.).h_full()
    } else {
        panel
    }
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
    if !state.scratchpad_open() {
        return None;
    }
    Some(render_surface(
        ui, state, scope, main_width, false, overlays,
    ))
}

pub(super) fn docked_view(
    ui: &Ui,
    state: &AppState,
    dock_width: f32,
    overlays: &mut Vec<El>,
) -> Option<El> {
    let scope = state.focused_scratchpad_scope()?;
    if !state.scratchpad_dock_visible() {
        return None;
    }
    Some(render_surface(ui, state, scope, dock_width, true, overlays))
}

fn render_surface(
    ui: &Ui,
    state: &AppState,
    scope: SessionScope,
    surface_width: f32,
    docked: bool,
    overlays: &mut Vec<El>,
) -> El {
    let k = ui_kit(ui);
    push_zoom_overlay(ui, state, &k, overlays);

    let pad = state.scratchpad.pad(scope.session_id);
    let steps = state.scratchpad.timeline_for(&scope);
    let selected = pad.selected_in(&steps);
    let selected_key = selected.map(|s| s.key.as_str());
    let unread = state.scratchpad.unread_for(&scope);
    let has_agent = state.scratchpad.agent_for_scope(&scope).is_some();
    let split_capable = !docked && surface_width >= SPLIT_MIN_WIDTH;
    let next_num = steps.len() + 1;
    let prev_index = steps.last().map(|s| s.index);

    let effective_layout = if !split_capable && pad.layout == TimelineLayout::Split {
        TimelineLayout::Advance
    } else {
        pad.layout
    };

    let content = match effective_layout {
        TimelineLayout::Advance => {
            let show_spine = split_capable && pad.spine_open;
            let mut stage = col()
                .key("scratchpad-advance-stage")
                .flex_basis(0.)
                .grow(1.)
                .min_w(0.)
                .min_h(0.)
                .h_full();

            if !show_spine && let Some(strip) = compact_step_strip(ui, &scope, &steps, selected_key)
            {
                stage = stage.child(strip);
            }

            if let Some(step) = selected {
                stage = stage.child(
                    col()
                        .key("scratchpad-step-stage")
                        .w_full()
                        .flex_basis(0.)
                        .grow(1.)
                        .min_h(0.)
                        .scroll(rune::ScrollSpec::default())
                        .child(
                            col()
                                .w_full()
                                .px(18.)
                                .py(14.)
                                .child(step_detail_card(ui, state, &scope, step, &k, true)),
                        ),
                );
            } else {
                stage = stage.child(empty_timeline_view(ui, has_agent));
            }

            stage = stage.child(composer_panel(
                ui,
                state,
                scope.session_id,
                pad,
                prev_index,
                &k,
                false,
                split_capable,
            ));

            if show_spine {
                row()
                    .w_full()
                    .flex_basis(0.)
                    .grow(1.)
                    .min_w(0.)
                    .min_h(0.)
                    .child(timeline_spine(ui, &scope, pad, &steps, selected_key))
                    .child(stage)
            } else {
                stage
            }
        }
        TimelineLayout::Split => {
            // Leave room for both delivery actions and a terminal selection.
            let left_ratio = pad.split_ratio.min(1. - 320. / surface_width.max(360.));
            let mut left = col()
                .key("scratchpad-timeline-pane")
                .flex_basis(0.)
                .grow(left_ratio)
                .min_w(0.)
                .min_h(0.)
                .h_full();
            if let Some(strip) = compact_step_strip(ui, &scope, &steps, selected_key) {
                left = left.child(strip);
            }
            if let Some(step) = selected {
                left = left.child(
                    col()
                        .key("scratchpad-step-stage")
                        .w_full()
                        .flex_basis(0.)
                        .grow(1.)
                        .min_h(0.)
                        .scroll(rune::ScrollSpec::default())
                        .child(
                            col()
                                .w_full()
                                .px(16.)
                                .py(12.)
                                .child(step_detail_card(ui, state, &scope, step, &k, true)),
                        ),
                );
            } else {
                left = left.child(empty_timeline_view(ui, has_agent));
            }

            let right = col()
                .key("scratchpad-composer-pane")
                .flex_basis(0.)
                .grow(1.0 - left_ratio)
                .min_w(0.)
                .min_h(0.)
                .h_full()
                .child(composer_panel(
                    ui,
                    state,
                    scope.session_id,
                    pad,
                    prev_index,
                    &k,
                    true,
                    true,
                ));

            row()
                .key("scratchpad-split")
                .w_full()
                .flex_basis(0.)
                .grow(1.)
                .min_h(0.)
                .min_w(0.)
                .on_layout(|s: &mut AppState, r| s.scratchpad.split_width = r[2])
                .child(left)
                .child(split_divider(ui, scope.session_id))
                .child(right)
        }
        TimelineLayout::Stream => {
            let show_spine = split_capable && pad.spine_open;
            let visible_steps: Vec<&TimelineStep> = if pad.pinned_only {
                steps.iter().filter(|s| s.pinned).collect()
            } else {
                steps.iter().collect()
            };
            let stream_body = if visible_steps.is_empty() {
                empty_timeline_view(ui, has_agent)
            } else {
                let mut stack = col().w_full().px(18.).py(14.).gap(18.);
                for (pos, step) in visible_steps.iter().enumerate() {
                    if pos > 0 {
                        stack = stack.child(
                            el().key(format!("separator-{}", step.key))
                                .w_full()
                                .h(1.)
                                .fill(ui.hairline),
                        );
                    }
                    let is_primary = selected_key == Some(step.key.as_str());
                    stack = stack.child(step_detail_card(ui, state, &scope, step, &k, is_primary));
                }
                let scope_advance = scope.clone();
                stack = stack.child(
                    row().w_full().pt(8.).center().child(
                        button(ui, row())
                            .key("scratchpad-stream-advance")
                            .role("button")
                            .label(tr!(ui, "scratchpad.frontierTitle", next = next_num))
                            .h(30.)
                            .px(14.)
                            .gap(6.)
                            .center()
                            .radius(8.)
                            .fill(ui.accent)
                            .on_press(move |s: &mut AppState| {
                                s.scratchpad
                                    .set_layout(&scope_advance, TimelineLayout::Advance);
                            })
                            .child(symbol(&SEND, 12.5, ui.accent_text))
                            .child(
                                text(tr!(ui, "scratchpad.frontierTitle", next = next_num))
                                    .font(label_font(12., 650.))
                                    .color(ui.accent_text),
                            ),
                    ),
                );
                col()
                    .key("scratchpad-stream-scroll")
                    .w_full()
                    .flex_basis(0.)
                    .grow(1.)
                    .min_h(0.)
                    .scroll(rune::ScrollSpec::default())
                    .child(stack)
            };

            if show_spine {
                row()
                    .w_full()
                    .flex_basis(0.)
                    .grow(1.)
                    .min_w(0.)
                    .min_h(0.)
                    .child(timeline_spine(ui, &scope, pad, &steps, selected_key))
                    .child(stream_body)
            } else {
                stream_body
            }
        }
    };

    let surface = col()
        .key(if docked {
            "tab-scratchpad-dock"
        } else {
            "tab-scratchpad-layer"
        })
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
            &steps,
            unread,
            split_capable,
            docked,
            &k,
        ))
        .child(content);
    if docked {
        surface.border_sides([0., 0., 0., 1.], ui.border)
    } else {
        surface.absolute(0., 0.)
    }
}
