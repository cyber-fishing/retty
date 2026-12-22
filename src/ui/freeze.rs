//! Pure Rune UI projection for Agent-first Workspace Freeze / Thaw.
//! Zero I/O, zero RPC, zero thread spawning; emits user intents back to `AppState`.

use super::*;
use crate::core::freeze::{FreezePhase, FreezeScope};

/// Modal confirmation & draining sheet shown while `FreezeCore` is `Confirming` or `Draining`.
pub(super) fn modal(ui: &Ui, state: &AppState) -> Option<El> {
    let phase = state.freeze_core.phase();
    if !matches!(phase, FreezePhase::Confirming | FreezePhase::Draining) {
        return None;
    }

    let scope_label = match state.freeze_core.confirming_scope() {
        Some(FreezeScope::Host(host_id)) => state
            .config
            .machine(host_id)
            .map(|m| m.display_name(ui.messages).to_owned())
            .unwrap_or_else(|| host_id.clone()),
        _ => tr!(ui, "freeze.scopeWorkspace").to_owned(),
    };

    let mut content = col().w_full().gap(12.);
    if phase == FreezePhase::Confirming {
        let items = state.freeze_core.confirming_items();
        let busy = state.freeze_core.busy_agent_count();
        content = content.child(
            text(tr!(ui, "freeze.confirmSubtitle", scope = scope_label))
                .font(label_font(12.5, 450.))
                .color(ui.muted)
                .w_full()
                .wrap_anywhere(),
        );
        if busy > 0 {
            content = content.child(
                row()
                    .key("freeze-busy-warning")
                    .w_full()
                    .px(10.)
                    .py(8.)
                    .gap(8.)
                    .center_y()
                    .radius(8.)
                    .fill(ui.warning.alpha(0.14))
                    .border(1., ui.warning.alpha(0.35))
                    .child(symbol(&ALERT, 15., ui.warning))
                    .child(
                        text(tr!(ui, "freeze.busyWarning", count = busy))
                            .font(label_font(12., 550.))
                            .color(ui.foreground)
                            .min_w(0.)
                            .grow(1.)
                            .wrap_anywhere(),
                    ),
            );
        }

        let agents: Vec<_> = items.iter().filter(|i| i.is_agent).collect();
        let plain_count = items.len().saturating_sub(agents.len());

        let mut list = col().w_full().gap(6.);
        for item in agents {
            let tid = item.terminal_id;
            let skipped = state.freeze_core.is_skipped(tid);
            let title = item.agent_name.as_deref().unwrap_or("Agent");
            let detail = if item.redacted_env_count > 0 {
                tr!(
                    ui,
                    "freeze.agentDetailRedacted",
                    env = item.env_var_count,
                    redacted = item.redacted_env_count
                )
            } else {
                tr!(ui, "freeze.agentDetail", env = item.env_var_count)
            };
            let badge_color = if item.agent_busy {
                ui.warning
            } else {
                ui.online
            };
            let badge_text = if item.agent_busy {
                tr!(ui, "freeze.stateBusy")
            } else {
                tr!(ui, "freeze.stateReady")
            };
            list = list.child(
                button(ui, row())
                    .key(format!("freeze-item-{tid}"))
                    .role("checkbox")
                    .checked(!skipped)
                    .label(title.to_owned())
                    .w_full()
                    .px(10.)
                    .py(8.)
                    .gap(8.)
                    .center_y()
                    .radius(8.)
                    .fill(if skipped { ui.bg } else { ui.field_bg })
                    .border(1., ui.border)
                    .on_press(move |s: &mut AppState| s.toggle_freeze_skip(tid))
                    .child(symbol(
                        if skipped { &CLOSE } else { &CHECK },
                        14.,
                        if skipped { ui.muted } else { ui.accent },
                    ))
                    .child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .gap(2.)
                            .child(
                                text(title.to_owned())
                                    .font(label_font(12.5, 600.))
                                    .color(if skipped { ui.muted } else { ui.foreground }),
                            )
                            .child(
                                text(detail)
                                    .font(label_font(11.5, 450.))
                                    .color(ui.muted)
                                    .truncate_fade(),
                            ),
                    )
                    .child(
                        row()
                            .px(6.)
                            .h(20.)
                            .center()
                            .radius(5.)
                            .fill(badge_color.alpha(0.16))
                            .child(
                                text(badge_text)
                                    .font(label_font(10.5, 600.))
                                    .color(badge_color),
                            ),
                    ),
            );
        }

        if plain_count > 0 {
            list = list.child(
                row()
                    .w_full()
                    .px(10.)
                    .py(7.)
                    .gap(8.)
                    .center_y()
                    .radius(8.)
                    .fill(ui.bg)
                    .border(1., ui.hairline)
                    .child(symbol(&PROMPT, 14., ui.muted))
                    .child(
                        text(tr!(ui, "freeze.plainSummary", count = plain_count))
                            .font(label_font(12., 500.))
                            .color(ui.muted)
                            .min_w(0.)
                            .grow(1.)
                            .wrap_anywhere(),
                    ),
            );
        }

        content = content.child(
            col()
                .key("freeze-items-scroll")
                .w_full()
                .max_h(220.)
                .scroll(rune::ScrollSpec::default())
                .child(list),
        );
    } else {
        let remaining = state.freeze_core.draining_remaining();
        let timed_out = state.freeze_core.drain_timed_out();
        content = content.child(
            row()
                .w_full()
                .px(12.)
                .py(12.)
                .gap(10.)
                .center_y()
                .radius(8.)
                .fill(ui.field_bg)
                .border(1., ui.border)
                .child(if timed_out {
                    symbol(&ALERT, 16., ui.warning)
                } else {
                    spinner(ui, 16., ui.accent)
                })
                .child(
                    text(if timed_out {
                        tr!(ui, "freeze.drainTimeout", count = remaining.len())
                    } else {
                        tr!(ui, "freeze.draining", count = remaining.len())
                    })
                    .font(label_font(12.5, 550.))
                    .color(ui.foreground)
                    .min_w(0.)
                    .grow(1.)
                    .wrap_anywhere(),
                ),
        );
    }

    let mut actions = row().w_full().gap(8.).center_y().child(el().grow(1.));
    actions = actions.child(
        text_button(
            ui,
            "freeze-cancel",
            tr!(ui, "form.cancel"),
            false,
            |s, _| s.cancel_freeze(),
        )
        .focusable(true)
        .autofocus(),
    );
    if phase == FreezePhase::Confirming {
        actions = actions.child(text_button(
            ui,
            "freeze-confirm",
            tr!(ui, "freeze.confirmAction"),
            true,
            |s, _| s.confirm_freeze(),
        ));
    } else if state.freeze_core.drain_timed_out() {
        actions = actions
            .child(text_button(
                ui,
                "freeze-wait-more",
                tr!(ui, "freeze.waitMore"),
                false,
                |s, _| s.wait_more_freeze(),
            ))
            .child(text_button(
                ui,
                "freeze-commit-now",
                tr!(ui, "freeze.commitNow"),
                true,
                |s, _| s.commit_freeze_now(),
            ));
    }

    let card = col()
        .key("freeze-modal")
        .role("alertdialog")
        .label(tr!(ui, "freeze.title"))
        .modal(true, |s: &mut AppState| s.cancel_freeze())
        .w(460.)
        .max_w((ui.panel.width - 32.).max(280.))
        .px(20.)
        .py(20.)
        .gap(14.)
        .child(
            row()
                .w_full()
                .gap(9.)
                .center_y()
                .child(symbol(&RESTORE_TAB, 18., ui.accent))
                .child(
                    text(tr!(ui, "freeze.title"))
                        .font(label_font(16., 700.))
                        .color(ui.foreground),
                ),
        )
        .child(content)
        .child(actions);

    let box_el = floating(ui, card, 14.);
    let x = ((ui.panel.width - 460.) / 2.).max(16.);
    let y = ((ui.panel.height - 360.) / 2.).max(24.);
    Some(
        el().key("freeze-scrim")
            .absolute(0., 0.)
            .size(ui.panel.width, ui.panel.height)
            .fill(c(0x050615).alpha(if ui.dark { 0.42 } else { 0.22 }))
            .on_press(|s: &mut AppState| s.cancel_freeze())
            .child(
                el().absolute(x, y)
                    .on_press(|_: &mut AppState| {})
                    .child(box_el),
            ),
    )
}

/// Non-intrusive top workspace banner shown when a frozen snapshot is ready to thaw (or blocked).
pub(super) fn banner(ui: &Ui, state: &AppState) -> Option<El> {
    match state.freeze_core.phase() {
        FreezePhase::Frozen => {
            let summary = state.freeze_core.frozen_summary()?;
            let hhmm = crate::app::freeze::format_hhmm(summary.created_at_secs);
            Some(
                row()
                    .key("freeze-thaw-banner")
                    .w_full()
                    .h(36.)
                    .px(12.)
                    .gap(8.)
                    .center_y()
                    .fill(ui.accent.alpha(if ui.dark { 0.14 } else { 0.1 }))
                    .border_sides([0., 0., 1., 0.], ui.accent.alpha(0.28))
                    .child(symbol(&RESTORE_TAB, 14., ui.accent))
                    .child(
                        text(tr!(
                            ui,
                            "freeze.bannerReady",
                            agents = summary.agent_count,
                            plains = summary.plain_count,
                            time = hhmm
                        ))
                        .font(label_font(12., 550.))
                        .color(ui.foreground)
                        .min_w(0.)
                        .grow(1.)
                        .truncate_fade(),
                    )
                    .child(
                        text_button(
                            ui,
                            "freeze-thaw-btn",
                            tr!(ui, "freeze.thawAction"),
                            true,
                            |s, _| s.thaw_workspace(),
                        )
                        .px(9.)
                        .h(24.),
                    )
                    .child(
                        glyph_button(
                            ui,
                            "freeze-dismiss-btn",
                            tr!(ui, "freeze.dismissAction"),
                            &CLOSE,
                            |s, _| s.dismiss_frozen_snapshot(),
                        )
                        .size(24., 24.),
                    ),
            )
        }
        FreezePhase::Blocked => {
            let reason = state.freeze_core.blocked_reason().unwrap_or("");
            Some(
                row()
                    .key("freeze-blocked-banner")
                    .w_full()
                    .h(36.)
                    .px(12.)
                    .gap(8.)
                    .center_y()
                    .fill(ui.warning.alpha(0.14))
                    .border_sides([0., 0., 1., 0.], ui.warning.alpha(0.32))
                    .child(symbol(&ALERT, 14., ui.warning))
                    .child(
                        text(tr!(ui, "freeze.blocked", error = reason))
                            .font(label_font(12., 550.))
                            .color(ui.foreground)
                            .min_w(0.)
                            .grow(1.)
                            .truncate_fade(),
                    )
                    .child(
                        glyph_button(
                            ui,
                            "freeze-blocked-dismiss",
                            tr!(ui, "freeze.dismissAction"),
                            &CLOSE,
                            |s, _| s.clear_freeze_blocked(),
                        )
                        .size(24., 24.),
                    ),
            )
        }
        _ => None,
    }
}
