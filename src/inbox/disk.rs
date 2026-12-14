//! Disk operations for the desktop inbox. Remote filenames are never paths.
//! Completed files are published without clobbering an existing file, and only
//! acknowledged after the receipt and content have both been synced.
use super::{Record, Stop};
use retty_daemon::{Client, TransferId};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn private(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(tr!("inbox.folderType")));
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// Release the lock explicitly, even if another thread just forked a shell
/// which has not yet closed the descriptors it inherited. During a rapid
/// reconnect the previous download may also still be stopping.
struct PartialLock<'a>(&'a File);

impl<'a> PartialLock<'a> {
    fn acquire(file: &'a File, stop: &Stop) -> io::Result<Self> {
        let start = std::time::Instant::now();
        loop {
            stop.check()?;
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(fs::TryLockError::Error(e)) => return Err(e),
                Err(fs::TryLockError::WouldBlock) if start.elapsed().as_millis() < 500 => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        tr!("inbox.otherWindow"),
                    ));
                }
            }
        }
    }
}

impl Drop for PartialLock<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn load_record(path: &Path) -> io::Result<Record> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || metadata.len() > 16384 {
        return Err(io::Error::other(tr!("inbox.invalidRecord")));
    }
    let record: Record = serde_json::from_slice(&fs::read(path)?)?;
    record.file.validate()?;
    Ok(record)
}

pub fn list(root: &Path) -> Vec<Record> {
    let mut records = Vec::new();
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return records;
    }
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir())
                && let Ok(record) = load_record(&entry.path().join("receipt.json"))
                && record.dir(root) == entry.path()
            {
                records.push(record);
            }
        }
    }
    records
        .sort_by_key(|r| std::cmp::Reverse((r.received_at.unwrap_or(u64::MAX), r.file.created_at)));
    records
}

fn save(root: &Path, record: &Record) -> io::Result<()> {
    let dir = record.dir(root);
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut tmp, record)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join("receipt.json")).map_err(|e| e.error)?;
    File::open(dir)?.sync_all()
}

pub(super) fn open_receipt(root: &Path, record: &Record) -> io::Result<File> {
    let dir = record.dir(root);
    for component in [root, &dir, &dir.join("files")] {
        if !component.symlink_metadata()?.is_dir() {
            return Err(io::Error::other(tr!("inbox.folderChanged")));
        }
    }
    open_regular(&record.path(root))
}

/// A previous process may have committed the receipt before the server got
/// its ACK. The file may also have been moved or edited in the meantime.
pub fn verify(root: &Path, record: &Record) -> io::Result<()> {
    let mut data = open_receipt(root, record)?;
    let mut digest = Sha256::new();
    if data.metadata()?.len() != record.file.bytes
        || io::copy(&mut data, &mut digest)? != record.file.bytes
        || format!("{:x}", digest.finalize()) != record.file.sha256
    {
        return Err(io::Error::other(tr!("inbox.copyChanged")));
    }
    Ok(())
}

/// A server may withdraw an upload after a partial download. Delete only
/// unfinished state that still belongs to this exact offer. Never unlink a
/// finished file, even if the application was interrupted while publishing it.
pub fn discard_partial(root: &Path, record: &Record) -> io::Result<()> {
    let dir = record.dir(root);
    let data = dir.join("files");
    if !dir.try_exists()? {
        return Ok(());
    }
    if !root.symlink_metadata()?.is_dir()
        || !dir.symlink_metadata()?.is_dir()
        || !data.symlink_metadata()?.is_dir()
        || record.path(root).try_exists()?
    {
        return Err(io::Error::other(tr!("inbox.folderConflict")));
    }
    let part = dir.join("partial");
    let file = match open_regular(&part) {
        Ok(file) => Some(file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let _lock = file
        .as_ref()
        .map(|f| PartialLock::acquire(f, &Stop::default()))
        .transpose()?;
    let meta = dir.join("receipt.json");
    let old = load_record(&meta)?;
    if old.received_at.is_some() || old.file != record.file {
        return Err(io::Error::other(tr!("inbox.recordConflict")));
    }
    if file.is_some() {
        fs::remove_file(part)?;
    }
    let _ = fs::remove_file(dir.join("paused"));
    fs::remove_file(meta)?;
    let _ = fs::remove_dir(data);
    let _ = fs::remove_dir(dir);
    Ok(())
}

pub(super) fn partial_size(root: &Path, record: &Record) -> u64 {
    record
        .dir(root)
        .join("partial")
        .symlink_metadata()
        .map(|m| m.len().min(record.file.bytes))
        .unwrap_or_default()
}

pub(super) fn paused(root: &Path, record: &Record) -> Option<u64> {
    record
        .dir(root)
        .join("paused")
        .is_file()
        .then(|| partial_size(root, record))
}

fn create_marker(path: &Path) -> io::Result<()> {
    match OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => Ok(()),
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists && path.symlink_metadata()?.is_file() =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

pub(super) fn mark_read(root: &Path, id: TransferId) -> io::Result<()> {
    create_marker(&root.join(id.to_string()).join("read"))
}

/// A user pause sticks across window restarts. A network interruption has
/// no pause marker and is eligible for normal auto-resume.
pub(super) fn set_pause(root: &Path, record: &Record, pause: bool) -> io::Result<()> {
    let marker = record.dir(root).join("paused");
    if pause {
        // The last block may have committed before a pause reached the worker.
        let saved = load_record(&record.dir(root).join("receipt.json"))?;
        if saved.received_at.is_none() && saved.file == record.file && saved.host == record.host {
            create_marker(&marker)?;
        }
    } else if let Err(e) = fs::remove_file(marker)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e);
    }
    Ok(())
}

pub(super) fn receive(
    stop: &Stop,
    socket: &Path,
    root: &Path,
    mut record: Record,
    mut progress: impl FnMut(u64) -> io::Result<()>,
) -> io::Result<Record> {
    let file = &record.file;
    file.validate()?;
    private(root)?;
    let dir = record.dir(root);
    private(&dir)?;
    let data = dir.join("files");
    private(&data)?;
    let target = record.path(root);
    let tmp = dir.join("partial");
    let partial = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&tmp)?;
    if !partial.metadata()?.is_file() {
        return Err(io::Error::other(tr!("inbox.tempType")));
    }
    let _lock = PartialLock::acquire(&partial, stop)?;
    let mut part = &partial;
    let meta = dir.join("receipt.json");
    if meta.try_exists()? {
        let old = load_record(&meta)?;
        if old.file != *file {
            return Err(io::Error::other(tr!("inbox.idConflict")));
        }
        if old.received_at.is_some() {
            if target.try_exists()? {
                verify(root, &old)?;
                let _ = fs::remove_file(&tmp);
                return Ok(old);
            }
            record.received_at = None;
            save(root, &record)?;
            let _ = fs::remove_file(dir.join("read"));
        } else if old.host != record.host || old.machine != record.machine {
            save(root, &record)?;
        }
    } else {
        record.received_at = None;
        save(root, &record)?;
        File::open(root)?.sync_all()?;
    }
    let mut offset = part.metadata()?.len();
    if offset > file.bytes {
        part.set_len(0)?;
        offset = 0;
    }
    #[cfg(unix)]
    if let Ok(stats) = nix::sys::statvfs::statvfs(root)
        && (stats.blocks_available() as u128) * (stats.fragment_size() as u128)
            < (file.bytes - offset) as u128 + 16 * 1024 * 1024
    {
        return Err(io::Error::other(tr!("inbox.diskFull")));
    }
    let mut hash = Sha256::new();
    progress(offset)?;
    if offset > 0 {
        part.rewind()?;
        let mut buf = vec![0; 128 * 1024];
        loop {
            stop.check()?;
            let n = part.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
        }
    }
    stop.check()?;
    let client = Client::connect(socket)?;
    stop.register(client.shutdown_handle()?)?;
    client.download(file, offset, |chunk| {
        stop.check()?;
        part.write_all(chunk)?;
        hash.update(chunk);
        offset += chunk.len() as u64;
        progress(offset)
    })?;
    if offset != file.bytes || format!("{:x}", hash.finalize()) != file.sha256 {
        part.set_len(0)?;
        return Err(io::Error::other(tr!("inbox.verifyError")));
    }
    part.sync_all()?;
    stop.check()?;
    // A crash may land between publishing the file and recording receipt.
    if target.try_exists()? {
        use std::os::unix::fs::MetadataExt;
        let previous = target.symlink_metadata()?;
        let new = part.metadata()?;
        if !previous.is_file() || previous.ino() != new.ino() || previous.dev() != new.dev() {
            return Err(io::Error::other(tr!("inbox.targetExists")));
        }
    } else {
        fs::hard_link(&tmp, &target)?;
    }
    File::open(&data)?.sync_all()?;
    record.received_at = Some(now());
    save(root, &record)?;
    // A failed cleanup must not turn an already committed delivery into a
    // failed transfer. Both paths refer to the same verified inode.
    let _ = fs::remove_file(tmp);
    let _ = fs::remove_file(dir.join("paused"));
    Ok(record)
}

pub(super) fn open_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(tr!("inbox.moved")));
    }
    Ok(file)
}

/// Save a user-requested copy via a temporary file on the destination volume.
/// The native Save dialog handles confirmation of an existing output file.
pub fn export(source: &Path, target: &Path) -> io::Result<()> {
    if source == target {
        return Ok(());
    }
    let mut file = open_regular(source)?;
    let mut dst = tempfile::NamedTempFile::new_in(
        target
            .parent()
            .ok_or_else(|| io::Error::other(tr!("inbox.invalidDestination")))?,
    )?;
    io::copy(&mut file, &mut dst)?;
    dst.as_file().sync_all()?;
    dst.persist(target).map(|_| ()).map_err(|e| e.error)
}

pub fn remove(root: &Path, record: &Record) -> io::Result<()> {
    match root.symlink_metadata() {
        Ok(meta) if !meta.is_dir() => return Err(io::Error::other(tr!("inbox.folderChanged"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let dir = record.dir(root);
    match dir.symlink_metadata() {
        Ok(meta) if !meta.is_dir() => return Err(io::Error::other(tr!("inbox.folderChanged"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let data = dir.join("files");
    let remove_payload = match data.symlink_metadata() {
        Ok(meta) if !meta.is_dir() => return Err(io::Error::other(tr!("inbox.folderChanged"))),
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    if remove_payload {
        match fs::remove_file(record.path(root)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    for path in [
        dir.join("partial"),
        dir.join("paused"),
        dir.join("read"),
        dir.join("receipt.json"),
    ] {
        match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    // Leave anything the user put here untouched.
    let _ = fs::remove_dir(data);
    let _ = fs::remove_dir(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_childs_inherited_descriptor_does_not_prevent_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial");
        let first = File::create(&path).unwrap();
        let lock = PartialLock::acquire(&first, &Stop::default()).unwrap();
        let inherited = first.try_clone().unwrap();
        let next = File::open(&path).unwrap();
        assert!(matches!(next.try_lock(), Err(fs::TryLockError::WouldBlock)));
        drop(lock);
        drop(first);
        next.try_lock().unwrap();
        drop(inherited);
    }

    #[test]
    fn a_reconnecting_receiver_waits_for_the_previous_write_to_finish() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial");
        let first = File::create(&path).unwrap();
        first.try_lock().unwrap();
        let next = File::open(&path).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            first.unlock().unwrap();
        });
        let _lock = PartialLock::acquire(&next, &Stop::default()).unwrap();
        release.join().unwrap();
    }
}
