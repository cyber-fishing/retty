use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub host: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<PathBuf>,
}

impl Machine {
    pub fn local() -> Self {
        Self {
            id: "local".into(),
            name: "Local machine".into(),
            host: None,
            user: None,
            port: None,
            identity_file: None,
        }
    }

    pub fn destination(&self) -> Option<String> {
        self.host.as_ref().map(|host| match self.user.as_deref() {
            Some(user) if !user.is_empty() => format!("{user}@{host}"),
            _ => host.clone(),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkPage {
    pub id: String,
    pub name: String,
    pub machine_id: String,
    pub cwd: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub machines: Vec<Machine>,
    pub pages: Vec<WorkPage>,
    pub active_page_id: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            machines: vec![Machine::local()],
            pages: vec![WorkPage {
                id: "page-1".into(),
                name: "General".into(),
                machine_id: "local".into(),
                cwd: home_dir(),
            }],
            active_page_id: "page-1".into(),
        }
    }
}

impl AppConfig {
    pub fn load() -> (Self, PathBuf) {
        let path = config_path();
        let mut config = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        config.repair();
        (config, path)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let temporary = path.with_extension("json.tmp");
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temporary, path)
    }

    fn repair(&mut self) {
        if self.machines.is_empty() {
            self.machines.push(Machine::local());
        }
        self.pages.retain(|page| {
            self.machines.iter().any(|machine| machine.id == page.machine_id)
        });
        if self.pages.is_empty() {
            let machine = self.machines.first().expect("machine was repaired");
            self.pages.push(WorkPage {
                id: "page-1".into(),
                name: "General".into(),
                machine_id: machine.id.clone(),
                cwd: home_dir(),
            });
        }
        if !self.pages.iter().any(|page| page.id == self.active_page_id) {
            self.active_page_id.clone_from(&self.pages[0].id);
        }
    }

    pub fn machine(&self, id: &str) -> Option<&Machine> {
        self.machines.iter().find(|machine| machine.id == id)
    }

    pub fn page(&self, id: &str) -> Option<&WorkPage> {
        self.pages.iter().find(|page| page.id == id)
    }

    pub fn new_page(&mut self) -> String {
        let number = self.pages.iter().filter(|page| page.machine_id == "local").count() + 1;
        let id = unique_id("page");
        self.pages.push(WorkPage {
            id: id.clone(),
            name: format!("Work page {number}"),
            machine_id: self.machines[0].id.clone(),
            cwd: home_dir(),
        });
        self.active_page_id.clone_from(&id);
        id
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("RETTY_CONFIG") {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("retty").join("config.json")
}

pub fn unique_id(prefix: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{prefix}-{millis}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_has_a_local_machine_and_page() {
        let config = AppConfig::default();
        assert_eq!(config.machines, vec![Machine::local()]);
        assert_eq!(config.pages.len(), 1);
        assert_eq!(config.pages[0].machine_id, "local");
    }

    #[test]
    fn machine_builds_an_ssh_destination() {
        let mut machine = Machine::local();
        machine.host = Some("example.test".into());
        machine.user = Some("dev".into());
        assert_eq!(machine.destination().as_deref(), Some("dev@example.test"));
    }
}
