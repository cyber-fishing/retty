//! Native application menu bar (`Retty` / `Terminal` / `Edit` / `View` / `Help`).
//!
//! Deliberately omits `key_equivalent` bindings so Rune's native menu never intercepts
//! terminal key encoding or customizable shortcuts managed in `src/app/input.rs`.

use rune::MenuItem;

use crate::app::{AppState, Panel};
use crate::i18n::Language;
use crate::manage::SettingsTab;

pub const DOCS_URL: &str = "https://isitlive.github.io/retty/";

impl AppState {
    pub fn open_help_settings(&mut self) {
        self.open_settings();
        if let Panel::Settings(form) = &mut self.panel {
            form.tab = SettingsTab::Help;
        }
    }

    pub fn open_shortcuts_settings(&mut self) {
        self.open_settings();
        if let Panel::Settings(form) = &mut self.panel {
            form.tab = SettingsTab::Shortcuts;
        }
    }

    pub(crate) fn open_docs_url(&mut self, tx: &mut rune::Tx) {
        if let Err(error) = tx.open_url(DOCS_URL) {
            self.warn(tr!("links.open", error = error));
        }
    }
}

fn item(
    title: &str,
    id: &str,
    menu: Option<&str>,
    action: fn(&mut AppState, &mut rune::Tx),
) -> MenuItem<AppState> {
    let entry = MenuItem::new(title, action).id(id);
    match menu {
        Some(name) => entry.menu(name),
        None => entry,
    }
}

pub fn build_items(language: Language) -> Vec<MenuItem<AppState>> {
    let lang = language.messages();
    let shell = tr!(@get lang, "menu.shell");
    let edit = tr!(@get lang, "menu.edit");
    let view = tr!(@get lang, "menu.view");
    let help = tr!(@get lang, "menu.help");

    vec![
        // App menu (macOS native app menu; omitted on non-macOS unless opted in)
        MenuItem::about(tr!(@get lang, "menu.about"), |s: &mut AppState, _| {
            s.open_help_settings()
        })
        .id("app-about"),
        item(
            tr!(@get lang, "settings.title"),
            "app-settings",
            None,
            |s, _| s.open_settings(),
        ),
        // Terminal / Shell menu
        item(
            tr!(@get lang, "terminal.add"),
            "shell-new-terminal",
            Some(shell),
            |s, _| s.add_terminal(),
        ),
        item(
            tr!(@get lang, "workspace.add"),
            "shell-new-page",
            Some(shell),
            |s, _| {
                let machine = s.config.active_page().machine_id.clone();
                s.new_page(&machine);
            },
        ),
        MenuItem::separator().menu(shell),
        item(
            tr!(@get lang, "split.right"),
            "shell-split-right",
            Some(shell),
            |s, _| s.split_right(),
        ),
        item(
            tr!(@get lang, "split.down"),
            "shell-split-down",
            Some(shell),
            |s, _| s.split_down(),
        ),
        item(
            tr!(@get lang, "split.create"),
            "shell-open-split",
            Some(shell),
            |s, _| s.open_split(),
        ),
        MenuItem::separator().menu(shell),
        item(
            tr!(@get lang, "switch.title"),
            "shell-quick-switch",
            Some(shell),
            |s, _| s.open_switcher(),
        ),
        item(
            tr!(@get lang, "freeze.command"),
            "shell-freeze-workspace",
            Some(shell),
            |s, _| s.begin_workspace_freeze(),
        ),
        item(
            tr!(@get lang, "terminal.close"),
            "shell-close-terminal",
            Some(shell),
            |s, _| s.close_focused(),
        ),
        // Edit menu
        item(
            tr!(@get lang, "terminal.copy"),
            "edit-copy",
            Some(edit),
            |s, tx| {
                if let Some(id) = s.focused_id() {
                    s.copy_selection_of(id, tx);
                }
            },
        ),
        item(
            tr!(@get lang, "terminal.copyScreen"),
            "edit-copy-screen",
            Some(edit),
            |s, tx| {
                if let Some(id) = s.focused_id() {
                    s.copy_screen_of(id, tx);
                }
            },
        ),
        item(
            tr!(@get lang, "terminal.paste"),
            "edit-paste",
            Some(edit),
            |s, tx| {
                if let Some(id) = s.focused_id() {
                    s.paste_from_clipboard_into(id, tx);
                }
            },
        ),
        item(
            tr!(@get lang, "menu.selectAll"),
            "edit-select-all",
            Some(edit),
            |s, _| s.select_all(),
        ),
        MenuItem::separator().menu(edit),
        item(
            tr!(@get lang, "search.title"),
            "edit-find",
            Some(edit),
            |s, tx| s.open_search(tx),
        ),
        item(
            tr!(@get lang, "shortcuts.clearHistory"),
            "edit-clear",
            Some(edit),
            |s, _| {
                s.clear_history();
            },
        ),
        // View menu
        item(
            tr!(@get lang, "sidebar.toggle"),
            "view-sidebar",
            Some(view),
            |s, _| {
                s.sidebar_open = !s.sidebar_open;
                s.save();
            },
        ),
        item(
            tr!(@get lang, "tools.toggle"),
            "view-tools",
            Some(view),
            |s, _| s.toggle_tools(),
        ),
        item(
            tr!(@get lang, "notify.openDrawer"),
            "view-notifications",
            Some(view),
            |s, _| {
                s.open_notifications();
            },
        ),
        item(
            tr!(@get lang, "notify.nextAttention"),
            "view-next-attention",
            Some(view),
            |s, _| {
                s.jump_next_attention();
            },
        ),
        #[cfg(unix)]
        item(
            tr!(@get lang, "inbox.title"),
            "view-inbox",
            Some(view),
            |s, _| s.open_inbox(),
        ),
        MenuItem::separator().menu(view),
        item(
            tr!(@get lang, "settings.larger"),
            "view-zoom-in",
            Some(view),
            |s, _| s.zoom(1.0),
        ),
        item(
            tr!(@get lang, "settings.smaller"),
            "view-zoom-out",
            Some(view),
            |s, _| s.zoom(-1.0),
        ),
        item(
            tr!(@get lang, "menu.zoomReset"),
            "view-zoom-reset",
            Some(view),
            |s, _| s.zoom(0.0),
        ),
        // Help menu
        item(
            tr!(@get lang, "menu.iconGuide"),
            "help-icons",
            Some(help),
            |s, _| {
                s.open_help_settings();
            },
        ),
        item(
            tr!(@get lang, "settings.shortcuts"),
            "help-shortcuts",
            Some(help),
            |s, _| {
                s.open_shortcuts_settings();
            },
        ),
        MenuItem::separator().menu(help),
        item(
            tr!(@get lang, "menu.docs"),
            "help-docs",
            Some(help),
            |s, tx| s.open_docs_url(tx),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn native_menu_has_unique_ids_in_both_languages_and_opens_help_and_shortcuts() {
        for lang in [Language::Chinese, Language::English] {
            let items = build_items(lang);
            let mut ids = HashSet::new();
            for item in &items {
                if item.item_id().is_empty() {
                    continue;
                }
                assert!(
                    ids.insert(item.item_id().to_owned()),
                    "duplicate menu id {:?} for {lang:?}",
                    item.item_id()
                );
            }
            assert!(ids.contains("app-about"));
            assert!(ids.contains("help-icons"));
            assert!(ids.contains("help-docs"));
            assert!(ids.contains("edit-copy-screen"));
            assert!(ids.contains("shell-new-terminal"));
        }

        let mut state = AppState::with_config(Default::default());
        state.open_help_settings();
        assert!(matches!(
            &state.panel,
            Panel::Settings(form) if form.tab == SettingsTab::Help
        ));
        state.close_panel();
        state.open_shortcuts_settings();
        assert!(matches!(
            &state.panel,
            Panel::Settings(form) if form.tab == SettingsTab::Shortcuts
        ));
    }
}
