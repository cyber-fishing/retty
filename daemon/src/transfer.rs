//! The server keeps immutable, per-user copies until the desktop confirms
//! the exact transfer id and digest. No client can request an arbitrary path.
use crate::protocol::{RESPONSE_LIMIT, Request, Response, write_message};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub type TransferId = uuid::Uuid;
pub const MAX_FILE_SIZE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_QUEUE_SIZE: u64 = 2 * MAX_FILE_SIZE;
pub(crate) const MAX_ENTRIES: usize = 256;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Transfer {
    pub id: TransferId,
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    pub created_at: u64,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

impl Transfer {
    /// Restrict both ends to one visible filename component. This is also
    /// checked by the client, even when a remote daemon claims it is valid.
    pub fn check_name(name: &str) -> io::Result<()> {
        if name.trim().is_empty()
            || name.len() > 255
            || matches!(name, "." | "..")
            || name.contains(['/', '\\'])
            || name.chars().any(|c| {
                c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        {
            return Err(invalid("expected a safe UTF-8 file name"));
        }
        Ok(())
    }

    pub(crate) fn input_size(file: &File) -> io::Result<u64> {
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MAX_FILE_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file up to 4 GiB",
            ));
        }
        Ok(meta.len())
    }

    pub fn validate(&self) -> io::Result<()> {
        Self::check_name(&self.name)?;
        if self.bytes > MAX_FILE_SIZE
            || self.id.is_nil()
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(invalid("invalid file size, id or SHA-256"));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Queue {
    items: HashMap<TransferId, Transfer>,
    uploading: HashMap<TransferId, u64>,
    streams: HashMap<RawFd, UnixStream>,
    closing: bool,
}

pub(crate) struct Outbox {
    dir: PathBuf,
    queue: Mutex<Queue>,
    pub changed: watch::Sender<()>,
}

struct Active<'a>(&'a Outbox, RawFd);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.queue.lock().unwrap().streams.remove(&self.1);
    }
}

struct Reservation<'a> {
    outbox: &'a Outbox,
    id: TransferId,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.outbox.queue.lock().unwrap().uploading.remove(&self.id);
    }
}

fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

// Only remove names owned by the daemon. Preserve any user-added files and
// never follow a symlink that replaced an entry directory.
fn remove_copy(dir: &Path) -> io::Result<()> {
    if !dir.symlink_metadata()?.is_dir() {
        return Err(invalid("outbox entry is not a directory"));
    }
    for name in ["data", "transfer.json"] {
        if let Err(e) = fs::remove_file(dir.join(name))
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    let _ = fs::remove_dir(dir);
    Ok(())
}

impl Outbox {
    pub fn open(socket: &Path) -> Self {
        let dir = socket.with_added_extension("outbox");
        let mut queue = Queue::default();
        if dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            && let Ok(entries) = fs::read_dir(&dir)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    continue;
                }
                if name.to_string_lossy().starts_with(".upload-") {
                    // No competing uploader can own this private socket at startup.
                    let _ = remove_copy(&entry.path());
                    continue;
                }
                let Some(id) = name.to_str().and_then(|s| s.parse::<TransferId>().ok()) else {
                    continue;
                };
                let meta = entry.path().join("transfer.json");
                if meta
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= 4096)
                    && let Ok(data) = fs::read(meta)
                    && let Ok(item) = serde_json::from_slice::<Transfer>(&data)
                    && item.validate().is_ok()
                    && item.id == id
                    && entry
                        .path()
                        .join("data")
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file() && m.len() == item.bytes)
                {
                    queue.items.insert(id, item);
                }
            }
        }
        Self {
            dir,
            queue: Mutex::new(queue),
            changed: watch::channel(()).0,
        }
    }

    pub fn list(&self) -> Vec<Transfer> {
        let mut items: Vec<_> = self.queue.lock().unwrap().items.values().cloned().collect();
        items.sort_by_key(|t| (t.created_at, t.id));
        items
    }

    fn reserve(&self, bytes: u64) -> io::Result<Reservation<'_>> {
        if bytes > MAX_FILE_SIZE {
            return Err(invalid("file exceeds the 4 GiB limit"));
        }
        let mut queue = self.queue.lock().unwrap();
        let used: u64 = queue
            .items
            .values()
            .map(|f| f.bytes)
            .chain(queue.uploading.values().copied())
            .sum();
        if queue.items.len() + queue.uploading.len() >= MAX_ENTRIES || used + bytes > MAX_QUEUE_SIZE
        {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "outbox full (256 files or 8 GiB)",
            ));
        }
        let id = TransferId::new_v4();
        queue.uploading.insert(id, bytes);
        Ok(Reservation { outbox: self, id })
    }

    /// A service upgrade may stop an idle daemon, but must not cut off an
    /// independent CLI upload or an inbox-only connection mid-file.
    pub(crate) fn resume(&self) {
        self.queue.lock().unwrap().closing = false;
    }

    pub fn shutdown(&self, force: bool) -> io::Result<()> {
        let mut queue = self.queue.lock().unwrap();
        if !force && !queue.streams.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                "file transfer in progress",
            ));
        }
        queue.closing = true;
        for stream in queue.streams.values() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        Ok(())
    }

    fn register(&self, stream: &UnixStream) -> io::Result<Active<'_>> {
        let mut queue = self.queue.lock().unwrap();
        if queue.closing {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "daemon shutting down",
            ));
        }
        let fd = stream.as_raw_fd();
        queue.streams.insert(fd, stream.try_clone()?);
        Ok(Active(self, fd))
    }

    /// A transfer uses its own blocking worker and socket. Neither terminal
    /// input nor the async runtime waits behind file I/O.
    pub fn serve(&self, mut stream: UnixStream, request: Request) -> io::Result<()> {
        let _active = self.register(&stream)?;
        stream.set_nonblocking(false)?;
        let timeout = Some(Duration::from_secs(60));
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        let result = match request {
            Request::Offer { name, bytes } => {
                self.offer(&mut stream, name, bytes).map(Response::Queued)
            }
            Request::Fetch { id, offset, paced } => match self.fetch(id, offset) {
                Ok((data, item)) => {
                    let remaining = item.bytes - offset;
                    write_message(&mut stream, &Response::Queued(item), RESPONSE_LIMIT)?;
                    return crate::flow_control::send(data, &mut stream, remaining, paced);
                }
                Err(e) => Err(e),
            },
            _ => unreachable!(),
        };
        write_message(
            &mut stream,
            &result.unwrap_or_else(|e| Response::error(&e)),
            RESPONSE_LIMIT,
        )
    }

    fn offer(&self, stream: &mut UnixStream, name: String, bytes: u64) -> io::Result<Transfer> {
        Transfer::check_name(&name)?;
        let reservation = self.reserve(bytes)?;
        let id = reservation.id;
        if !self.dir.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)?;
        }
        if !self.dir.symlink_metadata()?.is_dir() {
            return Err(invalid("outbox directory is a symlink or file"));
        }
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        if let Ok(stats) = nix::sys::statvfs::statvfs(self.dir.as_path()) {
            let available = stats.blocks_available() as u128 * stats.fragment_size() as u128;
            let pending: u64 = self.queue.lock().unwrap().uploading.values().sum();
            if available < pending as u128 + 16 * 1024 * 1024 {
                return Err(io::Error::other("insufficient disk space for the outbox"));
            }
        }
        let tmp = tempfile::Builder::new()
            .prefix(".upload-")
            .tempdir_in(&self.dir)?;
        let mut data = private_file(&tmp.path().join("data"))?;
        write_message(stream, &Response::Ack, RESPONSE_LIMIT)?;
        let mut hasher = Sha256::new();
        let mut remaining = bytes;
        let mut buf = vec![0; 128 * 1024];
        while remaining > 0 {
            let n = remaining.min(buf.len() as u64) as usize;
            stream.read_exact(&mut buf[..n])?;
            data.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            remaining -= n as u64;
        }
        data.sync_all()?;
        let item = Transfer {
            id,
            name,
            bytes,
            sha256: format!("{:x}", hasher.finalize()),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        };
        let mut meta = private_file(&tmp.path().join("transfer.json"))?;
        serde_json::to_writer(&mut meta, &item)?;
        meta.sync_all()?;
        File::open(tmp.path())?.sync_all()?;
        fs::rename(tmp.path(), self.dir.join(id.to_string()))?;
        File::open(&self.dir)?.sync_all()?;
        {
            let mut queue = self.queue.lock().unwrap();
            queue.uploading.remove(&id);
            queue.items.insert(id, item.clone());
        }
        self.changed.send_replace(());
        Ok(item)
    }

    fn fetch(&self, id: TransferId, offset: u64) -> io::Result<(File, Transfer)> {
        let item = self
            .queue
            .lock()
            .unwrap()
            .items
            .get(&id)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "transfer no longer queued"))?;
        if offset > item.bytes {
            return Err(invalid("invalid resume offset"));
        }
        let mut data = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(self.dir.join(id.to_string()).join("data"))?;
        let meta = data.metadata()?;
        if !meta.is_file() || meta.len() != item.bytes {
            return Err(invalid("queued file has changed"));
        }
        data.seek(SeekFrom::Start(offset))?;
        Ok((data, item))
    }

    pub fn received(&self, id: TransferId, sha256: &str) -> io::Result<()> {
        let mut queue = self.queue.lock().unwrap();
        let Some(item) = queue.items.get(&id) else {
            return Ok(());
        };
        if item.sha256 != sha256 {
            return Err(invalid("digest does not match queued file"));
        }
        remove_copy(&self.dir.join(id.to_string()))?;
        queue.items.remove(&id);
        self.changed.send_replace(());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_upgrade_waits_and_forced_shutdown_unblocks_an_upload() {
        use crate::protocol::read_message;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let outbox = Arc::new(Outbox::open(&dir.path().join("daemon.sock")));
        let (server, mut client) = UnixStream::pair().unwrap();
        let worker = outbox.clone();
        let handle = std::thread::spawn(move || {
            worker.serve(
                server,
                Request::Offer {
                    name: "slow".into(),
                    bytes: 42,
                },
            )
        });
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let ack: Response = read_message(&mut client, RESPONSE_LIMIT).unwrap();
        assert!(matches!(ack, Response::Ack));
        assert_eq!(
            outbox.shutdown(false).unwrap_err().kind(),
            io::ErrorKind::ResourceBusy
        );
        outbox.shutdown(true).unwrap();
        let mut byte = [0];
        assert_eq!(client.read(&mut byte).unwrap(), 0);
        assert!(handle.join().unwrap().is_err());
        assert!(outbox.queue.lock().unwrap().uploading.is_empty());
        assert!(outbox.list().is_empty());
        assert!(outbox.register(&client).is_err());
    }

    #[test]
    fn queue_cleanup_does_not_erase_unrelated_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        fs::write(&path, "queued").unwrap();
        let other = dir.path().join("user");
        fs::write(&other, "preserve").unwrap();
        remove_copy(dir.path()).unwrap();
        assert!(!path.exists());
        assert_eq!(fs::read(other).unwrap(), b"preserve");
    }

    #[test]
    fn validate_names_and_limit_concurrent_uploads() {
        for bad in [
            "/etc/passwd",
            "..",
            ".",
            "a/b",
            "a\\b",
            "a\n",
            "a\u{202e}fdp",
            "  ",
        ] {
            assert!(Transfer::check_name(bad).is_err(), "{bad:?}");
        }
        Transfer::check_name("报告 v1.pdf").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let queue = Outbox::open(&dir.path().join("daemon.sock"));
        let _a = queue.reserve(MAX_FILE_SIZE).unwrap();
        let b = queue.reserve(MAX_FILE_SIZE).unwrap();
        assert!(queue.reserve(1).is_err());
        drop(b);
        assert!(queue.reserve(MAX_FILE_SIZE).is_ok());
        assert!(queue.reserve(MAX_FILE_SIZE + 1).is_err());
    }
}
