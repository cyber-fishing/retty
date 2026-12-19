//! Headless Rune UI & layout integration tests covering:
//! - #39: per-terminal real network status, mode-change notice, 8 proxy env vars,
//!   background tab anomaly cue, and multi-terminal isolation.
//! - #35: Connections & Ports Auto helper status card states + read-only host form.
//! - #40: Pane bottom-right floating network pill, stable ~30px safe-area reservation
//!   preventing PTY overlap, clean space release on hide, focus/unfocused expansion,
//!   non-focus-stealing click to open drawer, and host-aggregate traffic counters.

use super::*;
use crate::core::network_mode::NetworkShareMode;
use crate::network_state::{
    CachedTerminalNet, HelperDeployStatus, TerminalNetCapability, TerminalNetDriver,
    TerminalNetHealth, TerminalNetRequested, TerminalNetworkInfo,
};

fn remote_state_with_two_terminals() -> (AppState, String, String, usize, usize) {
    let mut cfg = local_config();
    let mut machine = config::Machine::ssh("gpu-box", "gpu-box.invalid");
    machine.share_network = true;
    machine.network_share_mode = NetworkShareMode::Auto;
    let host = machine.id.clone();
    let page = config::WorkPage::new("work", &machine);
    let page_id = page.id.clone();
    cfg.active_page_id = page_id.clone();
    cfg.upsert_machine(machine);
    cfg.pages.push(page);
    let mut state = AppState::with_config(cfg);

    #[cfg(unix)]
    let (id1, id2) = {
        let s1 = terminal::TerminalSession::pending(
            1,
            page_id.clone(),
            "/tmp".into(),
            "ssh".into(),
            None,
        );
        let s2 = terminal::TerminalSession::pending(
            2,
            page_id.clone(),
            "/tmp".into(),
            "ssh".into(),
            None,
        );
        state.sessions.push(s1);
        state.sessions.push(s2);
        (1usize, 2usize)
    };
    #[cfg(not(unix))]
    let (id1, id2) = {
        let local_target = config::Machine::local().target();
        let s1 = terminal::TerminalSession::spawn(
            1,
            page_id.clone(),
            std::env::temp_dir(),
            local_target.clone(),
            &[],
            &[],
            state.wake.clone(),
        )
        .unwrap();
        let s2 = terminal::TerminalSession::spawn(
            2,
            page_id.clone(),
            std::env::temp_dir(),
            local_target,
            &[],
            &[],
            state.wake.clone(),
        )
        .unwrap();
        state.sessions.push(s1);
        state.sessions.push(s2);
        (1usize, 2usize)
    };
    state.next_id = 3;
    let view = state.pages.entry(page_id.clone()).or_default();
    view.tabs = vec![id1, id2];
    view.active = Some(id1);
    (state, host, page_id, id1, id2)
}

#[test]
fn issue_40_pane_safe_area_reserves_30px_and_releases_cleanly_on_hide() {
    let (mut state, _host, _page_id, id1, _id2) = remote_state_with_two_terminals();
    state.net_ui.session_meta.insert(
        id1,
        CachedTerminalNet {
            info: TerminalNetworkInfo {
                requested: TerminalNetRequested::Off,
                actual_driver: TerminalNetDriver::None,
                health: TerminalNetHealth::NotShared,
                capability: TerminalNetCapability::None,
                reason: None,
                upstream_port: None,
                upstream_generation: 0,
                cgroup_id: None,
            },
            helper_generation: 0,
        },
    );

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Badge enabled by default on remote panes: 30px safe area sits strictly below pane-primary.
    let (pane_rect_on, _) = rt.presented(app::PRIMARY_PANE).expect("pane-primary drawn");
    let (safe_rect, _) = rt
        .presented("pane-net-safe-area-0")
        .expect("safe area drawn");
    assert!(
        (safe_rect[3] - 30.0).abs() < 0.5,
        "safe area height should be ~30px, got {}",
        safe_rect[3]
    );
    assert!(
        pane_rect_on[1] + pane_rect_on[3] <= safe_rect[1] + 0.5,
        "terminal grid must not overlap the 30px safe area: pane={pane_rect_on:?} safe={safe_rect:?}"
    );
    assert!(rt.find("pane-net-badge-0").is_some());
    assert!(rt.find("pane-net-badge-label-0").is_some());
    let rows_with_badge = rt.state.grid[0].0;

    // Clicking the pill opens the existing Connections & Ports drawer without hiding pane.
    press_button(&mut rt, "pane-net-badge-0");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.tools_open);
    assert_eq!(rt.state.drawer_tab, app::DrawerTab::Connections);

    // Scroll the drawer to bring the badge toggle into view and click it,
    // releasing the 30px safe area cleanly in one layout update.
    if let Some((sx, sy)) = rt.find("tool-scroll") {
        rt.wheel(sx, sy, -400.0);
        rt.frame(1.0 / 60.0);
    }
    press_button(&mut rt, "toggle-network-badge");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.config.show_network_badge);
    assert!(rt.find("pane-net-safe-area-0").is_none());
    let (pane_rect_off, _) = rt.presented(app::PRIMARY_PANE).expect("pane-primary drawn");
    assert!(
        pane_rect_off[3] >= pane_rect_on[3] + 28.0,
        "hiding badge must release ~30px height: on={} off={}",
        pane_rect_on[3],
        pane_rect_off[3]
    );
    assert!(
        rt.state.grid[0].0 >= rows_with_badge,
        "PTY rows should expand or stay stable when safe area is released"
    );
}

#[test]
fn issue_40_and_39_split_focus_rules_background_anomaly_and_drawer_details() {
    let (mut state, host, page_id, id1, id2) = remote_state_with_two_terminals();

    // Terminal 1: unshared (`NotShared`). Terminal 2: bound to port 21000 while no share port
    // is live -> resolves strictly to `StaleUpstream`!
    state.net_ui.session_meta.insert(
        id1,
        CachedTerminalNet {
            info: TerminalNetworkInfo {
                requested: TerminalNetRequested::Off,
                actual_driver: TerminalNetDriver::None,
                health: TerminalNetHealth::NotShared,
                capability: TerminalNetCapability::None,
                reason: None,
                upstream_port: None,
                upstream_generation: 0,
                cgroup_id: None,
            },
            helper_generation: 0,
        },
    );
    state.net_ui.session_meta.insert(
        id2,
        CachedTerminalNet {
            info: TerminalNetworkInfo {
                requested: TerminalNetRequested::EnvOnly,
                actual_driver: TerminalNetDriver::Env,
                health: TerminalNetHealth::Working,
                capability: TerminalNetCapability::DualStack,
                reason: None,
                upstream_port: Some(21000),
                upstream_generation: 1,
                cgroup_id: None,
            },
            helper_generation: 0,
        },
    );
    state.net_ui.helper.entry(host.clone()).or_default().status = HelperDeployStatus::Missing;

    // Background tab (id2) has StaleUpstream -> tab_has_network_anomaly must be true for id2 only.
    assert!(!state.tab_has_network_anomaly(id1));
    assert!(state.tab_has_network_anomaly(id2));

    // Create a 2-pane split with id1 focused and id2 unfocused!
    let group = split::Group::new(vec![id1, id2], id1, split::Layout::Columns);
    state.pages.get_mut(&page_id).unwrap().groups.push(group);

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Slot 0 (focused id1) shows full label.
    assert!(rt.find("pane-net-badge-label-0").is_some());
    // Slot 1 (unfocused id2, StaleUpstream!) MUST remain expanded to show `Proxy stale` (#40)!
    assert!(rt.find("pane-net-badge-label-1").is_some());

    // Now switch focus to id2 -> slot 0 (unfocused id1, NotShared) collapses to compact dot!
    rt.state.activate_terminal(id2);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find("pane-net-badge-label-0").is_none(),
        "unfocused healthy/unshared pane must collapse to compact dot"
    );
    assert!(rt.find("pane-net-badge-0").is_some());
    assert!(rt.find("pane-net-badge-label-1").is_some());

    // Open Connections & Ports drawer and verify #39 + #35 + #40 UI sections render cleanly.
    rt.state
        .set_machine_network_mode(&host, NetworkShareMode::Env);
    rt.state.open_network_details_for_pane(id2);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("tools-net-scope-notice").is_some());
    assert!(rt.find("tools-net-new-terminal").is_some());
    assert!(rt.find("tools-net-summary-counts").is_some());
    assert!(rt.find("tools-net-env-vars-toggle").is_some());
    assert!(rt.find("toggle-network-badge").is_some());

    // Toggle 8 proxy env vars explanation open.
    press_button(&mut rt, "tools-net-env-vars-toggle");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.net_ui.env_vars_expanded.contains(&host));

    // Local panes must NOT reserve the remote network pill safe area.
    let local_rt = runtime(state_with_terminal());
    assert!(
        !local_rt
            .state
            .show_network_badge_for_pane(local_rt.state.focused_id().unwrap())
    );
}
