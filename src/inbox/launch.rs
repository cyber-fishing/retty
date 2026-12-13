//! Only pass a completed, still-present local receipt to the desktop.
//! Filesystem access and waiting for a selected launcher stay off the UI thread.
use super::{Event, Inbox, Phase, Record, TransferId, disk};
use crate::AppState;
use rune::{PathAction, Tx};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

#[cfg(target_os = "macos")]
const APPS: (&str, &str) = ("/Applications", "app");
#[cfg(not(target_os = "macos"))]
const APPS: (&str, &str) = ("/usr/share/applications", "desktop");

impl Inbox {
    pub fn choose_application(&self, id: TransferId, tx: &mut rune::Tx) {
        if self.received(id).is_none() {
            return;
        }
        tx.open_file(
            rune::FileDialogOptions {
                title: tr!("file.chooseApp").into(),
                directory: Some(APPS.0.into()),
                filters: vec![(tr!("file.chooseApp").into(), vec![APPS.1.into()])],
                confirm_label: Some(tr!("file.open").into()),
                add_to_recent: false,
                ..Default::default()
            },
            move |s: &mut AppState, choice, _| match choice {
                Ok(Some(app)) => s.inbox.with_file(id, move |root, file| {
                    run(root, &app, file).map(|()| Event::Opened(id))
                }),
                Ok(None) => {}
                Err(error) => {
                    s.notice = Some(tr!("file.openError", error = format_args!("{error:?}")))
                }
            },
        );
    }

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

    fn with_file(
        &self,
        id: TransferId,
        action: impl FnOnce(&Path, &Path) -> Result<Event, String> + Send + 'static,
    ) {
        let Some(record) = self.received(id).cloned() else {
            return;
        };
        let root = self.root.clone();
        let sender = self.sender("", Arc::default());
        std::thread::spawn(move || {
            // It may have been moved, replaced by a link, or edited in another app.
            // Check for a regular file, allowing edits without rehashing its contents.
            let event = match disk::open_receipt(&root, &record) {
                Ok(_) => action(&root, &record.path(&root)).unwrap_or_else(Event::Notice),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Event::Notice(tr!("inbox.moved").into())
                }
                Err(e) => Event::Notice(tr!("file.openError", error = e)),
            };
            sender.emit(event)
        });
    }

    pub fn request_path(&self, id: TransferId, action: PathAction) {
        self.with_file(id, move |_, _| Ok(Event::PathReady(id, action)));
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

fn launcher(application: &Path, file: &Path) -> Command {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-a").arg(application).arg("--");
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut cmd = {
        let mut command = Command::new("gio");
        command.arg("launch").arg(application);
        command
    };
    cmd.arg(file);
    cmd
}

fn run(root: &Path, app: &Path, file: &Path) -> Result<(), String> {
    let invalid = tr!("file.invalidApp");
    let app = app.canonicalize().map_err(|_| invalid)?;
    let root = root.canonicalize().map_err(|_| invalid)?;
    if app.starts_with(&root)
        || app.extension().and_then(|v| v.to_str()) != Some(APPS.1)
        || (cfg!(target_os = "macos") && !app.is_dir())
        || (!cfg!(target_os = "macos") && !app.is_file())
    {
        return Err(invalid.into());
    }
    if !file.symlink_metadata().is_ok_and(|m| m.is_file())
        || !file.canonicalize().is_ok_and(|p| p.starts_with(&root))
    {
        return Err(tr!("file.launchError").into());
    }
    let status = launcher(&app, file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| tr!("file.openError", error = e))?;
    if status.success() {
        Ok(())
    } else {
        Err(tr!("file.launchError").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn application_and_receipt_are_distinct_path_arguments() {
        let app = Path::new("/Applications/My App.app");
        let file = Path::new("/tmp/构建输出 /--report 'version 1'.txt");
        let cmd = launcher(app, file);
        let args = cmd.get_args().collect::<Vec<_>>();
        assert!(args.contains(&app.as_os_str()));
        assert_eq!(args.last().copied(), Some(file.as_os_str()));
    }
    #[test]
    fn received_file_cannot_itself_be_selected_as_an_application() {
        let d = tempfile::tempdir().unwrap();
        let app = d.path().join(format!("file.{}", APPS.1));
        std::fs::write(&app, []).unwrap();
        assert_eq!(
            run(d.path(), &app, &app).unwrap_err(),
            tr!("file.invalidApp")
        );
    }
}
