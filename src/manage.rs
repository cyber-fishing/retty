//! Managing machines, work pages and terminals: settings forms, renaming, restarting, dragging.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rune::{TextEdit, Tx};

use crate::app::{AppState, Panel};
use crate::config::Machine;
use crate::terminal::is_env_name;

pub const RENAME_FIELD: &str = "rename-field";

fn edit(text: impl Into<String>) -> TextEdit {
    let text = text.into();
    let mut edit = TextEdit::new(text.clone());
    edit.anchor = text.len();
    edit.focus = text.len();
    edit
}

/// Labels of the machine form's text fields, in order.
pub const MACHINE_FIELDS: [&str; 6] = ["名称", "主机", "用户", "端口", "密钥文件", "默认目录"];

/// Adding or editing an SSH machine.
pub struct MachineForm {
    /// The machine being edited; `None` adds a new one.
    pub id: Option<String>,
    pub fields: [TextEdit; 6],
    pub share_network: bool,
    pub error: Option<String>,
}

/// Labels of the page form's text fields, in order.
pub const PAGE_FIELDS: [&str; 4] = [
    "名称",
    "根目录",
    "环境变量（每行 KEY=VALUE）",
    "初始化命令（每行一条）",
];

/// Editing a work page's definition.
pub struct PageForm {
    pub page_id: String,
    pub fields: [TextEdit; 4],
    pub error: Option<String>,
}

fn parse_env(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("“{line}”缺少 ="))?;
        let key = key.trim().trim_start_matches("export ").trim();
        if !is_env_name(key) {
            return Err(format!("“{key}”不是合法的变量名"));
        }
        env.insert(key.to_owned(), value.trim().to_owned());
    }
    Ok(env)
}

impl AppState {
    /// The text field `index` of the open form (a scratch field once it closed).
    pub fn form_field(&mut self, index: usize) -> &mut TextEdit {
        match &mut self.panel {
            Panel::Machine(form) if index < form.fields.len() => &mut form.fields[index],
            Panel::Page(form) if index < form.fields.len() => &mut form.fields[index],
            _ => &mut self.scratch,
        }
    }

    pub fn close_panel(&mut self) {
        self.panel = Panel::None;
        self.focus_requested = true;
    }

    // ---- machines ------------------------------------------------------------------------

    pub fn open_machine_form(&mut self, id: Option<&str>) {
        let machine = id.and_then(|id| self.config.machine(id)).cloned();
        let form = match machine {
            Some(m) => MachineForm {
                id: Some(m.id.clone()),
                fields: [
                    edit(m.name.clone()),
                    edit(m.host.clone().unwrap_or_default()),
                    edit(m.user.clone().unwrap_or_default()),
                    edit(m.port.map(|port| port.to_string()).unwrap_or_default()),
                    edit(
                        m.identity_file
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    ),
                    edit(
                        m.cwd
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    ),
                ],
                share_network: m.share_network,
                error: None,
            },
            None => MachineForm {
                id: None,
                fields: std::array::from_fn(|_| edit("")),
                share_network: false,
                error: None,
            },
        };
        self.focus_requested = false;
        self.panel = Panel::Machine(Box::new(form));
    }

    pub fn toggle_form_share(&mut self) {
        if let Panel::Machine(form) = &mut self.panel {
            form.share_network = !form.share_network;
        }
    }

    /// Validates and saves the machine form. Returns whether it was saved.
    pub fn save_machine_form(&mut self) -> bool {
        let Panel::Machine(form) = &mut self.panel else {
            return false;
        };
        let value = |i: usize| form.fields[i].text.trim().to_owned();
        let existing = form
            .id
            .as_deref()
            .and_then(|id| self.config.machine(id))
            .cloned();
        let is_local = existing.as_ref().is_some_and(Machine::is_local);
        let host = value(1);
        if host.is_empty() && !is_local {
            form.error = Some("请填写主机地址".into());
            return false;
        }
        let port = match value(3) {
            text if text.is_empty() => None,
            text => match text.parse::<u16>() {
                Ok(port) if port > 0 => Some(port),
                _ => {
                    form.error = Some("端口应为 1–65535 的数字".into());
                    return false;
                }
            },
        };
        let name = match value(0) {
            name if name.is_empty() => host.clone(),
            name => name,
        };
        let optional = |text: String| (!text.is_empty()).then_some(text);
        let mut machine = existing.unwrap_or_else(|| Machine::ssh(&name, &host));
        machine.name = name;
        if !is_local {
            machine.host = Some(host);
            machine.user = optional(value(2));
            machine.port = port;
            machine.identity_file = optional(value(4)).map(PathBuf::from);
            machine.share_network = form.share_network;
        }
        machine.cwd = optional(value(5)).map(PathBuf::from);
        let id = machine.id.clone();
        let created = form.id.is_none();
        self.config.upsert_machine(machine);
        self.panel = Panel::None;
        if created {
            self.new_page(&id);
        } else {
            self.save();
        }
        self.focus_requested = true;
        true
    }

    /// Removes a remote machine, its pages and their terminals.
    pub fn delete_machine(&mut self, id: &str) {
        if self.config.machine(id).is_none_or(Machine::is_local) {
            return;
        }
        let pages: Vec<String> = self
            .config
            .pages_of(id)
            .map(|page| page.id.clone())
            .collect();
        for page in &pages {
            for terminal in self.page_view(page).tabs {
                self.close_terminal(terminal);
            }
            self.pages.remove(page);
        }
        self.config.remove_machine(id);
        self.forwards.close_machine(id);
        self.panel = Panel::None;
        let active = self.active_page_id();
        self.select_page(&active);
    }

    /// Turns network sharing on or off for a machine. Applies to terminals opened afterwards.
    pub fn toggle_share(&mut self, machine_id: &str) {
        let Some(mut machine) = self.config.machine(machine_id).cloned() else {
            return;
        };
        if machine.is_local() {
            return;
        }
        machine.share_network = !machine.share_network;
        let on = machine.share_network;
        let name = machine.name.clone();
        self.config.upsert_machine(machine);
        self.save();
        self.notice = Some(if on {
            format!("{name} 已开启本机网络共享，对之后新建的终端生效")
        } else {
            format!("{name} 已关闭本机网络共享，对之后新建的终端生效")
        });
    }

    // ---- pages ---------------------------------------------------------------------------

    pub fn open_page_settings(&mut self, page_id: &str) {
        let Some(page) = self.config.page(page_id).cloned() else {
            return;
        };
        let env: Vec<String> = page.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        self.focus_requested = false;
        self.panel = Panel::Page(Box::new(PageForm {
            page_id: page.id.clone(),
            fields: [
                edit(page.name.clone()),
                edit(page.cwd.display().to_string()),
                edit(env.join("\n")),
                edit(page.init.join("\n")),
            ],
            error: None,
        }));
    }

    pub fn save_page_form(&mut self) -> bool {
        let Panel::Page(form) = &mut self.panel else {
            return false;
        };
        let env = match parse_env(&form.fields[2].text) {
            Ok(env) => env,
            Err(error) => {
                form.error = Some(error);
                return false;
            }
        };
        let name = form.fields[0].text.trim().to_owned();
        if name.is_empty() {
            form.error = Some("名称不能为空".into());
            return false;
        }
        let cwd = form.fields[1].text.trim().to_owned();
        let init: Vec<String> = form.fields[3]
            .text
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
        let page_id = form.page_id.clone();
        if let Some(page) = self.config.pages.iter_mut().find(|page| page.id == page_id) {
            page.name = name;
            if !cwd.is_empty() {
                page.cwd = PathBuf::from(cwd);
            }
            page.env = env;
            page.init = init;
        }
        self.panel = Panel::None;
        self.focus_requested = true;
        self.save();
        true
    }

    pub fn move_page(&mut self, page_id: &str, delta: isize) {
        if self.config.move_page(page_id, delta) {
            self.save();
        }
    }

    pub fn start_rename(&mut self, page_id: &str, tx: &mut Tx) {
        let Some(page) = self.config.page(page_id) else {
            return;
        };
        let mut field = TextEdit::new(page.name.clone());
        field.anchor = 0;
        field.focus = page.name.len();
        self.focus_requested = false;
        self.renaming = Some((page_id.to_owned(), field));
        tx.focus(RENAME_FIELD, false);
    }

    pub fn rename_field(&mut self) -> &mut TextEdit {
        match &mut self.renaming {
            Some((_, field)) => field,
            None => &mut self.scratch,
        }
    }

    pub fn commit_rename(&mut self) {
        if let Some((page_id, field)) = self.renaming.take()
            && self.config.rename_page(&page_id, &field.text)
        {
            self.save();
        }
        self.focus_requested = true;
    }

    pub fn cancel_rename(&mut self) {
        self.renaming = None;
        self.focus_requested = true;
    }

    // ---- terminals -----------------------------------------------------------------------

    /// Starts a fresh terminal in place of an exited or lost one (same page, tab and side).
    pub fn restart_terminal(&mut self, id: usize) {
        let Some(old) = self.session(id) else { return };
        let page_id = old.page_id.clone();
        let cwd = old.cwd.clone();
        let size = old.size();
        let new_id = match self.spawn_terminal(&page_id, size, Some(cwd)) {
            Ok(new_id) => new_id,
            Err(error) => {
                self.notice = Some(error);
                return;
            }
        };
        if let Some(view) = self.pages.get_mut(&page_id) {
            for tab in &mut view.tabs {
                if *tab == id {
                    *tab = new_id;
                }
            }
            if view.active == Some(id) {
                view.active = Some(new_id);
            }
            if view.secondary == Some(id) {
                view.secondary = Some(new_id);
            }
        }
        if let Some(position) = self.sessions.iter().position(|session| session.id == id) {
            let mut old = self.sessions.remove(position);
            old.terminate();
        }
        self.focus_requested = true;
        self.save();
    }

    /// A tab dropped onto the terminal area: the right half makes it the right-hand terminal,
    /// the left half the main one.
    pub fn drop_tab(&mut self, id: usize, window_x: f32) {
        let page_id = self.active_page_id();
        let sidebar = if self.sidebar_open {
            crate::ui::SIDEBAR_WIDTH
        } else {
            0.0
        };
        let right = window_x > sidebar + self.main_width / 2.0;
        let Some(view) = self.pages.get_mut(&page_id) else {
            return;
        };
        if !view.tabs.contains(&id) {
            return;
        }
        if right {
            if view.active == Some(id) {
                // Moving the main terminal right: the previous right one (or another tab) takes
                // its place.
                view.active = view
                    .secondary
                    .or_else(|| view.tabs.iter().copied().find(|tab| *tab != id));
                if view.active.is_none() {
                    view.active = Some(id);
                    return;
                }
            }
            view.secondary = Some(id);
            self.focus_secondary = true;
        } else {
            if view.secondary == Some(id) {
                view.secondary = view.active.filter(|active| *active != id);
            }
            view.active = Some(id);
            self.focus_secondary = false;
        }
        self.focus_requested = true;
        self.save();
    }

    pub fn tab_has_bell(&self, id: usize) -> bool {
        let Some(session) = self.session(id) else {
            return false;
        };
        session.bell_count() > self.bells_seen.get(&id).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    fn state() -> AppState {
        let mut config = AppConfig {
            persist_sessions: false,
            ..AppConfig::default()
        };
        config.machines[0].shell = Some("/bin/sh".into());
        config.pages[0].cwd = std::env::temp_dir();
        AppState::with_config(config)
    }

    #[test]
    fn env_lines_parse_and_reject_bad_names() {
        let env = parse_env("A=1\n# comment\nexport B = two words\n\n").unwrap();
        assert_eq!(env.get("A").map(String::as_str), Some("1"));
        assert_eq!(env.get("B").map(String::as_str), Some("two words"));
        assert!(parse_env("1A=x").is_err());
        assert!(parse_env("novalue").is_err());
    }

    #[test]
    fn machine_form_validates_and_adds_a_machine_with_a_page() {
        let mut state = state();
        state.open_machine_form(None);
        assert!(!state.save_machine_form(), "host is required");
        state.form_field(1).text = "gpu.example".into();
        state.form_field(3).text = "abc".into();
        assert!(!state.save_machine_form(), "port must be a number");
        state.form_field(3).text = "2222".into();
        state.form_field(2).text = "me".into();
        state.toggle_form_share();
        assert!(state.save_machine_form());
        let machine = state
            .config
            .machines
            .iter()
            .find(|m| !m.is_local())
            .unwrap()
            .clone();
        assert_eq!(machine.name, "gpu.example");
        assert_eq!(machine.destination().as_deref(), Some("me@gpu.example"));
        assert_eq!(machine.port, Some(2222));
        assert!(machine.share_network);
        // A first page for the new machine is created and selected.
        assert_eq!(state.config.active_page().machine_id, machine.id);
        state.delete_machine(&machine.id);
        assert!(state.config.machine(&machine.id).is_none());
        assert!(state.config.active_page().machine_id == "local");
    }

    #[test]
    fn page_form_saves_root_env_and_init() {
        let mut state = state();
        let page = state.active_page_id();
        state.open_page_settings(&page);
        state.form_field(0).text = "Build".into();
        state.form_field(2).text = "BAD NAME=1".into();
        assert!(!state.save_page_form());
        state.form_field(2).text = "RETTY_TEST_VAR=hello".into();
        state.form_field(3).text = "echo INIT_$((1+1))\n".into();
        assert!(state.save_page_form());
        let page = state.config.page(&page).unwrap();
        assert_eq!(page.name, "Build");
        assert_eq!(
            page.env.get("RETTY_TEST_VAR").map(String::as_str),
            Some("hello")
        );
        assert_eq!(page.init, vec!["echo INIT_$((1+1))".to_owned()]);
    }
}
