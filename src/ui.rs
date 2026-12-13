//! The Rune view: machines and work pages on the left, terminal tabs and one or two panes in the
//! middle, an optional tool sidebar on the right, and settings forms in place of the terminals.

mod forms;
mod icons;
#[cfg(unix)]
mod inbox;
mod panes;
mod sidebar;
mod tabs;
mod tools;

use forms::panel;
use icons::*;
use panes::{empty_page, pane, paste_prompt, search_bar};
use sidebar::sidebar;
use tabs::{status_bar, tab_bar};
use tools::tools;

use rune::tok::type_;
use rune::{
    Cx, Drag, El, ImePurpose, KeyEvent, Phase, TextEdit, TextStyle, Tx, WheelEvent, col, el, row,
    text, text_input,
};
use rune::{Spring, SpringPair, Transition};

use crate::app::{AppState, PANE_PAD_X, PANE_PAD_Y, PRIMARY_PANE, Panel, SECONDARY_PANE, TabDrag};
use crate::interact::SEARCH_FIELD;
use crate::manage::{MACHINE_FIELDS, PAGE_FIELDS, RENAME_FIELD};
use crate::render::{Overlay, Palette};

fn present(state: &AppState, node: El, x: f32, y: f32) -> El {
    if state.config.reduce_motion {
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
fn button(node: El) -> El {
    node.preserve_focus_on_press(true)
        .cursor(rune::Cursor::Pointer)
        .hover(foreground().alpha(0.075))
        .press(foreground().alpha(0.10))
        .press_scale(0.96)
        .press_motion(Spring::smooth(0.12, 0.0), Spring::snappy(0.22, 0.05))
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

// A quiet dark theme: the terminal is the brightest, largest surface.
fn bg() -> rune::Color {
    c(0x141817)
}
fn sidebar_bg() -> rune::Color {
    c(0x171d1c)
}
fn selected_bg() -> rune::Color {
    c(0x28312f)
}
fn field_bg() -> rune::Color {
    c(0x101413)
}
fn border() -> rune::Color {
    c(0x303936)
}
fn foreground() -> rune::Color {
    c(0xe6e4da)
}
fn muted() -> rune::Color {
    c(0xa4afa9)
}
fn faint() -> rune::Color {
    c(0x84908a)
}
fn accent() -> rune::Color {
    c(0xe6bb77)
}
fn online() -> rune::Color {
    c(0x7bc8a4)
}
fn warning() -> rune::Color {
    c(0xe09a6b)
}

pub fn palette() -> Palette {
    Palette::default()
}

/// Cells in the hidden text that measures the monospace advance.
const PROBE_CELLS: usize = 20;

fn terminal_font(state: &AppState) -> TextStyle {
    TextStyle::new(state.font_size(), 400.0)
        .mono()
        .lh(state.line_height())
}

fn field_font() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(18.0)
}

fn icon_button(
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
    button(row())
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .on_press(action)
        .child(symbol(image, 16.0, muted()))
}

fn text_button(
    key: impl Into<String>,
    label: impl Into<String>,
    primary: bool,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    button(row())
        .key(key.into())
        .role("button")
        .label(label.clone())
        .h(34.0)
        .px(14.0)
        .center()
        .radius(6.0)
        .fill(if primary { accent() } else { selected_bg() })
        .on_press(action)
        .child(
            text(label)
                .font(type_::LABEL)
                .color(if primary { bg() } else { foreground() }),
        )
}

fn dot(color: rune::Color) -> El {
    el().size(6.0, 6.0).radius(3.0).fill(color)
}

fn section_title(label: &str) -> El {
    text(label.to_owned())
        .font(TextStyle::new(13.0, 600.0))
        .color(accent())
}

// ---- window --------------------------------------------------------------------------------

pub fn view(state: &AppState, cx: &mut Cx<AppState>) -> El {
    let width = cx.window_size().0;
    let mut chrome = cx.chrome_insets();
    // Rune's cross-platform --chrome simulator exposes the macOS inset separately.
    if chrome.leading == 0.0 && chrome.trailing == 0.0 {
        chrome.leading = cx.titlebar_inset();
    }
    let editing = !matches!(state.panel, Panel::None);
    let tools_visible = state.tools_open && !editing;
    let sidebar_visible =
        state.sidebar_open && (!tools_visible || width > 890.0) && (!editing || width >= 790.0);
    let content = match panel(state) {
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
                Some(id) => panes = panes.child(pane(state, 0, id, split)),
                None => panes = panes.child(empty_page()),
            }
            if let Some(id) = secondary {
                panes = panes
                    .child(
                        el().key("divider")
                            .motion(Spring::NONE)
                            .w(7.0)
                            .h_full()
                            .center()
                            .fill(c(palette().background))
                            .hover(accent().alpha(0.18))
                            .cursor(rune::Cursor::ResizeColumn)
                            .preserve_focus_on_press(true)
                            .help("拖动调整分屏，双击等分")
                            .on_drag(|s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
                                s.resize_split(drag)
                            })
                            .child(el().w(1.0).h_full().fill(border())),
                    )
                    .child(pane(state, 1, id, split));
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
    if sidebar_visible {
        chrome.leading = 0.0;
    }
    if editing && (chrome.leading > 0.0 || chrome.trailing > 0.0) {
        // Cover the whole panel, including notices and the inbox preview toolbar.
        main = main.child(
            el().key("panel-drag")
                .w_full()
                .h(TITLEBAR_HEIGHT)
                .window_drag()
                .preserve_focus_on_press(true),
        );
    }
    if let Some(bar) = search_bar(state) {
        main = main.child(bar);
    }
    if let Some(paste) = &state.pending_paste {
        main = main.child(paste_prompt(state, paste));
    }
    let dragging = state
        .tab_drag
        .as_ref()
        .is_some_and(|drag| drag.dy > TAB_DROP_DISTANCE);
    let notice = if dragging {
        Some("松开：放在左半边作为主终端，右半边作为右侧终端".to_owned())
    } else {
        state.notice.clone()
    };
    if let Some(notice) = notice {
        main = main.child(
            row()
                .key("notice")
                .h(32.0)
                .px(14.0)
                .center_y()
                .gap(10.0)
                .fill(selected_bg())
                .border_sides([0.0, 0.0, 1.0, 0.0], border())
                .child(dot(if dragging { accent() } else { warning() }))
                .child(
                    text(notice.clone())
                        .font(type_::LABEL)
                        .color(foreground())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate_fade()
                        .help(notice),
                )
                .child(icon_button(
                    "dismiss-notice".into(),
                    "关闭提示",
                    "×",
                    |s: &mut AppState, _: &mut Tx| s.notice = None,
                )),
        );
    }
    main = main.child(content);

    let mut layout = row().key("layout").min_h(0.0).flex_basis(0.0).grow(1.0);
    if !editing {
        main = main.child(status_bar(state));
    }
    if sidebar_visible {
        layout = layout.child(sidebar(state));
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
        body = body.child(present(state, tools(state), 20.0, 0.0));
    }
    let mut workspace = col().key("workspace").min_w(0.0).grow(1.0).h_full();
    if !editing {
        let bar_width = width - if sidebar_visible { SIDEBAR_WIDTH } else { 0.0 };
        workspace = workspace.child(tab_bar(state, sidebar_visible, chrome, bar_width));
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
        .fill(bg())
        .on_layout(|s: &mut AppState, r| s.window_width = r[2])
        .motion(if state.config.reduce_motion {
            Spring::NONE
        } else {
            Spring::snappy(0.26, 0.0)
        })
        .child(layout)
}
