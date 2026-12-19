//! The desktop keeps only delivery receipts. Selected source paths are held by
//! the worker for the duration of the send, never written to the catalog.
use super::*;
use crate::{AppState, upload::Target};
use std::io::Read;

const HISTORY: usize = 256;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Delivery {
    #[serde(skip)]
    Sending,
    #[serde(skip)]
    Failed(String),
    Sent(String),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Dispatch {
    pub id: TransferId,
    pub name: String,
    pub machine: String,
    pub status: Delivery,
    pub time: u64,
}

pub(super) fn load(root: &Path) -> (Vec<Dispatch>, bool) {
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return (Vec::new(), false);
    }
    let path = root.join("sent.json");
    let file = match disk::open_regular(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return (Vec::new(), false),
        Err(_) => return (Vec::new(), true),
    };
    let records: Vec<Dispatch> = match serde_json::from_reader(file.take(4 * 1024 * 1024)) {
        Ok(records) => records,
        Err(_) => return (Vec::new(), true),
    };
    let valid = records
        .into_iter()
        .filter(|record| {
            let Delivery::Sent(path) = &record.status else {
                return false;
            };
            Transfer::check_name(&record.name).is_ok()
                && Path::new(path).is_absolute()
                && !path.chars().any(char::is_control)
        })
        .take(HISTORY)
        .collect();
    (valid, false)
}

impl AppState {
    /// Capture the exact machine and SSH master *before* entering the system
    /// picker. A tab switch or a reconnection must not redirect the selection.
    pub fn pick_delivery(&mut self, host: &str, tx: &mut rune::Tx) {
        let Some(machine) = self.config.machine(host).cloned() else {
            return;
        };
        let name = machine
            .display_name(self.appearance().language.messages())
            .to_owned();
        let control = self.hosts.control(host);
        tx.open_files(
            rune::FileDialogOptions {
                title: tr!("upload.choose", name = name),
                confirm_label: Some(tr!("upload.send").to_owned()),
                add_to_recent: false,
                ..Default::default()
            },
            move |state: &mut Self, selection, _| {
                let paths = match selection {
                    Ok(Some(paths)) if !paths.is_empty() => paths,
                    Err(error) => {
                        state.warn(tr!("file.dialogError", error = format_args!("{error:?}")));
                        return;
                    }
                    _ => return,
                };
                if state.config.machine(&machine.id) != Some(&machine)
                    || state.hosts.control(&machine.id) != control
                {
                    state.warn(tr!("upload.disconnected"));
                    return;
                }
                let target = if machine.is_local() {
                    None
                } else {
                    match Target::new(&machine, control) {
                        Ok(target) => Some(target),
                        Err(e) => {
                            state.warn(e);
                            return;
                        }
                    }
                };
                if let Err(issue) = state.inbox.send_files(&name, target, paths) {
                    state.warn(issue);
                }
            },
        );
    }
}

impl Inbox {
    pub(crate) fn send_files(
        &mut self,
        machine: &str,
        target: Option<Target>,
        files: Vec<PathBuf>,
    ) -> Result<(), String> {
        if files.is_empty() {
            return Ok(());
        }
        if files.len() > 256 {
            return Err(tr!("upload.tooMany").into());
        }
        let mut jobs = Vec::new();
        let mut pending = Vec::new();
        for path in files {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| Transfer::check_name(s).is_ok())
                .ok_or(tr!("upload.invalidFile"))?
                .to_owned();
            let id = TransferId::new_v4();
            pending.push(Dispatch {
                id,
                name: name.clone(),
                machine: machine.to_owned(),
                status: Delivery::Sending,
                time: disk::now(),
            });
            jobs.push((id, name, path));
        }
        let sender = self.sender("", Arc::default());
        std::thread::Builder::new()
            .name("retty-delivery".into())
            .spawn(move || {
                let mut failed = 0;
                for (id, name, source) in jobs {
                    let result = match &target {
                        Some(target) => target.send_file(&source, true).map(|(path, _)| path),
                        None => disk::open_regular(&source)
                            .and_then(|file| retty_daemon::cache::deliver(&name, file))
                            .map(|path| path.to_string_lossy().into_owned())
                            .map_err(|e| e.to_string()),
                    };
                    failed += usize::from(result.is_err());
                    sender.emit(Event::Sent(id, result));
                }
                sender.emit(Event::SentBatch { failed });
            })
            .map_err(|e| e.to_string())?;
        self.sent.splice(0..0, pending);
        self.clear_search();
        self.search_open = false;
        self.select(Filter::Sent);
        Ok(())
    }

    pub(super) fn complete_dispatch(&mut self, id: TransferId, result: Result<String, String>) {
        if let Some(record) = self.sent.iter_mut().find(|record| record.id == id) {
            record.status = match result {
                Ok(path) => Delivery::Sent(path),
                Err(e) => Delivery::Failed(e),
            };
            record.time = disk::now();
        }
    }

    pub(super) fn save_dispatches(&mut self) {
        let (mut sent, mut failed) = (0, 0);
        self.sent.retain(|entry| match entry.status {
            Delivery::Sending => true,
            Delivery::Sent(_) => {
                sent += 1;
                sent <= HISTORY
            }
            Delivery::Failed(_) => {
                failed += 1;
                failed <= HISTORY
            }
        });
        if !self.root.as_os_str().is_empty() && !self.sent_blocked && self.loading.is_none() {
            let records = self
                .sent
                .iter()
                .filter(|entry| matches!(entry.status, Delivery::Sent(_)))
                .cloned()
                .collect();
            self.enqueue(Change::Sent(records));
        }
    }

    pub fn matching_sent(&self) -> impl Iterator<Item = &Dispatch> {
        let query = self.query.text.trim().to_lowercase();
        self.sent.iter().filter(move |record| {
            (self.filter != Filter::Pending || matches!(record.status, Delivery::Sending))
                && (query.is_empty()
                    || record.name.to_lowercase().contains(&query)
                    || record.machine.to_lowercase().contains(&query))
        })
    }

    pub fn clearable_sent(&self) -> usize {
        self.matching_sent()
            .filter(|record| !matches!(record.status, Delivery::Sending))
            .count()
    }

    pub fn remove_sent(&mut self, id: TransferId) -> bool {
        let before = self.sent.len();
        self.sent
            .retain(|record| record.id != id || matches!(record.status, Delivery::Sending));
        if self.sent.len() == before {
            return false;
        }
        self.save_dispatches();
        true
    }

    pub fn remove_sent_ids(&mut self, ids: &[TransferId]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let before = self.sent.len();
        self.sent.retain(|record| {
            matches!(record.status, Delivery::Sending) || !ids.contains(&record.id)
        });
        let removed = before.saturating_sub(self.sent.len());
        if removed > 0 {
            self.save_dispatches();
        }
        removed
    }
}
