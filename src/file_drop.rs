//! Desktop file drops share the clipboard uploader, but keep a stronger job
//! identity so a late answer cannot enter a reconnected or replaced terminal.
use crate::paste::Payload;
use crate::upload::{Cancellation, Target};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const MAX_FILES: usize = 256;

#[derive(Debug)]
pub(crate) struct Completion {
    pub terminal: usize,
    pub input_version: u64,
    pub session: u64,
    pub job: u64,
    pub result: Result<String, String>,
}

pub(crate) struct Active {
    pub id: u64,
    pub session: u64,
    pub cancelled: bool,
    pub cancel: Cancellation,
}

impl Active {
    pub fn new(session: u64) -> Self {
        static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_JOB.fetch_add(1, Ordering::Relaxed),
            session,
            cancelled: false,
            cancel: Cancellation::default(),
        }
    }
}

/// Cheap enough for native hover filtering. Filesystem checks happen on the
/// worker, never while Rune is hit-testing a moving drag.
pub(crate) fn acceptable_paths(paths: &[PathBuf]) -> bool {
    !paths.is_empty()
        && paths.len() <= MAX_FILES
        && paths
            .iter()
            .all(|path| crate::paste::path_argument(path).is_ok())
}

/// Drops are regular files only, in the source's original order. Directories,
/// symlinks, non-UTF-8 names and files over the existing 4 GiB limit are
/// rejected. There is no automatic retry: another explicit drop is required.
pub(crate) fn prepare(
    files: Vec<PathBuf>,
    target: Option<Target>,
    cancel: &Cancellation,
) -> Result<String, String> {
    if files.is_empty() {
        return Err(tr!("upload.invalidFile").into());
    }
    if files.len() > MAX_FILES {
        return Err(tr!("upload.tooMany").into());
    }
    for file in &files {
        cancel.check()?;
        crate::upload::check_file(file)?;
        // Validate local arguments as well as remote responses before any
        // network traffic starts, making a multi-file preflight atomic.
        crate::paste::path_argument(Path::new(file))?;
    }
    Payload::Files(files).prepare_cancellable(target, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_paths_keep_order_and_shell_quote_special_characters() {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            "plain.txt",
            "space and 'quote'.png",
            "中文 $(not-a-command).txt",
        ]
        .map(|name| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"test").unwrap();
            path
        });
        let prepared = prepare(files.to_vec(), None, &Cancellation::default()).unwrap();
        let expected = files
            .iter()
            .map(|path| crate::paste::path_argument(path).unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(prepared, expected);
        assert!(prepared.contains("'\\''"));
        assert!(prepared.contains("中文 $(not-a-command)"));
        assert!(!prepared.ends_with(['\r', '\n']));
    }

    #[test]
    fn drop_preflight_rejects_directories_links_bad_counts_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        assert!(prepare(Vec::new(), None, &Cancellation::default()).is_err());
        assert!(
            prepare(
                vec![dir.path().to_path_buf()],
                None,
                &Cancellation::default()
            )
            .is_err()
        );
        let file = dir.path().join("file");
        std::fs::write(&file, b"test").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(prepare(vec![link], None, &Cancellation::default()).is_err());
        assert!(
            prepare(
                vec![file.clone(); MAX_FILES + 1],
                None,
                &Cancellation::default()
            )
            .is_err()
        );
        assert!(
            prepare(
                vec![PathBuf::from("relative")],
                None,
                &Cancellation::default()
            )
            .is_err()
        );
        let cancel = Cancellation::default();
        cancel.cancel();
        assert_eq!(
            prepare(vec![file], None, &cancel).unwrap_err(),
            tr!("upload.cancelled")
        );
    }

    #[test]
    fn hover_validation_does_not_touch_the_filesystem() {
        assert!(!acceptable_paths(&[]));
        assert!(acceptable_paths(&[PathBuf::from(
            "/not/read/during hover.png"
        )]));
        assert!(!acceptable_paths(&[PathBuf::from("relative")]));
        assert!(!acceptable_paths(&[PathBuf::from("/tmp/bad\nname")]));
        assert!(!acceptable_paths(&vec![
            PathBuf::from("/tmp/file");
            MAX_FILES + 1
        ]));
    }
}
