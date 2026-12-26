//! Native system menu. Only counts and machine labels leave the window. No command
//! lines, terminal contents, forwarded URLs or file names go into system UI.
use crate::{AppState, app::Panel, i18n::Language, terminal::SessionStatus};
use rune::{AppHandle, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

#[derive(Default)]
pub struct StatusMenu {
    pub handle: Option<AppHandle<AppState>>,
    native: Option<Tray>,
    last: Option<Summary>,
    sampled_at: f64,
    failed: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct Summary {
    terminals: usize,
    servers: usize,
    unread: usize,
    attention: usize,
    unread_notifications: usize,
    network: Vec<(String, String, usize)>,
    language: Language,
}

impl Summary {
    fn read(state: &AppState) -> Self {
        use std::collections::{HashMap, HashSet};
        let mut terminals = 0;
        let mut online = HashSet::new();
        for session in &state.sessions {
            if matches!(session.status(), SessionStatus::Running) {
                terminals += 1;
                if let Some(page) = state.config.page(&session.page_id) {
                    online.insert(page.machine_id.as_str());
                }
            }
        }
        let mut servers = 0;
        let mut network = Vec::new();
        let mut mappings = HashMap::new();
        for f in state.forwards.list() {
            *mappings.entry(f.machine_id).or_insert(0) += 1;
        }
        let language = state.config.appearance.language;
        for m in &state.config.machines {
            let n = mappings.get(&m.id).copied().unwrap_or(0)
                + usize::from(state.shared_port(&m.id).is_some());
            if n > 0 {
                network.push((
                    m.id.clone(),
                    m.display_name(language.messages()).to_owned(),
                    n,
                ));
            }
            #[cfg(unix)]
            if state.hosts.connected(&m.id) {
                online.insert(&m.id);
            }
            if !m.is_local() && online.contains(m.id.as_str()) {
                servers += 1;
            }
        }
        #[cfg(unix)]
        let unread = state.inbox.unread();
        #[cfg(not(unix))]
        let unread = 0;
        let attention = state.attention_summary().map_or(0, |(_, count)| count);
        let unread_notifications = state.notify_center.unread_count();
        Self {
            terminals,
            servers,
            unread,
            attention,
            unread_notifications,
            network,
            language,
        }
    }

    fn items(&self) -> Vec<TrayItem> {
        let lang = self.language.messages();
        let channels: usize = self.network.iter().map(|(_, _, n)| n).sum();
        let label = tr!(@get lang,"tray.channels",channels=channels);
        let links = if channels == 0 {
            TrayItem::action("tools", label)
        } else {
            TrayItem::submenu(
                label,
                self.network.iter().map(|(id, name, n)| {
                    TrayItem::action(format!("server:{id}"), format!("{name}   ·   {n}"))
                }),
            )
        };
        let mut items = vec![
            TrayItem::action("open", tr!(@get lang,"tray.open")),
            TrayItem::action(
                "summary",
                tr!(@get lang,"tray.running",terminals=self.terminals,servers=self.servers),
            )
            .enabled(false),
            TrayItem::Separator,
            TrayItem::action("new_terminal", tr!(@get lang,"tray.newTerminal")),
            TrayItem::action("switcher", tr!(@get lang,"tray.switcher")),
        ];
        if self.attention > 0 {
            items.push(TrayItem::action(
                "next_attention",
                tr!(@get lang,"tray.nextAttention",count=self.attention),
            ));
        }
        items.push(TrayItem::action(
            "notifications",
            tr!(@get lang,"tray.notifications",unread=self.unread_notifications),
        ));
        #[cfg(unix)]
        items.push(TrayItem::action(
            "inbox",
            tr!(@get lang,"tray.inbox",unread=self.unread),
        ));
        items.extend([
            links,
            TrayItem::Separator,
            TrayItem::action("settings", tr!(@get lang,"settings.title")),
            TrayItem::action("help", tr!(@get lang,"tray.help")),
            TrayItem::action("docs", tr!(@get lang,"tray.docs")),
            TrayItem::Separator,
            TrayItem::action("quit", tr!(@get lang,"tray.quit")),
        ]);
        items
    }
}

impl AppState {
    fn tray_action(&mut self, action: &str, tx: &mut rune::Tx) {
        if action == "docs" {
            self.open_docs_url(tx);
            return;
        }
        // Bringing Retty to the foreground must not discard edits in an open form.
        if !matches!(self.panel, Panel::None) {
            return;
        }
        match action {
            "new_terminal" => self.add_terminal(),
            "switcher" => self.open_switcher(),
            "next_attention" => {
                self.jump_next_attention();
            }
            "notifications" => self.open_notifications(),
            "inbox" => self.open_inbox(),
            "settings" => self.open_settings(),
            "help" => self.open_help_settings(),
            "tools" => self.select_drawer_tab(crate::app::DrawerTab::Connections),
            _ => {
                if let Some(id) = action.strip_prefix("server:")
                    && self.config.machine(id).is_some()
                {
                    self.machine_tools(id);
                }
            }
        }
    }

    pub(crate) fn update_tray(&mut self, clock: f64, tx: &mut rune::Tx) -> bool {
        if self.tray.handle.is_none() {
            return false;
        }
        if !self.config.show_tray {
            self.tray.native = None;
            self.tray.last = None;
            self.tray.failed = false;
            return false;
        }
        if self.tray.failed {
            return false;
        }
        // Coalesce bursts of PTY output. One trailing sample captures the last
        // change, without a permanent refresh timer when the desktop is idle.
        let elapsed = clock - self.tray.sampled_at;
        if self.tray.last.is_some() && (0.0..0.5).contains(&elapsed) {
            tx.wake_after(std::time::Duration::from_secs_f64(0.501 - elapsed));
            return false;
        }
        self.tray.sampled_at = clock;
        let next = Summary::read(self);
        if self.tray.last.as_ref() == Some(&next) {
            return false;
        }
        let lang_changed = self
            .tray
            .last
            .as_ref()
            .is_some_and(|prev| prev.language != next.language);
        let items = next.items();
        let next_lang = next.language;
        self.tray.last = Some(next);
        if lang_changed && let Some(handle) = &self.tray.handle {
            let _ = handle.set_menu(crate::menu::build_items(next_lang));
        }
        if let Some(native) = &self.tray.native {
            native.set_menu(items);
            return false;
        }
        let spec = TraySpec::new("dev.retty.desktop", "Retty", status_icon())
            .tooltip("Retty")
            .menu_on_primary_click(true)
            .menu(items);
        let app = self.tray.handle.as_ref().unwrap().clone();
        match Tray::new(spec, move |event| match event {
            TrayEvent::Activate { token: Some(t) } => app.activate(t),
            TrayEvent::Activate { token: None } => app.open(),
            TrayEvent::Menu(id) if id == "quit" => app.quit(),
            TrayEvent::Menu(id) => {
                app.open();
                app.update(move |s, tx| s.tray_action(&id, tx));
            }
            _ => {}
        }) {
            Ok(native) => self.tray.native = Some(native),
            Err(error) => {
                self.tray.failed = true;
                self.warn(tr!("tray.failed", error = format_args!("{error:?}")));
                return true;
            }
        }
        false
    }
}

/// The app monogram, reduced to one ink for menu bars and system panels.
/// Ship exact 1× and 2× representations; macOS supplies template contrast.
fn status_icon() -> TrayIcon {
    let standard = TrayIcon::from_png(include_bytes!("../assets/tray-18.png"))
        .expect("the bundled Retty tray icon must be a valid PNG");
    let retina = TrayIcon::from_png(include_bytes!("../assets/tray-36.png"))
        .expect("the bundled Retty HiDPI tray icon must be a valid PNG");
    standard
        .with_representation(retina)
        .point_size(18., 18.)
        .template(cfg!(target_os = "macos"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_tray_icons_decode_at_both_scales() {
        drop(status_icon());
    }

    #[test]
    fn menu_reports_live_state_and_preserves_unsaved_edits() {
        let mut rt = rune::Runtime::new(
            AppState::with_config(Default::default()),
            |_, _| rune::el(),
            (800., 600.),
            rune::Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        assert_eq!(Summary::read(&rt.state).terminals, 0);
        rt.state.add_terminal();
        let summary = Summary::read(&rt.state);
        assert_eq!(
            (summary.terminals, summary.servers, summary.unread),
            (1, 0, 0)
        );
        let items = summary.items();
        #[cfg(unix)]
        assert!(items.iter().any(
            |item| matches!(item, TrayItem::Action { id, enabled: true, .. } if id == "inbox")
        ));
        for required in ["new_terminal", "switcher", "notifications", "help", "docs"] {
            assert!(
                items
                    .iter()
                    .any(|item| matches!(item, TrayItem::Action { id, enabled: true, .. } if id == required)),
                "missing tray action {required}"
            );
        }
        rt.update(|s, tx| s.tray_action("settings", tx));
        rt.state.form_field(0).text = "18".into();
        rt.update(|s, tx| s.tray_action("inbox", tx));
        assert!(matches!(rt.state.panel, Panel::Settings(_)));
        assert_eq!(rt.state.form_field(0).text, "18");
        rt.state.close_panel();
        rt.update(|s, tx| s.tray_action("help", tx));
        assert!(matches!(
            &rt.state.panel,
            Panel::Settings(f) if f.tab == crate::manage::SettingsTab::Help
        ));
        rt.state.close_panel();
        #[cfg(unix)]
        {
            rt.update(|s, tx| s.tray_action("inbox", tx));
            assert!(rt.state.inbox_open());
        }
        rt.update(|s, tx| s.tray_action("tools", tx));
        assert!(rt.state.connections_open());
        rt.update(|s, tx| s.tray_action("notifications", tx));
        assert!(rt.state.notifications_open());
        rt.update(|s, tx| s.tray_action("switcher", tx));
        assert!(matches!(rt.state.panel, Panel::Switcher { .. }));
        rt.state.close_panel();
        rt.update(|s, tx| s.tray_action("new_terminal", tx));
        assert_eq!(Summary::read(&rt.state).terminals, 2);
        // Headless runs never publish a status item.
        rt.state.config.show_tray = true;
        assert!(rt.state.tray.handle.is_none());
        assert!(rt.state.tray.native.is_none());
    }
}
