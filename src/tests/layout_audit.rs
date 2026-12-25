//! Universal Rune UI geometry & layout audit suite for Retty.
//!
//! Inspects the real rendered `rune::ElementInfo` tree across viewports, scales,
//! themes, and panels to catch the hardest UI regressions automatically:
//! 1. Non-finite / negative / out-of-viewport visible geometry;
//! 2. Text overflowing its content box (both single-line untruncated text AND
//!    wrapped text exceeding horizontal width, e.g. long CJK strings or URLs);
//! 3. Elements escaping non-scrolling parent containers (even when visually clipped);
//! 4. Overlapping siblings (both interactive controls and non-interactive labels);
//! 5. Cross-tree rendered text collisions within the same stacking plane.

use rune::{ElementInfo, Env, FlexDirection, FlexInfo, FlexJustify, Runtime};

use super::*;

const EPSILON: f32 = 1.0;
const MAX_ISSUES: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AuditPlane {
    raised: bool,
    layer_root: Option<usize>,
}

/// Return deterministic, human-readable geometry violations for one rendered frame.
pub(super) fn layout_violations(elements: &[ElementInfo], viewport: (f32, f32)) -> Vec<String> {
    let mut issues = Vec::new();
    for (idx, el) in elements.iter().enumerate() {
        if el.exiting || el.virtual_extent {
            continue;
        }
        for (name, rect) in [("rect", el.rect), ("visible", el.visible)] {
            if rect.iter().any(|v| !v.is_finite()) || rect[2] < 0.0 || rect[3] < 0.0 {
                issues.push(format!("{}: invalid {name} {rect:?}", el.path));
            }
        }
        if !el.moving
            && !el.flying
            && !has_moving_ancestor(elements, idx)
            && el.opacity > 0.01
            && el.visible[2] > 0.0
            && el.visible[3] > 0.0
            && !rect_inside(el.visible, [0.0, 0.0, viewport.0, viewport.1])
        {
            issues.push(format!(
                "{}: visible rect {:?} escaped viewport {viewport:?}",
                el.path, el.visible
            ));
        }
        if let Some(size) = el.text_size {
            if size.iter().any(|v| !v.is_finite() || *v < 0.0) {
                issues.push(format!("{}: invalid text_size {size:?}", el.path));
                continue;
            }
            if !el.inert
                && !is_terminal_grid_element(el)
                && el.opacity > 0.01
                && el.visible[2] > 0.0
                && el.visible[3] > 0.0
            {
                let text_box = if el.moving || el.flying || has_non_unit_scale(elements, idx) {
                    el.target
                } else {
                    el.rect
                };
                let content = [
                    (text_box[2] - el.inset[0] - el.inset[2]).max(0.0),
                    (text_box[3] - el.inset[1] - el.inset[3]).max(0.0),
                ];
                let exceeds_x = size[0] > content[0] + EPSILON;
                let exceeds_y = size[1] > content[1] + EPSILON;
                if el.role == "text" && !el.text_cut {
                    if !el.wrap && (exceeds_x || exceeds_y) {
                        issues.push(format!(
                            "{}: untruncated text {:?} {size:?} exceeds content {content:?} (truncate={} rect={:?})",
                            el.path, el.text, el.truncate, el.rect
                        ));
                    } else if el.wrap && exceeds_x {
                        issues.push(format!(
                            "{}: wrapped text {:?} width {:.1} exceeds content width {:.1} (rect={:?})",
                            el.path, el.text, size[0], content[0], el.rect
                        ));
                    }
                }
            }
        }
        if !el.inert
            && !el.moving
            && !el.flying
            && el.opacity > 0.01
            && el.rect[2] > 0.0
            && el.rect[3] > 0.0
            && !is_floating_layer_root(el)
            && !is_terminal_grid_element(el)
            && let Some(parent_idx) = el.parent
            && let Some(parent) = elements.get(parent_idx)
            && !is_mermaid_edge_hit_box(el, parent)
            && !parent.exiting
            && !parent.virtual_extent
            && parent.raised == el.raised
            && parent.rect[2] > 0.0
            && parent.rect[3] > 0.0
        {
            let horiz_ok = parent.scroll_axes[0]
                || (el.rect[0] >= parent.rect[0] - EPSILON
                    && el.rect[0] + el.rect[2] <= parent.rect[0] + parent.rect[2] + EPSILON);
            let vert_ok = parent.scroll_axes[1]
                || (el.rect[1] >= parent.rect[1] - EPSILON
                    && el.rect[1] + el.rect[3] <= parent.rect[1] + parent.rect[3] + EPSILON);
            if !(horiz_ok && vert_ok) {
                issues.push(format!(
                    "child escapes parent box: {} rect={:?} outside {} rect={:?}",
                    el.path, el.rect, parent.path, parent.rect
                ));
            }
        }
        let _ = idx;
    }

    // 0. Universal scroll-viewport invariants (S1, S2a, S2b — adapted from Pica's UI audit).
    for (scroll_idx, sv) in elements.iter().enumerate() {
        if sv.exiting
            || sv.inert
            || sv.virtual_extent
            || sv.opacity <= 0.01
            || sv.visible[2] <= 0.0
            || sv.visible[3] <= 0.0
            || !(sv.scroll_axes[0] || sv.scroll_axes[1])
        {
            continue;
        }
        // S1a: Scroll viewports must clip descendants.
        if !sv.clips {
            issues.push(format!(
                "scroll_viewport_unclipped: {} ({:?}) has scroll_axes={:?} without clipping",
                sv.path, sv.key, sv.scroll_axes
            ));
        }
        // S2a: Vertical scrolling columns must never center along main axis (cuts top on overflow).
        if sv.scroll_axes[1]
            && let Some(layout) = sv.layout
            && layout.direction == FlexDirection::Column
            && matches!(
                layout.justify,
                FlexJustify::Center | FlexJustify::SpaceAround | FlexJustify::SpaceEvenly
            )
        {
            issues.push(format!(
                "scroll_vertical_center_unsafe: {} ({:?}) uses {:?}",
                sv.path, sv.key, layout.justify
            ));
        }
        // S1b: Non-raised descendants of a scroll viewport must not bleed outside it.
        for (desc_idx, desc) in elements.iter().enumerate() {
            if desc_idx == scroll_idx
                || desc.exiting
                || desc.inert
                || desc.moving
                || desc.flying
                || desc.virtual_extent
                || desc.raised
                || desc.opacity <= 0.01
                || desc.visible[2] <= 0.0
                || desc.visible[3] <= 0.0
                || is_floating_layer_root(desc)
                || !is_ancestor_of(elements, scroll_idx, desc_idx)
            {
                continue;
            }
            if !rect_inside(
                desc.visible,
                [
                    sv.rect[0] - 1.0,
                    sv.rect[1] - 1.0,
                    sv.rect[2] + 2.0,
                    sv.rect[3] + 2.0,
                ],
            ) {
                issues.push(format!(
                    "scroll_viewport_bleed: {} visible={:?} escapes scroll viewport {} rect={:?}",
                    desc.path, desc.visible, sv.path, sv.rect
                ));
            }
            // S2b: At top scroll origin, direct visual children must not start above the viewport.
            if sv.scroll_axes[1]
                && desc.parent == Some(scroll_idx)
                && (desc.scrolled[1] - sv.scrolled[1]).abs() < 0.5
                && desc.rect[1] < sv.rect[1] - 2.0
            {
                issues.push(format!(
                    "scroll_top_cut_at_origin: {} rect={:?} starts above scroll viewport {} rect={:?}",
                    desc.path, desc.rect, sv.path, sv.rect
                ));
            }
        }
    }

    // 1. Direct sibling overlap (interactive controls AND text/labels/icons inside the same container).
    for (index, a) in elements.iter().enumerate() {
        if !auditable_leaf(a) {
            continue;
        }
        for b in elements.iter().skip(index + 1) {
            if auditable_leaf(b)
                && a.raised == b.raised
                && a.parent.is_some()
                && a.parent == b.parent
                && overlap_area(a.visible, b.visible) > 1.5
            {
                let kind = if a.focusable && b.focusable {
                    "interactive siblings overlap"
                } else {
                    "siblings overlap"
                };
                issues.push(format!(
                    "{kind}: {} {:?} vs {} {:?}",
                    a.path, a.visible, b.path, b.visible
                ));
            }
        }
    }

    // 2. Cross-tree visible rendered text overlap within the same stacking plane.
    let visible_texts: Vec<(usize, AuditPlane)> = elements
        .iter()
        .enumerate()
        .filter(|(_, el)| auditable_text(el))
        .map(|(idx, _)| (idx, audit_plane(elements, idx)))
        .collect();
    for (pos, &(ia, plane_a)) in visible_texts.iter().enumerate() {
        let a = &elements[ia];
        for &(ib, plane_b) in visible_texts.iter().skip(pos + 1) {
            let b = &elements[ib];
            if plane_a != plane_b
                || a.parent == b.parent
                || is_ancestor_of(elements, ia, ib)
                || is_ancestor_of(elements, ib, ia)
            {
                continue;
            }
            if overlap_area(a.visible, b.visible) > 2.0 {
                issues.push(format!(
                    "cross-tree text overlap: {} ({:?}) {:?} vs {} ({:?}) {:?}",
                    a.path, a.text, a.visible, b.path, b.text, b.visible
                ));
            }
        }
    }

    issues.truncate(MAX_ISSUES);
    issues
}

fn is_terminal_grid_element(el: &ElementInfo) -> bool {
    // Terminal PTY grid layers reflect the previous rows/cols for 1 frame during a window shrink
    // until `on_layout` propagates the new PTY size, and are clipped by their pane canvas.
    el.key
        .as_deref()
        .is_some_and(|k| k.starts_with("terminal-output-") || k.starts_with("terminal-background-"))
}

fn is_mermaid_edge_hit_box(el: &ElementInfo, parent: &ElementInfo) -> bool {
    // rune-mermaid pads SVG edge hit-target boxes (`e:*`) by 12px around bezier curves inside `diagram/fit`.
    parent.key.as_deref() == Some("fit") && el.key.as_deref().is_some_and(|k| k.starts_with("e:"))
}

fn is_floating_layer_root(el: &ElementInfo) -> bool {
    el.key.as_deref().is_some_and(|k| {
        matches!(
            k,
            "overlay"
                | "confirmation"
                | "dialog"
                | "drawer"
                | "scrim"
                | "image-preview"
                | "tab-scratchpad-layer"
                | "search-bar"
                | "link-preview"
                | "terminal-resize-hint"
                | "notice"
        ) || k.starts_with("pane-net-badge")
            || k.starts_with("scroll-bottom-")
            || k.starts_with("session-status-")
            || k.starts_with("tab-active-bg-")
    })
}

fn audit_plane(elements: &[ElementInfo], mut idx: usize) -> AuditPlane {
    let raised = elements.get(idx).is_some_and(|e| e.raised);
    let mut layer_root = None;
    while let Some(el) = elements.get(idx) {
        if is_floating_layer_root(el) {
            layer_root = Some(idx);
            break;
        }
        let Some(parent) = el.parent else {
            break;
        };
        if parent == idx {
            break;
        }
        idx = parent;
    }
    AuditPlane { raised, layer_root }
}

fn auditable_leaf(el: &ElementInfo) -> bool {
    (el.focusable
        || matches!(
            el.role,
            "text" | "button" | "menuitem" | "option" | "tab" | "textbox" | "icon"
        ))
        && !el.exiting
        && !el.inert
        && !el.moving
        && !el.flying
        && !el.virtual_extent
        && !is_floating_layer_root(el)
        && el.opacity > 0.01
        && el.visible[2] > 0.0
        && el.visible[3] > 0.0
}

fn auditable_text(el: &ElementInfo) -> bool {
    el.role == "text"
        && el.text.as_deref().is_some_and(|t| !t.trim().is_empty())
        && !el.exiting
        && !el.inert
        && !el.moving
        && !el.flying
        && !el.virtual_extent
        && el.opacity > 0.01
        && el.visible[2] > 1.0
        && el.visible[3] > 1.0
}

fn has_non_unit_scale(elements: &[ElementInfo], mut idx: usize) -> bool {
    while let Some(el) = elements.get(idx) {
        if (el.scale - 1.0).abs() > 0.001 {
            return true;
        }
        let Some(parent) = el.parent else {
            return false;
        };
        if parent == idx {
            return false;
        }
        idx = parent;
    }
    false
}

fn has_moving_ancestor(elements: &[ElementInfo], mut idx: usize) -> bool {
    while let Some(parent) = elements.get(idx).and_then(|e| e.parent) {
        if parent == idx {
            break;
        }
        if let Some(el) = elements.get(parent)
            && (el.moving || el.flying)
        {
            return true;
        }
        idx = parent;
    }
    false
}

fn is_ancestor_of(elements: &[ElementInfo], anc: usize, mut node: usize) -> bool {
    while let Some(parent) = elements.get(node).and_then(|e| e.parent) {
        if parent == anc {
            return true;
        }
        if parent == node {
            break;
        }
        node = parent;
    }
    false
}

fn rect_inside(inner: [f32; 4], outer: [f32; 4]) -> bool {
    inner[0] >= outer[0] - EPSILON
        && inner[1] >= outer[1] - EPSILON
        && inner[0] + inner[2] <= outer[0] + outer[2] + EPSILON
        && inner[1] + inner[3] <= outer[1] + outer[3] + EPSILON
}

fn overlap_area(a: [f32; 4], b: [f32; 4]) -> f32 {
    let width = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let height = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    width.max(0.0) * height.max(0.0)
}

fn assert_clean_frame(rt: &mut Runtime<AppState>, label: &str, vp: (f32, f32)) {
    // Advance several frames so layout measurements and springs settle cleanly.
    for _ in 0..4 {
        rt.frame(0.25);
    }
    let elements = rt.elements();
    let issues = layout_violations(&elements, vp);
    assert!(
        issues.is_empty(),
        "layout audit failed for {label} at {vp:?}:\n{}",
        issues.join("\n")
    );
}

#[test]
fn audit_detects_text_overflow_parent_escape_and_cross_tree_overlap() {
    let mut parent = ElementInfo::stub("card");
    parent.rect = [0.0, 0.0, 100.0, 40.0];
    parent.visible = parent.rect;

    let mut wrapped = ElementInfo::stub("wrapped-url");
    wrapped.parent = Some(0);
    wrapped.role = "text";
    wrapped.wrap = true;
    wrapped.text = Some("https://example.invalid/super-long-unbreakable-token".into());
    wrapped.text_size = Some([140.0, 16.0]);
    wrapped.rect = [0.0, 0.0, 120.0, 16.0];
    wrapped.visible = [0.0, 0.0, 100.0, 16.0];

    let mut col_b = ElementInfo::stub("col-b");
    col_b.rect = [0.0, 0.0, 200.0, 80.0];
    col_b.visible = col_b.rect;

    let mut other = ElementInfo::stub("other");
    other.parent = Some(2);
    other.role = "text";
    other.text = Some("重叠文本".into());
    other.rect = [10.0, 0.0, 60.0, 16.0];
    other.visible = [10.0, 0.0, 60.0, 16.0];

    let issues = layout_violations(&[parent, wrapped, col_b, other], (200.0, 80.0));
    assert!(
        issues.iter().any(|i| i.contains("wrapped text")),
        "expected wrapped text overflow: {issues:?}"
    );
    assert!(
        issues
            .iter()
            .any(|i| i.contains("child escapes parent box")),
        "expected parent escape: {issues:?}"
    );
    assert!(
        issues.iter().any(|i| i.contains("cross-tree text overlap")),
        "expected cross-tree text overlap: {issues:?}"
    );

    // Floating pane overlays (`scroll-bottom-*`, `session-status-*`) live on their own audit plane
    // above `terminal-output-*` and must not be flagged as colliding with terminal grid text.
    let mut pane = ElementInfo::stub("pane-primary");
    pane.rect = [0.0, 0.0, 320.0, 240.0];
    pane.visible = pane.rect;
    let mut term = ElementInfo::stub("terminal-output-0");
    term.parent = Some(0);
    term.role = "text";
    term.text = Some("C:\\> echo hi".into());
    term.rect = [0.0, 0.0, 320.0, 240.0];
    term.visible = term.rect;
    let mut pill = ElementInfo::stub("scroll-bottom-0");
    pill.parent = Some(0);
    pill.rect = [260.0, 8.0, 48.0, 24.0];
    pill.visible = pill.rect;
    let mut pill_text = ElementInfo::stub("scroll-count");
    pill_text.parent = Some(2);
    pill_text.role = "text";
    pill_text.text = Some("12".into());
    pill_text.rect = [280.0, 12.0, 16.0, 16.0];
    pill_text.visible = pill_text.rect;
    let floating_issues = layout_violations(&[pane, term, pill, pill_text], (320.0, 240.0));
    assert!(
        floating_issues.is_empty(),
        "floating scroll-bottom overlay should not conflict with terminal output: {floating_issues:?}"
    );
}

#[test]
fn planted_bug_scroll_viewport_unclipped_bleed_and_vertical_center_detected() {
    let mut sv = ElementInfo::stub("scroll-bad");
    sv.rect = [0.0, 20.0, 200.0, 100.0];
    sv.visible = sv.rect;
    sv.scroll_axes = [false, true];
    sv.clips = false;
    sv.layout = Some(FlexInfo {
        direction: FlexDirection::Column,
        justify: FlexJustify::Center,
        ..FlexInfo::default()
    });

    let mut child = ElementInfo::stub("child-top-cut-and-bleed");
    child.parent = Some(0);
    child.rect = [0.0, 5.0, 180.0, 140.0];
    child.visible = [0.0, 5.0, 180.0, 140.0];

    let issues = layout_violations(&[sv, child], (300.0, 200.0));
    for expected in [
        "scroll_viewport_unclipped",
        "scroll_vertical_center_unsafe",
        "scroll_viewport_bleed",
        "scroll_top_cut_at_origin",
    ] {
        assert!(
            issues.iter().any(|i| i.contains(expected)),
            "expected {expected} in {issues:?}"
        );
    }
}

#[test]
fn universal_layout_audit_across_workspace_panels_viewports_and_themes() {
    let viewports = [
        (520.0_f32, 360.0_f32, 1.0_f32),
        (820.0_f32, 560.0_f32, 1.5_f32),
        (1280.0_f32, 800.0_f32, 2.0_f32),
    ];

    for dark in [true, false] {
        for (w, h, scale) in viewports {
            let mut cfg = local_config();
            cfg.reduce_motion = true;
            let mut gpu = config::Machine::ssh(
                "超长服务器名称-gpu-cluster-production-01",
                "gpu-cluster-01.internal.example.invalid",
            );
            gpu.share_network = true;
            let mut jump_route = config::Route {
                id: "r-jump".into(),
                label: "公网跳板线路".into(),
                host: "gpu-pub.example.invalid".into(),
                user: Some("ops".into()),
                port: Some(2222),
                identity_file: None,
                proxy_jump: Some("bastion.example.invalid".into()),
                relay: None,
            };
            gpu.routes.push(std::mem::replace(
                &mut jump_route,
                config::Route {
                    id: String::new(),
                    label: String::new(),
                    host: String::new(),
                    user: None,
                    port: None,
                    identity_file: None,
                    proxy_jump: None,
                    relay: None,
                },
            ));
            let jump_host =
                config::Machine::ssh("中继跳板机-bastion-01", "bastion.example.invalid");
            let jump_id = jump_host.id.clone();
            let mut relay_node = config::Machine::ssh("内网节点-lab-02", "192.168.50.12");
            relay_node.unified_routes = true;
            relay_node.routes.push(config::Route {
                id: "r-relay-audit".into(),
                label: "安全中继通道".into(),
                host: "192.168.50.12".into(),
                user: None,
                port: None,
                identity_file: None,
                proxy_jump: None,
                relay: Some(config::RelayRoute {
                    jump_machine_id: Some(jump_id),
                    server: "bastion.example.invalid:7443".into(),
                    node: "lab-02".into(),
                    token: "audit-token".into(),
                }),
            });
            let gpu_page = config::WorkPage::default_for(&gpu);
            let gpu_page_id = gpu_page.id.clone();
            let relay_page = config::WorkPage::default_for(&relay_node);
            let relay_page_id = relay_page.id.clone();
            let local_machine = cfg.machines[0].clone();
            let extra_page = config::WorkPage::new("超长配置名称-训练任务监控", &local_machine);
            let extra_page_id = extra_page.id.clone();
            cfg.pages.push(extra_page);
            cfg.pages.push(gpu_page);
            cfg.pages.push(relay_page);
            cfg.upsert_machine(gpu);
            cfg.upsert_machine(jump_host);
            cfg.upsert_machine(relay_node);
            let mut state = AppState::with_config(cfg);
            let active_gpu_id = state.next_id;
            state.next_id += 1;
            let mut active_gpu = terminal::TerminalSession::pending(
                active_gpu_id,
                gpu_page_id.clone(),
                std::path::PathBuf::from("~"),
                "ssh gpu".into(),
                None,
            );
            active_gpu.hosted_remote = true;
            active_gpu.disconnect(terminal::SessionStatus::Running);
            state.sessions.push(active_gpu);
            let gview = state.pages.entry(gpu_page_id).or_default();
            gview.tabs.push(active_gpu_id);
            gview.active = Some(active_gpu_id);
            let dormant_id = state.next_id;
            state.next_id += 1;
            let mut dormant = terminal::TerminalSession::pending(
                dormant_id,
                relay_page_id.clone(),
                std::path::PathBuf::from("~"),
                "ssh lab-02".into(),
                None,
            );
            dormant.hosted_remote = true;
            dormant.disconnect(terminal::SessionStatus::Dormant);
            state.sessions.push(dormant);
            let rview = state.pages.entry(relay_page_id).or_default();
            rview.tabs.push(dormant_id);
            rview.active = Some(dormant_id);
            state.add_terminal();
            let first = state.focused_id().unwrap();
            let page = state.config.active_page_id.clone();
            state
                .pages
                .get_mut(&page)
                .unwrap()
                .tab_meta
                .entry(first)
                .or_default()
                .title = Some("超长中文标签页标题 · https://example.invalid/very/long/path".into());
            state.add_terminal();
            state.select_page(&extra_page_id);
            state.add_terminal();
            let ep_t1 = state.focused_id().unwrap();
            state.add_terminal();
            let ep_t2 = state.focused_id().unwrap();
            let ep_view = state.pages.get_mut(&extra_page_id).unwrap();
            ep_view.tab_meta.entry(ep_t1).or_default().title =
                Some("超长终端标题-模型评估服务-01".into());
            ep_view.tab_meta.entry(ep_t2).or_default().title =
                Some("超长终端标题-日志采集进程-02".into());
            state.select_page(&page);

            let mut rt = app(AppSpec {
                setup: Some(setup),
                poll: Some(poll),
                on_key: Some(on_key),
                ..AppSpec::without_init("Retty", (w, h), ui::view)
            })
            .with_state(state)
            .headless_runtime(
                (w, h),
                Env {
                    system_dark: dark,
                    scale,
                },
            );
            rt.set_titlebar_inset(ui::CHROME.titlebar_inset());

            // 1. Base workspace with sidebar open and collapsed.
            rt.state.sidebar_open = true;
            assert_clean_frame(
                &mut rt,
                &format!("workspace-sidebar-open(dark={dark})"),
                (w, h),
            );

            rt.state.sidebar_open = false;
            assert_clean_frame(
                &mut rt,
                &format!("workspace-sidebar-closed(dark={dark})"),
                (w, h),
            );

            // 2. Split panes + search bar.
            rt.state.open_right();
            assert_clean_frame(&mut rt, &format!("split-panes(dark={dark})"), (w, h));
            rt.update(|s, tx| s.open_search(tx));
            assert_clean_frame(&mut rt, &format!("search-bar(dark={dark})"), (w, h));
            rt.state.close_search();

            // 3. Tools / Connections drawer.
            rt.state.tools_open = true;
            rt.state.drawer_tab = app::DrawerTab::Connections;
            assert_clean_frame(&mut rt, &format!("tools-connections(dark={dark})"), (w, h));
            rt.state.tools_open = false;

            // 4. Settings dialog (all tabs, including scrolled cards in Help & General).
            let help_cards = [
                "help-docs-card",
                "help-host-lifecycle",
                "help-workspace-icons",
                "help-status-icons",
                "help-network-icons",
                "help-gestures-card",
            ];
            rt.state.open_settings();
            for tab in [
                manage::SettingsTab::Appearance,
                manage::SettingsTab::General,
                manage::SettingsTab::Agent,
                manage::SettingsTab::Shortcuts,
                manage::SettingsTab::Servers,
                manage::SettingsTab::Help,
            ] {
                if let app::Panel::Settings(form) = &mut rt.state.panel {
                    form.tab = tab;
                }
                assert_clean_frame(&mut rt, &format!("settings-{tab:?}(dark={dark})"), (w, h));
                if tab == manage::SettingsTab::General {
                    rt.update(|_, tx| tx.scroll_into_view("settings-net-env-vars"));
                    assert_clean_frame(
                        &mut rt,
                        &format!("settings-General-bottom(dark={dark})"),
                        (w, h),
                    );
                } else if tab == manage::SettingsTab::Servers {
                    for target in [
                        "servers-topology-diagram",
                        "servers-connected",
                        "servers-saved",
                    ] {
                        rt.update(|_, tx| tx.scroll_into_view(target));
                        assert_clean_frame(
                            &mut rt,
                            &format!("settings-Servers-{target}(dark={dark})"),
                            (w, h),
                        );
                    }
                } else if tab == manage::SettingsTab::Help {
                    for card in help_cards {
                        rt.update(|_, tx| tx.scroll_into_view(card));
                        assert_clean_frame(
                            &mut rt,
                            &format!("settings-Help-{card}(dark={dark})"),
                            (w, h),
                        );
                    }
                }
            }
            // Audit English labels on newly added/modified tabs as well.
            rt.state.config.appearance.language = crate::i18n::Language::English;
            for tab in [
                manage::SettingsTab::General,
                manage::SettingsTab::Agent,
                manage::SettingsTab::Servers,
                manage::SettingsTab::Help,
            ] {
                if let app::Panel::Settings(form) = &mut rt.state.panel {
                    form.tab = tab;
                }
                assert_clean_frame(
                    &mut rt,
                    &format!("settings-{tab:?}-en(dark={dark})"),
                    (w, h),
                );
                if tab == manage::SettingsTab::General {
                    rt.update(|_, tx| tx.scroll_into_view("settings-net-env-vars"));
                    assert_clean_frame(
                        &mut rt,
                        &format!("settings-General-en-bottom(dark={dark})"),
                        (w, h),
                    );
                } else if tab == manage::SettingsTab::Servers {
                    for target in [
                        "servers-topology-diagram",
                        "servers-connected",
                        "servers-saved",
                    ] {
                        rt.update(|_, tx| tx.scroll_into_view(target));
                        assert_clean_frame(
                            &mut rt,
                            &format!("settings-Servers-en-{target}(dark={dark})"),
                            (w, h),
                        );
                    }
                } else if tab == manage::SettingsTab::Help {
                    for card in help_cards {
                        rt.update(|_, tx| tx.scroll_into_view(card));
                        assert_clean_frame(
                            &mut rt,
                            &format!("settings-Help-en-{card}(dark={dark})"),
                            (w, h),
                        );
                    }
                }
            }
            rt.state.config.appearance.language = crate::i18n::Language::Chinese;
            rt.state.close_panel();

            // 5. Machine form & Import form & Switcher & Command Palette.
            rt.state.open_machine_form(None);
            assert_clean_frame(&mut rt, &format!("machine-form(dark={dark})"), (w, h));
            rt.state.close_panel();

            if let Some((_, init)) = SCENES.iter().find(|(name, _)| *name == "import") {
                init(&mut rt.state);
                assert_clean_frame(&mut rt, &format!("import-form(dark={dark})"), (w, h));
                rt.state.close_panel();
            }

            rt.state.open_switcher();
            assert_clean_frame(&mut rt, &format!("switcher(dark={dark})"), (w, h));
            rt.state.close_panel();

            #[cfg(unix)]
            {
                rt.state.open_inbox();
                assert_clean_frame(&mut rt, &format!("inbox(dark={dark})"), (w, h));
                rt.state.close_panel();
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn universal_layout_audit_scratchpad_markdown_math_mermaid_and_layouts() {
    use crate::scratchpad::{Mode, TimelineLayout};

    let sample = "# 自动化排版与几何压测报告\n\n\
        包含中文、超长不可断链接 https://github.com/anomalyco/rune/issues/11131?parameter=super_long_unbreakable_segment_for_wrap_audit 与行内公式 $E = mc^2$。\n\n\
        $$\n\\mathcal{L}(\\theta) = \\sum_{i=1}^{N} y_i \\log \\hat{y}_i + \\lambda \\|\\theta\\|_2^2\n$$\n\n\
        | 模型 | 吞吐 (tok/s) | 备注 |\n\
        | --- | ---: | --- |\n\
        | Baseline | 1240.5 | 稳定基线 |\n\
        | Canary | 1580.2 | 上游 Rune 自动同步校验 |\n\n\
        ```mermaid\nflowchart LR\n  A[上游 Rune 提交] --> B[无头布局审计]\n  B --> C[自动合并或 Bisect 告警]\n```\n";

    for dark in [true, false] {
        for (w, h) in [(820.0_f32, 560.0_f32), (1280.0_f32, 800.0_f32)] {
            let mut cfg = local_config();
            cfg.reduce_motion = true;
            cfg.agent_integration = true;
            let mut state = AppState::with_config(cfg);
            state.add_terminal();
            let tab_id = state.focused_id().unwrap();
            state.scratchpad.push_test_note_with_prompt(
                tab_id,
                "几何回归压测报告",
                sample,
                Some("请检查文字出界与元素重叠"),
            );
            state.scratchpad.pad_mut(tab_id).composer.edit = rune::TextEdit::new(
                "草稿输入：验证中文、Markdown 预览与分栏布局无溢出。\n\n- 第一项\n- 第二项",
            );
            state.open_scratchpad();

            let mut rt = app(AppSpec {
                setup: Some(setup),
                poll: Some(poll),
                on_key: Some(on_key),
                ..AppSpec::without_init("Retty", (w, h), ui::view)
            })
            .with_state(state)
            .headless_runtime(
                (w, h),
                Env {
                    system_dark: dark,
                    scale: 2.0,
                },
            );
            let scope = rt.state.session_scope(tab_id).unwrap();
            for layout in [
                TimelineLayout::Advance,
                TimelineLayout::Split,
                TimelineLayout::Stream,
            ] {
                rt.update(|s, _| {
                    s.scratchpad.set_layout(&scope, layout);
                    s.scratchpad.pad_mut(tab_id).composer.mode = Mode::Edit;
                });
                assert_clean_frame(
                    &mut rt,
                    &format!("scratchpad-{layout:?}-write(dark={dark})"),
                    (w, h),
                );
                if layout != TimelineLayout::Stream {
                    rt.update(|s, _| {
                        s.scratchpad.pad_mut(tab_id).composer.mode = Mode::Preview;
                    });
                    assert_clean_frame(
                        &mut rt,
                        &format!("scratchpad-{layout:?}-preview(dark={dark})"),
                        (w, h),
                    );
                }
            }
        }
    }
}
