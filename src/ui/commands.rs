//! Terminal context menu for marker-backed command navigation and copying.
use super::*;
use crate::command_blocks::{Action, CopyKind, Direction};

pub(super) fn menu(ui: &Ui, state: &AppState) -> Option<El> {
    let Panel::CommandMenu { id, x, y } = &state.panel else {
        return None;
    };
    let id = *id;
    let width = 282.0;
    let height = 166.0;
    let x = (*x - 6.0).clamp(8.0, (ui.panel.width - width - 8.0).max(8.0));
    let y = (*y - ui.panel.chrome.top + 4.0).clamp(8.0, (ui.panel.height - height - 8.0).max(8.0));
    let item = |key: &'static str,
                label: &'static str,
                hint: &'static str,
                action: Action,
                enabled: bool| {
        let row = row()
            .key(key)
            .role("button")
            .label(label)
            .h(36.)
            .px(10.)
            .w_full()
            .radius(6.)
            .gap(10.)
            .center_y()
            .opacity(if enabled { 1.0 } else { 0.42 });
        let row = if enabled {
            button(ui, row).on_press(move |s: &mut AppState, tx: &mut Tx| {
                s.close_panel();
                s.command_action(id, action, tx);
            })
        } else {
            row
        };
        row.child(text(label).font(field_font()).color(ui.foreground))
            .child(el().grow(1.0))
            .child(text(hint).font(type_::MONO_CAPTION).color(ui.muted))
    };
    let mac = cfg!(target_os = "macos");
    let body = col()
        .key("command-block-menu")
        .absolute(x, y)
        .w(width)
        .px(5.)
        .py(5.)
        .gap(2.)
        .modal(true, |s: &mut AppState| s.close_panel())
        .child(item(
            "command-previous",
            tr!(ui, "commands.previous"),
            if mac { "⌘ ↑" } else { "Ctrl Alt ↑" },
            Action::Navigate(Direction::Previous),
            state.command_available(id, Action::Navigate(Direction::Previous)),
        ))
        .child(item(
            "command-next",
            tr!(ui, "commands.next"),
            if mac { "⌘ ↓" } else { "Ctrl Alt ↓" },
            Action::Navigate(Direction::Next),
            state.command_available(id, Action::Navigate(Direction::Next)),
        ))
        .child(item(
            "command-copy",
            tr!(ui, "commands.copyCommand"),
            if mac {
                "⇧ ⌥ ⌘ C"
            } else {
                "Ctrl Shift Alt C"
            },
            Action::Copy(CopyKind::Command),
            state.command_available(id, Action::Copy(CopyKind::Command)),
        ))
        .child(item(
            "output-copy",
            tr!(ui, "commands.copyOutput"),
            if mac {
                "⇧ ⌥ ⌘ O"
            } else {
                "Ctrl Shift Alt O"
            },
            Action::Copy(CopyKind::Output),
            state.command_available(id, Action::Copy(CopyKind::Output)),
        ));
    Some(present(state, floating(ui, body, 11.), 0., -3.))
}
