//! Real Rune layout with the window-control bounds that AppKit reports, in points.

use super::*;

fn check_controls(rt: &Runtime<AppState>, width: f32, leading: f32, trailing: f32) {
    for el in rt.elements() {
        let [x, y, w, h] = el.visible;
        if el.opacity <= 0.01
            || w <= 0.0
            || h <= 0.0
            || (el.text.is_none() && !matches!(el.role, "button" | "textbox" | "icon" | "tab"))
        {
            continue;
        }
        if y < 34.0 && y + h > 12.0 {
            assert!(
                x >= leading && x + w <= width - trailing + 0.5,
                "{} {:?} in window controls ({leading}, {trailing}) at {width}",
                el.path,
                el.visible
            );
        }
    }
}

#[test]
fn native_controls_clear_tabs_and_panels_at_both_scales() {
    let mut rt = runtime(state_with_terminal());
    let lights = ui::CHROME.traffic_light_rects().unwrap();
    let inset = ui::CHROME.titlebar_inset();
    let mut time = 0.0;
    for (width, height, scale) in [(1280.0, 800.0, 2.0), (520.0, 360.0, 1.0)] {
        rt.set_viewport((width, height), scale);
        rt.set_titlebar_inset(inset);
        let scenes: &[&str] = if cfg!(unix) {
            &[
                "open", "closed", "tools", "settings", "machine", "import", "inbox",
            ]
        } else {
            &["open", "closed", "tools", "settings", "machine", "import"]
        };
        for &scene in scenes {
            rt.update(|s, _| {
                s.close_panel();
                s.sidebar_open = scene == "open";
                s.tools_open = scene == "tools";
                s.drawer_tab = app::DrawerTab::Connections;
                s.warn("Notice");
                if let Some((_, init)) = SCENES.iter().find(|(name, _)| *name == scene) {
                    init(s)
                }
            });
            for _ in 0..24 {
                time += 1.0 / 60.0;
                rt.frame(time);
                check_controls(&rt, width, inset + 4.0, 0.0);
            }
            if matches!(scene, "open" | "closed" | "tools") {
                let key = if scene == "open" {
                    "collapse-sidebar"
                } else {
                    "expand-sidebar"
                };
                let (_, y) = rt.find(key).unwrap();
                assert!((y - (lights[0][1] + lights[0][3] / 2.0)).abs() <= 1.0);
                assert!(rt.find("toggle-tools").unwrap().0 < width);
            } else {
                assert!(rt.find("close-panel").unwrap().0 < width);
            }
        }
    }
}

#[test]
fn closing_an_inactive_tab_from_the_right_does_not_take_focus() {
    let mut state = state_with_terminal();
    let first = state.focused_id().unwrap();
    state.add_terminal();
    let current = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.6);
    let key = format!("close-tab-{first}");
    let (tab, _) = rt.presented(&format!("terminal-tab-{first}")).unwrap();
    let (leading, _) = rt.presented(&format!("tab-leading-{first}")).unwrap();
    let (close, _) = rt.presented(&key).unwrap();
    assert!(leading[0] >= tab[0] && leading[0] - tab[0] <= 12.0);
    assert!(
        close[0] > leading[0] && (tab[0] + tab[2]) - (close[0] + close[2]) <= 7.0,
        "expected close button anchored to right edge: tab={tab:?} close={close:?}"
    );
    assert!(rt.presented(&format!("tab-divider-{first}")).is_none());
    press_button(&mut rt, &key);
    rt.frame(1.2);
    if rt.state.closing.is_some() {
        assert_eq!(rt.state.focused_id(), Some(current));
        rt.state.confirm_removal();
        rt.frame(0.2);
    }
    assert!(rt.state.session(first).is_none());
    assert_eq!(rt.state.focused_id(), Some(current));
    assert!(rt.state.tab_drag.is_none());
}

#[test]
fn inactive_tabs_show_subtle_dividers_and_relax_title_width() {
    let mut state = state_with_terminal();
    let first = state.focused_id().unwrap();
    let page = state.config.active_page_id.clone();
    state
        .pages
        .get_mut(&page)
        .unwrap()
        .tab_meta
        .entry(first)
        .or_default()
        .title = Some("agy · chinese-visual-phonetics".into());
    state.add_terminal();
    let second = state.focused_id().unwrap();
    state.add_terminal();
    let third = state.focused_id().unwrap();
    state.activate_terminal(first);
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.6);

    let (first_rect, _) = rt.presented(&format!("terminal-tab-{first}")).unwrap();
    assert!(
        first_rect[2] > 194.0 && first_rect[2] <= 261.0,
        "long tab title should expand past old 194px cap up to 260px: {first_rect:?}"
    );
    assert!(rt.presented(&format!("tab-divider-{first}")).is_none());
    assert!(rt.presented(&format!("tab-divider-{second}")).is_some());
    assert!(rt.presented(&format!("tab-divider-{third}")).is_some());
}

#[cfg(unix)]
#[test]
fn sidebar_connecting_dot_does_not_stretch_across_machine_row() {
    let mut state = state_with_terminal();
    state.sidebar_open = true;
    let id = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.6);

    let check = |snap: &rune::SnapshotFrame, phase: &str, step: usize| -> bool {
        let mut saw_dot = false;
        for cmd in &snap.snapshot.commands {
            if let rune::PaintCommand::Fill { shape, color, .. } = cmd
                && shape.rect[0] < ui::SIDEBAR_WIDTH
                && color.r > 0.7
                && color.g > 0.4
                && color.b < 0.35
                && color.a > 0.01
            {
                saw_dot = true;
                assert!(
                    shape.rect[2] <= 6.5 && shape.rect[3] <= 6.5,
                    "sidebar connecting dot stretched into a bar ({phase} frame {step}): {:?} color={color:?}",
                    shape.rect
                );
            }
        }
        saw_dot
    };

    rt.update(|s, tx| {
        tx.animated();
        s.session_mut(id)
            .unwrap()
            .disconnect(crate::terminal::SessionStatus::Connecting(
                "Connecting".into(),
            ));
    });
    let mut saw_connecting_dot = false;
    for step in 1..=12 {
        let snap = rt.frame_snapshot(1.0 / 60.0);
        saw_connecting_dot |= check(&snap, "connecting", step);
    }
    assert!(
        saw_connecting_dot,
        "expected connecting dot in sidebar while session is connecting"
    );

    rt.update(|s, tx| {
        tx.animated();
        s.add_terminal();
        s.close_terminal(id);
    });
    for step in 1..=12 {
        let snap = rt.frame_snapshot(1.0 / 60.0);
        check(&snap, "connected", step);
    }
}

#[cfg(unix)]
#[test]
fn terminal_cursor_glides_with_spring_and_respects_reduce_motion() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    rt.frame(0.1);
    rt.frame(0.1);
    let before = rt
        .presented("terminal-cursor-0")
        .expect("animated cursor")
        .0;
    let session = rt.state.focused_session().unwrap();
    session.send("printf '1234567890'\r");
    assert!(wait(&mut rt, |s| screen(s).contains("1234567890")));
    let mut saw_in_flight = false;
    let mut settled = before;
    for _ in 0..18 {
        rt.frame(1.0 / 60.0);
        if let Some((rect, _)) = rt.presented("terminal-cursor-0") {
            settled = rect;
            if rect[0] > before[0] + 2.0 && rect[0] < before[0] + 60.0 {
                saw_in_flight = true;
            }
        }
    }
    assert!(
        settled[0] > before[0] || saw_in_flight,
        "expected cursor to move from {before:?}, settled={settled:?}"
    );

    // Under reduce_motion, the live block cursor layer is disabled and bell pulses stay suppressed.
    rt.update(|s, _| s.config.reduce_motion = true);
    rt.frame(0.1);
    assert!(rt.presented("terminal-cursor-0").is_none());
}

#[cfg(unix)]
#[test]
fn focused_terminal_bell_triggers_inner_pulse_and_tab_switch_flies_pill() {
    let mut rt = runtime(state_with_terminal());
    let first = rt.state.focused_id().unwrap();
    rt.state.add_terminal();
    let second = rt.state.focused_id().unwrap();
    rt.frame(0.0);
    rt.frame(0.4);
    assert!(rt.presented(&format!("tab-active-bg-{second}")).is_some());

    // Switching tabs triggers Rune's matched-flight transition for the active tab pill.
    press_button(&mut rt, &format!("terminal-tab-{first}"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.focused_id(), Some(first));
    assert!(rt.presented(&format!("tab-active-bg-{first}")).is_some());

    // Sending BEL to the focused terminal triggers the inner bell glow pulse and expires cleanly.
    rt.state.focused_session().unwrap().send("printf '\\007'\r");
    assert!(wait(&mut rt, |s| !s.bell_flash.is_empty()));
    let bells = rt.state.bell_flash[&first].0;
    let key = format!("bell-pulse-{first}-{bells}");
    rt.frame(1.0 / 60.0);
    let (pulse, _) = rt.presented(&key).expect("bell pulse overlay drawn");
    let (pane, _) = rt.presented(app::PRIMARY_PANE).unwrap();
    assert!(
        pulse[0] >= pane[0] - 0.5
            && pulse[1] >= pane[1] - 0.5
            && pulse[0] + pulse[2] <= pane[0] + pane[2] + 0.5
            && pulse[1] + pulse[3] <= pane[1] + pane[3] + 0.5,
        "bell pulse must stay strictly inside terminal pane: pulse={pulse:?} pane={pane:?}"
    );
    rt.frame(0.6);
    assert!(rt.state.bell_flash.is_empty());
}
