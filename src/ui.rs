//! Desktop workspace. Dialogs and drawers are independent layers, so opening one never
//! changes terminal geometry or interrupts a program.

mod commands;
mod confirm;
mod forms;
mod freeze;
mod graph_canvas;
mod icons;
#[cfg(unix)]
mod inbox;
mod net_badge;
mod notifications;
mod panes;
mod scratchpad;
mod sidebar;
mod split;
mod switcher;
mod tabs;
mod theme;
mod tools;
mod tools_network;

use forms::panel;
use icons::*;
use panes::search_bar;
use sidebar::sidebar;
use tabs::{link_preview, tab_bar};
use theme::Ui;
use tools::drawer_view;

use rune::tok::type_;
use rune::{
    Cx, Drag, El, ImePurpose, KeyEvent, Phase, TextEdit, TextStyle, Tx, WheelEvent, col, el, row,
    text, text_input,
};
use rune::{Spring, SpringPair, Transition};

use crate::app::{AppState, PRIMARY_PANE, Panel, TabDrag};
use crate::interact::SEARCH_FIELD;
use crate::manage::RENAME_FIELD;
use crate::render::Overlay;

fn present(state: &AppState, node: El, x: f32, y: f32) -> El {
    if state.reduce_motion() || state.system_reduced_motion.get() {
        node
    } else {
        node.transition(
            Transition::offset(x, y)
                .combined(Transition::opacity())
                .springs(SpringPair::new(
                    Spring::snappy(0.27, 0.01),
                    Spring::smooth(0.19, 0.0),
                )),
        )
    }
}

const BREATHE_STOPS: &[(f32, f32)] = &[(0.0, 1.0), (0.5, 0.36), (1.0, 1.0)];

const BREATHE_CYCLE: rune::Cycle = rune::Cycle {
    period: 1.5,
    phase: 0.0,
    stops: BREATHE_STOPS,
    still: 1.0,
    fps: 30.0,
};

const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.28), (0.28, 1.0), (0.62, 0.28), (1.0, 0.28)];

const SPINNER_DOTS: &[rune::DotCycleDot] = &[
    rune::DotCycleDot {
        x: 1.5,
        y: 6.25,
        size: 3.5,
        radius: 1.75,
        still: 0.9,
        cycle: Some(rune::Cycle {
            period: 0.96,
            phase: 0.0,
            stops: SPINNER_STOPS,
            still: 0.9,
            fps: 30.0,
        }),
    },
    rune::DotCycleDot {
        x: 6.25,
        y: 6.25,
        size: 3.5,
        radius: 1.75,
        still: 0.65,
        cycle: Some(rune::Cycle {
            period: 0.96,
            phase: 0.18,
            stops: SPINNER_STOPS,
            still: 0.65,
            fps: 30.0,
        }),
    },
    rune::DotCycleDot {
        x: 11.0,
        y: 6.25,
        size: 3.5,
        radius: 1.75,
        still: 0.4,
        cycle: Some(rune::Cycle {
            period: 0.96,
            phase: 0.36,
            stops: SPINNER_STOPS,
            still: 0.4,
            fps: 30.0,
        }),
    },
];

fn spinner(_ui: &Ui, size: f32, color: rune::Color) -> El {
    el().size(size, size).dot_cycle(rune::DotCycle {
        view: 16.0,
        color,
        fps: 30.0,
        dots: SPINNER_DOTS,
        essential: true,
    })
}

fn caret_style(ui: &Ui) -> rune::CaretStyle {
    let base = rune::CaretStyle::new().width(2.0).radius(1.0);
    if ui.reduce_motion {
        base
    } else {
        base.pulse(std::time::Duration::from_millis(1100))
    }
}
fn button(ui: &Ui, node: El) -> El {
    let node = node
        .preserve_focus_on_press(true)
        .cursor(rune::Cursor::Pointer)
        .hover(ui.foreground.alpha(0.075))
        .press(ui.foreground.alpha(0.10));
    if ui.reduce_motion {
        node
    } else {
        node.press_scale(0.96)
            .press_motion(Spring::smooth(0.12, 0.0), Spring::snappy(0.22, 0.05))
    }
}

pub const SIDEBAR_WIDTH: f32 = 226.0;
const DRAWER_WIDTH: f32 = 408.;
const TITLEBAR_HEIGHT: f32 = 52.0;
pub fn sidebar_width(width: f32) -> f32 {
    if width < 940. {
        195.
    } else if width < 1100. {
        207.
    } else {
        SIDEBAR_WIDTH
    }
}
const LIGHT_PADDING: f32 = (TITLEBAR_HEIGHT - rune::Chrome::TRAFFIC_LIGHT) / 2.0;
/// AppKit keeps its native buttons. The tab row and sidebar share their centre line.
pub const CHROME: rune::Chrome = rune::Chrome {
    traffic_lights: Some((LIGHT_PADDING, LIGHT_PADDING)),
    drag_regions: true,
    ..rune::Chrome::DEFAULT
};
/// Pointer travel that turns a tab press into a drag onto the panes.
const TAB_DROP_DISTANCE: f32 = 36.0;

fn c(value: u32) -> rune::Color {
    rune::Color::srgb(value)
}

/// Cells in the hidden text that measures the monospace advance.
const PROBE_CELLS: usize = 20;

fn terminal_font(state: &AppState) -> TextStyle {
    grid_font(state.font_size())
}

fn grid_font(size: f32) -> TextStyle {
    TextStyle::new(size, 400.0)
        .mono()
        .features("'kern' 0, 'calt' 0, 'liga' 0, 'clig' 0")
        .lh(AppState::line_height_for(size))
}

fn label_font(size: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh((size * 1.45).round())
}
fn field_font() -> TextStyle {
    label_font(13., 500.)
}

fn glyph_button(
    ui: &Ui,
    key: impl Into<String>,
    label: impl Into<String>,
    image: &'static rune::Icon,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    button(ui, row())
        .key(key.into())
        .role("button")
        .label(label.clone())
        .help(label)
        .size(30., 30.)
        .center()
        .radius(7.)
        .on_press(action)
        .child(symbol(image, 17., ui.body))
}

fn text_button(
    ui: &Ui,
    key: impl Into<String>,
    label: impl Into<String>,
    primary: bool,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    button(ui, row())
        .key(key.into())
        .role("button")
        .label(label.clone())
        .h(34.0)
        .px(14.0)
        .center()
        .radius(8.0)
        .fill(if primary { ui.accent } else { ui.raised })
        .on_press(action)
        .child(text(label).font(label_font(13., 650.)).color(if primary {
            ui.accent_text
        } else {
            ui.foreground
        }))
}

fn latency_duration(duration: std::time::Duration) -> String {
    if duration.as_millis() == 0 {
        "<1 ms".into()
    } else {
        format!("{} ms", duration.as_millis())
    }
}

fn latency(
    ui: &Ui,
    state: &AppState,
    target: Option<crate::latency::Endpoint>,
    key: impl Into<String>,
) -> Option<El> {
    use crate::latency::{Endpoint, Reading, Service};
    let target = target?;
    let service = state.probes.service(&target);
    let mut help = match target {
        Endpoint::Ssh(..) => tr!(ui, "latency.tcp").to_owned(),
        #[cfg(unix)]
        Endpoint::Tunnel(_) => tr!(ui, "latency.tunnel").to_owned(),
        Endpoint::Relay { .. } => tr!(ui, "latency.relay").to_owned(),
    };
    if matches!(target, Endpoint::Ssh(..)) {
        help.push_str(&format!("\n{}", tr!(ui, "latency.auth")));
    }
    let (label, color) = match state.probes.get(&target)? {
        Reading::Timed(d) => {
            let value = latency_duration(d);
            let prefix = match (&target, service) {
                (Endpoint::Ssh(..), Service::Ssh) => "SSH ",
                (Endpoint::Ssh(..), _) => "TCP ",
                #[cfg(unix)]
                (Endpoint::Tunnel(_), _) => "",
                (Endpoint::Relay { .. }, _) => "",
            };
            (
                format!("{prefix}{value}"),
                if service == Service::Other || d.as_millis() >= 250 {
                    ui.warning
                } else {
                    ui.muted
                },
            )
        }
        Reading::Pending => ("…".into(), ui.faint),
        Reading::Unknown => (tr!(ui, "latency.unknown").to_owned(), ui.faint),
        Reading::TimedOut => (tr!(ui, "latency.timeout").to_owned(), ui.danger),
        Reading::Unreachable => (tr!(ui, "latency.unreachable").to_owned(), ui.danger),
    };
    Some(
        text(label)
            .key(key.into())
            .help(help)
            .font(label_font(11.5, 550.))
            .color(color),
    )
}

fn dot(color: rune::Color) -> El {
    el().size(6.0, 6.0).radius(3.0).fill(color)
}

#[derive(Clone, Copy)]
struct PanelLayout {
    chrome: rune::ChromeInsets,
    width: f32,
    height: f32,
    short: bool,
}

fn floating(ui: &Ui, node: El, radius: f32) -> El {
    let base = node
        .fill(if ui.reduce_motion {
            ui.panel_bg
        } else {
            ui.panel_bg.alpha(if ui.dark { 0.91 } else { 0.94 })
        })
        .radius(radius)
        .clip_rounded(radius)
        .border(1., ui.foreground.alpha(if ui.dark { 0.13 } else { 0.11 }))
        .box_shadow(rune::Shadow {
            y: 16.,
            blur: 55.,
            color: c(0x050615).alpha(if ui.dark { 0.38 } else { 0.16 }),
            ..Default::default()
        });
    if ui.reduce_motion {
        base
    } else {
        base.backdrop_blur(rune::BackdropBlur::new(14.0).saturate(1.3))
    }
}

fn layer(ui: &Ui, state: &AppState, body: El, width: f32, height: f32, drawer: bool) -> El {
    let panel = ui.panel;
    let margin = if drawer { 9. } else { 18. };
    let w = width.min(panel.width - 2. * margin);
    let x = if drawer {
        panel.width - margin - w
    } else {
        (panel.width - w) / 2.
    };
    let controls =
        x < panel.chrome.leading + 5. || x + w > panel.width - panel.chrome.trailing - 5.;
    let top = if controls && panel.chrome.leading + panel.chrome.trailing > 0. {
        42.
    } else {
        margin
    };
    let h = height.min(panel.height - margin - top);
    let y = if drawer {
        top
    } else {
        ((panel.height - h) * 0.5).max(top)
    };
    let card = floating(
        ui,
        col()
            .key(if drawer { "drawer" } else { "dialog" })
            .absolute(x, y)
            .size(w, h)
            .modal(true, |s: &mut AppState| s.back())
            .child(body),
        if drawer { 13. } else { 17. },
    );
    let scrim = el()
        .key("scrim")
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .fill(c(0x050615).alpha(if drawer {
            0.27
        } else if ui.dark {
            0.44
        } else {
            0.23
        }));
    col()
        .key("overlay")
        .absolute(0., panel.chrome.top)
        .size(panel.width, panel.height)
        .child(present(state, scrim, 0., 0.))
        .child(if drawer {
            present(state, card, 24., 0.)
        } else {
            present(state, card, 0., 9.)
        })
}

fn dialog(ui: &Ui, state: &AppState, body: El, width: f32, height: f32) -> El {
    layer(ui, state, body, width, height, false)
}

/// Full-window opaque overlay matching the entire application window surface.
/// Used by Page Overview so active machines, work status, and network topology
/// cover the underlying workspace completely without peeking chrome.
fn full_overlay(ui: &Ui, state: &AppState, body: El) -> El {
    let panel = ui.panel;
    let surface = col()
        .key("dialog")
        .absolute(0., 0.)
        .size(panel.width, panel.height)
        .fill(ui.panel_bg)
        .modal(true, |s: &mut AppState| s.back())
        .child(body);
    col()
        .key("overlay")
        .absolute(0., panel.chrome.top)
        .size(panel.width, panel.height)
        .child(present(state, surface, 0., 8.))
}
fn ui_kit(ui: &Ui) -> rune_kit_core::Kit {
    let mut kit = rune_kit_core::Kit::neutral(ui.dark);
    kit.c.bg_accent = ui.accent;
    kit.c.border_focus = ui.accent;
    kit.c.bg_base = ui.panel_bg;
    kit.c.bg_deep = ui.field_bg;
    kit.c.bg_button_neutral = ui.raised;
    kit.c.layer_01 = ui.panel_bg;
    kit.c.layer_02 = ui.field_bg;
    kit.c.layer_03 = ui.raised;
    kit.c.text_base = ui.foreground;
    kit.c.text_muted = ui.muted;
    kit.c.border_base = ui.foreground.alpha(0.11);
    kit.c.border_strong = ui.foreground.alpha(0.18);
    kit
}

fn drawer(ui: &Ui, state: &AppState, body: El) -> El {
    layer(ui, state, body, DRAWER_WIDTH, ui.panel.height, true)
}

// Transient messages never participate in layout, hit testing or focus.
fn resize_hint(ui: &Ui, state: &AppState) -> Option<El> {
    let (id, _) = state.resize_hint?;
    if state.notice.is_some() || state.focused_id() != Some(id) || !state.terminal_active() {
        return None;
    }
    let (rows, cols) = state.session(id)?.size();
    Some(
        row()
            .key("terminal-resize-hint")
            .inert()
            .absolute(
                (ui.panel.width - 116.).max(0.),
                (ui.panel.height + ui.panel.chrome.top - 54.).max(0.),
            )
            .size(98., 26.)
            .center()
            .radius(7.)
            .fill(ui.raised)
            .border(1., ui.border)
            .child(
                text(format!("{cols} × {rows}"))
                    .font(label_font(11.5, 550.).mono())
                    .color(ui.muted),
            ),
    )
}

fn notice(ui: &Ui, state: &AppState, modal: bool) -> Option<El> {
    let dragging = state
        .tab_drag
        .as_ref()
        .is_some_and(|d| !d.reordered && d.dy > TAB_DROP_DISTANCE);
    let (value, icon, ink) = if dragging {
        (tr!(ui, "split.drop"), &SPLIT, ui.accent)
    } else {
        let toast = state.notice.as_ref()?;
        if toast.warning {
            (toast.message.as_str(), &ALERT, ui.warning)
        } else {
            (toast.message.as_str(), &CHECK, ui.accent)
        }
    };
    let label = value.lines().next().unwrap_or_default();
    let width = label
        .chars()
        .take(64)
        .map(|c| if c.is_ascii() { 7. } else { 12.5 })
        .sum::<f32>();
    let w = (width + 40.)
        .clamp(88., 348.)
        .min((ui.panel.width - 32.).max(1.));
    let bottom = ui.panel.height + ui.panel.chrome.top - if modal { 104. } else { 74. };
    let body = row()
        .key("notice")
        .role("status")
        .label(value.to_owned())
        .inert()
        .absolute(ui.panel.width - w - 18., bottom)
        .size(w, 30.)
        .px(10.)
        .center_y()
        .gap(6.)
        .radius(9.)
        .fill(ui.raised)
        .border(1., ui.foreground.alpha(0.1))
        .box_shadow(rune::Shadow {
            y: 3.,
            blur: 12.,
            color: c(0x050615).alpha(0.18),
            ..Default::default()
        })
        .child(symbol(icon, 14., ink))
        .child(
            text(label.to_owned())
                .font(label_font(12., 550.))
                .color(ui.foreground)
                .min_w(0.)
                .grow(1.)
                .truncate_fade(),
        );
    Some(present(state, body, 0., 4.))
}

pub fn view(state: &AppState, cx: &mut Cx<AppState>) -> El {
    let (width, height) = cx.window_size();
    let mut chrome = cx.chrome_insets();
    if chrome.leading == 0. && chrome.trailing == 0. {
        chrome.leading = cx.titlebar_inset()
    }
    let panel_layout = PanelLayout {
        chrome,
        width,
        height: height - chrome.top,
        short: height - chrome.top < 520.,
    };
    let mut theme = Ui::new(state, cx.system_dark(), panel_layout);
    let system_reduced_motion = cx.system_reduced_motion();
    state.system_reduced_motion.set(system_reduced_motion);
    theme.reduce_motion |= system_reduced_motion;
    cx.reduced_motion(theme.reduce_motion);
    let ui = &theme;
    let sidebar_visible = state.sidebar_open;
    let bar_width = width
        - if sidebar_visible {
            sidebar_width(width)
        } else {
            0.
        };
    if sidebar_visible {
        chrome.leading = 0.
    }
    let mut overlays = Vec::new();
    let overlay = if let Some(prompt) = freeze::modal(ui, state) {
        Some(prompt)
    } else if let Some(prompt) = confirm::view(ui, state) {
        Some(prompt)
    } else if state.tools_open && matches!(state.panel, Panel::None) {
        Some(drawer(ui, state, drawer_view(ui, state, &mut overlays)))
    } else {
        panel(ui, state, &mut overlays)
    };
    let toast_over_panel = overlay.is_some();
    let tab_scratchpad = scratchpad::view(ui, state, bar_width, &mut overlays);
    let dock_visible = state.scratchpad_dock_visible();
    let panes = panes::workspace(ui, state);
    let panes = if tab_scratchpad.is_some() {
        panes.inert()
    } else {
        panes
    };
    let main = if dock_visible && let Some(focused_id) = state.focused_id() {
        let ratio = state.scratchpad.dock.ratio(focused_id);
        let dock_width = (bar_width * ratio).max(280.);
        let docked_pad = scratchpad::docked_view(ui, state, dock_width, &mut overlays);
        let left_terminal = col()
            .key("main")
            .flex_basis(0.)
            .grow(1.0 - ratio)
            .min_w(260.)
            .min_h(0.)
            .h_full()
            .motion(Spring::NONE)
            .fill(c(ui.terminal.background))
            .child(panes)
            .children(link_preview(ui, state))
            .children(search_bar(ui, state));
        let divider = el()
            .key("scratchpad-dock-divider")
            .w(9.)
            .mx(-4.)
            .h_full()
            .motion(Spring::NONE)
            .center()
            .hover(ui.accent.alpha(0.16))
            .press(ui.accent.alpha(0.22))
            .cursor(rune::Cursor::ResizeColumn)
            .preserve_focus_on_press(true)
            .help(tr!(ui, "scratchpad.dockResize"))
            .on_drag(move |s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
                s.scratchpad.dock.resize_divider(focused_id, drag);
            })
            .child(el().w(1.).h_full().fill(ui.border));
        let right_dock = col()
            .flex_basis(0.)
            .grow(ratio)
            .min_w(280.)
            .min_h(0.)
            .h_full()
            .motion(Spring::NONE)
            .children(docked_pad);
        row()
            .key("workspace-dock-split")
            .grow(1.)
            .min_h(0.)
            .min_w(0.)
            .w_full()
            .motion(Spring::NONE)
            .on_layout(|s: &mut AppState, r| s.scratchpad.dock.container_width = r[2])
            .child(left_terminal)
            .child(divider)
            .child(right_dock)
    } else {
        col()
            .key("main")
            .grow(1.)
            .min_h(0.)
            .min_w(0.)
            .w_full()
            .motion(Spring::NONE)
            .fill(c(ui.terminal.background))
            .child(panes)
            .children(link_preview(ui, state))
            .children(search_bar(ui, state))
            .children(tab_scratchpad)
    };
    let workspace = col()
        .key("workspace")
        .min_w(0.)
        .grow(1.)
        .h_full()
        .motion(Spring::NONE)
        .child(tab_bar(ui, state, sidebar_visible, chrome, bar_width))
        .children(freeze::banner(ui, state))
        .child(main);
    let mut layout = row()
        .key("layout")
        .w_full()
        .min_h(0.)
        .flex_basis(0.)
        .grow(1.);
    if sidebar_visible {
        layout = layout.child(sidebar(ui, state));
    }
    let app_root = col()
        .key("app")
        .on_paste_content(|s: &mut AppState, content, _| {
            if (s.scratchpad_open() || s.scratchpad_dock_captures_input())
                && let Some(id) = s.focused_id()
            {
                let _ = s.paste_into_scratchpad(id, content);
            } else if s.terminal_active()
                && let Some(id) = s.focused_id()
            {
                s.paste_clipboard(id, content)
            }
        })
        .w_full()
        .h_full()
        .pt(chrome.top)
        .fill(ui.bg)
        .on_layout(|s: &mut AppState, r| s.window_layout(r[2], r[3]))
        .motion(if ui.reduce_motion {
            Spring::NONE
        } else {
            Spring::snappy(0.26, 0.)
        })
        .child(layout.child(workspace))
        .children(overlay)
        .children(overlays)
        .children(resize_hint(ui, state))
        .children(notice(ui, state, toast_over_panel));
    if ui.reduce_motion {
        app_root
    } else {
        app_root.hover_motion_within(
            rune::Curve::tween(0.08, rune::Easing::EASE_OUT),
            rune::Curve::tween(0.14, rune::Easing::EASE_OUT),
        )
    }
}
fn panel_heading(ui: &Ui, title: &str, icon: &'static rune::Icon) -> El {
    row()
        .key("panel-heading")
        .w_full()
        .h(32.)
        .gap(10.)
        .window_drag()
        .preserve_focus_on_press(true)
        .center_y()
        .child(symbol(icon, 19., ui.accent))
        .child(
            text(title.to_owned())
                .font(label_font(17., 700.))
                .color(ui.foreground),
        )
        .child(el().grow(1.))
        .child(glyph_button(
            ui,
            "close-panel",
            tr!(ui, "form.close"),
            &CLOSE,
            |s, _| s.back(),
        ))
}
