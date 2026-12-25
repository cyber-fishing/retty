//! In-app help & icon legend tab inside Settings.

use super::*;

pub const DOCS_URL: &str = "https://cyber-fishing.github.io/retty/";

fn section_card(ui: &Ui, key: &'static str, title: &'static str) -> El {
    col()
        .key(key)
        .w_full()
        .px(12.)
        .py(11.)
        .gap(8.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(
            text(title)
                .font(label_font(12.5, 650.))
                .color(ui.foreground)
                .w_full()
                .wrap_anywhere(),
        )
}

fn legend_row(ui: &Ui, glyph: El, title: &'static str, desc: &'static str) -> El {
    row()
        .w_full()
        .gap(10.)
        .center_y()
        .child(
            row()
                .size(28., 28.)
                .shrink_by(0.)
                .center()
                .radius(7.)
                .fill(ui.raised)
                .border(1., ui.hairline)
                .child(glyph),
        )
        .child(
            col()
                .min_w(0.)
                .grow(1.)
                .gap(1.)
                .child(
                    text(title)
                        .font(label_font(12., 600.))
                        .color(ui.foreground)
                        .w_full()
                        .wrap_anywhere(),
                )
                .child(
                    text(desc)
                        .font(label_font(11.2, 450.))
                        .color(ui.muted)
                        .w_full()
                        .wrap_anywhere(),
                ),
        )
}

fn glyph_dot(color: rune::Color) -> El {
    el().size(6., 6.).radius(3.).fill(color)
}

fn status_glyph(glyph: &'static str, color: rune::Color) -> El {
    text(glyph).font(label_font(12., 700.)).color(color)
}

fn gesture_row(ui: &Ui, title: &'static str, keys: &'static str, desc: &'static str) -> El {
    col()
        .w_full()
        .gap(2.)
        .child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .flex_wrap()
                .child(text(title).font(label_font(12., 600.)).color(ui.foreground))
                .child(
                    text(keys)
                        .font(type_::MONO_CAPTION)
                        .color(ui.accent)
                        .px(6.)
                        .py(1.5)
                        .radius(5.)
                        .fill(ui.raised),
                ),
        )
        .child(
            text(desc)
                .font(label_font(11.2, 450.))
                .color(ui.muted)
                .w_full()
                .wrap_anywhere(),
        )
}

pub(super) fn view(ui: &Ui, _state: &AppState) -> El {
    let mac = cfg!(target_os = "macos");

    let docs_card = section_card(ui, "help-docs-card", tr!(ui, "help.docsTitle"))
        .child(
            text(tr!(
                ui,
                "help.docsBody",
                version = env!("CARGO_PKG_VERSION")
            ))
            .font(label_font(11.5, 450.))
            .color(ui.muted)
            .w_full()
            .wrap_anywhere(),
        )
        .child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .flex_wrap()
                .child(
                    text_button(
                        ui,
                        "help-open-docs",
                        tr!(ui, "help.openDocs"),
                        true,
                        |s, tx| {
                            if let Err(error) = tx.open_url(DOCS_URL) {
                                s.warn(tr!("links.open", error = error));
                            }
                        },
                    )
                    .h(30.)
                    .px(12.),
                )
                .child(
                    text_button(
                        ui,
                        "help-open-shortcuts",
                        tr!(ui, "help.openShortcuts"),
                        false,
                        |s, _| s.open_shortcuts_settings(),
                    )
                    .h(30.)
                    .px(10.),
                ),
        );

    let workspace_card = section_card(ui, "help-workspace-icons", tr!(ui, "help.workspaceTitle"))
        .child(legend_row(
            ui,
            symbol(&SIDE, 15., ui.body),
            tr!(ui, "help.iconSidebarTitle"),
            tr!(ui, "help.iconSidebarDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&GRID, 15., ui.body),
            tr!(ui, "help.iconSwitcherTitle"),
            tr!(ui, "help.iconSwitcherDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&PLUS, 15., ui.body),
            tr!(ui, "help.iconPlusTitle"),
            tr!(ui, "help.iconPlusDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&SQUARE_ACTIVITY, 15., ui.accent),
            tr!(ui, "help.iconActivityTitle"),
            tr!(ui, "help.iconActivityDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&RESTORE_TAB, 15., ui.body),
            tr!(ui, "help.iconRestoreTitle"),
            tr!(ui, "help.iconRestoreDesc"),
        ))
        .child(legend_row(
            ui,
            col()
                .gap(2.)
                .center()
                .child(
                    row()
                        .gap(2.)
                        .center_y()
                        .child(symbol(&PROMPT, 9., ui.body))
                        .child(symbol(&SPLIT, 9., ui.muted)),
                )
                .child(symbol(&DOCUMENT, 9., ui.muted)),
            tr!(ui, "help.iconViewsTitle"),
            tr!(ui, "help.iconViewsDesc"),
        ));

    let badges_card = section_card(ui, "help-status-icons", tr!(ui, "help.statusTitle"))
        .child(legend_row(
            ui,
            symbol(&CIRCLE_HELP, 15., ui.warning),
            tr!(ui, "help.badgeBlockedTitle"),
            tr!(ui, "help.badgeBlockedDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&ALERT, 15., ui.danger),
            tr!(ui, "help.badgeErrorTitle"),
            tr!(ui, "help.badgeErrorDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&UNPLUG, 15., ui.warning),
            tr!(ui, "help.badgeNetworkTitle"),
            tr!(ui, "help.badgeNetworkDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&CHECK, 15., ui.online),
            tr!(ui, "help.badgeDoneTitle"),
            tr!(ui, "help.badgeDoneDesc"),
        ))
        .child(legend_row(
            ui,
            spinner(ui, 13., ui.accent),
            tr!(ui, "help.badgeWorkingTitle"),
            tr!(ui, "help.badgeWorkingDesc"),
        ))
        .child(legend_row(
            ui,
            col()
                .gap(3.)
                .center()
                .child(
                    row()
                        .gap(3.)
                        .center_y()
                        .child(glyph_dot(ui.online))
                        .child(glyph_dot(ui.warning)),
                )
                .child(
                    row()
                        .gap(3.)
                        .center_y()
                        .child(glyph_dot(ui.danger))
                        .child(glyph_dot(ui.faint)),
                ),
            tr!(ui, "help.badgeMachineTitle"),
            tr!(ui, "help.badgeMachineDesc"),
        ));

    let network_card = section_card(ui, "help-network-icons", tr!(ui, "help.networkTitle"))
        .child(legend_row(
            ui,
            symbol(&GLOBE, 15., ui.online),
            tr!(ui, "help.netShareTitle"),
            tr!(ui, "help.netShareDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&PORT_FORWARD, 15., ui.accent),
            tr!(ui, "help.netForwardTitle"),
            tr!(ui, "help.netForwardDesc"),
        ))
        .child(legend_row(
            ui,
            status_glyph("●", ui.online),
            tr!(ui, "help.netPillOkTitle"),
            tr!(ui, "help.netPillOkDesc"),
        ))
        .child(legend_row(
            ui,
            status_glyph("▲", ui.warning),
            tr!(ui, "help.netPillDegradedTitle"),
            tr!(ui, "help.netPillDegradedDesc"),
        ))
        .child(legend_row(
            ui,
            status_glyph("■", ui.danger),
            tr!(ui, "help.netPillStaleTitle"),
            tr!(ui, "help.netPillStaleDesc"),
        ));

    let gestures_card = section_card(ui, "help-gestures-card", tr!(ui, "help.gesturesTitle"))
        .child(gesture_row(
            ui,
            tr!(ui, "help.gestureCopyTitle"),
            if mac {
                "⌘ C / ⇧ ⌘ C"
            } else {
                "Ctrl Shift C"
            },
            tr!(ui, "help.gestureCopyDesc"),
        ))
        .child(gesture_row(
            ui,
            tr!(ui, "help.gestureTuiTitle"),
            if mac {
                tr!(ui, "help.gestureTuiKeysMac")
            } else {
                tr!(ui, "help.gestureTuiKeysOther")
            },
            tr!(ui, "help.gestureTuiDesc"),
        ))
        .child(gesture_row(
            ui,
            tr!(ui, "help.gestureLinkTitle"),
            if mac { "⌘ + Click" } else { "Ctrl + Click" },
            tr!(ui, "help.gestureLinkDesc"),
        ));

    let lifecycle_card = section_card(ui, "help-host-lifecycle", tr!(ui, "help.lifecycleTitle"))
        .child(legend_row(
            ui,
            symbol(&LINK, 15., ui.online),
            tr!(ui, "help.lifecycleAttachTitle"),
            tr!(ui, "help.lifecycleAttachDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&UNPLUG, 15., ui.accent),
            tr!(ui, "help.lifecycleDetachTitle"),
            tr!(ui, "help.lifecycleDetachDesc"),
        ))
        .child(legend_row(
            ui,
            symbol(&TRASH, 15., ui.danger),
            tr!(ui, "help.lifecycleKillTitle"),
            tr!(ui, "help.lifecycleKillDesc"),
        ));

    col()
        .key("settings-help-view")
        .w_full()
        .pb(12.)
        .gap(10.)
        .child(docs_card)
        .child(lifecycle_card)
        .child(workspace_card)
        .child(badges_card)
        .child(network_card)
        .child(gestures_card)
}
