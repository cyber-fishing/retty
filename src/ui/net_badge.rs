//! Non-intrusive bottom-right floating network status pill inside remote terminal
//! panes, paired with a stable ~30px safe-area layout reservation (#40).

use super::*;
use crate::network_state::{NetBadgeKind, ResolvedTerminalNetwork, TerminalNetCapability};

/// Fixed logical height (in points, scaled automatically by window DPI) reserved at
/// the bottom of remote panes when the floating network pill is enabled so PTY rows,
/// scrollback, and full-screen TUIs (Vim, htop, tmux) are never obscured.
pub(super) const NET_BADGE_SAFE_HEIGHT: f32 = 30.0;

pub(super) fn badge_visuals(
    ui: &Ui,
    resolved: &ResolvedTerminalNetwork,
) -> (&'static str, &'static str, rune::Color, bool) {
    match resolved.badge_kind() {
        NetBadgeKind::EbpfWorking => {
            let label = if resolved.capability == TerminalNetCapability::Ipv4Only {
                tr!(ui, "netState.ebpfWorkingV4")
            } else {
                tr!(ui, "netState.ebpfWorking")
            };
            ("●", label, ui.online, false)
        }
        NetBadgeKind::EnvWorking => ("●", tr!(ui, "netState.envWorking"), ui.online, false),
        NetBadgeKind::NotShared => ("○", tr!(ui, "netState.notShared"), ui.muted, false),
        NetBadgeKind::EnvDegraded => ("▲", tr!(ui, "netState.envDegraded"), ui.warning, false),
        NetBadgeKind::StaleUpstream => ("■", tr!(ui, "netState.staleUpstream"), ui.danger, true),
        NetBadgeKind::Unknown => ("?", tr!(ui, "netState.unknown"), ui.faint, false),
    }
}

/// Renders the stable 30px safe-area footer containing only the compact bottom-right
/// floating pill (no divider bar; area outside the pill is inert so terminal clicks
/// and focus behavior are never obstructed).
pub(super) fn pane_network_footer(ui: &Ui, state: &AppState, slot: usize, id: usize) -> Option<El> {
    if !state.show_network_badge_for_pane(id) {
        return None;
    }
    let resolved = state.terminal_network_state(id);
    let focused = state.focused_id() == Some(id);
    let (glyph, label, color, is_error) = badge_visuals(ui, &resolved);
    let expanded = focused || is_error;

    let mut help_lines = vec![format!("{glyph} {label}")];
    if let Some(port) = resolved.upstream_port {
        help_lines.push(format!("127.0.0.1:{port}"));
    }
    if resolved.capability == TerminalNetCapability::DualStack {
        help_lines.push(tr!(ui, "netState.capDualStack").to_owned());
    } else if resolved.capability == TerminalNetCapability::Ipv4Only {
        help_lines.push(tr!(ui, "netState.capIpv4Only").to_owned());
    }
    if let Some(reason) = &resolved.reason {
        help_lines.push(reason.clone());
    }
    let help = help_lines.join("\n");
    let accessible = format!("{} · {glyph} {label}", tr!(ui, "sidebar.connections"));

    let pill_bg = if is_error {
        ui.danger.alpha(0.14)
    } else if ui.reduce_motion {
        ui.raised
    } else {
        ui.raised.alpha(0.90)
    };
    let pill_border = if is_error {
        ui.danger.alpha(0.55)
    } else {
        ui.foreground.alpha(0.10)
    };

    let mut pill = button(ui, row())
        .key(format!("pane-net-badge-{slot}"))
        .role("button")
        .label(accessible)
        .help(help)
        .preserve_focus_on_press(true)
        .h(22.)
        .px(if expanded { 8. } else { 6. })
        .gap(5.)
        .center_y()
        .radius(11.)
        .fill(pill_bg)
        .border(1., pill_border)
        .on_press(move |s: &mut AppState| s.open_network_details_for_pane(id))
        .child(text(glyph).font(label_font(10.5, 700.)).color(color));

    if expanded {
        pill = pill.child(
            text(label)
                .key(format!("pane-net-badge-label-{slot}"))
                .font(label_font(11., if is_error { 650. } else { 550. }))
                .color(if is_error { ui.danger } else { ui.body }),
        );
    }

    Some(
        row()
            .key(format!("pane-net-safe-area-{slot}"))
            .motion(Spring::NONE)
            .w_full()
            .h(NET_BADGE_SAFE_HEIGHT)
            .pr(4.)
            .center_y()
            .child(el().grow(1.).inert())
            .child(pill),
    )
}
