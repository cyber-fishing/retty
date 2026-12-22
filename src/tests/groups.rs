//! Exercise the same picker, gestures and shell input routes as a native window.
use super::*;
#[cfg(unix)]
use crate::split::Axis;
use crate::split::{Choice, Layout};

fn tabs(n: usize) -> Runtime<AppState> {
    let mut state = state_with_terminal();
    for _ in 1..n {
        state.add_terminal();
    }
    let mut rt = runtime(state);
    rt.frame(0.);
    rt.frame(0.4);
    rt
}

fn tap(rt: &mut Runtime<AppState>, key: &str) {
    press_button(rt, key);
    rt.frame(0.5);
    rt.frame(1.);
}

fn split_menu(rt: &mut Runtime<AppState>) {
    let id = rt.state.focused_id().unwrap();
    assert!(rt.find("toggle-right").is_none());
    tap(rt, &format!("tab-options-{id}"));
    tap(rt, "toggle-right");
}

#[cfg(unix)]
fn arrow(rt: &mut Runtime<AppState>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: rune::Mods {
            cmd: true,
            ctrl: cfg!(target_os = "linux"),
            shift: true,
            ..Default::default()
        },
    });
}

#[test]
fn staging_and_cancelling_are_side_effect_free_and_only_confirmed_new_tabs_launch() {
    let mut rt = tabs(1);
    let first = rt.state.focused_id().unwrap();
    split_menu(&mut rt);
    assert!(rt.find("split-picker").is_some());
    // Enter with only one selection must neither close the dialog nor create a session.
    rt.key(Key::Enter.into());
    tap(&mut rt, "add-pick");
    tap(&mut rt, "add-pick");
    tap(&mut rt, "pick-columns");
    assert_eq!(rt.state.sessions.len(), 1);
    rt.key(Key::Escape.into());
    rt.frame(1.5);
    assert!(matches!(rt.state.panel, app::Panel::None));
    assert_eq!(rt.state.visible_ids(), &[first]);
    assert_eq!(rt.state.sessions.len(), 1);

    split_menu(&mut rt);
    tap(&mut rt, "add-pick");
    tap(&mut rt, "add-pick");
    tap(&mut rt, "pick-new-1");
    tap(&mut rt, "pick-rows");
    rt.key(Key::Enter.into());
    rt.frame(2.);
    assert_eq!(rt.state.sessions.len(), 2);
    assert_eq!(rt.state.active_group().unwrap().layout, Layout::Rows);
    assert_eq!(rt.state.focused_id(), Some(first));
    assert!(rt.find("divider-0-row-0").is_some());
    assert!(rt.find("divider").is_none());
}

#[cfg(unix)]
#[test]
fn three_shells_follow_selection_order_resize_focus_zoom_and_return_to_tabs() {
    let mut rt = tabs(3);
    let order = rt.state.active_view().tabs;
    let [a, b, c] = order[..] else { panic!() };
    rt.key(Key::Command('d').into());
    rt.frame(0.6);
    rt.frame(1.);
    for id in [a, b] {
        tap(&mut rt, &format!("pick-tab-{id}"));
    }
    tap(&mut rt, "apply-split");
    assert_eq!(rt.state.visible_ids(), &[c, a, b]);
    assert_eq!(rt.state.active_view().units(), vec![c]);
    assert!(rt.find(&format!("split-location-{c}-3")).is_some());
    let col0 = rt.state.grid[0];
    let row1 = rt.state.grid[1];
    let row2 = rt.state.grid[2];
    let (x, y) = rt.find("divider-1-row-0").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 74.);
    rt.pointer_up(x, y + 74.);
    rt.frame(1.1);
    rt.frame(1.2);
    assert!(rt.state.grid[1].0 > row1.0);
    assert!(rt.state.grid[2].0 < row2.0);
    assert_eq!(rt.state.grid[0], col0);
    drag_divider(&mut rt, 90.);
    rt.frame(1.4);
    let sizes = rt.state.active_group().unwrap().sizes.clone();
    assert!(sizes.weight(Axis::Columns, 0) > 1000);
    assert!(sizes.weight(Axis::Rows(1), 0) > 1000);

    // Do not wait for a render between arrow presses or before typing.
    arrow(&mut rt, Key::Right);
    arrow(&mut rt, Key::Down);
    type_text(&mut rt, "echo THIRD_$((7*3))");
    rt.key(Key::Enter.into());
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "THIRD_21")));
    assert_eq!(rt.state.focused_id(), Some(b));
    for id in [a, c] {
        assert!(!rt.state.session(id).unwrap().contents().contains("THIRD_"));
    }
    tap(&mut rt, &format!("pane-zoom-{b}"));
    assert_eq!(rt.state.visible_ids(), &[b]);
    tap(&mut rt, "previous-pane");
    assert_eq!(rt.state.focused_id(), Some(a));
    tap(&mut rt, &format!("pane-zoom-{a}"));
    assert_eq!(rt.state.visible_ids(), &[c, a, b]);
    assert_eq!(rt.state.active_group().unwrap().sizes, sizes);

    tap(&mut rt, "pane-2");
    assert_eq!(rt.state.focused_id(), Some(b));
    rt.set_viewport((561., 420.), 1.);
    rt.frame(2.);
    rt.frame(2.5);
    assert_eq!(rt.state.visible_ids(), &[b]);
    type_text(&mut rt, "echo N_$((3+6))");
    rt.key(Key::Enter.into());
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "N_9")));
    rt.set_viewport((1280., 800.), 1.);
    rt.frame(3.);
    rt.frame(3.5);
    assert_eq!(rt.state.focused_slot(), 2);
    type_text(&mut rt, "echo W_$((6+5))");
    rt.key(Key::Enter.into());
    assert!(wait(&mut rt, |s| has_result_line(&screen(s), "W_11")));
    rt.update(|s, _| s.config.reduce_motion = true);
    rt.frame(4.);
    assert!(rt.find(&format!("split-location-{b}-3")).is_none());
    assert!(rt.find(&format!("pane-focus-{b}")).is_some());
    tap(&mut rt, &format!("close-tab-{b}"));
    assert!(rt.state.active_group().is_none());
    assert_eq!(rt.state.active_view().units(), order);
    assert_eq!(rt.state.sessions.len(), 3);
    assert!(has_result_line(&screen(&rt.state), "W_11"));
}

#[test]
fn multiple_groups_can_be_edited_and_closed_without_stealing_members() {
    let mut rt = tabs(5);
    let order = rt.state.active_view().tabs;
    let [a, b, c, d, e] = order[..] else { panic!() };
    rt.state.open_split();
    let draft = rt.state.split_draft().unwrap();
    draft.toggle(Choice::Tab(b));
    draft.toggle(Choice::Tab(d));
    rt.state.apply_split();
    rt.state.activate_terminal(a);
    rt.state.open_split();
    let draft = rt.state.split_draft().unwrap();
    assert_eq!(draft.options, [Choice::Tab(a), Choice::Tab(c)]);
    draft.toggle(Choice::Tab(c));
    rt.state.apply_split();
    assert_eq!(rt.state.active_view().units(), [a, e]);
    rt.state.cycle_terminal(1);
    assert_eq!(rt.state.visible_ids(), [e, b, d]);
    rt.state.open_split();
    rt.state.split_draft().unwrap().toggle(Choice::Tab(e));
    rt.state.apply_split();
    assert_eq!(rt.state.visible_ids(), [b, d]);
    assert_eq!(rt.state.active_view().units(), [a, b, e]);
    assert_eq!(rt.state.active_view().tabs, order);
    rt.frame(1.);
    rt.key(Key::Command('w').into());
    rt.frame(1.5);
    if rt.state.closing.is_some() {
        rt.state.confirm_removal();
        rt.frame(0.2);
    }
    assert_eq!(rt.state.visible_ids(), [d]);
    assert_eq!(rt.state.active_view().units(), [a, d, e]);
    assert!(rt.state.session(b).is_none());
    rt.state.activate_index(0);
    assert_eq!(rt.state.visible_ids(), [a, c]);
    rt.frame(2.);
    split_menu(&mut rt);
    tap(&mut rt, "ungroup");
    assert_eq!(rt.state.active_view().units(), [a, c, d, e]);
    assert_eq!(rt.state.sessions.len(), 4);
}

#[test]
fn picker_digits_select_by_position_without_typing_into_a_shell() {
    let mut rt = tabs(3);
    let [a, b, c] = rt.state.active_view().tabs[..] else {
        panic!()
    };
    split_menu(&mut rt);
    type_text(&mut rt, "3219");
    rt.frame(1.1);
    let draft = rt.state.split_draft().unwrap();
    assert_eq!(draft.selected, [Choice::Tab(b), Choice::Tab(a)]);
    rt.key(Key::Enter.into());
    rt.frame(1.5);
    assert_eq!(rt.state.visible_ids(), &[b, a]);
    assert!(!rt.state.session(c).unwrap().contents().contains("3219"));
    assert_eq!(rt.state.sessions.len(), 3);
}

#[test]
fn direct_split_right_down_and_pane_header_popout_close_preserve_siblings() {
    let mut rt = tabs(1);
    let first = rt.state.focused_id().unwrap();

    // 1-step Split Right creates Columns group directly and focuses new pane.
    rt.state.split_right();
    rt.frame(0.5);
    let second = rt.state.focused_id().unwrap();
    assert_ne!(first, second);
    assert_eq!(rt.state.visible_ids(), &[first, second]);
    assert_eq!(rt.state.active_group().unwrap().layout, Layout::Columns);
    assert!(rt.find(&format!("pane-unsplit-{second}")).is_some());
    assert!(rt.find(&format!("pane-close-{second}")).is_some());

    // Splitting down inside a Columns group upgrades to 3-pane Grid.
    rt.state.split_down();
    rt.frame(0.6);
    let third = rt.state.focused_id().unwrap();
    assert_eq!(rt.state.visible_ids(), &[first, second, third]);
    assert_eq!(rt.state.active_group().unwrap().layout, Layout::Grid);

    // Pop out middle pane (`second`) via pane header button without killing its PTY.
    tap(&mut rt, &format!("pane-unsplit-{second}"));
    assert_eq!(rt.state.visible_ids(), &[first, third]);
    assert!(rt.state.session(second).is_some());
    assert_eq!(rt.state.sessions.len(), 3);

    // Close `third` via pane header close button -> leaves `first` intact and dissolves 2-pane group.
    tap(&mut rt, &format!("pane-close-{third}"));
    if rt.state.closing.is_some() {
        rt.state.confirm_removal();
        rt.frame(0.2);
    }
    assert!(rt.state.session(third).is_none());
    assert!(rt.state.active_group().is_none());
    assert_eq!(rt.state.visible_ids(), &[first]);
    assert!(rt.state.session(second).is_some());

    // Direct Split Down from a standalone tab creates a Rows group.
    rt.state.split_down();
    rt.frame(0.8);
    let fourth = rt.state.focused_id().unwrap();
    assert_eq!(rt.state.visible_ids(), &[first, fourth]);
    assert_eq!(rt.state.active_group().unwrap().layout, Layout::Rows);
}
