//! Atomically persist only the latest complete workspace. fsync may take seconds on
//! slow volumes, so the Rune thread only replaces a pending value and signals the writer.
use crate::config::{AppConfig, FreezeSnapshot, RuntimeState};
use crate::terminal::{SharedWaker, wake};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

type Pending = Arc<Mutex<Option<(AppConfig, RuntimeState)>>>;

pub struct Storage {
    dir: PathBuf,
    pub initial: RuntimeState,
    pub initial_freeze: Result<Option<FreezeSnapshot>, String>,
    pending: Pending,
    signal: Option<mpsc::SyncSender<()>>,
    worker: Option<JoinHandle<()>>,
    errors: mpsc::Receiver<String>,
}

impl Storage {
    pub fn open(dir: &Path, waker: SharedWaker) -> Result<(AppConfig, Self), String> {
        let config_path = dir.join("config.json");
        let state_path = dir.join("state.json");
        let freeze_path = dir.join("freeze.json");
        let config = AppConfig::load_from(&config_path)
            .map_err(|e| tr!("config.read", path = config_path.display(), error = e))?;
        let initial = RuntimeState::load_from(&state_path)
            .map_err(|e| tr!("config.read", path = state_path.display(), error = e))?;
        let initial_freeze = FreezeSnapshot::load_from(&freeze_path)
            .map_err(|e| tr!("config.read", path = freeze_path.display(), error = e));
        let (signal, rx) = mpsc::sync_channel(1);
        let (report, errors) = mpsc::channel();
        let pending: Pending = Arc::default();
        let queue = pending.clone();
        let worker = thread::Builder::new()
            .name("retty-save".into())
            .spawn(move || {
                let mut previous = None;
                while rx.recv().is_ok() {
                    let Some((config, state)) = queue.lock().unwrap().take() else {
                        continue;
                    };
                    let result = (|| {
                        if previous.as_ref().is_none_or(|(c, _)| c != &config) {
                            config.save(&config_path)?;
                        }
                        if previous.as_ref().is_none_or(|(_, s)| s != &state) {
                            state.save(&state_path)?;
                        }
                        std::io::Result::Ok(())
                    })();
                    if let Err(e) = result {
                        previous = None;
                        let _ = report.send(tr!("config.save", error = e));
                        wake(&waker);
                    } else {
                        previous = Some((config, state));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok((
            config,
            Self {
                dir: dir.to_path_buf(),
                initial,
                initial_freeze,
                pending,
                signal: Some(signal),
                worker: Some(worker),
                errors,
            },
        ))
    }

    /// Atomically persists a `FreezeSnapshot` to `freeze.json`, refusing to overwrite a corrupted file.
    pub fn save_freeze(&self, snapshot: &FreezeSnapshot) -> Result<(), String> {
        let path = self.dir.join("freeze.json");
        let _ = FreezeSnapshot::load_from(&path)
            .map_err(|e| tr!("config.read", path = path.display(), error = e))?;
        snapshot
            .save(&path)
            .map_err(|e| tr!("config.save", error = e))
    }

    /// Archives a consumed or dismissed `freeze.json` to `freeze.last.json` so it will not re-trigger.
    pub fn archive_consumed_freeze(&self) -> Result<(), String> {
        let path = self.dir.join("freeze.json");
        let backup = self.dir.join("freeze.last.json");
        match std::fs::rename(&path, &backup) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            },
        }
    }

    pub fn save(&self, config: &AppConfig, state: RuntimeState) {
        *self.pending.lock().unwrap() = Some((config.clone(), state));
        if let Some(tx) = &self.signal {
            let _ = tx.try_send(());
        }
    }
    pub fn error(&self) -> Option<String> {
        self.errors.try_iter().last()
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        drop(self.signal.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
