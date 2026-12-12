//! The Rune view: machines and work pages on the left, terminal tabs and one or two panes in the
//! middle, an optional tool sidebar on the right, and settings forms in place of the terminals.

use rune::tok::type_;
use rune::{
    Cx, Drag, El, ImePurpose, KeyEvent, Phase, TextEdit, TextStyle, Tx, WheelEvent, col, el, row,
    text, text_input,
};

use crate::app::{AppState, PANE_PAD_X, PANE_PAD_Y, PRIMARY_PANE, Panel, SECONDARY_PANE, TabDrag};
use crate::interact::SEARCH_FIELD;
use crate::manage::{MACHINE_FIELDS, PAGE_FIELDS, RENAME_FIELD};
use crate::render::{Overlay, Palette};

pub const SIDEBAR_WIDTH: f32 = 228.0;
const TOOLS_WIDTH: f32 = 288.0;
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
    c(0x181d1c)
}
fn selected_bg() -> rune::Color {
    c(0x242b29)
}
fn field_bg() -> rune::Color {
    c(0x101413)
}
fn border() -> rune::Color {
    c(0x2a3230)
}
fn foreground() -> rune::Color {
    c(0xe6e4da)
}
fn muted() -> rune::Color {
    c(0x8d978f)
}
fn faint() -> rune::Color {
    c(0x5c6661)
}
fn accent() -> rune::Color {
    c(0xd8b26a)
}
fn online() -> rune::Color {
    c(0x83b386)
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
    row()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .size(24.0, 24.0)
        .center()
        .radius(5.0)
        .on_press(action)
        .child(text(glyph).font(type_::LABEL).color(muted()))
}

fn text_button(
    key: impl Into<String>,
    label: impl Into<String>,
    primary: bool,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let label = label.into();
    row()
        .key(key.into())
        .role("button")
        .label(label.clone())
        .h(30.0)
        .px(12.0)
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
    text(label.to_owned()).font(type_::LABEL).color(faint())
}

// ---- sidebar -------------------------------------------------------------------------------

fn page_row(state: &AppState, page: &crate::config::WorkPage) -> El {
    let selected = page.id == state.config.active_page().id;
    if let Some((renaming, field)) = &state.renaming
        && *renaming == page.id
    {
        return row()
            .key(format!("page-{}", page.id))
            .h(32.0)
            .pl(18.0)
            .pr(6.0)
            .center_y()
            .child(
                text_input(field, field_font())
                    .key(RENAME_FIELD)
                    .label("Rename work page")
                    .single_line()
                    .grow(1.0)
                    .h(26.0)
                    .px(6.0)
                    .radius(5.0)
                    .fill(field_bg())
                    .border(1.0, accent())
                    .color(foreground())
                    .on_edit(|s: &mut AppState| s.rename_field())
                    .on_submit(|s: &mut AppState, _: &mut Tx| s.commit_rename())
                    .on_escape(|s: &mut AppState, _: &mut Tx| s.cancel_rename()),
            );
    }
    let page_id = page.id.clone();
    let rename_id = page.id.clone();
    let count = state.terminal_count(&page.id);
    let mut item = row()
        .key(format!("page-{}", page.id))
        .role("button")
        .label(page.name.clone())
        .h(32.0)
        .pl(22.0)
        .pr(4.0)
        .center_y()
        .gap(4.0)
        .radius(6.0)
        .fill(if selected {
            selected_bg()
        } else {
            sidebar_bg()
        })
        .on_press(move |s: &mut AppState, _: &mut Tx| s.select_page(&page_id))
        .on_double_press(move |s: &mut AppState, tx: &mut Tx| s.start_rename(&rename_id, tx))
        .child(
            text(page.name.clone())
                .font(type_::LABEL)
                .color(if selected { foreground() } else { muted() })
                .truncate_fade(),
        )
        .child(el().grow(1.0));
    if selected {
        let (up, down, settings) = (page.id.clone(), page.id.clone(), page.id.clone());
        item = item
            .child(icon_button(
                format!("page-up-{}", page.id),
                "Move page up (⌘⌥↑)",
                "↑",
                move |s: &mut AppState, _: &mut Tx| s.move_page(&up, -1),
            ))
            .child(icon_button(
                format!("page-down-{}", page.id),
                "Move page down (⌘⌥↓)",
                "↓",
                move |s: &mut AppState, _: &mut Tx| s.move_page(&down, 1),
            ))
            .child(icon_button(
                format!("page-settings-{}", page.id),
                "Work page settings (⌘,)",
                "⚙",
                move |s: &mut AppState, _: &mut Tx| s.open_page_settings(&settings),
            ));
    } else if count > 0 {
        item = item.child(
            text(count.to_string())
                .font(type_::MONO_CAPTION)
                .color(faint()),
        );
    }
    item
}

fn sidebar(state: &AppState) -> El {
    let mut machines = col().key("machines").gap(16.0);
    for machine in &state.config.machines {
        let new_page_id = machine.id.clone();
        let edit_id = machine.id.clone();
        let alive = state.sessions.iter().any(|session| {
            session.alive()
                && state
                    .config
                    .page(&session.page_id)
                    .is_some_and(|page| page.machine_id == machine.id)
        });
        let status = if machine.is_local() || alive {
            online()
        } else {
            faint()
        };
        let mut header = row()
            .key(format!("machine-row-{}", machine.id))
            .h(28.0)
            .px(8.0)
            .center_y()
            .gap(8.0)
            .child(dot(status))
            .child(
                text(machine.name.clone())
                    .font(type_::LABEL)
                    .color(muted())
                    .truncate_fade(),
            );
        if machine.share_network && !machine.is_local() {
            header = header.child(text("⇅").font(type_::MONO_CAPTION).color(online()));
        }
        header = header
            .child(el().grow(1.0))
            .child(icon_button(
                format!("edit-machine-{}", machine.id),
                "Machine settings",
                "⚙",
                move |s: &mut AppState, _: &mut Tx| s.open_machine_form(Some(&edit_id)),
            ))
            .child(icon_button(
                format!("new-page-{}", machine.id),
                "New work page (⌘N)",
                "+",
                move |s: &mut AppState, _: &mut Tx| s.new_page(&new_page_id),
            ));
        let mut group = col()
            .key(format!("machine-{}", machine.id))
            .gap(2.0)
            .child(header);
        for page in state.config.pages_of(&machine.id) {
            group = group.child(page_row(state, page));
        }
        machines = machines.child(group);
    }
    machines = machines.child(
        row()
            .key("add-machine")
            .role("button")
            .label("Add SSH machine")
            .h(28.0)
            .px(8.0)
            .center_y()
            .gap(8.0)
            .radius(6.0)
            .on_press(|s: &mut AppState, _: &mut Tx| s.open_machine_form(None))
            .child(text("+ 添加 SSH Machine").font(type_::LABEL).color(faint())),
    );

    col()
        .key("sidebar")
        .w(SIDEBAR_WIDTH)
        .h_full()
        .px(10.0)
        .pt(16.0)
        .pb(12.0)
        .gap(20.0)
        .fill(sidebar_bg())
        .border_sides([0.0, 1.0, 0.0, 0.0], border())
        .child(
            row()
                .key("brand")
                .h(28.0)
                .px(8.0)
                .center_y()
                .gap(10.0)
                .child(
                    el().size(22.0, 22.0)
                        .center()
                        .radius(5.0)
                        .fill(accent())
                        .child(text("R").font(type_::LABEL).color(bg())),
                )
                .child(text("Retty").font(type_::TITLE).color(foreground()))
                .child(el().grow(1.0))
                .child(icon_button(
                    "collapse-sidebar".into(),
                    "Hide sidebar (⌘B)",
                    "‹",
                    |s: &mut AppState, _: &mut Tx| s.sidebar_open = false,
                )),
        )
        .child(machines)
        .child(el().grow(1.0))
        .child(
            row()
                .key("settings")
                .role("button")
                .label("Settings")
                .h(30.0)
                .px(8.0)
                .center_y()
                .gap(8.0)
                .radius(6.0)
                .on_press(|s: &mut AppState, tx: &mut Tx| {
                    s.save();
                    let path = crate::config::config_dir().join("config.json");
                    let _ = tx.open_path(path);
                })
                .child(text("Settings").font(type_::LABEL).color(muted()))
                .child(el().grow(1.0))
                .child(
                    text(if state.uses_daemon() {
                        "persistent"
                    } else {
                        "direct"
                    })
                    .font(type_::MONO_CAPTION)
                    .color(faint()),
                ),
        )
}

// ---- tab bar -------------------------------------------------------------------------------

fn tab(state: &AppState, id: usize) -> Option<El> {
    let view = state.active_view();
    let session = state.session(id)?;
    let is_focused = state.focused_id() == Some(id);
    let visible = view.active == Some(id) || (view.secondary == Some(id) && state.split_visible());
    let on_right = view.secondary == Some(id);
    let label = session.title();
    let indicator = if !session.alive() {
        warning()
    } else if state.tab_has_bell(id) {
        online()
    } else if is_focused {
        accent()
    } else {
        faint()
    };
    let dragging = state
        .tab_drag
        .as_ref()
        .is_some_and(|drag| drag.terminal == id);
    Some(
        row()
            .key(format!("terminal-tab-{id}"))
            .role("tab")
            .label(label.clone())
            .h(30.0)
            .pl(10.0)
            .pr(4.0)
            .center_y()
            .gap(7.0)
            .radius(6.0)
            .opacity(if dragging { 0.5 } else { 1.0 })
            .fill(if visible { selected_bg() } else { bg() })
            .on_press(move |s: &mut AppState, _: &mut Tx| s.activate_terminal(id))
            .on_drag(move |s: &mut AppState, drag: &mut Drag, _: &mut Tx| {
                let [window_x, _] = drag.window_point();
                match drag.phase {
                    Phase::Down => {
                        s.tab_drag = Some(TabDrag {
                            terminal: id,
                            window_x,
                            dy: 0.0,
                        })
                    }
                    Phase::Move => {
                        if let Some(tab) = s.tab_drag.as_mut() {
                            tab.window_x = window_x;
                            tab.dy = drag.dy;
                        }
                    }
                    Phase::Up => {
                        let dropped = s.tab_drag.take();
                        if !drag.cancelled()
                            && let Some(tab) = dropped
                            && tab.dy > TAB_DROP_DISTANCE
                        {
                            s.drop_tab(id, window_x);
                        } else if drag.dx.abs() < 4.0 && drag.dy.abs() < 4.0 {
                            s.activate_terminal(id);
                        }
                    }
                }
            })
            .child(dot(indicator))
            .child(
                text(label)
                    .font(type_::LABEL)
                    .color(if visible { foreground() } else { muted() })
                    .truncate_fade(),
            )
            .child(if on_right {
                text("▐").font(type_::MONO_CAPTION).color(faint())
            } else {
                el()
            })
            .child(icon_button(
                format!("close-tab-{id}"),
                "Close terminal (⌘W)",
                "×",
                move |s: &mut AppState, _: &mut Tx| s.close_terminal(id),
            )),
    )
}

fn tab_bar(state: &AppState) -> El {
    let view = state.active_view();
    let page = state.config.active_page();
    let machine_name = state
        .config
        .machine(&page.machine_id)
        .map(|machine| machine.name.clone())
        .unwrap_or_default();

    let mut tabs = row()
        .key("terminal-tabs")
        .h(40.0)
        .px(10.0)
        .center_y()
        .gap(4.0)
        .fill(bg())
        .border_sides([0.0, 0.0, 1.0, 0.0], border());
    if !state.sidebar_open {
        tabs = tabs
            .child(icon_button(
                "expand-sidebar".into(),
                "Show sidebar (⌘B)",
                "☰",
                |s: &mut AppState, _: &mut Tx| s.sidebar_open = true,
            ))
            .child(
                text(format!("{machine_name} › {}", page.name))
                    .font(type_::LABEL)
                    .color(muted()),
            )
            .child(el().w(10.0));
    }
    for id in view.tabs.iter().copied() {
        if let Some(tab) = tab(state, id) {
            tabs = tabs.child(tab);
        }
    }
    let status = state
        .focused_session()
        .map(|session| {
            let (rows, cols) = session.size();
            let cwd = session.display_cwd();
            let home = crate::config::home_dir();
            let cwd = match cwd.strip_prefix(&home) {
                Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
                Ok(rest) => format!("~/{}", rest.display()),
                Err(_) => cwd.display().to_string(),
            };
            format!("{} · {cwd} · {cols}×{rows}", session.shell_name)
        })
        .unwrap_or_default();
    tabs.child(icon_button(
        "add-terminal".into(),
        "New terminal (⌘T)",
        "+",
        |s: &mut AppState, _: &mut Tx| s.add_terminal(),
    ))
    .child(el().grow(1.0))
    .child(
        text(status)
            .font(type_::MONO_CAPTION)
            .color(faint())
            .truncate_fade(),
    )
    .child(el().w(6.0))
    .child(icon_button(
        "toggle-right".into(),
        if view.secondary.is_some() {
            "Hide right terminal (⌘⇧D)"
        } else {
            "Open terminal on the right (⌘D)"
        },
        if view.secondary.is_some() {
            "▣"
        } else {
            "◫"
        },
        |s: &mut AppState, _: &mut Tx| s.toggle_right(),
    ))
    .child(icon_button(
        "toggle-tools".into(),
        "Tools: connection, forwards, network (⌘⇧B)",
        "☷",
        |s: &mut AppState, _: &mut Tx| s.tools_open = !s.tools_open,
    ))
}

// ---- find bar ------------------------------------------------------------------------------

fn search_bar(state: &AppState) -> Option<El> {
    let search = state.search.as_ref()?;
    let counter = match (search.current, search.matches.len()) {
        (_, 0) if search.indexed.is_some() => "无结果".to_owned(),
        (Some(i), n) => format!("{}/{n}", i + 1),
        (None, n) if n > 0 => format!("{n} 处"),
        _ => "Enter 查找".to_owned(),
    };
    Some(
        row()
            .key("search-bar")
            .h(38.0)
            .px(12.0)
            .center_y()
            .gap(8.0)
            .fill(sidebar_bg())
            .border_sides([0.0, 0.0, 1.0, 0.0], border())
            .child(text("查找").font(type_::LABEL).color(muted()))
            .child(
                text_input(&search.edit, field_font())
                    .key(SEARCH_FIELD)
                    .label("Find in terminal")
                    .single_line()
                    .w(280.0)
                    .h(26.0)
                    .px(8.0)
                    .radius(5.0)
                    .fill(field_bg())
                    .border(1.0, border())
                    .color(foreground())
                    .placeholder("在终端和历史中查找", faint())
                    .on_edit(|s: &mut AppState| -> &mut TextEdit {
                        match &mut s.search {
                            Some(search) => &mut search.edit,
                            None => &mut s.scratch,
                        }
                    })
                    .on_submit(|s: &mut AppState, _: &mut Tx| s.search_step(true))
                    .on_escape(|s: &mut AppState, _: &mut Tx| s.close_search()),
            )
            .child(text(counter).font(type_::MONO_CAPTION).color(faint()))
            .child(icon_button(
                "search-older".into(),
                "Older match (Enter, ⌘G)",
                "↑",
                |s: &mut AppState, _: &mut Tx| s.search_step(true),
            ))
            .child(icon_button(
                "search-newer".into(),
                "Newer match (⌘⇧G)",
                "↓",
                |s: &mut AppState, _: &mut Tx| s.search_step(false),
            ))
            .child(el().grow(1.0))
            .child(icon_button(
                "search-close".into(),
                "Close find (Esc)",
                "×",
                |s: &mut AppState, _: &mut Tx| s.close_search(),
            )),
    )
}

// ---- panes ---------------------------------------------------------------------------------

fn pane(state: &AppState, slot: usize, id: usize, split: bool) -> El {
    let key = if slot == 0 {
        PRIMARY_PANE
    } else {
        SECONDARY_PANE
    };
    let Some(session) = state.session(id) else {
        return el().key(key).grow(1.0);
    };
    let focused = state.focused_id() == Some(id);
    let overlay = Overlay {
        cursor: focused,
        preedit: if focused { state.preedit.as_str() } else { "" },
        selection: state.selection_in_view(id),
        search: state.search_query(id),
    };
    let rendered = session.render(&palette(), overlay);
    let (cursor_row, cursor_col) = session.screen().cursor_position();
    let cell = state.cell_width;
    let line_height = state.line_height();

    // Zero-height rows that take no space: one measures the font's cell advance, the other
    // anchors the input method's candidate window at the cursor.
    let probe = row().key(format!("cell-probe-{slot}")).h(0.0).child(
        text("M".repeat(PROBE_CELLS))
            .font(terminal_font(state))
            .color(rune::Color::srgba(0))
            .on_layout(|s: &mut AppState, rect| {
                s.set_cell_width(rect[2] / PROBE_CELLS as f32);
            }),
    );
    let mut caret = el()
        .key(format!("ime-anchor-{slot}"))
        .size(cell.max(1.0), line_height)
        .ml(f32::from(cursor_col) * cell)
        .mt(f32::from(cursor_row) * line_height);
    if focused && session.alive() && session.scroll_offset() == 0 && state.search.is_none() {
        caret = caret.ime_cursor().ime_purpose(ImePurpose::Terminal);
    }

    let mut body = col()
        .key(key)
        .grow(1.0)
        .h_full()
        .px(PANE_PAD_X)
        .py(PANE_PAD_Y)
        .fill(c(palette().background))
        .focusable(true)
        .cursor(rune::Cursor::Text)
        .on_drag(move |s: &mut AppState, drag: &mut Drag, tx: &mut Tx| s.pane_drag(slot, drag, tx))
        .on_wheel(move |s: &mut AppState, event: WheelEvent, _: &mut Tx| s.pane_wheel(slot, &event))
        .on_key(move |s: &mut AppState, event: &KeyEvent, _| s.pane_key(slot, event))
        .on_paste(move |s: &mut AppState, pasted: &str, _| s.pane_paste(slot, pasted))
        .on_layout(move |s: &mut AppState, rect| s.pane_layout(slot, rect))
        .child(probe)
        .child(row().h(0.0).child(caret))
        .child(
            text(rendered.text)
                .key(format!("terminal-output-{slot}"))
                .spans(rendered.spans)
                .font(terminal_font(state))
                .color(foreground()),
        );
    if split && focused {
        body = body.border_sides([2.0, 0.0, 0.0, 0.0], accent());
    }
    if let Some(label) = AppState::status_label(session) {
        body = body.child(el().grow(1.0)).child(
            row()
                .key(format!("exit-banner-{slot}"))
                .h(32.0)
                .px(10.0)
                .center_y()
                .gap(8.0)
                .radius(6.0)
                .fill(selected_bg())
                .child(dot(warning()))
                .child(text(label).font(type_::LABEL).color(foreground()))
                .child(el().grow(1.0))
                .child(text_button(
                    format!("restart-{slot}"),
                    "R 重新启动",
                    false,
                    move |s: &mut AppState, _: &mut Tx| s.restart_terminal(id),
                ))
                .child(text_button(
                    format!("close-exited-{slot}"),
                    "Enter 关闭",
                    false,
                    move |s: &mut AppState, _: &mut Tx| s.close_terminal(id),
                )),
        );
    } else if session.scroll_offset() > 0 {
        body = body.child(el().grow(1.0)).child(
            row()
                .key(format!("scroll-banner-{slot}"))
                .h(26.0)
                .px(10.0)
                .center_y()
                .radius(6.0)
                .fill(selected_bg())
                .child(
                    text(format!(
                        "历史 ↑{} 行 · Shift+PageDown 或滚轮返回，输入任意键回到底部",
                        session.scroll_offset()
                    ))
                    .font(type_::LABEL)
                    .color(muted()),
                ),
        );
    }
    body
}

fn empty_page() -> El {
    col()
        .key(PRIMARY_PANE)
        .grow(1.0)
        .center()
        .gap(12.0)
        .fill(c(palette().background))
        .focusable(true)
        .child(
            text("这个工作页还没有终端")
                .font(type_::LABEL)
                .color(muted()),
        )
        .child(text_button(
            "empty-new-terminal",
            "New terminal  ⌘T",
            true,
            |s: &mut AppState, _: &mut Tx| s.add_terminal(),
        ))
}

// ---- settings forms ------------------------------------------------------------------------

fn form_field(label: &str, index: usize, edit: &TextEdit, multiline: bool) -> El {
    let mut input = text_input(edit, field_font())
        .key(format!("form-field-{index}"))
        .label(label.to_owned())
        .w_full()
        .px(8.0)
        .py(5.0)
        .radius(5.0)
        .fill(field_bg())
        .border(1.0, border())
        .color(foreground())
        .on_edit(move |s: &mut AppState| s.form_field(index));
    input = if multiline {
        input.h(96.0).return_inserts_newline(true)
    } else {
        input.single_line().h(30.0)
    };
    col()
        .gap(6.0)
        .child(text(label.to_owned()).font(type_::LABEL).color(muted()))
        .child(input)
}

fn machine_panel(form: &crate::manage::MachineForm, local: bool) -> El {
    let mut body = col()
        .key("machine-form")
        .w(520.0)
        .gap(14.0)
        .child(
            text(match (&form.id, local) {
                (None, _) => "添加 SSH Machine",
                (Some(_), true) => "本机设置",
                (Some(_), false) => "Machine 设置",
            })
            .font(type_::TITLE)
            .color(foreground()),
        )
        .child(
            text("同一 Machine 的所有终端共享一条 SSH 主连接（OpenSSH ControlMaster）。")
                .font(type_::LABEL)
                .color(faint()),
        );
    for (index, label) in MACHINE_FIELDS.iter().enumerate() {
        // The local machine only has a name and a starting directory.
        if local && !matches!(index, 0 | 5) {
            continue;
        }
        body = body.child(form_field(label, index, &form.fields[index], false));
    }
    if !local {
        body = body.child(
            row()
                .key("form-share")
                .role("switch")
                .label("Share this computer's network")
                .h(30.0)
                .gap(10.0)
                .center_y()
                .on_press(|s: &mut AppState, _: &mut Tx| s.toggle_form_share())
                .child(
                    el().size(30.0, 18.0)
                        .radius(9.0)
                        .fill(if form.share_network {
                            online()
                        } else {
                            border()
                        })
                        .child(
                            el().size(14.0, 14.0)
                                .radius(7.0)
                                .mt(2.0)
                                .ml(if form.share_network { 14.0 } else { 2.0 })
                                .fill(foreground()),
                        ),
                )
                .child(
                    text("共享本机网络：远程程序通过本机的网络访问外部（反向 SOCKS）")
                        .font(type_::LABEL)
                        .color(muted()),
                ),
        );
    }
    if let Some(error) = &form.error {
        body = body.child(text(error.clone()).font(type_::LABEL).color(warning()));
    }
    let mut buttons = row()
        .gap(8.0)
        .child(text_button(
            "form-save",
            "保存",
            true,
            |s: &mut AppState, _: &mut Tx| {
                s.save_machine_form();
            },
        ))
        .child(text_button(
            "form-cancel",
            "取消",
            false,
            |s: &mut AppState, _: &mut Tx| s.close_panel(),
        ));
    if let (Some(id), false) = (&form.id, local) {
        let id = id.clone();
        buttons = buttons.child(el().grow(1.0)).child(text_button(
            "form-delete",
            "删除 Machine 及其工作页",
            false,
            move |s: &mut AppState, _: &mut Tx| s.delete_machine(&id),
        ));
    }
    body.child(buttons)
}

fn page_panel(state: &AppState, form: &crate::manage::PageForm) -> El {
    let mut body = col()
        .key("page-form")
        .w(560.0)
        .gap(14.0)
        .child(text("工作页设置").font(type_::TITLE).color(foreground()))
        .child(
            text("新终端从根目录启动，带上这里的环境变量，并依次执行初始化命令。已打开的终端不受影响。")
                .font(type_::LABEL)
                .color(faint()),
        );
    for (index, label) in PAGE_FIELDS.iter().enumerate() {
        body = body.child(form_field(label, index, &form.fields[index], index >= 2));
    }
    if let Some(error) = &form.error {
        body = body.child(text(error.clone()).font(type_::LABEL).color(warning()));
    }
    let mut buttons = row()
        .gap(8.0)
        .child(text_button(
            "form-save",
            "保存",
            true,
            |s: &mut AppState, _: &mut Tx| {
                s.save_page_form();
            },
        ))
        .child(text_button(
            "form-cancel",
            "取消",
            false,
            |s: &mut AppState, _: &mut Tx| s.close_panel(),
        ));
    if state.config.pages.len() > 1 {
        let id = form.page_id.clone();
        buttons = buttons.child(el().grow(1.0)).child(text_button(
            "form-delete",
            "删除工作页（结束其中的终端）",
            false,
            move |s: &mut AppState, _: &mut Tx| {
                s.close_panel();
                s.remove_page(&id);
            },
        ));
    }
    body.child(buttons)
}

fn panel(state: &AppState) -> Option<El> {
    let content = match &state.panel {
        Panel::None => return None,
        Panel::Machine(form) => {
            let local = form
                .id
                .as_deref()
                .and_then(|id| state.config.machine(id))
                .is_some_and(crate::config::Machine::is_local);
            machine_panel(form, local)
        }
        Panel::Page(form) => page_panel(state, form),
    };
    Some(
        col()
            .key("panel")
            .grow(1.0)
            .w_full()
            .px(40.0)
            .py(32.0)
            .fill(bg())
            .on_escape(|s: &mut AppState, _: &mut Tx| s.close_panel())
            .child(content),
    )
}

// ---- tool sidebar --------------------------------------------------------------------------

fn idle_label(seconds: u64) -> String {
    match seconds {
        0..=59 => "刚刚使用".to_owned(),
        60..=3599 => format!("闲置 {} 分钟", seconds / 60),
        _ => format!("闲置 {} 小时", seconds / 3600),
    }
}

fn tools(state: &AppState) -> El {
    let page = state.config.active_page();
    let machine = state.config.machine(&page.machine_id);
    let running = state.sessions.iter().filter(|s| s.alive()).count();

    let mut connection = col().w_full().gap(6.0).child(section_title("连接"));
    if let Some(machine) = machine {
        connection = connection
            .child(
                text(machine.name.clone())
                    .font(type_::LABEL)
                    .color(foreground())
                    .w_full()
                    .wrap_anywhere(),
            )
            .child(
                text(match machine.destination() {
                    Some(destination) => format!("SSH {destination}（共享主连接）"),
                    None => "本机".to_owned(),
                })
                .font(type_::MONO_CAPTION)
                .color(muted())
                .w_full()
                .wrap_anywhere(),
            );
    }
    connection = connection.child(
        text(format!("{running} 个终端运行中 · {}", state.daemon_label()))
            .font(type_::LABEL)
            .color(muted())
            .w_full()
            .wrap_anywhere(),
    );

    let mut forwards = col().w_full().gap(8.0).child(section_title("端口转发"));
    let mappings = state.forwards.list();
    if mappings.is_empty() {
        forwards = forwards.child(
            text(
                "⌘ 点击远程终端里的 localhost 链接，会自动转发到本机并打开浏览器；闲置后自动回收。",
            )
            .font(type_::LABEL)
            .color(faint())
            .w_full()
            .wrap_anywhere(),
        );
    }
    for mapping in mappings {
        let machine_name = state
            .config
            .machine(&mapping.machine_id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| mapping.machine_id.clone());
        let (id, port, pinned) = (mapping.id, mapping.local_port, mapping.pinned);
        let mut item = col()
            .key(format!("forward-{id}"))
            .w_full()
            .gap(4.0)
            .px(8.0)
            .py(8.0)
            .radius(6.0)
            .fill(selected_bg())
            .child(
                text(format!(
                    "{machine_name} {}:{} → localhost:{port}",
                    mapping.remote_host, mapping.remote_port
                ))
                .font(type_::MONO_CAPTION)
                .color(foreground())
                .w_full()
                .wrap_anywhere(),
            )
            .child(
                text(format!(
                    "{} 个连接 · {}{}",
                    mapping.active_connections,
                    idle_label(mapping.last_used.elapsed().as_secs()),
                    if pinned { " · 已固定" } else { "" }
                ))
                .font(type_::LABEL)
                .color(muted())
                .w_full()
                .wrap_anywhere(),
            );
        if let Some(error) = &mapping.last_error {
            item = item.child(
                text(error.clone())
                    .font(type_::LABEL)
                    .color(warning())
                    .w_full()
                    .wrap_anywhere(),
            );
        }
        item = item.child(
            row()
                .gap(6.0)
                .child(text_button(
                    format!("forward-open-{id}"),
                    "打开",
                    false,
                    move |_: &mut AppState, tx: &mut Tx| {
                        let _ = tx.open_url(&format!("http://127.0.0.1:{port}/"));
                    },
                ))
                .child(text_button(
                    format!("forward-pin-{id}"),
                    if pinned { "取消固定" } else { "固定" },
                    false,
                    move |s: &mut AppState, _: &mut Tx| {
                        s.forwards.set_pinned(id, !pinned);
                    },
                ))
                .child(text_button(
                    format!("forward-close-{id}"),
                    "关闭",
                    false,
                    move |s: &mut AppState, _: &mut Tx| {
                        s.forwards.close(id);
                    },
                )),
        );
        forwards = forwards.child(item);
    }

    let mut share = col().w_full().gap(6.0).child(section_title("本机网络共享"));
    match machine {
        Some(machine) if !machine.is_local() => {
            let id = machine.id.clone();
            let port = machine
                .network_share()
                .map(|share| share.remote_port)
                .unwrap_or_else(|| retty_net::share::default_share_port(&machine.id));
            share = share
                .child(
                    text(if machine.share_network {
                        format!("已开启：远程 socks5h://127.0.0.1:{port}，新终端自动设置 ALL_PROXY 等变量")
                    } else {
                        "关闭：远程程序使用服务器自己的网络".to_owned()
                    })
                    .font(type_::LABEL)
                    .color(muted())
                    .w_full()
                    .wrap_anywhere(),
                )
                .child(text_button(
                    "toggle-share",
                    if machine.share_network {
                        "关闭共享"
                    } else {
                        "开启共享"
                    },
                    !machine.share_network,
                    move |s: &mut AppState, _: &mut Tx| s.toggle_share(&id),
                ));
        }
        _ => {
            share = share.child(
                text("本机终端直接使用本机网络。")
                    .font(type_::LABEL)
                    .color(faint())
                    .w_full()
                    .wrap_anywhere(),
            );
        }
    }

    col()
        .key("tools")
        .w(TOOLS_WIDTH)
        .h_full()
        .px(14.0)
        .pt(16.0)
        .gap(22.0)
        .fill(sidebar_bg())
        .border_sides([0.0, 0.0, 0.0, 1.0], border())
        .child(
            row()
                .center_y()
                .child(text("工具").font(type_::TITLE).color(foreground()))
                .child(el().grow(1.0))
                .child(icon_button(
                    "close-tools".into(),
                    "Hide tools (⌘⇧B)",
                    "›",
                    |s: &mut AppState, _: &mut Tx| s.tools_open = false,
                )),
        )
        .child(connection)
        .child(forwards)
        .child(share)
}

// ---- window --------------------------------------------------------------------------------

pub fn view(state: &AppState, _cx: &mut Cx<AppState>) -> El {
    let content = match panel(state) {
        Some(panel) => panel,
        None => {
            let (primary, secondary) = state.visible();
            let split = secondary.is_some();
            let mut panes = row().key("panes").grow(1.0).w_full();
            match primary {
                Some(id) => panes = panes.child(pane(state, 0, id, split)),
                None => panes = panes.child(empty_page()),
            }
            if let Some(id) = secondary {
                panes = panes
                    .child(el().w(1.0).h_full().fill(border()))
                    .child(pane(state, 1, id, split));
            }
            panes
        }
    };

    let mut main = col()
        .key("main")
        .grow(1.0)
        .h_full()
        .on_layout(|s: &mut AppState, rect| s.main_width = rect[2])
        .child(tab_bar(state));
    if let Some(bar) = search_bar(state) {
        main = main.child(bar);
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
                    text(notice)
                        .font(type_::LABEL)
                        .color(foreground())
                        .truncate_fade(),
                )
                .child(el().grow(1.0))
                .child(icon_button(
                    "dismiss-notice".into(),
                    "Dismiss",
                    "×",
                    |s: &mut AppState, _: &mut Tx| s.notice = None,
                )),
        );
    }
    main = main.child(content);

    let mut layout = row().key("layout").grow(1.0);
    if state.sidebar_open {
        layout = layout.child(sidebar(state));
    }
    layout = layout.child(main);
    if state.tools_open {
        layout = layout.child(tools(state));
    }
    col().key("app").w_full().h_full().fill(bg()).child(layout)
}
