//! Serialize small file mutations in click order, including fast pause-resume
//! sequences. A full disk or a slow unlink must not stop terminal input.
use super::{Event, Record, Sender, TransferId, disk};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

pub(super) enum Change {
    Sent(Vec<super::Dispatch>),
    Read(Vec<TransferId>),
    Pause(Record, bool),
    Discard(Vec<Record>),
    Remove(Record),
    RemoveMany(Vec<Record>),
}

pub(super) struct Changes {
    tx: Option<mpsc::Sender<Change>>,
    worker: Option<JoinHandle<()>>,
}

impl Changes {
    pub(super) fn new(root: PathBuf, sender: Sender) -> Self {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            for change in rx {
                match change {
                    Change::Sent(records) => {
                        if let Err(e) = disk::private(&root).and_then(|()| {
                            crate::config::write_json(&root.join("sent.json"), &records)
                        }) {
                            sender.emit(Event::Notice(tr!("upload.saveFailed", error = e)));
                        }
                    }
                    Change::Read(ids) => {
                        let mut error = None;
                        for id in ids {
                            if let Err(e) = disk::mark_read(&root, id) {
                                error = Some(e);
                            }
                        }
                        if let Some(e) = error {
                            sender.emit(Event::Notice(tr!("inbox.readStateError", error = e)));
                        }
                    }
                    Change::Pause(record, pause) => {
                        if let Err(e) = disk::set_pause(&root, &record, pause) {
                            sender.emit(Event::Notice(tr!("inbox.pauseStateError", error = e)));
                        }
                    }
                    Change::Discard(records) => {
                        for record in records {
                            let _ = disk::discard_partial(&root, &record);
                        }
                    }
                    Change::Remove(record) => {
                        let partial = record.received_at.is_none();
                        let result = if partial {
                            disk::discard_partial(&root, &record)
                        } else {
                            disk::remove(&root, &record)
                        };
                        sender.emit(Event::Removed {
                            id: record.file.id,
                            partial,
                            result,
                        });
                    }
                    Change::RemoveMany(records) => {
                        let mut removed = Vec::with_capacity(records.len());
                        let mut failed = Vec::new();
                        for record in records {
                            let partial = record.received_at.is_none();
                            let result = if partial {
                                disk::discard_partial(&root, &record)
                            } else {
                                disk::remove(&root, &record)
                            };
                            match result {
                                Ok(()) => removed.push((record.file.id, partial)),
                                Err(e) => failed.push((record.file.id, e.to_string())),
                            }
                        }
                        sender.emit(Event::RemovedMany { removed, failed });
                    }
                }
            }
        });
        Self {
            tx: Some(tx),
            worker: Some(worker),
        }
    }

    pub(super) fn enqueue(&self, change: Change) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(change);
        }
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
