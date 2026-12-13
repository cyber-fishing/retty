//! Desktop uploads. Clipboard files expire separately from files explicitly
//! addressed to the agent. No partial file is ever listed by `retty inbox`.
use crate::{MAX_FILE_SIZE, Transfer, TransferId};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const TTL: Duration = Duration::from_secs(24 * 60 * 60);
const CACHE_LIMIT: u64 = 2 * MAX_FILE_SIZE;

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn private_dir(path: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let meta = path.symlink_metadata()?;
            if !meta.is_dir() || meta.uid() != nix::unistd::Uid::effective().as_raw() {
                return Err(invalid("expected a private Retty directory"));
            }
            if meta.mode() & 0o077 != 0 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn root() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.to_str().is_some_and(|s| !s.chars().any(char::is_control)))
        .ok_or_else(|| invalid("set HOME to an absolute UTF-8 path"))?;
    let root = home.join(".retty");
    private_dir(&root)?;
    Ok(root)
}

#[derive(Serialize)]
pub(crate) struct Delivery {
    id: TransferId,
    pub path: PathBuf,
    pub bytes: u64,
    received_at: u64,
}

// Only Retty-owned UUID directories are candidates for expiration. Ignore
// links and foreign children. Don't recursively delete arbitrary directories.
fn scan(dir: &Path, expire: bool, now: SystemTime) -> io::Result<Vec<Delivery>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(id) = entry.file_name().to_string_lossy().parse::<TransferId>() else {
            continue;
        };
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let created = entry.metadata()?.modified()?;
        let stale = expire && now.duration_since(created).is_ok_and(|age| age > TTL);
        for file in fs::read_dir(entry.path())? {
            let file = file?;
            if !file.file_type()?.is_file() {
                continue;
            }
            if stale {
                fs::remove_file(file.path())?;
                continue;
            }
            if file
                .file_name()
                .to_str()
                .is_some_and(|name| Transfer::check_name(name).is_ok())
            {
                result.push(Delivery {
                    id,
                    path: file.path(),
                    bytes: file.metadata()?.len(),
                    received_at: created
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                });
            }
        }
        if stale {
            let _ = fs::remove_dir(entry.path());
        }
    }
    Ok(result)
}

pub(crate) fn inbox() -> io::Result<Vec<Delivery>> {
    let dir = root()?.join("inbox");
    private_dir(&dir)?;
    let mut list = scan(&dir, false, SystemTime::now())?;
    list.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.received_at));
    Ok(list)
}

/// Upload tools receive a generated ASCII leaf, never the original filename.
pub(crate) fn stage() -> io::Result<PathBuf> {
    stage_in(&root()?)
}

fn stage_in(base: &Path) -> io::Result<PathBuf> {
    let dir = base.join("staging");
    private_dir(&dir)?;
    let lock = File::open(&dir)?;
    lock.lock()?;
    scan(&dir, true, SystemTime::now())?;
    let dest = dir.join(TransferId::new_v4().to_string());
    fs::DirBuilder::new().mode(0o700).create(&dest)?;
    Ok(dest.join("upload"))
}

fn staged_file(base: &Path, id: TransferId) -> io::Result<PathBuf> {
    let parent = base.join("staging");
    private_dir(&parent)?;
    let dir = parent.join(id.to_string());
    if !dir.symlink_metadata()?.is_dir() {
        return Err(invalid("invalid staging directory"));
    }
    Ok(dir.join("upload"))
}

pub(crate) fn discard(id: TransferId) -> io::Result<()> {
    let path = staged_file(&root()?, id)?;
    match fs::remove_file(&path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::remove_dir(path.parent().unwrap())
}

pub fn put(name: &str, input: impl Read) -> io::Result<PathBuf> {
    store(&root()?, name, false, input, None, None)
}

/// Local desktop delivery uses the same inbox as the installed agent CLI.
pub fn deliver(name: &str, source: File) -> io::Result<PathBuf> {
    Transfer::input_size(&source)?;
    store(&root()?, name, true, source, None, None)
}

pub(crate) fn receive(
    name: &str,
    inbox: bool,
    from: Option<TransferId>,
    sha256: Option<&str>,
) -> io::Result<PathBuf> {
    store(&root()?, name, inbox, io::stdin().lock(), from, sha256)
}

fn store(
    base: &Path,
    name: &str,
    inbox: bool,
    mut input: impl Read,
    from: Option<TransferId>,
    sha256: Option<&str>,
) -> io::Result<PathBuf> {
    Transfer::check_name(name)?;
    if from.is_some() && sha256.is_none() {
        return Err(invalid("a staged file requires --sha256"));
    }
    let path = match from {
        Some(id) => staged_file(base, id)?,
        None => stage_in(base)?,
    };
    let staging = path.parent().unwrap();
    let result = (|| {
        let mut file = if from.is_some() {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                .open(&path)?;
            if file.metadata()?.nlink() != 1 {
                return Err(invalid("expected a private file"));
            }
            Transfer::input_size(&file)?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file
        } else {
            use std::io::Seek;
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            let n = io::copy(&mut (&mut input).take(MAX_FILE_SIZE + 1), &mut file)?;
            if n > MAX_FILE_SIZE {
                return Err(invalid("file exceeds 4 GiB"));
            }
            file.rewind()?;
            file
        };
        let bytes = Transfer::input_size(&file)?;
        if let Some(expected) = sha256 {
            let mut hash = Sha256::new();
            if io::copy(&mut file, &mut hash)? != bytes
                || format!("{:x}", hash.finalize()) != expected
            {
                return Err(invalid("upload SHA-256 mismatch"));
            }
        }
        file.sync_all()?;
        let dir = base.join(if inbox { "inbox" } else { "cache" });
        private_dir(&dir)?;
        // Count and publish under one lock, without blocking other uploads on network I/O.
        let lock = File::open(&dir)?;
        lock.lock()?;
        if !inbox {
            let used = scan(&dir, true, SystemTime::now())?
                .iter()
                .fold(0u64, |n, f| n.saturating_add(f.bytes));
            if used.saturating_add(bytes) > CACHE_LIMIT {
                return Err(invalid("Retty cache is full"));
            }
        }
        let dest = dir.join(TransferId::new_v4().to_string());
        fs::DirBuilder::new().mode(0o700).create(&dest)?;
        let target = dest.join(name);
        if let Err(e) = fs::rename(&path, &target) {
            let _ = fs::remove_dir(dest);
            return Err(e);
        }
        Ok(target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&path);
    }
    let _ = fs::remove_dir(staging);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_cache_expires_only_its_own_files() {
        let tmp = tempfile::tempdir().unwrap();
        let path = store(tmp.path(), "image '1'.png", false, &b"png"[..], None, None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"png");
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        let dir = tmp.path().join("cache");
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        let foreign = dir.join("notes");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("keep"), "test").unwrap();
        scan(&dir, true, SystemTime::now() + TTL + Duration::from_secs(1)).unwrap();
        assert!(!path.exists());
        assert!(foreign.join("keep").exists());
        assert!(store(tmp.path(), "../escape", false, io::empty(), None, None).is_err());
    }

    #[test]
    fn unverified_uploads_and_links_cannot_be_published() {
        let tmp = tempfile::tempdir().unwrap();
        let file = stage_in(tmp.path()).unwrap();
        let id = file
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        fs::write(&file, b"truncated").unwrap();
        assert!(store(tmp.path(), "a", true, io::empty(), Some(id), Some("bad")).is_err());
        assert!(!file.exists());
        assert!(!tmp.path().join("inbox").exists());
        std::os::unix::fs::symlink(tmp.path(), tmp.path().join("cache")).unwrap();
        assert!(store(tmp.path(), "x", false, io::empty(), None, None).is_err());
    }
}
