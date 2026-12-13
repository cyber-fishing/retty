//! Atomically persist only the latest complete workspace. fsync may take seconds on
//! slow volumes, so the Rune thread only replaces a pending value and signals the writer.
use crate::config::{AppConfig, RuntimeState};
use crate::terminal::{SharedWaker, wake};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

type Pending = Arc<Mutex<Option<(AppConfig, RuntimeState)>>>;

pub struct Storage {
    pub initial: RuntimeState,
    pending: Pending,
    signal: Option<mpsc::SyncSender<()>>,
    worker: Option<JoinHandle<()>>,
    errors: mpsc::Receiver<String>,
}

impl Storage {
    pub fn open(dir: &Path, waker: SharedWaker) -> Result<(AppConfig, Self), String> {
        let config_path = dir.join("config.json");
        let state_path = dir.join("state.json");
        let config = AppConfig::load_from(&config_path)
            .map_err(|e| tr!("config.read", path = config_path.display(), error = e))?;
        let initial = RuntimeState::load_from(&state_path)
            .map_err(|e| tr!("config.read", path = state_path.display(), error = e))?;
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
                initial,
                pending,
                signal: Some(signal),
                worker: Some(worker),
                errors,
            },
        ))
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
