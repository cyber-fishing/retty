//! The Rune view: machines and work pages on the left, terminal tabs and one or two panes in the
//! middle, an optional tool sidebar on the right, and settings forms in place of the terminals.

mod forms;
mod icons;
#[cfg(unix)]
mod inbox;
mod panes;
mod sidebar;
mod tabs;
mod theme;
mod tools;

use forms::panel;
use icons::*;
use panes::{empty_page, pane, paste_prompt, search_bar};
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

use crate::app::{AppState, PANE_PAD_X, PANE_PAD_Y, PRIMARY_PANE, Panel, SECONDARY_PANE, TabDrag};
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

pub const SIDEBAR_WIDTH: f32 = 238.0;
const TOOLS_WIDTH: f32 = 288.0;
const TITLEBAR_HEIGHT: f32 = 46.0;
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

fn field_font() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(18.0)
}

fn icon_button(
    ui: &Ui,
    key: String,
    label: &'static str,
    glyph: &'static str,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let image = match glyph {
        "+" => &PLUS,
        "×" => &CLOSE,
        "↑" => &UP,
        "↓" => &DOWN,
        "⚙" => &SETTINGS,
        "☷" => &TOOLS,
        "◫" | "▣" => &SPLIT,
        "›" => &RIGHT,
        "?" => &FIND,
        "copy" => &COPY,
        _ => &SIDE,
    };
    button(ui, row())
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .on_press(action)
        .child(symbol(image, 16.0, ui.muted))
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
        .radius(6.0)
        .fill(if primary { ui.accent } else { ui.selected_bg })
        .on_press(action)
        .child(
            text(label)
                .font(type_::LABEL)
                .color(if primary { ui.bg } else { ui.foreground }),
        )
}

fn dot(color: rune::Color) -> El {
    el().size(6.0, 6.0).radius(3.0).fill(color)
}

fn section_title(ui: &Ui, label: &str) -> El {
    text(label.to_owned())
        .font(TextStyle::new(13.0, 600.0))
        .color(ui.accent)
}

/// A panel may share its heading with the window controls. Only pad the part of the
/// heading that actually intersects them, accounting for the centered content column.
#[derive(Clone, Copy)]
struct PanelLayout {
    chrome: rune::ChromeInsets,
    width: f32,
    short: bool,
}

impl PanelLayout {
    fn column(self, max_width: f32, gap: f32) -> El {
        let integrated = self.chrome.leading > 0.0 || self.chrome.trailing > 0.0;
        let padding = if self.short { 12.0 } else { 22.0 };
        col()
            .w_full()
            .max_w(max_width)
            .px(24.0)
            .pt(if integrated { 0.0 } else { padding })
            .pb(padding)
            .min_h(0.0)
            .grow(1.0)
            .gap(if self.short { 10.0 } else { gap })
    }

    fn heading(self, max_width: f32) -> El {
        let margin = 24.0 + (self.width - max_width).max(0.0) * 0.5;
        let mut header = row()
            .key("panel-heading")
            .w_full()
            .center_y()
            .window_drag()
            .preserve_focus_on_press(true);
        if self.chrome.leading > 0.0 || self.chrome.trailing > 0.0 {
            header = header
                .min_h(TITLEBAR_HEIGHT)
                .pl((self.chrome.leading + 14.0 - margin).max(0.0))
                .pr((self.chrome.trailing + 14.0 - margin).max(0.0));
        }
        header
    }
}

// ---- window --------------------------------------------------------------------------------

pub fn view(state: &AppState, cx: &mut Cx<AppState>) -> El {
    let (width, height) = cx.window_size();
    let mut chrome = cx.chrome_insets();
    // Rune's cross-platform --chrome simulator exposes the macOS inset separately.
    if chrome.leading == 0.0 && chrome.trailing == 0.0 {
        chrome.leading = cx.titlebar_inset();
    }
    let editing = !matches!(state.panel, Panel::None);
    let tools_visible = state.tools_open && !editing;
    let sidebar_visible =
        state.sidebar_open && (!tools_visible || width > 890.0) && (!editing || width >= 790.0);
    if sidebar_visible {
        chrome.leading = 0.0;
    }
    let bar_width = width - if sidebar_visible { SIDEBAR_WIDTH } else { 0.0 };
    let panel_layout = PanelLayout {
        chrome,
        width: bar_width,
        short: height - chrome.top < 520.0,
    };
    let ui = &Ui::new(state, cx.system_dark(), panel_layout);
    let mut overlays = Vec::new();
    let content = match panel(ui, state, &mut overlays) {
        Some(panel) => panel,
        None => {
            let (primary, secondary) = state.visible();
            let split = secondary.is_some();
            // Size the PTY from the space remaining below the toolbar and
            // transient rows, never from the previous screen's line count.
            let mut panes = row()
                .key("panes")
                .motion(Spring::NONE)
                .flex_basis(0.0)
                .min_h(0.0)
                .grow(1.0)
                .w_full();
            match primary {
                Some(id) => panes = panes.child(pane(ui, state, 0, id, split)),
                None => panes = panes.child(empty_page(ui)),
            }
            if let Some(id) = secondary {
                panes = panes
                    .child(
                        el().key("divider")
                            .motion(Spring::NONE)
                            .w(7.0)
                            .h_full()
                            .center()
                            .fill(c(ui.terminal.background))
                            .hover(ui.accent.alpha(0.18))
                            .cursor(rune::Cursor::ResizeColumn)
                            .preserve_focus_on_press(true)
                            .help(tr!(ui, "split.resize"))
                            .on_drag(|s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
                                s.resize_split(drag)
                            })
                            .child(el().w(1.0).h_full().fill(ui.border)),
                    )
                    .child(pane(ui, state, 1, id, split));
            }
            panes
        }
    };

    let mut main = col()
        .key("main")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .on_layout(|s: &mut AppState, rect| s.main_width = rect[2]);
    if let Some(bar) = search_bar(ui, state) {
        main = main.child(bar);
    }
    if let Some(paste) = &state.pending_paste {
        main = main.child(paste_prompt(ui, state, paste));
    }
    let dragging = state
        .tab_drag
        .as_ref()
        .is_some_and(|drag| drag.dy > TAB_DROP_DISTANCE);
    let notice = if dragging {
        Some(tr!(ui, "split.drop").to_owned())
    } else {
        state.notice.clone()
    };
    let notice = notice.map(|notice| {
        row()
            .key("notice")
            .h(32.0)
            .px(14.0)
            .center_y()
            .gap(10.0)
            .fill(ui.selected_bg)
            .border_sides([0.0, 0.0, 1.0, 0.0], ui.border)
            .child(dot(if dragging { ui.accent } else { ui.warning }))
            .child(
                text(notice.clone())
                    .font(type_::LABEL)
                    .color(ui.foreground)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate_fade()
                    .help(notice),
            )
            .child(icon_button(
                ui,
                "dismiss-notice".into(),
                tr!(ui, "notice.dismiss"),
                "×",
                |s: &mut AppState, _: &mut Tx| s.notice = None,
            ))
    });
    // A settings or inbox notification stays below the content, away from the
    // traffic lights. Terminal notices still sit immediately below the tab bar.
    main = if editing {
        main.child(content).children(notice)
    } else {
        main.children(notice).child(content)
    };

    let mut layout = row().key("layout").min_h(0.0).flex_basis(0.0).grow(1.0);
    if !editing {
        main = main.child(status_bar(ui, state));
    }
    if sidebar_visible {
        layout = layout.child(sidebar(ui, state));
    }
    // Keep the titlebar across the entire workspace. Opening tools must not
    // squeeze the tab actions into the window controls at the minimum width.
    let mut body = row()
        .key("body")
        .min_h(0.0)
        .flex_basis(0.0)
        .grow(1.0)
        .child(main);
    if tools_visible {
        body = body.child(present(state, tools(ui, state), 20.0, 0.0));
    }
    let mut workspace = col().key("workspace").min_w(0.0).grow(1.0).h_full();
    if !editing {
        workspace = workspace.child(tab_bar(ui, state, sidebar_visible, chrome, bar_width));
    }
    layout = layout.child(workspace.child(body));
    col()
        .key("app")
        // Rune delivers non-textbox clipboard data to the root handler.
        .on_paste(|s: &mut AppState, pasted: &str, _| {
            if let Some(id) = s.focused_id() {
                s.paste_for(id, pasted);
            }
        })
        .w_full()
        .h_full()
        .pt(chrome.top)
        .fill(ui.bg)
        .on_layout(|s: &mut AppState, r| s.window_width = r[2])
        .motion(if state.reduce_motion() {
            Spring::NONE
        } else {
            Spring::snappy(0.26, 0.0)
        })
        .child(layout)
        .children(overlays)
}
