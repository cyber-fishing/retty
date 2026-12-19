//! Connections & Ports drawer sections for:
//! - #35: Bundled `retty-net-helper` Auto status card, one-click SSH upload + explicit
//!   visible sudo install, retry, and health/build verification feedback.
//! - #39: Per-terminal real proxy state breakdown, mode-switch notice ("only applies to
//!   new terminals"), "New terminal" CTA, and the 8 standard proxy env var explanation.
//! - #40: Low-frequency host-aggregate shared network traffic counters and floating badge toggle.

use super::*;
use crate::config::Machine;
use crate::network_state::{
    HelperDeployStatus, STANDARD_PROXY_ENV_VARS, TerminalNetCapability, format_bytes, format_rate,
};

/// Status & one-click deploy/update card rendered inside Auto mode in Connections & Ports (#35).
pub(super) fn helper_status_card(ui: &Ui, state: &AppState, machine: &Machine, online: bool) -> El {
    let host = machine.id.clone();
    let status = state.helper_status(&host);
    let mut card = col()
        .key("tools-net-helper-card")
        .w_full()
        .px(10.)
        .py(8.)
        .gap(6.)
        .radius(7.)
        .fill(ui.raised)
        .border(1., ui.border);

    let (status_color, status_text, show_spinner, action_kind) =
        if !online || !machine.remote_daemon {
            (
                ui.muted,
                tr!(ui, "netHelper.connectFirst").to_owned(),
                false,
                None,
            )
        } else {
            match &status {
                HelperDeployStatus::Idle => (
                    ui.muted,
                    tr!(ui, "netHelper.probing").to_owned(),
                    false,
                    Some("recheck"),
                ),
                HelperDeployStatus::Probing => (
                    ui.accent,
                    tr!(ui, "netHelper.probing").to_owned(),
                    true,
                    None,
                ),
                HelperDeployStatus::UnsupportedPlatform => (
                    ui.muted,
                    tr!(ui, "netHelper.unsupported").to_owned(),
                    false,
                    None,
                ),
                HelperDeployStatus::Missing => (
                    ui.warning,
                    tr!(ui, "netHelper.missing").to_owned(),
                    false,
                    Some("install"),
                ),
                HelperDeployStatus::Outdated { running } => {
                    let mut msg = tr!(ui, "netHelper.outdated").to_owned();
                    if let Some(r) = running {
                        msg.push_str(&format!(" ({r})"));
                    }
                    (ui.warning, msg, false, Some("install"))
                }
                HelperDeployStatus::NewerIncompatible { running } => (
                    ui.warning,
                    format!("{} ({running})", tr!(ui, "netHelper.newer")),
                    false,
                    Some("recheck"),
                ),
                HelperDeployStatus::Staging => (
                    ui.accent,
                    tr!(ui, "netHelper.staging").to_owned(),
                    true,
                    None,
                ),
                HelperDeployStatus::AwaitingSudo { .. } => (
                    ui.accent,
                    tr!(ui, "netHelper.awaitingSudo").to_owned(),
                    true,
                    None,
                ),
                HelperDeployStatus::Verifying => (
                    ui.accent,
                    tr!(ui, "netHelper.verifying").to_owned(),
                    true,
                    None,
                ),
                HelperDeployStatus::Healthy { ipv6_ready, .. } => (
                    ui.online,
                    if *ipv6_ready {
                        tr!(ui, "netHelper.healthyDual").to_owned()
                    } else {
                        tr!(ui, "netHelper.healthyV4").to_owned()
                    },
                    false,
                    Some("recheck"),
                ),
                HelperDeployStatus::Failed { reason } => {
                    (ui.danger, reason.clone(), false, Some("retry"))
                }
            }
        };

    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut head = row()
        .w_full()
        .center_y()
        .gap(6.)
        .child(if show_spinner {
            spinner(ui, 12., ui.accent)
        } else {
            dot(status_color)
        })
        .child(
            text(tr!(ui, "netHelper.title"))
                .font(label_font(11., 600.))
                .color(ui.foreground)
                .grow(1.),
        );

    #[cfg(unix)]
    match action_kind {
        Some("install") => {
            let h = host.clone();
            head = head.child(
                text_button(
                    ui,
                    "tools-net-helper-install",
                    tr!(ui, "netHelper.installBtn"),
                    true,
                    move |s, _| s.install_or_update_net_helper(&h),
                )
                .h(22.)
                .px(8.),
            );
        }
        Some("retry") => {
            let h = host.clone();
            head = head.child(
                text_button(
                    ui,
                    "tools-net-helper-retry",
                    tr!(ui, "netHelper.retryBtn"),
                    true,
                    move |s, _| s.install_or_update_net_helper(&h),
                )
                .h(22.)
                .px(8.),
            );
        }
        Some("recheck") => {
            let h = host.clone();
            head = head.child(
                text_button(
                    ui,
                    "tools-net-helper-recheck",
                    tr!(ui, "netHelper.recheckBtn"),
                    false,
                    move |s, _| s.probe_net_helper(&h),
                )
                .h(22.)
                .px(8.),
            );
        }
        _ => {}
    }
    #[cfg(not(unix))]
    let _ = action_kind;

    card = card.child(head).child(
        text(status_text)
            .key("tools-net-helper-status")
            .font(label_font(11., 450.))
            .color(status_color)
            .w_full()
            .wrap_anywhere(),
    );
    card
}

/// Per-terminal real network state summary, mode-change notice, 8-var explainer,
/// and floating pill visibility toggle inside Connections & Ports (#39, #40).
pub(super) fn terminals_network_section(ui: &Ui, state: &AppState, machine: &Machine) -> El {
    let host = machine.id.clone();
    let summary = state.host_network_summary(&host);
    let mut section = col().key("tools-terminals-network").w_full().gap(8.);

    // Explicit rule: mode/share changes only apply to newly created terminals (#39).
    let change_notice = state.net_ui.mode_change_notice.get(&host);
    if summary.total() > 0 || change_notice.is_some() {
        let mut lines = Vec::new();
        if summary.ebpf_working > 0 {
            lines.push(tr!(
                ui,
                "netState.summaryEbpf",
                count = summary.ebpf_working
            ));
        }
        if summary.env_working > 0 {
            lines.push(tr!(ui, "netState.summaryEnv", count = summary.env_working));
        }
        if summary.env_degraded > 0 {
            lines.push(tr!(
                ui,
                "netState.summaryDegraded",
                count = summary.env_degraded
            ));
        }
        if summary.not_shared > 0 {
            lines.push(tr!(
                ui,
                "netState.summaryUnshared",
                count = summary.not_shared
            ));
        }
        if summary.stale_upstream > 0 {
            lines.push(tr!(
                ui,
                "netState.summaryStale",
                count = summary.stale_upstream
            ));
        }
        if summary.unknown > 0 {
            lines.push(tr!(ui, "netState.summaryUnknown", count = summary.unknown));
        }

        let scope_heading = match change_notice {
            Some(change) if !change.share_enabled => {
                format!(
                    "{} · {}",
                    tr!(ui, "netState.terminalsTitle"),
                    tr!(ui, "netState.notShared")
                )
            }
            Some(change) => {
                let mode_name = match change.mode {
                    crate::core::network_mode::NetworkShareMode::Env => {
                        tr!(ui, "machine.netModeEnv")
                    }
                    _ => tr!(ui, "machine.netModeAuto"),
                };
                format!("{} · {mode_name}", tr!(ui, "netState.terminalsTitle"))
            }
            None => tr!(ui, "netState.terminalsTitle").to_owned(),
        };

        let new_host = host.clone();
        let mut notice = col()
            .key("tools-net-scope-notice")
            .w_full()
            .px(12.)
            .py(10.)
            .gap(6.)
            .radius(9.)
            .fill(ui.field_bg)
            .border(
                1.,
                if summary.stale_upstream > 0 {
                    ui.danger.alpha(0.45)
                } else {
                    ui.border
                },
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(6.)
                    .child(
                        text(scope_heading)
                            .font(label_font(11.5, 650.))
                            .color(ui.foreground)
                            .min_w(0.)
                            .grow(1.)
                            .truncate_fade(),
                    )
                    .child(
                        text_button(
                            ui,
                            "tools-net-new-terminal",
                            tr!(ui, "netState.newTerminal"),
                            false,
                            move |s, _| s.new_terminal_for_host(&new_host),
                        )
                        .h(22.)
                        .px(8.),
                    ),
            )
            .child(
                text(tr!(ui, "netState.newTerminalsOnly"))
                    .key("tools-net-new-only-hint")
                    .font(label_font(11., 450.))
                    .color(ui.muted)
                    .w_full()
                    .wrap_anywhere(),
            );

        if !lines.is_empty() {
            notice = notice.child(
                text(
                    lines
                        .iter()
                        .map(|l| format!("• {l}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
                .key("tools-net-summary-counts")
                .font(label_font(11., 500.))
                .color(ui.body)
                .w_full()
                .wrap_anywhere(),
            );
        }

        for entry in &summary.items {
            let (glyph, label, color, is_error) =
                super::net_badge::badge_visuals(ui, &entry.resolved);
            let mut meta = Vec::new();
            if entry.resolved.capability == TerminalNetCapability::DualStack {
                meta.push(tr!(ui, "netState.capDualStack").to_owned());
            } else if entry.resolved.capability == TerminalNetCapability::Ipv4Only {
                meta.push(tr!(ui, "netState.capIpv4Only").to_owned());
            }
            if let Some(port) = entry.resolved.upstream_port {
                meta.push(format!(":{port}"));
            }
            let status_line = if meta.is_empty() {
                format!("{glyph} {label}")
            } else {
                format!("{glyph} {label} · {}", meta.join(" · "))
            };
            let mut item = col()
                .key(format!("tools-net-term-{}", entry.id))
                .w_full()
                .px(9.)
                .py(6.)
                .gap(2.)
                .radius(7.)
                .fill(if is_error {
                    ui.danger.alpha(0.08)
                } else {
                    ui.raised
                })
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(6.)
                        .child(
                            text(format!("{} · {}", entry.page_name, entry.title))
                                .font(label_font(11.5, 550.))
                                .color(ui.foreground)
                                .min_w(0.)
                                .grow(1.)
                                .truncate_fade(),
                        )
                        .child(text(status_line).font(label_font(10.5, 600.)).color(color)),
                );
            if let Some(reason) = &entry.resolved.reason {
                item = item.child(
                    text(reason.clone())
                        .font(label_font(10.5, 450.))
                        .color(if is_error { ui.danger } else { ui.muted })
                        .w_full()
                        .wrap_anywhere(),
                );
            }
            notice = notice.child(item);
        }
        section = section.child(notice);
    }

    // Collapsible 8 standard proxy env vars explanation (#39).
    let expanded = state.net_ui.env_vars_expanded.contains(&host);
    let toggle_host = host.clone();
    let mut env_card = col()
        .key("tools-net-env-vars")
        .w_full()
        .px(12.)
        .py(8.)
        .gap(6.)
        .radius(8.)
        .fill(ui.field_bg)
        .child(
            button(ui, row())
                .key("tools-net-env-vars-toggle")
                .role("button")
                .label(tr!(ui, "netState.envVarsToggle"))
                .w_full()
                .center_y()
                .gap(6.)
                .on_press(move |s: &mut AppState| s.toggle_env_vars_help(&toggle_host))
                .child(
                    text(tr!(ui, "netState.envVarsToggle"))
                        .font(label_font(11.5, 600.))
                        .color(ui.body)
                        .grow(1.),
                )
                .child(symbol(if expanded { &UP } else { &DOWN }, 12., ui.muted)),
        );
    if expanded {
        let port_str = state
            .shared_port(&host)
            .map(|p| p.to_string())
            .unwrap_or_else(|| "<port>".into());
        let vars_text = STANDARD_PROXY_ENV_VARS
            .iter()
            .map(|(k, v)| format!("{k}={}", v.replace("<port>", &port_str)))
            .collect::<Vec<_>>()
            .join("\n");
        env_card = env_card
            .child(
                text(tr!(ui, "netState.envVarsDesc"))
                    .font(label_font(11., 450.))
                    .color(ui.muted)
                    .w_full()
                    .wrap_anywhere(),
            )
            .child(
                text(vars_text)
                    .font(label_font(10.5, 450.).mono())
                    .color(ui.body)
                    .w_full()
                    .wrap_anywhere(),
            );
    }
    section = section.child(env_card);

    // Floating Pane network badge preference toggle (#40).
    section = section.child(forms::switch(
        ui,
        "toggle-network-badge",
        tr!(ui, "netState.badgeToggle"),
        tr!(ui, "netState.badgeToggleHelp"),
        state.config.show_network_badge,
        |s, _| s.toggle_network_badge(),
    ));

    section
}

/// Host-aggregate data-plane traffic statistics card inside Connections & Ports (#40).
pub(super) fn traffic_section(ui: &Ui, state: &AppState, machine_id: &str) -> Option<El> {
    let shared = state.shared_port(machine_id).is_some();
    let sampled = state.host_traffic(machine_id);
    if !shared && sampled.is_none() {
        return None;
    }

    let mut card = col()
        .key("tools-net-traffic")
        .w_full()
        .px(12.)
        .py(10.)
        .gap(5.)
        .radius(10.)
        .fill(ui.field_bg)
        .child(
            text(tr!(ui, "netTraffic.title"))
                .font(label_font(11.5, 650.))
                .color(ui.foreground),
        )
        .child(
            text(tr!(ui, "netTraffic.note"))
                .font(label_font(10.5, 450.))
                .color(ui.muted)
                .w_full()
                .wrap_anywhere(),
        );

    if let Some((snap, rates)) = sampled {
        card = card
            .child(
                row().w_full().gap(8.).child(
                    text(format!(
                        "{}: ↑ {} · ↓ {}",
                        tr!(ui, "netTraffic.rate"),
                        format_rate(rates.tx_bytes_per_sec),
                        format_rate(rates.rx_bytes_per_sec)
                    ))
                    .key("tools-net-traffic-rate")
                    .font(label_font(11., 550.).mono())
                    .color(ui.body),
                ),
            )
            .child(
                text(format!(
                    "{}: ↑ {} · ↓ {}",
                    tr!(ui, "netTraffic.total"),
                    format_bytes(snap.tx_bytes),
                    format_bytes(snap.rx_bytes)
                ))
                .key("tools-net-traffic-total")
                .font(label_font(11., 500.).mono())
                .color(ui.muted),
            )
            .child(
                text(tr!(
                    ui,
                    "netTraffic.conns",
                    active = snap.active_conns,
                    total = snap.total_conns,
                    failed = snap.failed_conns
                ))
                .key("tools-net-traffic-conns")
                .font(label_font(11., 500.))
                .color(ui.muted),
            );
        if let Some(idle) = snap.idle_for {
            let secs = idle.as_secs();
            let age = if secs < 60 {
                tr!(ui, "tools.recent").to_owned()
            } else if secs < 3600 {
                tr!(ui, "tools.minutes", minutes = secs / 60)
            } else {
                tr!(ui, "tools.hours", hours = secs / 3600)
            };
            card = card.child(
                text(tr!(ui, "netTraffic.lastActivity", age = age))
                    .font(label_font(10.5, 450.))
                    .color(ui.faint),
            );
        }
        if snap.last_error != retty_net::TrafficErrorKind::None {
            card = card.child(
                text(tr!(
                    ui,
                    "netTraffic.lastError",
                    kind = snap.last_error.as_code()
                ))
                .key("tools-net-traffic-error")
                .font(label_font(10.5, 550.).mono())
                .color(ui.warning),
            );
        }
    } else {
        card = card.child(
            text(tr!(ui, "netTraffic.idle"))
                .font(label_font(11., 450.))
                .color(ui.faint),
        );
    }
    Some(card)
}
