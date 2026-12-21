//! Deterministic randomized headless UI monkey tests.
//!
//! Drives the full Rune headless runtime (`ui::view`, `on_key`, `poll`, pointer,
//! wheel, IME, paste, drag-selection, divider/tab drag, splits, pages, drawers,
//! search, modals, and viewport resizes) across Linux, Windows, and macOS while
//! enforcing strict `AppState`, drag-lifecycle, IME, and layout invariants.
//!
//! Tune depth via environment variables:
//! - `RETTY_FUZZ_SEED=<u64>`    replay one specific seed
//! - `RETTY_FUZZ_SEEDS=<usize>` number of seeds (default: 4)
//! - `RETTY_FUZZ_STEPS=<usize>` steps per seed (default: 150)

use std::collections::HashSet;

use rune::{Ime, Key, KeyEvent, Mods, PhysicalInput, Runtime, WheelEvent};

use super::*;

pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub(super) fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next() as usize) % upper
        }
    }

    fn bool(&mut self) -> bool {
        (self.next() & 1) == 1
    }

    fn f32_range(&mut self, lo: f32, hi: f32) -> f32 {
        let unit = ((self.next() >> 40) as f32) / ((1u32 << 24) as f32);
        lo + unit * (hi - lo)
    }
}

fn assert_ui_invariants(
    rt: &Runtime<AppState>,
    seed: u64,
    step: usize,
    pointer_held: bool,
    vp: (f32, f32),
) {
    let state = &rt.state;

    // 1. All layout & font metrics remain finite and valid.
    assert!(
        state.window_width.is_finite()
            && state.main_width.is_finite()
            && state.main_height.is_finite()
            && state.cell_width.is_finite()
            && state.cell_width > 0.0,
        "seed={seed} step={step}: invalid layout metrics ({}, {}, {}, {})",
        state.window_width,
        state.main_width,
        state.main_height,
        state.cell_width
    );

    // 2. Session IDs are unique and every session's VT / scrollback bounds hold.
    let mut live_ids = HashSet::with_capacity(state.sessions.len());
    for session in &state.sessions {
        assert!(
            live_ids.insert(session.id),
            "seed={seed} step={step}: duplicate session id {}",
            session.id
        );
        let (rows, cols) = session.size();
        assert!(
            rows >= 1 && cols >= 1,
            "seed={seed} step={step}: invalid terminal grid {rows}x{cols} for session {}",
            session.id
        );
        let scroll = session.scroll_offset();
        let history = session.history_len();
        assert!(
            scroll <= history,
            "seed={seed} step={step}: session {} scroll_offset {scroll} > history_len {history}",
            session.id
        );
        let vt_scroll = session.screen().scrollback();
        let vt_history = session.screen().scrollback_len();
        assert!(
            vt_scroll <= vt_history,
            "seed={seed} step={step}: session {} vt scrollback {vt_scroll} > scrollback_len {vt_history}",
            session.id
        );
    }

    // 3. Every page's tabs, active tab, and split groups reference live unique sessions.
    for (page_id, view) in &state.pages {
        let mut seen_tabs = HashSet::with_capacity(view.tabs.len());
        for &id in &view.tabs {
            assert!(
                live_ids.contains(&id),
                "seed={seed} step={step}: page {page_id} references dead session {id}"
            );
            assert!(
                seen_tabs.insert(id),
                "seed={seed} step={step}: page {page_id} has duplicate tab {id}"
            );
        }
        if let Some(active) = view.active {
            assert!(
                seen_tabs.contains(&active),
                "seed={seed} step={step}: page {page_id} active session {active} not in tabs {:?}",
                view.tabs
            );
        }
        for group in &view.groups {
            for &member in &group.members {
                assert!(
                    seen_tabs.contains(&member),
                    "seed={seed} step={step}: page {page_id} split member {member} not in tabs"
                );
            }
        }
    }

    // 4. Visible slots and focused session are always live.
    for &id in state.visible_ids() {
        assert!(
            live_ids.contains(&id),
            "seed={seed} step={step}: visible_ids contains dead session {id}"
        );
    }
    if let Some(focused) = state.focused_id() {
        assert!(
            live_ids.contains(&focused),
            "seed={seed} step={step}: focused_id {focused} is dead"
        );
    }

    // 5. No drag / pointer-capture state may linger after release or cancel.
    if !pointer_held && let Some(stuck) = state.stuck_drag_state() {
        panic!(
            "seed={seed} step={step}: transient drag state `{stuck}` remained stuck after pointer release/cancel"
        );
    }

    // 6. Every rendered element has finite, non-negative bounding geometry, and
    //    visible terminal tabs / visible split panes never overlap each other.
    let mut tab_rects: Vec<(&str, [f32; 4])> = Vec::new();
    let mut pane_rects: Vec<(&str, [f32; 4])> = Vec::new();
    let elements = rt.elements();
    for el in &elements {
        let [x, y, w, h] = el.visible;
        assert!(
            x.is_finite()
                && y.is_finite()
                && w.is_finite()
                && h.is_finite()
                && w >= 0.0
                && h >= 0.0,
            "seed={seed} step={step}: invalid element rect {:?} (key={:?})",
            el.visible,
            el.key
        );
        if !el.exiting
            && el.opacity > 0.5
            && w >= 2.0
            && h >= 2.0
            && let Some(key) = el.key.as_deref()
        {
            if key.starts_with("terminal-tab-") {
                tab_rects.push((key, el.visible));
            } else if key == app::PRIMARY_PANE
                || key == app::SECONDARY_PANE
                || (key.starts_with("pane-")
                    && key["pane-".len()..].bytes().all(|b| b.is_ascii_digit()))
            {
                pane_rects.push((key, el.visible));
            }
        }
    }
    let check_disjoint = |kind: &str, rects: &[(&str, [f32; 4])]| {
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let (ka, [ax, ay, aw, ah]) = rects[i];
                let (kb, [bx, by, bw, bh]) = rects[j];
                let ox = (ax + aw).min(bx + bw) - ax.max(bx);
                let oy = (ay + ah).min(by + bh) - ay.max(by);
                assert!(
                    ox <= 1.0 || oy <= 1.0,
                    "seed={seed} step={step}: overlapping {kind} `{ka}` {:?} and `{kb}` {:?} (overlap {ox:.1}x{oy:.1})",
                    rects[i].1,
                    rects[j].1
                );
            }
        }
    };
    check_disjoint("tabs", &tab_rects);
    check_disjoint("panes", &pane_rects);

    // 7. At all valid desktop window sizes (>= min_size 520x360), enforce universal
    //    text-overflow, parent-box containment, sibling-overlap, and cross-tree text checks.
    if vp.0 >= 520.0 && vp.1 >= 360.0 {
        let violations = super::layout_audit::layout_violations(&elements, vp);
        assert!(
            violations.is_empty(),
            "seed={seed} step={step} vp={vp:?}: universal layout violations:\n{}",
            violations.join("\n")
        );
    }
}

fn random_point(rng: &mut Rng, vp: (f32, f32), allow_outside: bool) -> (f32, f32) {
    if allow_outside && rng.range(3) == 0 {
        // Explicitly drive drags outside every edge of the viewport.
        match rng.range(4) {
            0 => (rng.f32_range(-80.0, -5.0), rng.f32_range(0.0, vp.1)),
            1 => (
                rng.f32_range(vp.0 + 5.0, vp.0 + 80.0),
                rng.f32_range(0.0, vp.1),
            ),
            2 => (rng.f32_range(0.0, vp.0), rng.f32_range(-80.0, -5.0)),
            _ => (
                rng.f32_range(0.0, vp.0),
                rng.f32_range(vp.1 + 5.0, vp.1 + 80.0),
            ),
        }
    } else {
        (
            rng.f32_range(4.0, (vp.0 - 4.0).max(8.0)),
            rng.f32_range(4.0, (vp.1 - 4.0).max(8.0)),
        )
    }
}

fn run_monkey_seed(seed: u64, steps: usize) {
    let mut rng = Rng::new(seed);
    let mut vp = (1280.0f32, 800.0f32);
    let mut rt = runtime(state_with_terminal());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let mut pointer_held = false;
    let mut active_mods = Mods::NONE;
    let mut in_preedit = false;

    for step in 0..steps {
        match rng.range(100) {
            // Keyboard text, CJK, and navigation keys
            0..=17 => {
                let key = match rng.range(16) {
                    0 => Key::Text("a".into()),
                    1 => Key::Text(" ".into()),
                    2 => Key::Text("中".into()),
                    3 => Key::Text("测试".into()),
                    4 => Key::Text("0".into()),
                    5 => Key::Enter,
                    6 => Key::Backspace,
                    7 => Key::Tab,
                    8 => Key::Escape,
                    9 => Key::Up,
                    10 => Key::Down,
                    11 => Key::Left,
                    12 => Key::Right,
                    13 => Key::Home,
                    14 => Key::PageUp,
                    _ => Key::PageDown,
                };
                rt.key(KeyEvent::from(key));
            }
            // Application shortcuts & modifier transitions
            18..=29 => {
                let mods_choices = [
                    Mods::NONE,
                    Mods::SHIFT,
                    Mods::CTRL,
                    Mods::ALT,
                    Mods::SHIFT | Mods::CTRL,
                ];
                let next_mods = mods_choices[rng.range(mods_choices.len())];
                if next_mods != active_mods {
                    active_mods = next_mods;
                    rt.physical_input(PhysicalInput::Modifiers(active_mods));
                }
                let cmd = match rng.range(9) {
                    0 => Key::Command('f'),
                    1 => Key::Command('='),
                    2 => Key::Command('-'),
                    3 => Key::Command('0'),
                    4 => Key::Command('b'),
                    5 => Key::Command('k'),
                    6 => Key::Command(','),
                    7 => Key::Command('a'),
                    _ => Key::Escape,
                };
                rt.key(KeyEvent::from(cmd));
            }
            // IME composition sequences including mid-preedit tab/focus changes and
            // long / multi-line voice dictation
            30..=39 => match rng.range(6) {
                0 => {
                    rt.ime(Ime::Enabled);
                    rt.ime(Ime::Preedit("zhong".into(), Some((0, 5)), Vec::new()));
                    in_preedit = true;
                }
                1 => {
                    rt.ime(Ime::Preedit("中文输入".into(), Some((12, 12)), Vec::new()));
                    in_preedit = true;
                }
                2 => {
                    rt.ime(Ime::Preedit(
                        "第一段语音听写内容比较长，用来验证自动换行浮层。\n第二段语音听写内容测试。"
                            .into(),
                        None,
                        Vec::new(),
                    ));
                    in_preedit = true;
                }
                3 => {
                    rt.ime(Ime::Commit("中文测试".into()));
                    rt.frame(1.0 / 60.0);
                    in_preedit = false;
                    assert!(
                        rt.state.preedit.is_empty(),
                        "seed={seed} step={step}: preedit lingered after Ime::Commit: {:?}",
                        rt.state.preedit
                    );
                }
                4 => {
                    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
                    rt.frame(1.0 / 60.0);
                    in_preedit = false;
                    assert!(
                        rt.state.preedit.is_empty(),
                        "seed={seed} step={step}: preedit lingered after empty Preedit: {:?}",
                        rt.state.preedit
                    );
                }
                _ => {
                    rt.ime(Ime::Disabled);
                    rt.frame(1.0 / 60.0);
                    in_preedit = false;
                    assert!(
                        rt.state.preedit.is_empty(),
                        "seed={seed} step={step}: preedit lingered after Ime::Disabled: {:?}",
                        rt.state.preedit
                    );
                }
            },
            // Clipboard paste (short, CJK, and multi-line modal confirmation)
            40..=45 => {
                let payload = match rng.range(4) {
                    0 => "hello",
                    1 => "中文粘贴👩\u{200d}💻",
                    2 => "line1\nline2\nline3",
                    _ => "",
                };
                rt.paste(payload);
            }
            // Complete drag gesture (selection / divider / tab drag) with out-of-bounds + release or cancel
            46..=61 => {
                if pointer_held {
                    rt.cancel_pointer();
                    rt.frame(1.0 / 60.0);
                }
                // Pick a real start point: divider, tab, pane, or random point.
                let start = match rng.range(4) {
                    0 => rt
                        .find("divider")
                        .or_else(|| rt.find(app::PRIMARY_PANE))
                        .unwrap_or_else(|| random_point(&mut rng, vp, false)),
                    1 => {
                        let tab_key = rt
                            .state
                            .active_view()
                            .tabs
                            .first()
                            .map(|id| format!("terminal-tab-{id}"));
                        tab_key
                            .as_deref()
                            .and_then(|k| rt.find(k))
                            .unwrap_or_else(|| random_point(&mut rng, vp, false))
                    }
                    2 => rt
                        .find(app::PRIMARY_PANE)
                        .unwrap_or_else(|| random_point(&mut rng, vp, false)),
                    _ => random_point(&mut rng, vp, false),
                };
                rt.pointer_move(start.0, start.1);
                rt.pointer_down(start.0, start.1);
                rt.frame(1.0 / 60.0);

                let hops = 1 + rng.range(4);
                let mut last = start;
                for _ in 0..hops {
                    last = random_point(&mut rng, vp, true);
                    rt.pointer_move(last.0, last.1);
                    rt.frame(1.0 / 60.0);
                }
                if rng.bool() {
                    rt.pointer_up(last.0, last.1);
                } else {
                    rt.cancel_pointer();
                }
                if rng.range(3) == 0 {
                    rt.pointer_leave();
                }
                pointer_held = false;
            }
            // Interleaved pointer down / move / up / leave across steps
            62..=69 => {
                if !pointer_held {
                    // Click a safe visible interactive element or random point.
                    let candidates: Vec<(f32, f32)> = rt
                        .elements()
                        .into_iter()
                        .filter(|el| {
                            !el.exiting
                                && el.opacity > 0.05
                                && el.visible[2] >= 4.0
                                && el.visible[3] >= 4.0
                                && el.key.as_deref().is_some_and(|k| {
                                    k.starts_with("terminal-tab-")
                                        || k.starts_with("pane-")
                                        || k.starts_with("page-")
                                        || k == "divider"
                                        || k == "sidebar"
                                        || k == "empty-new-terminal"
                                        || k == "split-picker"
                                        || k == "apply-split"
                                })
                        })
                        .map(|el| {
                            (
                                el.visible[0] + el.visible[2] * 0.5,
                                el.visible[1] + el.visible[3] * 0.5,
                            )
                        })
                        .collect();
                    let pt = if !candidates.is_empty() && rng.bool() {
                        candidates[rng.range(candidates.len())]
                    } else {
                        random_point(&mut rng, vp, false)
                    };
                    rt.pointer_move(pt.0, pt.1);
                    rt.pointer_down(pt.0, pt.1);
                    pointer_held = true;
                } else {
                    let pt = random_point(&mut rng, vp, true);
                    rt.pointer_move(pt.0, pt.1);
                    if rng.bool() {
                        if rng.bool() {
                            rt.pointer_up(pt.0, pt.1);
                        } else {
                            rt.cancel_pointer();
                        }
                        pointer_held = false;
                    }
                }
            }
            // High-frequency wheel scroll bursts and sign reversals
            70..=78 => {
                let pt = rt
                    .find(app::PRIMARY_PANE)
                    .unwrap_or_else(|| random_point(&mut rng, vp, false));
                let burst = 1 + rng.range(5);
                for _ in 0..burst {
                    let dy = match rng.range(5) {
                        0 => 120.0,
                        1 => -120.0,
                        2 => 18.5,
                        3 => -18.5,
                        _ => rng.f32_range(-600.0, 600.0),
                    };
                    let dx = if rng.range(4) == 0 {
                        rng.f32_range(-80.0, 80.0)
                    } else {
                        0.0
                    };
                    rt.wheel_event(WheelEvent::new(dx, dy).at(pt.0, pt.1));
                }
            }
            // Workspace, tab, split, page, drawer, and modal transitions
            79..=92 => match rng.range(12) {
                0 => {
                    if rt.state.sessions.len() < 5 {
                        rt.state.add_terminal();
                    }
                }
                1 => {
                    if rt.state.sessions.len() < 5 {
                        rt.state.open_right();
                    }
                }
                2 => {
                    let tabs = rt.state.active_view().tabs;
                    if !tabs.is_empty() {
                        let target = tabs[rng.range(tabs.len())];
                        rt.state.activate_terminal(target);
                    }
                }
                3 => {
                    if rt.state.sessions.len() > 1 {
                        let id = rt.state.sessions[rng.range(rt.state.sessions.len())].id;
                        rt.state.close_terminal(id);
                    }
                }
                4 => {
                    rt.state.sidebar_open = !rt.state.sidebar_open;
                }
                5 => {
                    rt.state.toggle_tools();
                }
                6 => {
                    rt.state.open_settings();
                }
                7 => {
                    rt.state.open_switcher();
                }
                8 => {
                    rt.state.open_split();
                    if rng.bool() {
                        rt.state.apply_split();
                    }
                }
                9 => {
                    rt.state.dismiss_panel();
                }
                10 => {
                    if rt.state.config.pages.len() < 3 && rt.state.sessions.len() < 5 {
                        rt.state.new_page("local");
                    } else if rt.state.config.pages.len() > 1 {
                        let idx = rng.range(rt.state.config.pages.len());
                        let page_id = rt.state.config.pages[idx].id.clone();
                        if rng.bool() {
                            rt.state.select_page(&page_id);
                        } else if !rt.state.config.pages[idx].is_root() {
                            rt.state.remove_page(&page_id);
                        }
                    }
                }
                _ => {
                    rt.state.close_search();
                    rt.state.close_panel();
                }
            },
            // Dynamic viewport resizes and HiDPI scale changes
            _ => {
                const VIEWPORTS: &[(f32, f32, f32)] = &[
                    (360.0, 260.0, 1.0),
                    (520.0, 380.0, 1.0),
                    (780.0, 560.0, 1.25),
                    (1024.0, 680.0, 1.5),
                    (1280.0, 800.0, 1.0),
                    (1440.0, 900.0, 2.0),
                ];
                let (w, h, scale) = VIEWPORTS[rng.range(VIEWPORTS.len())];
                vp = (w, h);
                rt.set_viewport(vp, scale);
            }
        }

        let dt = if rng.range(6) == 0 { 0.25 } else { 1.0 / 60.0 };
        rt.frame(dt);
        assert_ui_invariants(&rt, seed, step, pointer_held, vp);
    }

    // Teardown checks: releasing pointer, modifiers, and IME must leave a completely clean state.
    if pointer_held {
        rt.cancel_pointer();
    }
    if active_mods != Mods::NONE {
        rt.physical_input(PhysicalInput::Modifiers(Mods::NONE));
    }
    if in_preedit {
        rt.ime(Ime::Disabled);
    }
    rt.frame(1.0 / 60.0);
    assert_ui_invariants(&rt, seed, steps, false, vp);
    assert!(
        rt.state.preedit.is_empty(),
        "seed={seed}: preedit not cleared on teardown"
    );
}

#[test]
fn headless_ui_randomized_monkey_invariants() {
    let steps: usize = std::env::var("RETTY_FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);

    if let Ok(single) = std::env::var("RETTY_FUZZ_SEED")
        && let Ok(seed) = single.parse::<u64>()
    {
        run_monkey_seed(seed, steps);
        return;
    }

    let seeds: usize = std::env::var("RETTY_FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);

    for i in 0..seeds {
        let seed =
            0x0101_face_0000_0001u64.wrapping_add((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        run_monkey_seed(seed, steps);
    }
}

#[test]
fn drag_lifecycle_release_and_cancel_outside_viewport_never_sticks() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(1.0 / 60.0);
    rt.state.open_right();
    rt.state.add_terminal();
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    // 1. Tab drag outside viewport: release and cancel must both clear `tab_drag`.
    let tab_id = rt.state.active_view().tabs[0];
    let tab_key = format!("terminal-tab-{tab_id}");
    if let Some((x, y)) = rt.find(&tab_key) {
        for cancel in [false, true] {
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_move(-40.0, -40.0);
            rt.frame(1.0 / 60.0);
            if cancel {
                rt.cancel_pointer();
            } else {
                rt.pointer_up(-40.0, -40.0);
            }
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.stuck_drag_state(), None);
        }
    }

    // Return to split view and exercise divider drag + pane selection drag outside bounds.
    rt.state.activate_terminal(tab_id);
    rt.frame(1.0 / 60.0);
    if let Some((dx, dy)) = rt.find("divider") {
        for cancel in [false, true] {
            rt.pointer_move(dx, dy);
            rt.pointer_down(dx, dy);
            rt.pointer_move(1400.0, dy);
            rt.frame(1.0 / 60.0);
            if cancel {
                rt.cancel_pointer();
            } else {
                rt.pointer_up(1400.0, dy);
            }
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.stuck_drag_state(), None);
        }
    }

    if let Some((px, py)) = rt.find(app::PRIMARY_PANE) {
        for (outside_y, cancel) in [(-60.0, false), (920.0, true)] {
            rt.pointer_move(px, py);
            rt.pointer_down(px, py);
            rt.pointer_move(px, outside_y);
            rt.frame(0.1);
            if cancel {
                rt.cancel_pointer();
            } else {
                rt.pointer_up(px, outside_y);
            }
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.stuck_drag_state(), None);
        }
    }
}

/// Deterministic idle-wakeup & zero-spin performance floor (`graph-harness` §03 Oracle #4):
/// once startup springs settle with no PTY output or user events, quiet frames must not
/// report spurious state changes every tick (preventing 0ms CPU spin loops).
#[test]
fn idle_runtime_does_not_spin_dirty_across_quiet_frames() {
    let mut rt = runtime(state_with_terminal());
    // Let initial layout, shell prompt, and spring animations settle.
    for _ in 0..30 {
        rt.frame(0.1);
    }
    let mut dirty_polls = 0usize;
    let mut clock = 10.0f64;
    for _ in 0..40 {
        clock += 1.0 / 60.0;
        let mut tx = rune::Tx::default();
        if rt.state.poll(clock, &mut tx) {
            dirty_polls += 1;
        }
        rt.frame(1.0 / 60.0);
    }
    // Cursor blink toggles at 500ms (~1-2 times in 40 frames at 60Hz); anything near 40
    // indicates a broken 0ms spin loop.
    assert!(
        dirty_polls <= 6,
        "[UI-PERF FLOOR FAIL] src/tests/monkey.rs\n\
         - 40 帧静默期触发了 {dirty_polls} 次 state.poll() 脏更新 (上限 <= 6)\n\
         - 修复指引: 检查 poll() 是否每帧无条件返回 true 或挂了 0ms 周期唤醒导致空转。"
    );
}

/// Verifies `ddmin` (`retty_core::harness::shrink_minimal`) works directly over recorded
/// high-level workspace UI operations (shrinking long random workspace sequences on failure).
#[test]
fn headless_ui_workspace_ops_shrink_with_ddmin_to_strict_1_minimal() {
    use retty_core::harness::{Rng, shrink_minimal};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum UiOp {
        AddTab,
        OpenSearch,
        CloseSearch,
        ToggleTools,
        OpenSettings,
        ClosePanel,
        Escape,
    }

    let mut rng = Rng::new(0x0101_0042);
    let mut ops = Vec::with_capacity(80);
    for _ in 0..80 {
        ops.push(match rng.gen_range(7) {
            0 => UiOp::AddTab,
            1 => UiOp::OpenSearch,
            2 => UiOp::CloseSearch,
            3 => UiOp::ToggleTools,
            4 => UiOp::OpenSettings,
            5 => UiOp::ClosePanel,
            _ => UiOp::Escape,
        });
    }
    // Inject a synthetic failure predicate: "Search AND Settings open simultaneously"
    // so ddmin proves it shrinks an 80-step UI op trace down to strictly 2 steps.
    let triggers_stacked = |seq: &[UiOp]| -> bool {
        let mut rt = runtime(state_with_terminal());
        rt.frame(0.0);
        for &op in seq {
            match op {
                UiOp::AddTab => {
                    if rt.state.sessions.len() < 4 {
                        rt.state.add_terminal();
                    }
                }
                UiOp::OpenSearch => rt.update(|s, tx| s.open_search(tx)),
                UiOp::CloseSearch => rt.state.close_search(),
                UiOp::ToggleTools => rt.state.toggle_tools(),
                UiOp::OpenSettings => rt.state.open_settings(),
                UiOp::ClosePanel => rt.state.close_panel(),
                UiOp::Escape => rt.key(KeyEvent::from(Key::Escape)),
            }
            if rt.state.search.is_some() && matches!(rt.state.panel, app::Panel::Settings(_)) {
                return true;
            }
        }
        false
    };
    assert!(
        triggers_stacked(&ops),
        "seed must trigger stacked search+settings"
    );
    let minimal = shrink_minimal(&ops, 300, triggers_stacked);
    assert_eq!(
        minimal.len(),
        2,
        "ddmin must shrink 80 UI ops down to 2 minimal steps, got {minimal:?}"
    );
    for drop_idx in 0..minimal.len() {
        let mut shorter = minimal.clone();
        shorter.remove(drop_idx);
        assert!(!triggers_stacked(&shorter));
    }
}
