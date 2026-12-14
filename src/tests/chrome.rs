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
        for scene in [
            "open", "closed", "tools", "settings", "machine", "import", "inbox",
        ] {
            rt.update(|s, _| {
                s.close_panel();
                s.sidebar_open = scene == "open";
                s.tools_open = scene == "tools";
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
fn closing_an_inactive_tab_from_the_left_does_not_take_focus() {
    let mut state = state_with_terminal();
    let first = state.focused_id().unwrap();
    state.add_terminal();
    let current = state.focused_id().unwrap();
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.6);
    let key = format!("close-tab-{first}");
    let (tab, _) = rt.presented(&format!("terminal-tab-{first}")).unwrap();
    let (close, _) = rt.presented(&key).unwrap();
    assert!(close[0] >= tab[0] && close[0] - tab[0] <= 6.0);
    press_button(&mut rt, &key);
    rt.frame(1.2);
    assert!(rt.state.session(first).is_none());
    assert_eq!(rt.state.focused_id(), Some(current));
    assert!(rt.state.tab_drag.is_none());
}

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
