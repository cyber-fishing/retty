//! Notification center tab inside the unified right-hand drawer.

use super::*;
use crate::core::notify::AlertKind;
use crate::notify::center::NotificationRecord;

fn relative_age(ui: &Ui, at: std::time::Instant) -> String {
    let seconds = at.elapsed().as_secs();
    match seconds {
        0..=59 => tr!(ui, "time.now").to_owned(),
        60..=3599 => tr!(ui, "time.minutes", count = seconds / 60),
        3600..=86399 if seconds / 3600 == 1 => tr!(ui, "time.hours.one", count = 1),
        3600..=86399 => tr!(ui, "time.hours.other", count = seconds / 3600),
        _ if seconds / 86400 == 1 => tr!(ui, "time.days.one", count = 1),
        _ => tr!(ui, "time.days.other", count = seconds / 86400),
    }
}

fn kind_visuals(ui: &Ui, kind: AlertKind) -> (&'static str, rune::Color) {
    match kind {
        AlertKind::Blocked => (tr!(ui, "notify.blocked"), ui.warning),
        AlertKind::Error => (tr!(ui, "notify.error"), ui.danger),
        AlertKind::Done => (tr!(ui, "notify.done"), ui.online),
        AlertKind::Bell => (tr!(ui, "notify.bell"), ui.accent),
    }
}

fn record_card(ui: &Ui, state: &AppState, record: &NotificationRecord) -> El {
    let (status_label, tone) = kind_visuals(ui, record.kind);
    let id = record.id;
    let alive = state.session(record.session_id).is_some();
    let title = match record.agent_name.as_deref() {
        Some(agent) if !agent.is_empty() => format!("{agent} · {}", record.machine_name),
        _ => record.machine_name.clone(),
    };
    let age = relative_age(ui, record.received_at);
    let badge = row()
        .px(7.)
        .py(2.)
        .radius(6.)
        .fill(tone.alpha(0.16))
        .center_y()
        .gap(5.)
        .child(dot(tone))
        .child(
            text(status_label)
                .font(label_font(10.5, 650.))
                .color(tone)
                .nowrap(),
        );

    let mut header = row()
        .w_full()
        .center_y()
        .gap(6.)
        .child(badge)
        .children(
            record
                .unread
                .then(|| dot(ui.accent).key(format!("notify-unread-{id}"))),
        )
        .child(el().grow(1.))
        .child(
            text(age)
                .font(label_font(10.5, 500.))
                .color(ui.faint)
                .nowrap(),
        )
        .child(
            glyph_button(
                ui,
                format!("notify-remove-{id}"),
                tr!(ui, "notify.remove"),
                &CLOSE,
                move |s, _| s.remove_notification_record(id),
            )
            .size(22., 22.),
        );
    if !alive {
        header = header.child(
            text(tr!(ui, "notify.closed"))
                .font(label_font(10., 550.))
                .color(ui.faint)
                .nowrap(),
        );
    }

    button(ui, col())
        .key(format!("notify-item-{id}"))
        .role("button")
        .label(format!("{status_label} · {title} · {}", record.tab_title))
        .w_full()
        .px(12.)
        .py(10.)
        .gap(5.)
        .radius(10.)
        .fill(if record.unread {
            ui.raised
        } else {
            ui.field_bg
        })
        .border(
            1.,
            if record.unread {
                tone.alpha(0.32)
            } else {
                ui.border
            },
        )
        .on_press(move |s: &mut AppState| s.activate_notification(id))
        .child(header)
        .child(
            text(title)
                .font(label_font(12.5, if record.unread { 650. } else { 550. }))
                .color(if alive { ui.foreground } else { ui.muted })
                .nowrap()
                .w_full()
                .truncate_fade(),
        )
        .child(
            text(record.tab_title.clone())
                .font(label_font(11.5, 450.))
                .color(ui.muted)
                .nowrap()
                .w_full()
                .truncate_fade(),
        )
}

pub(super) fn body(ui: &Ui, state: &AppState) -> El {
    let records = state.notify_center.records();
    let unread = state.notify_center.unread_count();
    let mut top = row()
        .key("notify-center-toolbar")
        .w_full()
        .center_y()
        .gap(6.)
        .child(
            text(if unread > 0 {
                tr!(ui, "notify.unreadSummary", count = unread)
            } else {
                tr!(ui, "notify.allCount", count = records.len())
            })
            .font(label_font(11.5, 600.))
            .color(ui.muted)
            .grow(1.),
        );
    if unread > 0 {
        top = top.child(
            text_button(
                ui,
                "notify-mark-all-read",
                tr!(ui, "notify.markAllRead"),
                false,
                |s, _| s.mark_all_notifications_read(),
            )
            .h(24.)
            .px(8.),
        );
    }
    if !records.is_empty() {
        top = top.child(
            text_button(
                ui,
                "notify-clear",
                tr!(ui, "notify.clear"),
                false,
                |s, _| s.clear_notifications(),
            )
            .h(24.)
            .px(8.),
        );
    }

    let mut list = col()
        .key("notify-center-scroll")
        .scroll(rune::ScrollSpec::default())
        .min_h(0.)
        .grow(1.)
        .w_full()
        .pb(18.)
        .gap(8.);

    if records.is_empty() {
        list = list.child(
            col()
                .key("notify-center-empty")
                .w_full()
                .px(16.)
                .py(28.)
                .gap(8.)
                .center()
                .radius(12.)
                .fill(ui.field_bg)
                .child(symbol(&BELL, 22., ui.faint))
                .child(
                    text(tr!(ui, "notify.empty"))
                        .font(label_font(13., 600.))
                        .color(ui.body),
                )
                .child(
                    text(tr!(ui, "notify.emptyHelp"))
                        .font(label_font(11.5, 450.))
                        .color(ui.muted)
                        .w_full()
                        .wrap_anywhere(),
                ),
        );
    } else {
        for record in records {
            list = list.child(record_card(ui, state, record));
        }
    }

    col()
        .key("notifications-drawer")
        .w_full()
        .min_h(0.)
        .grow(1.)
        .px(20.)
        .gap(10.)
        .child(top)
        .child(list)
}
