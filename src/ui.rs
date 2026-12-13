//! Desktop workspace. Dialogs and drawers are independent layers, so opening one never
//! changes terminal geometry or interrupts a program.

mod forms;
mod icons;
#[cfg(unix)]
mod inbox;
mod panes;
mod sidebar;
mod split;
mod switcher;
mod tabs;
mod theme;
mod tools;

use forms::panel;
use icons::*;
use panes::{paste_prompt, search_bar};
use sidebar::sidebar;
use tabs::{status_bar, tab_bar};
use theme::Ui;
use tools::tools;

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
    if state.reduce_motion() {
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
    node.fill(ui.panel_bg)
        .radius(radius)
        .clip_rounded(radius)
        .border(1., ui.foreground.alpha(if ui.dark { 0.13 } else { 0.11 }))
        .box_shadow(rune::Shadow {
            y: 16.,
            blur: 55.,
            color: c(0x050615).alpha(if ui.dark { 0.38 } else { 0.16 }),
            ..Default::default()
        })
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
            .modal(true, |s: &mut AppState| {
                if s.tools_open {
                    s.toggle_tools();
                } else {
                    s.back();
                }
            })
            .child(body)
            .children(notice(ui, state, w, h, true)),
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
fn drawer(ui: &Ui, state: &AppState, body: El) -> El {
    layer(ui, state, body, DRAWER_WIDTH, ui.panel.height, true)
}

fn notice(ui: &Ui, state: &AppState, width: f32, height: f32, modal: bool) -> Option<El> {
    let dragging = state
        .tab_drag
        .as_ref()
        .is_some_and(|d| d.dy > TAB_DROP_DISTANCE);
    let value = if dragging {
        tr!(ui, "split.drop").to_owned()
    } else {
        state.feedback.as_ref().or(state.notice.as_ref())?.clone()
    };
    let w = (value.chars().count() as f32 * 12. + 77.).clamp(200., (width - 22.).clamp(200., 590.));
    let body = row()
        .key("notice")
        .absolute((width - w) * 0.5, height - if modal { 110. } else { 87. })
        .size(w, 38.)
        .pl(14.)
        .pr(4.)
        .center_y()
        .gap(9.)
        .child(dot(if dragging || state.feedback.is_some() {
            ui.accent
        } else {
            ui.warning
        }))
        .child(
            text(value.clone())
                .font(field_font())
                .color(ui.foreground)
                .grow(1.)
                .min_w(0.)
                .truncate_fade()
                .help(value),
        )
        .child(glyph_button(
            ui,
            "dismiss-notice",
            tr!(ui, "notice.dismiss"),
            &CLOSE,
            |s, _| {
                if s.feedback.take().is_none() {
                    s.notice = None;
                }
            },
        ));
    Some(present(state, floating(ui, body, 10.), 0., 6.))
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
    theme.reduce_motion |= cx.system_reduced_motion();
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
    let overlay = if state.tools_open && matches!(state.panel, Panel::None) {
        Some(drawer(ui, state, tools(ui, state)))
    } else {
        panel(ui, state, &mut overlays)
    };
    let mut main = col()
        .key("main")
        .grow(1.)
        .min_h(0.)
        .min_w(0.)
        .w_full()
        .motion(Spring::NONE)
        .fill(c(ui.terminal.background));
    if let Some(paste) = &state.pending_paste {
        main = main.child(paste_prompt(ui, state, paste));
    }
    main = main
        .child(panes::workspace(ui, state, bar_width))
        .child(status_bar(ui, state))
        .children(search_bar(ui, state));
    let workspace = col()
        .key("workspace")
        .min_w(0.)
        .grow(1.)
        .h_full()
        .motion(Spring::NONE)
        .child(tab_bar(ui, state, sidebar_visible, chrome, bar_width))
        .child(main)
        .children(if overlay.is_none() {
            notice(ui, state, bar_width, panel_layout.height, false)
        } else {
            None
        });
    let mut layout = row()
        .key("layout")
        .w_full()
        .min_h(0.)
        .flex_basis(0.)
        .grow(1.);
    if sidebar_visible {
        layout = layout.child(sidebar(ui, state));
    }
    col()
        .key("app")
        .on_paste(|s: &mut AppState, pasted: &str, _| {
            if matches!(s.panel, Panel::None)
                && !s.tools_open
                && s.search.is_none()
                && s.renaming.is_none()
                && let Some(id) = s.focused_id()
            {
                s.paste_for(id, pasted);
            }
        })
        .w_full()
        .h_full()
        .pt(chrome.top)
        .fill(ui.bg)
        .on_layout(|s: &mut AppState, r| s.window_width = r[2])
        .motion(if ui.reduce_motion {
            Spring::NONE
        } else {
            Spring::snappy(0.26, 0.)
        })
        .child(layout.child(workspace))
        .children(overlay)
        .children(overlays)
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
