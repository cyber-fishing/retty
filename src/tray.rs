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
        Self {
            terminals,
            servers,
            unread,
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
        vec![
            TrayItem::action("open", tr!(@get lang,"tray.open")),
            TrayItem::action(
                "summary",
                tr!(@get lang,"tray.running",terminals=self.terminals,servers=self.servers),
            )
            .enabled(false),
            TrayItem::Separator,
            TrayItem::action("inbox", tr!(@get lang,"tray.inbox",unread=self.unread)),
            links,
            TrayItem::Separator,
            TrayItem::action("settings", tr!(@get lang,"settings.title")),
            TrayItem::action("quit", tr!(@get lang,"tray.quit")),
        ]
    }
}

impl AppState {
    fn tray_action(&mut self, action: &str) {
        // Bringing Retty to the foreground must not discard edits in an open form.
        if !matches!(self.panel, Panel::None) {
            return;
        }
        match action {
            "inbox" => self.open_inbox(),
            "settings" => self.open_settings(),
            "tools" => {
                if !self.tools_open {
                    self.toggle_tools();
                }
            }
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
        let items = next.items();
        self.tray.last = Some(next);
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
                app.update(move |s, _| s.tray_action(&id));
            }
            _ => {}
        }) {
            Ok(native) => self.tray.native = Some(native),
            Err(error) => {
                self.tray.failed = true;
                self.notice = Some(tr!("tray.failed", error = format_args!("{error:?}")));
                return true;
            }
        }
        false
    }
}

/// A small template glyph. The OS supplies contrast for the macOS menu bar.
/// Build it once at 2× with antialiased round joins, with no separate image decoder.
fn status_icon() -> TrayIcon {
    let mut rgba = Vec::with_capacity(36 * 36 * 4);
    for y in 0..36 {
        for x in 0..36 {
            let x = (x as f32 + 0.5) * 0.5;
            let y = (y as f32 + 0.5) * 0.5;
            let d = |ax: f32, ay: f32, bx: f32, by: f32| {
                let dx = bx - ax;
                let dy = by - ay;
                let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
                (x - ax - t * dx).hypot(y - ay - t * dy)
            };
            let line = d(4.75, 6., 7.5, 8.75)
                .min(d(7.5, 8.75, 4.75, 11.5))
                .min(d(9., 11.75, 13., 11.75));
            let edge = (((x - 9.).abs() - 5.3)
                .max(0.)
                .hypot(((y - 9.).abs() - 4.0).max(0.))
                - 2.25)
                .abs();
            let coverage = ((1.0 - line.min(edge)) * 2.).clamp(0., 1.);
            let ink = if cfg!(target_os = "macos") { 0 } else { 232 };
            rgba.extend([ink, ink, ink, (coverage * 255.).round() as u8]);
        }
    }
    TrayIcon::rgba(36, 36, rgba)
        .point_size(18., 18.)
        .template(cfg!(target_os = "macos"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn menu_reports_live_state_and_preserves_unsaved_edits() {
        let mut state = AppState::with_config(Default::default());
        assert_eq!(Summary::read(&state).terminals, 0);
        state.add_terminal();
        let summary = Summary::read(&state);
        assert_eq!(
            (summary.terminals, summary.servers, summary.unread),
            (1, 0, 0)
        );
        assert!(
            summary
                .items()
                .iter()
                .any(|item| matches!(item,TrayItem::Action{id,enabled:true,..} if id=="inbox"))
        );
        state.tray_action("settings");
        state.form_field(0).text = "18".into();
        state.tray_action("inbox");
        assert!(matches!(state.panel, Panel::Settings(_)));
        assert_eq!(state.form_field(0).text, "18");
        state.close_panel();
        state.tray_action("inbox");
        assert!(matches!(state.panel, Panel::Inbox));
        // Headless runs never publish a status item.
        state.config.show_tray = true;
        assert!(state.tray.handle.is_none());
        assert!(state.tray.native.is_none());
    }
}
