use super::*;

fn forward_label(ui: &Ui, mapping: &retty_net::forward::Mapping) -> String {
    let host = &mapping.remote_host;
    let remote = if host.contains(':') {
        format!("[{host}]:{}", mapping.remote_port)
    } else {
        format!("{host}:{}", mapping.remote_port)
    };
    tr!(
        ui,
        "sidebar.forward",
        local = mapping.local_port,
        remote = remote
    )
}

/// Only show confirmed channels. A reverse SOCKS listener is separate from
/// the number of local ports forwarding to this machine.
pub(super) fn network_badges(ui: &Ui, state: &AppState, host: &str, sidebar: bool) -> Option<El> {
    let shared = state.shared_port(host);
    let mut details = Vec::new();
    if let Some(port) = shared {
        details.push(tr!(ui, "sidebar.reverse", port = port));
    }
    let mut count = 0;
    for mapping in ui.mappings.iter().filter(|m| m.machine_id == host) {
        count += 1;
        details.push(forward_label(ui, mapping));
    }
    if details.is_empty() {
        return None;
    }

    let key = if sidebar {
        format!("network-{host}")
    } else {
        format!("status-network-{host}")
    };
    let host = host.to_owned();
    let help = details.join("\n");
    let mut group = button(ui, row())
        .key(key.clone())
        .role("button")
        .label(format!("{} · {help}", tr!(ui, "sidebar.connections")))
        .help(help)
        .h(26.)
        .px(5.)
        .gap(9.)
        .center_y()
        .radius(6.)
        .on_press(move |s: &mut AppState| s.machine_tools(&host));
    if shared.is_some() {
        group = group.child(symbol(&GLOBE, 15., ui.online).key(format!("{key}-share")));
    }
    if count > 0 {
        group = group.child(
            row()
                .key(format!("{key}-forwards"))
                .center_y()
                .gap(3.)
                .child(symbol(&PORT_FORWARD, 16., ui.accent))
                .child(
                    text(count.to_string())
                        .key(format!("{key}-count"))
                        .font(label_font(11.5, 550.).mono())
                        .color(ui.body),
                ),
        );
    }
    Some(group)
}

fn idle_label(ui: &Ui, seconds: u64) -> String {
    match seconds {
        0..=59 => tr!(ui, "tools.recent").to_owned(),
        60..=3599 => tr!(ui, "tools.minutes", minutes = seconds / 60),
        _ => tr!(ui, "tools.hours", hours = seconds / 3600),
    }
}

fn sample_age(ui: &Ui, at: std::time::Instant) -> String {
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct HistoryMark {
    rect: [f32; 4],
    reading: crate::latency::Reading,
}

fn history_marks(
    history: &[crate::latency::Observation],
    width: f32,
    height: f32,
) -> Vec<HistoryMark> {
    use crate::latency::Reading;
    let count = history.len();
    let slot = width / 24.;
    let start = width - count as f32 * slot;
    let plot_height = height - 12.;
    let maximum = history
        .iter()
        .filter_map(|sample| match sample.reading {
            Reading::Timed(duration) => Some(duration.as_secs_f64()),
            _ => None,
        })
        .fold(0_f64, f64::max);
    history
        .iter()
        .enumerate()
        .filter_map(|(index, sample)| {
            let center = start + (index as f32 + 0.5) * slot;
            let rect = match sample.reading {
                Reading::Timed(duration) => {
                    let bar_width = (slot - 2.).clamp(2., 8.);
                    let bar_height = if maximum > 0. {
                        ((duration.as_secs_f64() / maximum) as f32 * plot_height)
                            .clamp(2., plot_height)
                    } else {
                        2.
                    };
                    [
                        center - bar_width / 2.,
                        height - 8. - bar_height,
                        bar_width,
                        bar_height,
                    ]
                }
                Reading::TimedOut | Reading::Unreachable | Reading::Unknown => {
                    // A failure tick is not a zero-height RTT bar.
                    [center - 2., height - 5., 4., 3.]
                }
                Reading::Pending => return None,
            };
            Some(HistoryMark {
                rect,
                reading: sample.reading,
            })
        })
        .collect()
}

fn latency_summary(ui: &Ui, history: &[crate::latency::Observation]) -> String {
    use crate::latency::Reading;
    let mut min = None::<std::time::Duration>;
    let mut max = None::<std::time::Duration>;
    let mut sum = std::time::Duration::ZERO;
    let mut count = 0u32;
    for sample in history {
        if let Reading::Timed(duration) = sample.reading {
            min = Some(min.map_or(duration, |m| m.min(duration)));
            max = Some(max.map_or(duration, |m| m.max(duration)));
            sum += duration;
            count += 1;
        }
    }
    if let (Some(min), Some(max)) = (min, max)
        && count > 0
    {
        let avg = sum / count;
        tr!(
            ui,
            "latency.range",
            min = latency_duration(min),
            avg = latency_duration(avg),
            max = latency_duration(max)
        )
    } else {
        tr!(ui, "latency.history").to_owned()
    }
}

fn latency_history(ui: &Ui, snapshot: &crate::latency::Snapshot) -> Option<El> {
    use crate::latency::Reading;
    if snapshot.history.is_empty() {
        return None;
    }
    let summary = latency_summary(ui, &snapshot.history);
    let history = snapshot.history.clone();
    let count = history.len().min(24);
    let mut overlay = row()
        .key("latency-history-slots")
        .absolute(0., 0.)
        .w_full()
        .h_full();
    if count < 24 {
        overlay = overlay.child(
            el().key("latency-bar-pad")
                .flex_basis(0.)
                .grow((24 - count) as f32)
                .h_full()
                .help(summary.clone()),
        );
    }
    for (index, sample) in snapshot.history.iter().enumerate() {
        let value = match sample.reading {
            Reading::Timed(duration) => latency_duration(duration),
            Reading::TimedOut => tr!(ui, "latency.timeout").to_owned(),
            Reading::Unreachable => tr!(ui, "latency.unreachable").to_owned(),
            Reading::Unknown => tr!(ui, "latency.unknown").to_owned(),
            Reading::Pending => tr!(ui, "latency.pending").to_owned(),
        };
        let tip = format!("#{}  ·  {value}\n{summary}", index + 1);
        overlay = overlay.child(
            el().key(format!("latency-bar-{index}"))
                .flex_basis(0.)
                .grow(1.)
                .h_full()
                .radius(3.)
                .hover(ui.foreground.alpha(0.10))
                .help(tip),
        );
    }
    let accent = ui.accent;
    let warning = ui.warning;
    let danger = ui.danger;
    let faint = ui.faint;
    let baseline = ui.hairline;
    let surface = ui.field_bg;
    Some(
        el().key("latency-history")
            .role("img")
            .label(format!("{} · {summary}", tr!(ui, "latency.history")))
            .w_full()
            .h(30.)
            .fill(surface)
            .radius(6.)
            .shape_with(move |[width, height], _| {
                let mut shape = rune::Shape::new().rect([0., height - 7., width, 1.], baseline);
                for mark in history_marks(&history, width, height) {
                    shape = match mark.reading {
                        Reading::Timed(_) => {
                            shape.rounded_rect_corners(mark.rect, [2., 2., 0., 0.], accent)
                        }
                        Reading::TimedOut => shape.rect(mark.rect, warning),
                        Reading::Unreachable => shape.rect(mark.rect, danger),
                        Reading::Unknown => shape.rect(mark.rect, faint),
                        Reading::Pending => shape,
                    };
                }
                shape
            })
            .child(overlay),
    )
}

fn latency_badge_info(
    ui: &Ui,
    endpoint: &crate::latency::Endpoint,
    snapshot: &crate::latency::Snapshot,
) -> (String, rune::Color, String, Option<String>) {
    use crate::latency::{Endpoint, Reading, Service};
    let (value, color) = match snapshot.reading {
        Reading::Timed(duration) => (
            latency_duration(duration),
            if snapshot.service == Service::Other || duration.as_millis() >= 200 {
                ui.warning
            } else {
                ui.muted
            },
        ),
        Reading::Pending => ("…".to_owned(), ui.faint),
        Reading::TimedOut => (tr!(ui, "latency.timeout").to_owned(), ui.danger),
        Reading::Unreachable => (tr!(ui, "latency.unreachable").to_owned(), ui.danger),
        Reading::Unknown => (tr!(ui, "latency.unknown").to_owned(), ui.faint),
    };
    let stats = snapshot.statistics;
    let service = match (endpoint, snapshot.service) {
        (Endpoint::Ssh(..), Service::Ssh) => tr!(ui, "latency.sshService"),
        (Endpoint::Ssh(..), Service::Other) => tr!(ui, "latency.nonSsh"),
        #[cfg(unix)]
        (Endpoint::Tunnel(_), Service::Tunnel) => tr!(ui, "latency.tunnelService"),
        (Endpoint::Relay { .. }, Service::Ssh) => tr!(ui, "latency.relayService"),
        _ => tr!(ui, "latency.unknown"),
    };
    let mut tooltip = vec![format!("{service} · {value}")];
    if let Some(jitter) = stats.jitter {
        tooltip.push(format!(
            "{}: {}",
            tr!(ui, "latency.jitter"),
            latency_duration(jitter)
        ));
    }
    if stats.sample_count > 0 {
        let rate = stats.timeout_rate.map_or(0., |r| (r * 100.).round());
        tooltip.push(format!(
            "{}: {}% ({}/{})",
            tr!(ui, "latency.timeoutRate"),
            rate,
            stats.timeout_count,
            stats.sample_count
        ));
    }
    if let Some(sample) = snapshot.history.last() {
        tooltip.push(format!(
            "{}: {}",
            tr!(ui, "latency.lastSample"),
            sample_age(ui, sample.at)
        ));
    }
    // Only surface an inline warning when the link is actually degraded.
    let mut warning_parts = Vec::new();
    if stats.timeout_count > 0 {
        warning_parts.push(format!(
            "{} {}/{}",
            tr!(ui, "latency.timeout"),
            stats.timeout_count,
            stats.sample_count
        ));
    }
    if let Some(jitter) = stats.jitter
        && jitter.as_millis() >= 40
    {
        warning_parts.push(format!(
            "{} {}",
            tr!(ui, "latency.jitter"),
            latency_duration(jitter)
        ));
    }
    let warning = (!warning_parts.is_empty()).then(|| warning_parts.join(" · "));
    (value, color, tooltip.join("\n"), warning)
}

#[cfg(unix)]
fn session_details(ui: &Ui, session: &crate::terminal::TerminalSession) -> Option<El> {
    use crate::diagnostics::ConnectionStage;
    let diagnostic = session.connection_diagnostic();
    let caps = session.capabilities();
    let limited = session.daemon().is_some() && caps != retty_daemon::SessionCapabilities::CURRENT;
    if diagnostic.is_none() && !limited {
        return None;
    }
    let title = match diagnostic.map(|d| d.stage()) {
        Some(ConnectionStage::AddressResolution) => tr!(ui, "diagnosis.address"),
        Some(ConnectionStage::PortUnreachable) => tr!(ui, "diagnosis.port"),
        Some(ConnectionStage::SshAuthentication) => tr!(ui, "diagnosis.auth"),
        Some(ConnectionStage::ServiceStart) => tr!(ui, "diagnosis.start"),
        Some(ConnectionStage::VersionMismatch) => tr!(ui, "diagnosis.version"),
        Some(ConnectionStage::ChannelInterrupted) => tr!(ui, "diagnosis.interrupted"),
        Some(ConnectionStage::SessionMissing) => tr!(ui, "diagnosis.missing"),
        Some(ConnectionStage::ProcessExit) => tr!(ui, "diagnosis.exit"),
        None => tr!(ui, "diagnosis.limited"),
    };
    let mut title = title.to_owned();
    if let Some(exit) = diagnostic.and_then(|d| d.exit()) {
        if let Some(code) = exit.code {
            title.push_str(&format!(" · {code}"));
        }
        if let Some(signal) = &exit.signal {
            title.push_str(&format!(" · {signal}"));
        }
    }
    let id = session.id;
    let diagnostic = diagnostic.cloned();
    Some(
        row()
            .key("session-diagnostic")
            .center_y()
            .gap(6.)
            .w_full()
            .child(symbol(&INFO, 14., ui.warning))
            .child(
                text(title)
                    .font(label_font(12., 550.))
                    .color(ui.body)
                    .grow(1.)
                    .min_w(0.)
                    .wrap_anywhere(),
            )
            .child(
                glyph_button(
                    ui,
                    "copy-diagnostic",
                    tr!(ui, "diagnosis.copy"),
                    &COPY,
                    move |s, tx| {
                        if s.focused_id() != Some(id) {
                            return;
                        }
                        let mut summary = format!(
                            "hyperlinks={} graphics={} logical_history={} palette={}",
                            caps.hyperlinks, caps.graphics, caps.logical_history, caps.palette
                        );
                        if let Some(diagnostic) = &diagnostic {
                            summary.push('\n');
                            summary.push_str(&diagnostic.redacted_summary());
                        }
                        tx.copy(summary);
                        s.acknowledge(tr!("diagnosis.copied"));
                    },
                )
                .size(24., 24.),
            ),
    )
}

fn route_reading(
    ui: &Ui,
    reading: Option<crate::latency::Reading>,
    proxied: bool,
) -> (String, rune::Color) {
    use crate::latency::Reading;
    if proxied {
        return (tr!(ui, "route.proxied").to_owned(), ui.faint);
    }
    match reading {
        Some(Reading::Timed(duration)) => (latency_duration(duration), ui.online),
        Some(Reading::TimedOut) => (tr!(ui, "latency.timeout").to_owned(), ui.warning),
        Some(Reading::Unreachable) => (tr!(ui, "latency.unreachable").to_owned(), ui.danger),
        Some(Reading::Unknown) => (tr!(ui, "route.proxied").to_owned(), ui.faint),
        Some(Reading::Pending) | None => (tr!(ui, "latency.pending").to_owned(), ui.faint),
    }
}

fn routes_section(ui: &Ui, state: &AppState, machine: &crate::config::Machine, online: bool) -> El {
    let host_id = machine.id.clone();
    #[cfg(unix)]
    let active_route = state.hosts.route_id(&host_id);
    #[cfg(not(unix))]
    let active_route: Option<String> = None;
    #[cfg(unix)]
    let switching = state.hosts.switching_route(&host_id).map(str::to_owned);
    #[cfg(not(unix))]
    let switching: Option<String> = None;

    let routes = machine.all_routes();
    let policy_label = match machine.route_policy {
        crate::config::RoutePolicy::Priority => tr!(ui, "route.policyPriority"),
        crate::config::RoutePolicy::Fastest => tr!(ui, "route.policyFastest"),
    };
    let toggle_host = host_id.clone();
    let mut head = row().w_full().center_y().gap(8.).child(
        text(tr!(ui, "tools.routes"))
            .font(label_font(12., 600.))
            .color(ui.muted)
            .grow(1.),
    );
    if routes.len() > 1 {
        head = head.child(
            button(ui, row())
                .key("tools-route-policy")
                .role("button")
                .label(format!("{}: {policy_label}", tr!(ui, "route.policy")))
                .h(22.)
                .px(7.)
                .center_y()
                .radius(5.)
                .fill(ui.raised)
                .border(1., ui.border)
                .on_press(move |s: &mut AppState| s.toggle_machine_route_policy(&toggle_host))
                .child(
                    text(policy_label)
                        .font(label_font(10.5, 550.))
                        .color(ui.body),
                ),
        );
    }
    let mut section = col()
        .key("tools-routes")
        .w_full()
        .gap(7.)
        .pt(3.)
        .child(head);

    for route in routes {
        let is_active = online && active_route.as_deref() == Some(route.id.as_str());
        let is_switching = switching.as_deref() == Some(route.id.as_str());
        let endpoint = crate::latency::Endpoint::route(&route);
        let reading = endpoint.as_ref().and_then(|e| state.probes.get(e));
        let (rtt_text, dot_color) = route_reading(ui, reading, endpoint.is_none());
        let dot_color = if is_active { ui.online } else { dot_color };
        let label = route.display_label(ui.messages);
        let target = route.target_summary();
        let mut item = row()
            .key(format!("tools-route-{}", route.id))
            .w_full()
            .px(9.)
            .py(7.)
            .gap(8.)
            .center_y()
            .radius(8.)
            .fill(if is_active {
                ui.accent.alpha(0.12)
            } else {
                ui.raised
            })
            .child(dot(dot_color))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .gap(2.)
                    .child(
                        row()
                            .w_full()
                            .center_y()
                            .gap(6.)
                            .child(
                                text(label)
                                    .font(label_font(12., 600.))
                                    .color(ui.foreground)
                                    .shrink()
                                    .min_w(0.)
                                    .truncate_fade(),
                            )
                            .child(
                                text(rtt_text)
                                    .font(label_font(10.5, 500.).mono())
                                    .color(ui.muted),
                            ),
                    )
                    .child(
                        text(target.clone())
                            .font(label_font(10.5, 450.).mono())
                            .color(ui.faint)
                            .w_full()
                            .min_w(0.)
                            .truncate_fade()
                            .help(target),
                    ),
            );
        if is_active {
            item = item.child(
                text(tr!(ui, "route.active"))
                    .key(format!("route-active-{}", route.id))
                    .font(label_font(10.5, 600.))
                    .color(ui.online),
            );
        } else if is_switching {
            item = item.child(
                text(tr!(ui, "route.switching"))
                    .key(format!("route-switching-{}", route.id))
                    .font(label_font(10.5, 550.))
                    .color(ui.accent),
            );
        } else if machine.remote_daemon {
            let action = if online {
                tr!(ui, "route.switch")
            } else {
                tr!(ui, "route.connect")
            };
            #[cfg(unix)]
            {
                let h = host_id.clone();
                let r = route.id.clone();
                item = item.child(
                    text_button(
                        ui,
                        format!("route-switch-{}", route.id),
                        action,
                        false,
                        move |s, _| s.switch_route(&h, &r),
                    )
                    .h(24.)
                    .px(8.),
                );
            }
            #[cfg(not(unix))]
            let _ = action;
        }
        section = section.child(item);
    }
    section
}

fn connections_body(ui: &Ui, state: &AppState) -> El {
    let page = state.config.active_page();
    let machine_id = state.tools_machine.as_deref().unwrap_or(&page.machine_id);
    let machine = state.config.machine(machine_id);
    let current = machine_id == page.machine_id;
    let online = state.machine_active(machine_id);
    let endpoint = machine.filter(|m| !m.is_local()).and_then(|m| {
        if current {
            state
                .status_endpoint()
                .or_else(|| state.machine_endpoint(m))
        } else {
            state.machine_endpoint(m)
        }
    });
    let snapshot = endpoint.as_ref().and_then(|ep| state.probes.snapshot(ep));
    let badge = endpoint
        .as_ref()
        .zip(snapshot.as_ref())
        .map(|(ep, snap)| latency_badge_info(ui, ep, snap));

    let mut connection = col()
        .key("connection-card")
        .w_full()
        .px(14.)
        .py(12.)
        .radius(12.)
        .fill(ui.field_bg)
        .gap(10.);
    if let Some(machine) = machine {
        let id = machine.id.clone();
        let dot_color = match snapshot.as_ref().map(|s| s.reading) {
            Some(crate::latency::Reading::TimedOut | crate::latency::Reading::Unreachable) => {
                ui.danger
            }
            Some(crate::latency::Reading::Timed(d))
                if d.as_millis() >= 200
                    || snapshot
                        .as_ref()
                        .is_some_and(|s| s.service == crate::latency::Service::Other) =>
            {
                ui.warning
            }
            _ if online || machine.is_local() => ui.online,
            _ => ui.faint,
        };
        let mut name_help = Vec::new();
        if let Some(mut dest) = machine.destination() {
            if let Some(port) = machine.port {
                dest.push_str(&format!(":{port}"));
            }
            name_help.push(dest);
        }
        let status = if current {
            state.daemon_label()
        } else if online {
            #[cfg(unix)]
            {
                state
                    .hosts
                    .label(machine_id)
                    .unwrap_or_else(|| tr!(ui, "session.connected").to_owned())
            }
            #[cfg(not(unix))]
            {
                tr!(ui, "session.connected").to_owned()
            }
        } else {
            tr!(ui, "session.disconnected").to_owned()
        };
        if !status.is_empty() {
            name_help.push(status);
        }
        let mut head = row()
            .w_full()
            .center_y()
            .gap(8.)
            .child(dot(dot_color))
            .child(
                text(machine.display_name(ui.messages).to_owned())
                    .font(label_font(14., 650.))
                    .color(ui.foreground)
                    .help(name_help.join("\n"))
                    .min_w(0.)
                    .shrink()
                    .truncate_fade(),
            );
        if let Some((rtt, color, tip, _)) = &badge {
            head = head.child(
                text(rtt.clone())
                    .key("tools-card-latency")
                    .font(label_font(12., 550.).mono())
                    .color(*color)
                    .help(tip.clone()),
            );
        }
        head = head.child(el().grow(1.)).child(
            glyph_button(
                ui,
                "tools-machine",
                tr!(ui, "machine.edit"),
                &EDIT,
                move |s, _| s.open_machine_form(Some(&id)),
            )
            .size(24., 24.),
        );
        connection = connection.child(head);
        if current && let Some(session) = state.focused_session() {
            let shell = &session.shell_name;
            let detail = machine
                .destination()
                .map_or_else(|| shell.to_owned(), |dest| format!("{dest} · {shell}"));
            connection = connection.child(
                text(detail)
                    .key("tools-session-detail")
                    .font(label_font(11.5, 500.).mono())
                    .color(ui.muted)
                    .min_w(0.)
                    .w_full()
                    .truncate_fade(),
            );
        }

        if let Some(summary) = state.daemon_summary(&machine.id) {
            let mut tip = format!(
                "{}\nDaemon: {}\nPID: {}",
                summary.platform, summary.build, summary.pid
            );
            if !summary.up_to_date {
                tip.push_str(&format!("\nRetty: {}", summary.expected_short_build));
                if !summary.has_payload {
                    tip.push('\n');
                    tip.push_str(&tr!(ui, "daemon.noPayload", platform = summary.platform));
                }
            }
            let mut daemon_row = row()
                .key("tools-daemon-version")
                .w_full()
                .center_y()
                .gap(6.)
                .help(tip)
                .child(text("Daemon").font(label_font(11.5, 550.)).color(ui.faint))
                .child(
                    text(summary.short_build)
                        .font(label_font(11., 500.).mono())
                        .color(if summary.up_to_date {
                            ui.muted
                        } else {
                            ui.warning
                        })
                        .grow(1.)
                        .min_w(0.)
                        .truncate_fade(),
                );
            if summary.up_to_date {
                daemon_row = daemon_row.child(
                    text(tr!(ui, "daemon.current"))
                        .font(label_font(10.5, 600.))
                        .color(ui.online),
                );
            } else if summary.upgrading {
                daemon_row = daemon_row.child(spinner(ui, 12., ui.accent)).child(
                    text(tr!(ui, "daemon.upgrading"))
                        .font(label_font(10.5, 550.))
                        .color(ui.accent),
                );
            } else if summary.can_upgrade {
                let upgrade_host = machine.id.clone();
                daemon_row = daemon_row.child(
                    text_button(
                        ui,
                        "tools-daemon-upgrade",
                        tr!(ui, "daemon.upgradeNow"),
                        true,
                        move |s, _| s.upgrade_daemon(&upgrade_host),
                    )
                    .h(22.)
                    .px(8.),
                );
            } else {
                daemon_row = daemon_row.child(
                    text(tr!(ui, "daemon.outdated"))
                        .font(label_font(10.5, 600.))
                        .color(ui.warning),
                );
            }
            connection = connection.child(daemon_row);
        }
        if let Some(snap) = snapshot.as_ref()
            && let Some(history) = latency_history(ui, snap)
        {
            connection = connection.child(history);
        }
        if let Some((_, color, _, Some(warning))) = &badge {
            connection = connection.child(
                text(warning.clone())
                    .key("tools-latency-warning")
                    .font(label_font(11.5, 550.).mono())
                    .color(*color),
            );
        }
        let routes = machine.all_routes();
        if routes.len() > 1 || routes.first().is_some_and(|r| !r.label.trim().is_empty()) {
            connection = connection.child(routes_section(ui, state, machine, online));
        }
    }
    #[cfg(unix)]
    if state.hosts.logout_risk(machine_id) {
        connection = connection.child(
            text(tr!(ui, "host.logout"))
                .key("logout-risk")
                .font(type_::LABEL)
                .w_full()
                .wrap_anywhere()
                .color(ui.warning),
        );
    }
    #[cfg(unix)]
    if current
        && let Some(session) = state.focused_session()
        && let Some(details) = session_details(ui, session)
    {
        connection = connection.child(details);
    }

    let mut actions = row().w_full().center_y().gap(6.).flex_wrap();
    let mut has_actions = false;
    #[cfg(unix)]
    if let Some(machine) = machine
        && machine.remote_daemon
        && (machine_id != page.machine_id
            || state.focused_session().is_none_or(|s| s.hosted_remote))
    {
        let host = machine.id.clone();
        let alt_host = host.clone();
        use crate::core::host_lifecycle::HostPhase;
        let id = state.focused_id();
        let phase = state.host_phase(machine_id);
        let connected = phase == HostPhase::Attached
            || current
                && state.focused_session().is_some_and(|s| {
                    s.alive() || matches!(s.status(), crate::terminal::SessionStatus::Connecting(_))
                });
        has_actions = true;
        let mut btn = text_button(
            ui,
            "host-connect",
            if connected {
                tr!(ui, "host.detachShort")
            } else if phase == HostPhase::Detached {
                tr!(ui, "host.reattach")
            } else {
                tr!(ui, "terminal.reconnect")
            },
            false,
            move |s, _| {
                if connected {
                    s.detach_host(&host);
                } else if !current {
                    s.toggle_tools();
                    s.connect_machine(&host);
                } else if let Some(id) = id {
                    s.resume_page();
                    s.restart_terminal(id);
                } else {
                    s.add_terminal();
                }
            },
        )
        .h(28.)
        .px(10.);
        if connected {
            btn = btn.help(tr!(ui, "host.detachHelp"));
        }
        actions = actions.child(btn);
        if connected || phase == HostPhase::Detached {
            let kill_btn = button(ui, row())
                .key("host-kill")
                .role("button")
                .label(tr!(ui, "host.kill"))
                .help(tr!(ui, "host.killHelp"))
                .h(28.)
                .px(10.)
                .gap(5.)
                .center_y()
                .radius(7.)
                .fill(ui.danger.alpha(0.10))
                .border(1., ui.danger.alpha(0.32))
                .on_press(move |s: &mut AppState| s.request_kill_host(&alt_host))
                .child(symbol(&TRASH, 13., ui.danger))
                .child(
                    text(tr!(ui, "host.killShort"))
                        .font(label_font(12., 600.))
                        .color(ui.danger)
                        .nowrap(),
                );
            actions = actions.child(kill_btn);
        }
    }
    if endpoint.is_some() {
        has_actions = true;
        actions = actions.child(el().grow(1.)).child(
            glyph_button(
                ui,
                "latency-retry",
                tr!(ui, "latency.retry"),
                &RESTORE_TAB,
                |s, _| s.retry_latency(),
            )
            .size(24., 24.),
        );
        #[cfg(unix)]
        if let Some(id) = state
            .focused_session()
            .filter(|s| s.daemon().is_some() && s.alive())
            .map(|s| s.id)
        {
            actions = actions.child(
                glyph_button(
                    ui,
                    "copy-link-stats",
                    tr!(ui, "diagnosis.copy"),
                    &COPY,
                    move |state: &mut AppState, tx: &mut Tx| {
                        if let Some(stats) = state
                            .focused_session()
                            .filter(|s| s.id == id)
                            .and_then(|s| s.daemon())
                            .and_then(|d| d.pacing_snapshot())
                        {
                            tx.copy(stats.summary());
                            state.acknowledge(tr!("diagnosis.copied"));
                        }
                    },
                )
                .size(24., 24.),
            );
        }
    }
    if has_actions {
        connection = connection.child(actions);
    }
    let mut forwards = col().w_full().gap(8.0).child(
        row()
            .w_full()
            .center_y()
            .gap(6.)
            .child(
                text(tr!(ui, "tools.forwards"))
                    .font(label_font(12., 650.))
                    .color(ui.muted)
                    .min_w(0.)
                    .grow(1.),
            )
            .child(
                button(ui, row())
                    .key("tools-add-forward-toggle")
                    .role("button")
                    .label(tr!(ui, "tools.addForward"))
                    .h(24.)
                    .px(8.)
                    .gap(4.)
                    .center_y()
                    .radius(6.)
                    .fill(if state.net_ui.forward_form_open {
                        ui.accent.alpha(0.16)
                    } else {
                        ui.field_bg
                    })
                    .border(
                        1.,
                        if state.net_ui.forward_form_open {
                            ui.accent.alpha(0.45)
                        } else {
                            ui.border
                        },
                    )
                    .on_press(|s: &mut AppState, tx: &mut Tx| {
                        s.toggle_manual_forward_form();
                        if s.net_ui.forward_form_open {
                            tx.focus("tools-forward-remote", false);
                        }
                    })
                    .child(symbol(
                        &PLUS,
                        12.,
                        if state.net_ui.forward_form_open {
                            ui.accent
                        } else {
                            ui.body
                        },
                    ))
                    .child(
                        text(tr!(ui, "tools.addForward"))
                            .font(label_font(11.5, 600.))
                            .color(if state.net_ui.forward_form_open {
                                ui.accent
                            } else {
                                ui.body
                            }),
                    ),
            ),
    );
    if state.net_ui.forward_form_open {
        let submit_mid = machine_id.to_owned();
        let submit_mid_local = submit_mid.clone();
        let submit_mid_btn = submit_mid.clone();
        let mut form_card = col()
            .key("tools-add-forward-form")
            .w_full()
            .px(11.)
            .py(10.)
            .gap(8.)
            .radius(9.)
            .fill(ui.field_bg)
            .border(1., ui.border)
            .child(
                col()
                    .w_full()
                    .gap(4.)
                    .child(
                        text(tr!(ui, "tools.forwardRemote"))
                            .font(label_font(11., 600.))
                            .color(ui.muted),
                    )
                    .child(
                        text_input(&state.net_ui.forward_remote, field_font().mono())
                            .key("tools-forward-remote")
                            .label(tr!(ui, "tools.forwardRemote"))
                            .placeholder(tr!(ui, "tools.forwardRemoteHint"), ui.faint)
                            .single_line()
                            .w_full()
                            .h(32.)
                            .px(9.)
                            .py(6.)
                            .radius(6.)
                            .fill(ui.raised)
                            .border(1., ui.border)
                            .color(ui.foreground)
                            .on_edit(|s: &mut AppState| &mut s.net_ui.forward_remote)
                            .on_submit(move |s: &mut AppState, _: &mut Tx| {
                                s.submit_manual_forward(&submit_mid);
                            })
                            .on_escape(|s: &mut AppState, _: &mut Tx| {
                                s.net_ui.forward_form_open = false;
                                s.net_ui.forward_error = None;
                            }),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .gap(8.)
                    .center_y()
                    .child(
                        col()
                            .min_w(0.)
                            .grow(1.)
                            .gap(4.)
                            .child(
                                text(tr!(ui, "tools.forwardLocal"))
                                    .font(label_font(11., 600.))
                                    .color(ui.muted),
                            )
                            .child(
                                text_input(&state.net_ui.forward_local, field_font().mono())
                                    .key("tools-forward-local")
                                    .label(tr!(ui, "tools.forwardLocal"))
                                    .placeholder(tr!(ui, "tools.forwardLocalHint"), ui.faint)
                                    .single_line()
                                    .w_full()
                                    .h(32.)
                                    .px(9.)
                                    .py(6.)
                                    .radius(6.)
                                    .fill(ui.raised)
                                    .border(1., ui.border)
                                    .color(ui.foreground)
                                    .on_edit(|s: &mut AppState| &mut s.net_ui.forward_local)
                                    .on_submit(move |s: &mut AppState, _: &mut Tx| {
                                        s.submit_manual_forward(&submit_mid_local);
                                    })
                                    .on_escape(|s: &mut AppState, _: &mut Tx| {
                                        s.net_ui.forward_form_open = false;
                                        s.net_ui.forward_error = None;
                                    }),
                            ),
                    )
                    .child(
                        text_button(
                            ui,
                            "tools-forward-submit",
                            tr!(ui, "tools.forwardSubmit"),
                            true,
                            move |s, _| {
                                s.submit_manual_forward(&submit_mid_btn);
                            },
                        )
                        .h(32.)
                        .mt(18.)
                        .px(12.),
                    ),
            );
        if let Some(error) = &state.net_ui.forward_error {
            form_card = form_card.child(
                text(error.clone())
                    .key("tools-forward-error")
                    .font(label_font(11.5, 500.))
                    .color(ui.warning)
                    .w_full()
                    .wrap_anywhere(),
            );
        }
        forwards = forwards.child(form_card);
    }
    let mappings: Vec<_> = ui
        .mappings
        .iter()
        .filter(|m| m.machine_id == machine_id)
        .collect();
    let show_forwards = true;
    if mappings.is_empty() {
        forwards = forwards.child(
            text(if cfg!(target_os = "macos") {
                tr!(ui, "tools.forwardMac")
            } else {
                tr!(ui, "tools.forward")
            })
            .font(label_font(12., 500.))
            .color(ui.muted)
            .w_full()
            .wrap_anywhere(),
        );
    }
    for mapping in mappings {
        let (id, port, pinned) = (mapping.id, mapping.local_port, mapping.pinned);
        let mut item = col()
            .key(format!("forward-{id}"))
            .w_full()
            .gap(4.0)
            .px(12.)
            .py(12.)
            .radius(10.)
            .fill(ui.field_bg)
            .child(
                text(forward_label(ui, mapping))
                    .font(type_::MONO_CAPTION)
                    .color(ui.foreground)
                    .w_full()
                    .wrap_anywhere(),
            )
            .child(
                text(tr!(
                    ui,
                    "tools.connections",
                    count = mapping.active_connections,
                    idle = idle_label(ui, mapping.last_used.elapsed().as_secs()),
                    pinned = if pinned {
                        format!(" · {}", tr!(ui, "tools.isPinned"))
                    } else {
                        String::new()
                    }
                ))
                .font(type_::LABEL)
                .color(ui.muted)
                .w_full()
                .wrap_anywhere(),
            )
            .child(
                text(tr!(
                    ui,
                    "netTraffic.forwardStats",
                    total = mapping.total_connections,
                    failed = mapping.failed_connections,
                    tx = crate::network_state::format_bytes(mapping.tx_bytes),
                    rx = crate::network_state::format_bytes(mapping.rx_bytes)
                ))
                .key(format!("forward-traffic-{id}"))
                .font(label_font(10.5, 450.).mono())
                .color(ui.faint)
                .w_full()
                .wrap_anywhere(),
            );
        if let Some(error) = &mapping.last_error {
            item = item.child(
                text(error.clone())
                    .font(type_::LABEL)
                    .color(ui.warning)
                    .w_full()
                    .wrap_anywhere(),
            );
        }
        let link = state
            .forward_urls
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("http://127.0.0.1:{port}/"));
        let copy = link.clone();
        item = item.child(
            row()
                .gap(5.0)
                .center_y()
                .flex_wrap()
                .child(
                    text_button(
                        ui,
                        format!("forward-open-{id}"),
                        tr!(ui, "file.open"),
                        false,
                        move |s: &mut AppState, tx: &mut Tx| {
                            if let Err(e) = tx.open_url(&link) {
                                s.warn(tr!("tools.openError", error = format_args!("{e:?}")));
                            }
                        },
                    )
                    .px(8.0),
                )
                .child(glyph_button(
                    ui,
                    format!("forward-copy-{id}"),
                    tr!(ui, "tools.copy"),
                    &COPY,
                    move |s, tx| {
                        tx.copy(copy.clone());
                        s.acknowledge(tr!("tools.copied"));
                    },
                ))
                .child(
                    text_button(
                        ui,
                        format!("forward-pin-{id}"),
                        if pinned {
                            tr!(ui, "tools.unpin")
                        } else {
                            tr!(ui, "tools.pin")
                        },
                        false,
                        move |s: &mut AppState, _: &mut Tx| {
                            s.forwards.set_pinned(id, !pinned);
                        },
                    )
                    .px(8.0),
                )
                .child(
                    text_button(
                        ui,
                        format!("forward-close-{id}"),
                        tr!(ui, "terminal.dismiss"),
                        false,
                        move |s: &mut AppState, _: &mut Tx| {
                            s.forwards.close(id);
                            s.forward_urls.remove(&id);
                        },
                    )
                    .px(8.0),
                ),
        );
        forwards = forwards.child(item);
    }

    let sharing = if let Some(machine) = machine.filter(|m| !m.is_local()) {
        use crate::core::network_mode::NetworkShareMode;
        let id = machine.id.clone();
        let mode = machine.network_share_mode;
        let description = if let Some(port) = state.shared_port(machine_id) {
            tr!(ui, "tools.shared", port = port)
        } else if machine.share_network {
            tr!(ui, "tools.requested").into()
        } else {
            tr!(ui, "tools.unshared").into()
        };
        let mut block = col().w_full().gap(8.).child(forms::switch(
            ui,
            "toggle-share",
            tr!(ui, "machine.share"),
            &description,
            machine.share_network,
            move |s, _| s.toggle_share(&id),
        ));
        if machine.share_network {
            let is_auto = mode != NetworkShareMode::Env;
            let id_auto = machine.id.clone();
            let id_env = machine.id.clone();
            let mode_btn = |key: &'static str,
                            label: &str,
                            active: bool,
                            mid: String,
                            target: NetworkShareMode| {
                button(ui, row())
                    .key(key)
                    .role("radio")
                    .checked(active)
                    .label(label)
                    .h(24.)
                    .px(9.)
                    .center_y()
                    .radius(6.)
                    .fill(if active {
                        ui.accent.alpha(0.16)
                    } else {
                        ui.raised
                    })
                    .border(1., if active { ui.accent } else { ui.border })
                    .on_press(move |s: &mut AppState| s.set_machine_network_mode(&mid, target))
                    .child(
                        text(label)
                            .font(label_font(11., if active { 600. } else { 500. }))
                            .color(if active { ui.accent } else { ui.body }),
                    )
            };
            let mut card = col()
                .key("tools-network-mode")
                .w_full()
                .px(12.)
                .py(9.)
                .gap(7.)
                .radius(8.)
                .fill(ui.field_bg)
                .border(1., ui.border)
                .help(tr!(ui, "machine.netModeHelp"))
                .child(
                    row()
                        .w_full()
                        .gap(6.)
                        .center_y()
                        .child(
                            text(tr!(ui, "machine.netMode"))
                                .font(label_font(11.5, 600.))
                                .color(ui.foreground)
                                .grow(1.),
                        )
                        .child(mode_btn(
                            "tools-net-mode-auto",
                            tr!(ui, "machine.netModeAuto"),
                            is_auto,
                            id_auto,
                            NetworkShareMode::Auto,
                        ))
                        .child(mode_btn(
                            "tools-net-mode-env",
                            tr!(ui, "machine.netModeEnv"),
                            !is_auto,
                            id_env,
                            NetworkShareMode::Env,
                        )),
                );
            if is_auto {
                card = card.child(super::tools_network::helper_status_card(
                    ui, state, machine, online,
                ));
            }
            block = block.child(card);
        }
        block
    } else {
        row()
            .gap(9.)
            .center_y()
            .w_full()
            .px(14.)
            .py(14.)
            .radius(10.)
            .fill(ui.field_bg)
            .child(symbol(&INFO, 16., ui.accent))
            .child(
                text(tr!(ui, "tools.local"))
                    .font(label_font(12., 500.))
                    .color(ui.muted)
                    .min_w(0.)
                    .grow(1.)
                    .wrap_anywhere(),
            )
    };
    let terminal_network = machine
        .filter(|m| !m.is_local())
        .and_then(|m| super::tools_network::terminals_network_section(ui, state, m));
    let traffic = machine
        .filter(|m| !m.is_local())
        .and_then(|_| super::tools_network::traffic_section(ui, state, machine_id));
    col()
        .key("tools")
        .w_full()
        .min_h(0.)
        .grow(1.)
        .px(20.)
        .child(
            col()
                .key("tool-scroll")
                .scroll(rune::ScrollSpec::default())
                .min_h(0.)
                .grow(1.)
                .w_full()
                .pb(18.)
                .gap(17.)
                .child(connection)
                .children(cfg!(unix).then_some(sharing))
                .children(show_forwards.then_some(forwards))
                .children(traffic)
                .children(terminal_network),
        )
}

fn drawer_tabs(ui: &Ui, state: &AppState) -> El {
    use crate::app::DrawerTab;
    #[cfg(unix)]
    let inbox_count = state.inbox.unread() + state.inbox.pending();
    let notify_count = state.notify_center.unread_count();
    let mut group = row()
        .key("drawer-tabs")
        .grow(1.)
        .min_w(0.)
        .h(34.)
        .center_y()
        .gap(2.)
        .px(3.)
        .fill(ui.field_bg)
        .radius(9.);
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut tabs: Vec<(
        &'static str,
        &'static rune::Icon,
        &'static str,
        DrawerTab,
        usize,
        &'static str,
    )> = vec![
        (
            "drawer-tab-connections",
            &LINK,
            tr!(ui, "tools.tabConnections"),
            DrawerTab::Connections,
            0usize,
            "",
        ),
        (
            "drawer-tab-notifications",
            &BELL,
            tr!(ui, "notify.title"),
            DrawerTab::Notifications,
            notify_count,
            "drawer-notifications-count",
        ),
    ];
    #[cfg(unix)]
    tabs.push((
        "drawer-tab-inbox",
        &INBOX,
        tr!(ui, "inbox.title"),
        DrawerTab::Inbox,
        inbox_count,
        "drawer-inbox-count",
    ));
    for (key, icon, label, choice, badge, badge_key) in tabs {
        let selected = state.drawer_tab == choice;
        let mut tab = button(ui, row())
            .key(key)
            .role("tab")
            .label(label)
            .checked(selected)
            .h(28.)
            .flex_basis(0.)
            .grow(1.)
            .min_w(0.)
            .px(6.)
            .gap(5.)
            .center()
            .radius(7.)
            .fill(if selected && ui.reduce_motion {
                ui.raised
            } else {
                rune::Color::TRANSPARENT
            })
            .on_press(move |s: &mut AppState| s.select_drawer_tab(choice));
        if selected && !ui.reduce_motion {
            tab = tab.child(
                el().key(format!("{key}-pill"))
                    .inert()
                    .absolute(0., 0.)
                    .w_full()
                    .h_full()
                    .radius(7.)
                    .fill(ui.raised)
                    .matched("drawer-tab-pill")
                    .matched_in_place()
                    .matched_motion(Spring::snappy(0.22, 0.04)),
            );
        }
        tab = tab
            .child(symbol(
                icon,
                14.,
                if selected { ui.accent } else { ui.muted },
            ))
            .child(
                text(label)
                    .key(format!("{key}-label"))
                    .font(label_font(12., if selected { 650. } else { 550. }))
                    .color(if selected { ui.foreground } else { ui.muted })
                    .truncate_fade(),
            );
        if badge > 0 {
            tab = tab.child(
                row()
                    .key(badge_key)
                    .inert()
                    .min_w(17.)
                    .px(4.5)
                    .h(17.)
                    .center()
                    .radius(5.5)
                    .fill(ui.accent.alpha(0.18))
                    .child(
                        text(badge.to_string())
                            .font(label_font(10.5, 700.))
                            .color(ui.accent),
                    ),
            );
        }
        group = group.child(tab);
    }
    group
}

pub(super) fn drawer_view(ui: &Ui, state: &AppState, overlays: &mut Vec<El>) -> El {
    let mut header = row()
        .key("panel-heading")
        .w_full()
        .h(34.)
        .px(18.)
        .center_y()
        .gap(8.)
        .window_drag()
        .preserve_focus_on_press(true)
        .child(drawer_tabs(ui, state));
    #[cfg(unix)]
    if state.inbox_open() && state.inbox.filter != crate::inbox::Filter::Servers {
        header = header.child(glyph_button(
            ui,
            "inbox-search-toggle",
            tr!(ui, "inbox.search"),
            &FIND,
            |s, tx| {
                s.inbox.search_open = !s.inbox.search_open;
                if s.inbox.search_open {
                    tx.focus("inbox-find", false)
                } else {
                    s.inbox.clear_search()
                }
            },
        ));
    }
    header = header.child(glyph_button(
        ui,
        "close-panel",
        tr!(ui, "form.close"),
        &CLOSE,
        |s, _| s.close_drawer(),
    ));

    let content = match state.drawer_tab {
        crate::app::DrawerTab::Connections => connections_body(ui, state),
        crate::app::DrawerTab::Notifications => super::notifications::body(ui, state),
        #[cfg(unix)]
        crate::app::DrawerTab::Inbox => super::inbox::body(ui, state, overlays),
    };
    #[cfg(not(unix))]
    let _ = overlays;

    col()
        .key("right-drawer")
        .w_full()
        .h_full()
        .pt(if ui.panel.short { 8. } else { 15. })
        .gap(if ui.panel.short { 8. } else { 12. })
        .child(header)
        .child(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latency::{Observation, Reading};
    use std::time::{Duration, Instant};

    #[test]
    fn history_chart_matches_rtt_ratios_and_keeps_timeout_out_of_rtt_bars() {
        let now = Instant::now();
        let history = [
            Observation {
                at: now,
                reading: Reading::Timed(Duration::from_millis(10)),
            },
            Observation {
                at: now,
                reading: Reading::Timed(Duration::from_millis(20)),
            },
            Observation {
                at: now,
                reading: Reading::TimedOut,
            },
        ];
        let marks = history_marks(&history, 240., 44.);
        assert_eq!(marks.len(), 3);
        assert!((marks[0].rect[3] - 16.).abs() < 0.001);
        assert!((marks[1].rect[3] - 32.).abs() < 0.001);
        assert!((marks[0].rect[3] * 2. - marks[1].rect[3]).abs() < 0.001);
        assert_eq!(marks[2].reading, Reading::TimedOut);
        assert_eq!(marks[2].rect, [233., 39., 4., 3.]);
        assert!(marks.iter().all(|mark| {
            mark.reading != Reading::Timed(Duration::ZERO)
                && mark.rect[0] >= 0.
                && mark.rect[0] + mark.rect[2] <= 240.
        }));
    }
}
