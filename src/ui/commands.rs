//! Terminal pane right-click context menu: standard editing/split/workspace actions
//! plus conditional OSC 133 command-block navigation & copy items.
use super::*;
use crate::command_blocks::{Action, CopyKind, Direction};
use crate::shortcuts::ShortcutAction;

fn sep(ui: &Ui) -> El {
    el().w_full().h(1.).my(3.).fill(ui.hairline)
}

pub(super) fn menu(ui: &Ui, state: &AppState) -> Option<El> {
    let Panel::CommandMenu { id, x, y } = &state.panel else {
        return None;
    };
    let id = *id;
    let alive = state.session(id).is_some_and(|s| s.alive());
    let has_selection = state.has_selection(id);
    let has_blocks = state.has_any_command_block(id);
    let mac = cfg!(target_os = "macos");

    type MenuAction = Box<dyn Fn(&mut AppState, &mut Tx)>;
    let item = |key: &'static str,
                label: &'static str,
                hint: String,
                enabled: bool,
                action: MenuAction| {
        let row = row()
            .key(key)
            .role("button")
            .label(label)
            .h(34.)
            .px(10.)
            .w_full()
            .radius(6.)
            .gap(10.)
            .center_y()
            .opacity(if enabled { 1.0 } else { 0.42 });
        let row = if enabled {
            button(ui, row).on_press(move |s: &mut AppState, tx: &mut Tx| {
                s.close_panel();
                action(s, tx);
            })
        } else {
            row
        };
        row.child(
            text(label)
                .min_w(0.)
                .grow(1.)
                .truncate_fade()
                .font(field_font())
                .color(ui.foreground),
        )
        .child(
            text(hint)
                .shrink_by(0.)
                .font(type_::MONO_CAPTION)
                .color(ui.muted),
        )
    };

    let cmd_item =
        |key: &'static str, label: &'static str, hint: String, action: Action, enabled: bool| {
            item(
                key,
                label,
                hint,
                enabled,
                Box::new(move |s, tx| s.command_action(id, action, tx)),
            )
        };

    let mut row_count = 8usize;
    let mut items = col()
        .w_full()
        .gap(2.)
        .child(item(
            "ctx-copy",
            tr!(ui, "terminal.copy"),
            if mac { "⌘ C" } else { "Ctrl Shift C" }.into(),
            has_selection,
            Box::new(move |s, tx| s.copy_selection_of(id, tx)),
        ))
        .child(item(
            "ctx-copy-screen",
            tr!(ui, "terminal.copyScreen"),
            if mac { "⇧ ⌘ C" } else { "Ctrl Shift Alt C" }.into(),
            state.session(id).is_some(),
            Box::new(move |s, tx| s.copy_screen_of(id, tx)),
        ))
        .child(item(
            "ctx-paste",
            tr!(ui, "terminal.paste"),
            if mac { "⌘ V" } else { "Ctrl Shift V" }.into(),
            alive,
            Box::new(move |s, tx| s.paste_from_clipboard_into(id, tx)),
        ))
        .child(sep(ui))
        .child(item(
            "ctx-split-right",
            tr!(ui, "split.right"),
            state.shortcut_label(ShortcutAction::SplitRight),
            state.session(id).is_some(),
            Box::new(move |s, _| {
                s.activate_terminal(id);
                s.split_right();
            }),
        ))
        .child(item(
            "ctx-split-down",
            tr!(ui, "split.down"),
            state.shortcut_label(ShortcutAction::SplitDown),
            state.session(id).is_some(),
            Box::new(move |s, _| {
                s.activate_terminal(id);
                s.split_down();
            }),
        ));
    items = items.child(if has_selection {
        item(
            "ctx-open-canvas",
            tr!(ui, "canvas.openSelection"),
            String::new(),
            alive,
            Box::new(move |s, _| {
                s.activate_terminal(id);
                s.open_selection_in_canvas(id);
            }),
        )
    } else {
        item(
            "ctx-open-canvas",
            tr!(ui, "canvas.open"),
            state.shortcut_label(ShortcutAction::ToggleScratchpad),
            alive,
            Box::new(move |s, _| {
                s.activate_terminal(id);
                s.toggle_scratchpad();
            }),
        )
    });
    items = items
        .child(sep(ui))
        .child(item(
            "ctx-find",
            tr!(ui, "search.title"),
            state.shortcut_label(ShortcutAction::Find),
            state.session(id).is_some(),
            Box::new(move |s, tx| {
                s.activate_terminal(id);
                s.open_search(tx);
            }),
        ))
        .child(item(
            "ctx-clear",
            tr!(ui, "shortcuts.clearHistory"),
            state.shortcut_label(ShortcutAction::ClearHistory),
            alive,
            Box::new(move |s, _| {
                s.activate_terminal(id);
                s.clear_history();
            }),
        ));

    let mut sep_count = 2usize;
    if has_blocks {
        row_count += 4;
        sep_count += 1;
        items = items
            .child(sep(ui))
            .child(cmd_item(
                "command-previous",
                tr!(ui, "commands.previous"),
                state.shortcut_label(ShortcutAction::CommandPrev),
                Action::Navigate(Direction::Previous),
                state.command_available(id, Action::Navigate(Direction::Previous)),
            ))
            .child(cmd_item(
                "command-next",
                tr!(ui, "commands.next"),
                state.shortcut_label(ShortcutAction::CommandNext),
                Action::Navigate(Direction::Next),
                state.command_available(id, Action::Navigate(Direction::Next)),
            ))
            .child(cmd_item(
                "command-copy",
                tr!(ui, "commands.copyCommand"),
                state.shortcut_label(ShortcutAction::CopyCommand),
                Action::Copy(CopyKind::Command),
                state.command_available(id, Action::Copy(CopyKind::Command)),
            ))
            .child(cmd_item(
                "output-copy",
                tr!(ui, "commands.copyOutput"),
                state.shortcut_label(ShortcutAction::CopyOutput),
                Action::Copy(CopyKind::Output),
                state.command_available(id, Action::Copy(CopyKind::Output)),
            ));
    }

    let width = 286.0_f32.min((ui.panel.width - 16.0).max(160.0));
    let natural_h = 10.0 + row_count as f32 * 36.0 + sep_count as f32 * 9.0;
    let max_h = (ui.panel.height - 16.0).max(120.0);
    let height = natural_h.min(max_h);
    let x = (*x - 6.0).clamp(8.0, (ui.panel.width - width - 8.0).max(8.0));
    let y = (*y - ui.panel.chrome.top + 4.0).clamp(8.0, (ui.panel.height - height - 8.0).max(8.0));

    let body = col()
        .key("command-block-menu")
        .absolute(x, y)
        .w(width)
        .h(height)
        .px(5.)
        .py(5.)
        .modal(true, |s: &mut AppState| s.close_panel())
        .child(
            col()
                .w_full()
                .grow(1.)
                .min_h(0.)
                .scroll(rune::ScrollSpec::default())
                .child(items),
        );
    Some(present(state, floating(ui, body, 11.), 0., -3.))
}
