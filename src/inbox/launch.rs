//! Only pass a completed, still-present local receipt to the desktop.
//! Check receipt paths in the background before opening or revealing them.
use super::{Event, Inbox, Phase, Record, TransferId, disk};
use rune::{PathAction, Tx};
use std::sync::Arc;

impl Inbox {
    fn received(&self, id: TransferId) -> Option<&Record> {
        if self.removing(id) {
            return None;
        }
        self.entries
            .iter()
            .find(|e| {
                e.record.file.id == id
                    && e.phase == Phase::Received
                    && e.record.received_at.is_some()
            })
            .map(|e| &e.record)
    }

    pub fn request_path(&self, id: TransferId, action: PathAction) {
        let Some(record) = self.received(id).cloned() else {
            return;
        };
        let root = self.root.clone();
        let sender = self.sender("", Arc::default());
        std::thread::spawn(move || {
            // It may have been moved, replaced by a link, or edited in another app.
            // Check for a regular file, allowing edits without rehashing its contents.
            let event = match disk::open_receipt(&root, &record) {
                Ok(_) => Event::PathReady(id, action),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Event::Notice(tr!("inbox.moved").into())
                }
                Err(e) => Event::Notice(tr!("file.openError", error = e)),
            };
            sender.emit(event)
        });
    }

    pub(super) fn dispatch_path(
        &mut self,
        id: TransferId,
        action: PathAction,
        tx: &mut Tx,
    ) -> Result<(), String> {
        let Some(record) = self.received(id) else {
            return Ok(());
        };
        let file = record.path(&self.root);
        match action {
            PathAction::Open => tx
                .open_path(file)
                .map_err(|e| tr!("file.openError", error = e))?,
            PathAction::Reveal => tx
                .reveal_path(file)
                .map_err(|e| tr!("file.revealError", error = e))?,
        }
        self.mark_read(id);
        Ok(())
    }
}
