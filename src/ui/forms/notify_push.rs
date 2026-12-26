//! Settings -> Behavior card for conditional external push notifications.

use super::*;
use crate::notify::push::PushTransport;

fn transport_label(ui: &Ui, transport: PushTransport) -> &'static str {
    match transport {
        PushTransport::Webhook => tr!(ui, "notifyPush.transportWebhook"),
        PushTransport::Command => tr!(ui, "notifyPush.transportCommand"),
    }
}

fn transport_key(transport: PushTransport) -> &'static str {
    match transport {
        PushTransport::Webhook => "webhook",
        PushTransport::Command => "command",
    }
}

fn target_labels(ui: &Ui, transport: PushTransport) -> (&'static str, &'static str) {
    match transport {
        PushTransport::Webhook => (
            tr!(ui, "notifyPush.targetWebhook"),
            tr!(ui, "notifyPush.targetWebhookHint"),
        ),
        PushTransport::Command => (
            tr!(ui, "notifyPush.targetCommand"),
            tr!(ui, "notifyPush.targetCommandHint"),
        ),
    }
}

pub(super) fn card(ui: &Ui, state: &AppState, form: &SettingsForm) -> El {
    let push = &form.notify_push;
    let mut root = col()
        .key("settings-notify-push")
        .w_full()
        .px(12.)
        .py(10.)
        .gap(9.)
        .radius(10.)
        .fill(ui.field_bg)
        .border(1., ui.border)
        .child(switch(
            ui,
            "setting-notify-push-enabled",
            tr!(ui, "notifyPush.enabled"),
            tr!(ui, "notifyPush.enabledHelp"),
            push.enabled,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.notify_push.enabled = !f.notify_push.enabled;
                }
            },
        ));

    if !push.enabled {
        return root;
    }

    let mut transports = row().w_full().gap(5.).center_y().flex_wrap();
    for transport in PushTransport::ALL {
        let active = push.transport == transport;
        let label = transport_label(ui, transport);
        transports = transports.child(
            button(ui, row())
                .key(format!(
                    "setting-push-transport-{}",
                    transport_key(transport)
                ))
                .role("radio")
                .checked(active)
                .label(label)
                .h(26.)
                .px(9.)
                .center_y()
                .radius(6.)
                .fill(if active {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .border(1., if active { ui.accent } else { ui.border })
                .on_press(move |s: &mut AppState| {
                    if let Panel::Settings(f) = &mut s.panel {
                        f.notify_push.transport = transport;
                    }
                })
                .child(
                    text(label)
                        .font(label_font(11.5, if active { 600. } else { 500. }))
                        .color(if active { ui.accent } else { ui.body })
                        .nowrap(),
                ),
        );
    }

    let (target_label, target_hint) = target_labels(ui, push.transport);
    let target_input = text_input(&push.target, field_font().mono())
        .key("setting-push-target")
        .label(target_label)
        .placeholder(target_hint, ui.faint)
        .single_line()
        .w_full()
        .h(32.)
        .px(9.)
        .py(6.)
        .radius(6.)
        .fill(ui.raised)
        .border(1., ui.border)
        .color(ui.foreground)
        .on_edit(|s: &mut AppState| s.form_field(2));

    let toggle_pill =
        |key: &'static str,
         label: &'static str,
         active: bool,
         on_toggle: fn(&mut crate::notify::push::PushFormState)| {
            button(ui, row())
                .key(key)
                .role("checkbox")
                .checked(active)
                .label(label)
                .h(26.)
                .px(9.)
                .center_y()
                .radius(6.)
                .fill(if active {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .border(1., if active { ui.accent } else { ui.border })
                .on_press(move |s: &mut AppState| {
                    if let Panel::Settings(f) = &mut s.panel {
                        on_toggle(&mut f.notify_push);
                    }
                })
                .child(
                    text(label)
                        .font(label_font(11.5, if active { 600. } else { 500. }))
                        .color(if active { ui.accent } else { ui.body })
                        .nowrap(),
                )
        };

    let triggers = row()
        .w_full()
        .gap(5.)
        .center_y()
        .flex_wrap()
        .child(toggle_pill(
            "setting-push-trigger-blocked",
            tr!(ui, "notifyPush.triggerBlocked"),
            push.on_blocked,
            |p| p.on_blocked = !p.on_blocked,
        ))
        .child(toggle_pill(
            "setting-push-trigger-error",
            tr!(ui, "notifyPush.triggerError"),
            push.on_error,
            |p| p.on_error = !p.on_error,
        ))
        .child(toggle_pill(
            "setting-push-trigger-done",
            tr!(ui, "notifyPush.triggerDone"),
            push.on_done,
            |p| p.on_done = !p.on_done,
        ))
        .child(toggle_pill(
            "setting-push-trigger-bell",
            tr!(ui, "notifyPush.triggerBell"),
            push.on_bell,
            |p| p.on_bell = !p.on_bell,
        ));

    let keywords_input = text_input(&push.keywords, field_font().mono())
        .key("setting-push-keywords")
        .label(tr!(ui, "notifyPush.keywords"))
        .placeholder(tr!(ui, "notifyPush.keywordsHint"), ui.faint)
        .single_line()
        .w_full()
        .h(32.)
        .px(9.)
        .py(6.)
        .radius(6.)
        .fill(ui.raised)
        .border(1., ui.border)
        .color(ui.foreground)
        .on_edit(|s: &mut AppState| s.form_field(3));

    let mut cooldowns = row().gap(5.).center_y().flex_wrap();
    for secs in [15u64, 30, 60, 300] {
        let active = push.cooldown_secs == secs;
        let label = if secs >= 60 {
            tr!(ui, "notifyPush.cooldownMins", mins = secs / 60)
        } else {
            tr!(ui, "notifyPush.cooldownSecs", secs = secs)
        };
        cooldowns = cooldowns.child(
            button(ui, row())
                .key(format!("setting-push-cooldown-{secs}"))
                .role("radio")
                .checked(active)
                .label(label.clone())
                .h(26.)
                .px(9.)
                .center_y()
                .radius(6.)
                .fill(if active {
                    ui.accent.alpha(0.16)
                } else {
                    ui.raised
                })
                .border(1., if active { ui.accent } else { ui.border })
                .on_press(move |s: &mut AppState| {
                    if let Panel::Settings(f) = &mut s.panel {
                        f.notify_push.cooldown_secs = secs;
                    }
                })
                .child(
                    text(label)
                        .font(label_font(11.5, if active { 600. } else { 500. }))
                        .color(if active { ui.accent } else { ui.body })
                        .nowrap(),
                ),
        );
    }

    let mut test_row = row().w_full().gap(8.).center_y().flex_wrap().child(
        text_button(
            ui,
            "setting-push-test",
            tr!(ui, "notifyPush.testBtn"),
            false,
            |s, _| s.test_notify_push(),
        )
        .h(28.)
        .px(10.),
    );
    if state.notify_push.test_in_flight {
        test_row = test_row.child(spinner(ui, 12., ui.accent)).child(
            text(tr!(ui, "notifyPush.testSending"))
                .font(label_font(11.2, 500.))
                .color(ui.muted),
        );
    } else if let Some(result) = &state.notify_push.last_test {
        match result {
            Ok(_) => {
                test_row = test_row.child(
                    text(tr!(ui, "notifyPush.testSent"))
                        .font(label_font(11.2, 550.))
                        .color(ui.online),
                );
            }
            Err(error) => {
                test_row = test_row.child(
                    text(tr!(ui, "notifyPush.testFailed", error = error))
                        .font(label_font(11.2, 500.))
                        .color(ui.warning)
                        .min_w(0.)
                        .shrink()
                        .wrap_anywhere(),
                );
            }
        }
    }

    root = root
        .child(divider(ui))
        .child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    text(tr!(ui, "notifyPush.transport"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                )
                .child(transports),
        )
        .child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    text(target_label)
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                )
                .child(target_input),
        )
        .child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    text(tr!(ui, "notifyPush.triggers"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                )
                .child(triggers),
        )
        .child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    text(tr!(ui, "notifyPush.keywords"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                )
                .child(keywords_input),
        )
        .child(switch(
            ui,
            "setting-push-unfocused",
            tr!(ui, "notifyPush.onlyUnfocused"),
            tr!(ui, "notifyPush.onlyUnfocusedHelp"),
            push.only_when_unfocused,
            |s, _| {
                if let Panel::Settings(f) = &mut s.panel {
                    f.notify_push.only_when_unfocused = !f.notify_push.only_when_unfocused;
                }
            },
        ))
        .child(
            col()
                .w_full()
                .gap(5.)
                .child(
                    text(tr!(ui, "notifyPush.cooldown"))
                        .font(label_font(12., 600.))
                        .color(ui.foreground),
                )
                .child(cooldowns),
        )
        .child(test_row);

    root
}
