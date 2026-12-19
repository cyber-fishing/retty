//! Scratchpad Markdown notes and bundled local/remote images owned by the daemon.
//!
//! Agents submit notes via `retty note` (stdin or `--file`). Referenced local
//! image files are validated, streamed over the daemon socket without base64
//! JSON inflation, persisted under `<socket>.notes/`, and pushed live to every
//! watching desktop client.

use crate::protocol::{RESPONSE_LIMIT, Response, SessionId, write_message};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub type NoteId = uuid::Uuid;

pub const MAX_NOTE_BODY_BYTES: usize = 256 * 1024;
pub const MAX_NOTE_PROMPT_BYTES: usize = 16 * 1024;
pub const MAX_NOTE_TITLE_BYTES: usize = 256;
pub const MAX_NOTE_IMAGES: usize = 16;
pub const MAX_NOTE_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_NOTE_TOTAL_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_STORED_NOTES: usize = 32;

const MAX_IMAGE_SRC_BYTES: usize = 1024;

/// Metadata sent in `Request::PostNote` before streaming raw image bytes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NoteImageOffer {
    /// Exact Markdown source string as written inside `![alt](src)`.
    pub src: String,
    /// Safe filename component.
    pub name: String,
    /// Exact byte length that follows on the socket.
    pub bytes: u64,
}

/// Persisted and delivered image attachment bundled inside a [`Note`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NoteImage {
    pub src: String,
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

/// One Markdown note delivered from an agent or CLI command to the desktop Scratchpad.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: NoteId,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Stable per harness and conversation. Only the daemon may assign this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_key: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<NoteImage>,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn invalid_input(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

pub fn check_image_src(src: &str) -> io::Result<()> {
    if src.trim().is_empty() || src.len() > MAX_IMAGE_SRC_BYTES || src.chars().any(char::is_control)
    {
        return Err(invalid("invalid note image source"));
    }
    Ok(())
}

pub fn check_sha256(sha256: &str) -> io::Result<()> {
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("invalid note image SHA-256"));
    }
    Ok(())
}

impl NoteImageOffer {
    pub fn validate(&self) -> io::Result<()> {
        check_image_src(&self.src)?;
        crate::Transfer::check_name(&self.name)?;
        if self.bytes == 0 || self.bytes > MAX_NOTE_IMAGE_BYTES {
            return Err(invalid_input("note image size outside 1 B..=16 MiB"));
        }
        Ok(())
    }
}

impl NoteImage {
    pub fn validate(&self) -> io::Result<()> {
        check_image_src(&self.src)?;
        crate::Transfer::check_name(&self.name)?;
        if self.bytes == 0 || self.bytes > MAX_NOTE_IMAGE_BYTES {
            return Err(invalid("invalid note image size"));
        }
        check_sha256(&self.sha256)?;
        Ok(())
    }
}

impl Note {
    pub fn validate(&self) -> io::Result<()> {
        if self.id.is_nil() {
            return Err(invalid("nil note id"));
        }
        if let Some(key) = &self.conversation_key {
            check_sha256(key)?;
        }
        if self.title.len() > MAX_NOTE_TITLE_BYTES || self.title.chars().any(char::is_control) {
            return Err(invalid("invalid note title"));
        }
        if self.body.len() > MAX_NOTE_BODY_BYTES {
            return Err(invalid("note body exceeds 256 KiB"));
        }
        if self
            .prompt
            .as_deref()
            .is_some_and(|p| p.len() > MAX_NOTE_PROMPT_BYTES)
        {
            return Err(invalid("note prompt exceeds 16 KiB"));
        }
        if self.images.len() > MAX_NOTE_IMAGES {
            return Err(invalid("too many note images"));
        }
        let mut total = 0u64;
        for image in &self.images {
            image.validate()?;
            total = total.saturating_add(image.bytes);
        }
        if total > MAX_NOTE_TOTAL_IMAGE_BYTES {
            return Err(invalid("note images exceed 32 MiB total"));
        }
        Ok(())
    }
}

/// Sanitizes an untrusted note title into one compact single-line label.
pub fn sanitize_title(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let compact = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for ch in compact.chars() {
        if out.len() + ch.len_utf8() > MAX_NOTE_TITLE_BYTES {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "Note".to_owned()
    } else {
        out
    }
}

/// Derives a default note title from the first Markdown ATX heading or fallback label.
pub fn infer_title(body: &str, fallback: Option<&str>) -> String {
    let mut in_fence = false;
    let mut fence_char = b'`';
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(ch) = fence_marker(trimmed) {
            if !in_fence {
                in_fence = true;
                fence_char = ch;
            } else if ch == fence_char {
                in_fence = false;
            }
            continue;
        }
        if in_fence {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let heading = rest.trim_start_matches('#').trim();
            if !heading.is_empty() {
                return sanitize_title(heading);
            }
        }
    }
    if let Some(name) = fallback {
        let s = sanitize_title(name);
        if !s.is_empty() {
            return s;
        }
    }
    "Note".to_owned()
}

fn fence_marker(trimmed: &str) -> Option<u8> {
    if trimmed.starts_with("```") {
        Some(b'`')
    } else if trimmed.starts_with("~~~") {
        Some(b'~')
    } else {
        None
    }
}

/// Returns whether a filename has a supported raster or vector image extension.
pub fn is_supported_image_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "bmp"
            | "tif"
            | "tiff"
            | "avif"
            | "ico"
            | "svg"
            | "svgz"
    )
}

/// Extracts deduplicated local image sources referenced via `![alt](src)` in Markdown,
/// skipping fenced code blocks and remote/data/anchor URLs.
pub fn extract_local_images(markdown: &str) -> Vec<String> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    let mut in_fence = false;
    let mut fence_char = b'`';

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some(ch) = fence_marker(trimmed) {
            if !in_fence {
                in_fence = true;
                fence_char = ch;
            } else if ch == fence_char {
                in_fence = false;
            }
            continue;
        }
        if in_fence {
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut in_inline_code = false;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                in_inline_code = !in_inline_code;
                i += 1;
                continue;
            }
            if !in_inline_code && bytes[i] == b'!' && bytes.get(i + 1) == Some(&b'[') {
                // Skip past alt text `...]` allowing escaped `\]`.
                let mut j = i + 2;
                let mut depth = 1usize;
                while j < bytes.len() && depth > 0 {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'[' {
                        depth += 1;
                    } else if bytes[j] == b']' {
                        depth -= 1;
                    }
                    j += 1;
                }
                if depth == 0 && bytes.get(j) == Some(&b'(') {
                    let target_start = j + 1;
                    if let Some((raw_target, next_idx)) = parse_md_destination(line, target_start) {
                        if is_local_image_src(&raw_target) && seen.insert(raw_target.clone()) {
                            results.push(raw_target);
                        }
                        i = next_idx;
                        continue;
                    }
                }
            }
            i += 1;
        }
    }
    results
}

fn parse_md_destination(line: &str, start: usize) -> Option<(String, usize)> {
    let rest = &line[start..];
    let trimmed_offset = rest.len() - rest.trim_start().len();
    let s = &rest[trimmed_offset..];
    if let Some(inner) = s.strip_prefix('<') {
        let close = inner.find('>')?;
        let dest = inner[..close].trim().to_owned();
        let after_gt = &inner[close + 1..];
        let close_paren = after_gt.find(')')?;
        let consumed = start + trimmed_offset + 1 + close + 1 + close_paren + 1;
        return Some((dest, consumed));
    }
    let mut parens = 0usize;
    let bytes = s.as_bytes();
    let mut end = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'(' {
            parens += 1;
        } else if bytes[i] == b')' {
            if parens == 0 {
                end = Some(i);
                break;
            }
            parens -= 1;
        }
        i += 1;
    }
    let close_paren = end?;
    let inside = s[..close_paren].trim();
    // Strip optional title separated by whitespace (`path "title"` or `path 'title'`).
    let dest = split_destination_and_title(inside);
    Some((dest.to_owned(), start + trimmed_offset + close_paren + 1))
}

fn split_destination_and_title(inside: &str) -> &str {
    for (idx, ch) in inside.char_indices() {
        if ch.is_whitespace() {
            let tail = inside[idx..].trim_start();
            if tail.starts_with('"') || tail.starts_with('\'') || tail.starts_with('(') {
                return &inside[..idx];
            }
        }
    }
    inside
}

fn is_local_image_src(src: &str) -> bool {
    let s = src.trim();
    if s.is_empty() || s.starts_with('#') || s.chars().any(char::is_control) {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
        || lower.starts_with("ftp://")
    {
        return false;
    }
    let path_str = s.strip_prefix("file://").unwrap_or(s);
    is_supported_image_extension(Path::new(path_str))
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if !meta.is_dir() {
            return Err(invalid("notes storage path is not a directory"));
        }
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        return Ok(());
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn remove_note_dir(dir: &Path) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_file()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

#[derive(Default)]
struct Store {
    /// Newest note first.
    items: VecDeque<Note>,
    /// Eviction from the live subscription must not delete a bound conversation
    /// or its images. Only retain the index in memory, oldest first.
    older: Vec<(NoteId, String)>,
}

impl Store {
    fn push_with_cap(&mut self, note: Note, cap: usize) -> Vec<NoteId> {
        self.items.push_front(note);
        let mut evicted_unbound = Vec::new();
        while self.items.len() > cap {
            if let Some(dropped) = self.items.pop_back() {
                if let Some(key) = dropped.conversation_key {
                    self.older.push((dropped.id, key));
                } else {
                    evicted_unbound.push(dropped.id);
                }
            }
        }
        evicted_unbound
    }
}

pub(crate) struct Notes {
    dir: PathBuf,
    store: Mutex<Store>,
    pub changed: watch::Sender<()>,
}

impl Notes {
    pub fn open(socket: &Path) -> Self {
        let dir = socket.with_added_extension("notes");
        let mut loaded = Vec::new();
        if dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            && let Ok(entries) = fs::read_dir(&dir)
        {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    continue;
                }
                let name = entry.file_name();
                if let Some(id) = name.to_str().and_then(|s| s.parse::<NoteId>().ok())
                    && name == std::ffi::OsStr::new(&id.to_string())
                    && let Ok(note) = Self::read_note(&dir, id)
                {
                    loaded.push((note.created_at, id, note.conversation_key));
                }
            }
        }
        // Newest first.
        loaded.sort_unstable_by(|a, b| b.cmp(a));
        let mut store = Store::default();
        for (_, id, key) in loaded {
            if store.items.len() < MAX_STORED_NOTES {
                if let Ok(note) = Self::read_note(&dir, id) {
                    store.items.push_back(note);
                }
            } else if let Some(key) = key {
                store.older.push((id, key));
            }
        }
        store.older.reverse();
        let (changed, _) = watch::channel(());
        Self {
            dir,
            store: Mutex::new(store),
            changed,
        }
    }

    fn read_note(dir: &Path, id: NoteId) -> io::Result<Note> {
        let path = dir.join(id.to_string()).join("note.json");
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)?;
        let note: Note = serde_json::from_reader(io::BufReader::new(file))?;
        note.validate()?;
        if note.id != id {
            return Err(invalid("note id mismatch"));
        }
        Ok(note)
    }

    pub fn history(&self, key: &str, after: Option<NoteId>) -> io::Result<Vec<Note>> {
        let ids: Vec<_> = {
            let store = self.store.lock().unwrap();
            let start = match after {
                Some(cursor) => store
                    .older
                    .iter()
                    .position(|(id, k)| *id == cursor && k == key)
                    .map_or(store.older.len(), |i| i + 1),
                None => 0,
            };
            // Bound the response even for heavily escaped JSON bodies.
            store.older[start..]
                .iter()
                .filter(|(_, k)| k == key)
                .take(8)
                .map(|(id, _)| *id)
                .collect()
        };
        ids.into_iter()
            .map(|id| {
                let note = Self::read_note(&self.dir, id)?;
                if note.conversation_key.as_deref() != Some(key) {
                    return Err(invalid("conversation mismatch"));
                }
                Ok(note)
            })
            .collect()
    }

    pub fn list(&self) -> Vec<Note> {
        self.store.lock().unwrap().items.iter().cloned().collect()
    }

    pub fn delete(&self, id: NoteId) -> io::Result<()> {
        let removed = {
            let mut store = self.store.lock().unwrap();
            store.older.retain(|(old, _)| *old != id);
            let before = store.items.len();
            store.items.retain(|n| n.id != id);
            store.items.len() != before
        };
        remove_note_dir(&self.dir.join(id.to_string()));
        if removed {
            let _ = self.changed.send(());
        }
        Ok(())
    }

    pub fn clear(&self) -> io::Result<()> {
        let ids: Vec<NoteId> = {
            let mut store = self.store.lock().unwrap();
            let mut ids: Vec<_> = store.older.drain(..).map(|(id, _)| id).collect();
            ids.extend(store.items.drain(..).map(|n| n.id));
            ids
        };
        for id in ids {
            remove_note_dir(&self.dir.join(id.to_string()));
        }
        let _ = self.changed.send(());
        Ok(())
    }

    pub fn serve_post(
        &self,
        mut stream: UnixStream,
        title: String,
        target: (
            Option<SessionId>,
            Option<SessionId>,
            &crate::agents::AgentRegistry,
        ),
        prompt: Option<String>,
        body_bytes: u64,
        images: Vec<NoteImageOffer>,
    ) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));

        let result = self.receive_post(&mut stream, title, target, prompt, body_bytes, images);
        match result {
            Ok(note) => write_message(&mut stream, &Response::Note(note), RESPONSE_LIMIT),
            Err(err) => write_message(&mut stream, &Response::error(&err), RESPONSE_LIMIT),
        }
    }

    fn receive_post(
        &self,
        stream: &mut UnixStream,
        title: String,
        target: (
            Option<SessionId>,
            Option<SessionId>,
            &crate::agents::AgentRegistry,
        ),
        prompt: Option<String>,
        body_bytes: u64,
        images: Vec<NoteImageOffer>,
    ) -> io::Result<Note> {
        let (session_id, binding_id, agents) = target;
        agents.with_binding(session_id, binding_id, |_| Ok(()))?;
        let title = sanitize_title(&title);
        let prompt = prompt
            .map(|p| p.replace("\r\n", "\n").trim().to_owned())
            .filter(|p| !p.is_empty());
        if prompt
            .as_deref()
            .is_some_and(|p| p.len() > MAX_NOTE_PROMPT_BYTES)
        {
            return Err(invalid_input("note prompt exceeds 16 KiB limit"));
        }
        if body_bytes as usize > MAX_NOTE_BODY_BYTES {
            return Err(invalid_input("note body exceeds 256 KiB limit"));
        }
        if images.len() > MAX_NOTE_IMAGES {
            return Err(invalid_input("too many note images (max 16)"));
        }
        let mut total_images = 0u64;
        for offer in &images {
            offer.validate()?;
            total_images = total_images.saturating_add(offer.bytes);
        }
        if total_images > MAX_NOTE_TOTAL_IMAGE_BYTES {
            return Err(invalid_input("total note images exceed 32 MiB limit"));
        }

        ensure_private_dir(&self.dir)?;
        let id = NoteId::new_v4();
        let entry_dir = self.dir.join(id.to_string());
        ensure_private_dir(&entry_dir)?;

        // Acknowledge header before reading raw body and image streams.
        write_message(stream, &Response::Ack, RESPONSE_LIMIT)?;

        let outcome = (|| -> io::Result<Note> {
            let mut body_buf = vec![0u8; body_bytes as usize];
            stream.read_exact(&mut body_buf)?;
            let body = String::from_utf8(body_buf)
                .map_err(|_| invalid_input("note body must be valid UTF-8"))?;

            let mut stored_images = Vec::with_capacity(images.len());
            let mut buf = [0u8; 32 * 1024];
            for (idx, offer) in images.into_iter().enumerate() {
                let tmp_path = entry_dir.join(format!("img-{idx}.tmp"));
                let mut file = private_file(&tmp_path)?;
                let mut hasher = Sha256::new();
                let mut remaining = offer.bytes;
                while remaining > 0 {
                    let want = (remaining as usize).min(buf.len());
                    let n = stream.read(&mut buf[..want])?;
                    if n == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated note image stream",
                        ));
                    }
                    file.write_all(&buf[..n])?;
                    hasher.update(&buf[..n]);
                    remaining -= n as u64;
                }
                file.sync_all()?;
                drop(file);
                let sha256 = hex_lower(&hasher.finalize());
                let final_path = entry_dir.join(format!("{sha256}.blob"));
                if !final_path.exists() {
                    fs::rename(&tmp_path, &final_path)?;
                } else {
                    let _ = fs::remove_file(&tmp_path);
                }
                stored_images.push(NoteImage {
                    src: offer.src,
                    name: offer.name,
                    bytes: offer.bytes,
                    sha256,
                });
            }

            let created_at = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            agents.with_binding(session_id, binding_id, |conversation_key| {
                let note = Note {
                    conversation_key,
                    id,
                    title,
                    body,
                    prompt,
                    session_id,
                    created_at,
                    images: stored_images,
                };
                note.validate()?;

                let json = serde_json::to_vec(&note)?;
                let tmp_meta = entry_dir.join("note.json.tmp");
                let mut meta_file = private_file(&tmp_meta)?;
                meta_file.write_all(&json)?;
                meta_file.sync_all()?;
                drop(meta_file);
                fs::rename(&tmp_meta, entry_dir.join("note.json"))?;
                Ok(note)
            })
        })();

        let note = match outcome {
            Ok(note) => note,
            Err(err) => {
                remove_note_dir(&entry_dir);
                return Err(err);
            }
        };

        let evicted: Vec<NoteId> = {
            let mut store = self.store.lock().unwrap();
            store.push_with_cap(note.clone(), MAX_STORED_NOTES)
        };
        for old_id in evicted {
            remove_note_dir(&self.dir.join(old_id.to_string()));
        }
        let _ = self.changed.send(());
        Ok(note)
    }

    pub fn serve_fetch_image(
        &self,
        mut stream: UnixStream,
        note_id: NoteId,
        sha256: &str,
    ) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
        let expected_bytes = {
            let result = (|| -> io::Result<u64> {
                check_sha256(sha256)?;
                let store = self.store.lock().unwrap();
                let from_disk;
                let note = if let Some(live) = store.items.iter().find(|n| n.id == note_id) {
                    live
                } else if store.older.iter().any(|(id, _)| *id == note_id) {
                    from_disk = Self::read_note(&self.dir, note_id)?;
                    &from_disk
                } else {
                    return Err(io::Error::new(io::ErrorKind::NotFound, "note not found"));
                };
                let img = note
                    .images
                    .iter()
                    .find(|img| img.sha256 == sha256)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "note image not found")
                    })?;
                Ok(img.bytes)
            })();
            match result {
                Ok(bytes) => bytes,
                Err(err) => {
                    return write_message(&mut stream, &Response::error(&err), RESPONSE_LIMIT);
                }
            }
        };

        let blob_path = self
            .dir
            .join(note_id.to_string())
            .join(format!("{sha256}.blob"));
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(&blob_path)
        {
            Ok(f) => f,
            Err(err) => {
                return write_message(&mut stream, &Response::error(&err), RESPONSE_LIMIT);
            }
        };
        let meta = match file.metadata() {
            Ok(m) if m.is_file() && m.len() == expected_bytes => m,
            Ok(_) => {
                let err = invalid("stored note image size mismatch");
                return write_message(&mut stream, &Response::error(&err), RESPONSE_LIMIT);
            }
            Err(err) => {
                return write_message(&mut stream, &Response::error(&err), RESPONSE_LIMIT);
            }
        };
        let _ = meta;
        write_message(&mut stream, &Response::Ack, RESPONSE_LIMIT)?;
        io::copy(&mut file.take(expected_bytes), &mut stream)?;
        stream.flush()
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_local_images_parses_markdown_and_skips_code_and_urls() {
        let md = r#"
# Report

![Loss](./plots/loss.png)
![Matrix](/tmp/confusion_matrix.svg "Title here")
![With spaces](<./charts/my plot.webp>)
![Remote](https://example.com/a.png)
![Inline](data:image/png;base64,AAAA)
![Duplicate](./plots/loss.png)
`![Inline code](./ignored.png)`

```markdown
![In fence](./fenced.png)
```

![Not an image](./notes.txt)
"#;
        assert_eq!(
            extract_local_images(md),
            vec![
                "./plots/loss.png",
                "/tmp/confusion_matrix.svg",
                "./charts/my plot.webp",
            ]
        );
    }

    #[test]
    fn reopen_indexes_only_bound_history_and_respects_deletions() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("daemon.sock");
        let key = "a".repeat(64);
        let dir = socket.with_added_extension("notes");
        for i in 0..MAX_STORED_NOTES + 11 {
            let id = NoteId::new_v4();
            let note = Note {
                id,
                title: "test".into(),
                body: i.to_string(),
                prompt: None,
                session_id: None,
                conversation_key: (i != 1).then(|| key.clone()),
                created_at: i as u64,
                images: vec![],
            };
            let folder = dir.join(id.to_string());
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("note.json"), serde_json::to_vec(&note).unwrap()).unwrap();
        }
        let notes = Notes::open(&socket);
        assert_eq!(notes.list().len(), MAX_STORED_NOTES);
        let first = notes.history(&key, None).unwrap();
        assert_eq!(first.len(), 8);
        assert_eq!(first[0].body, "0");
        assert_eq!(first[1].body, "2");
        assert_eq!(notes.history(&key, Some(first[7].id)).unwrap().len(), 2);
        assert!(notes.history(&"b".repeat(64), None).unwrap().is_empty());
        notes.delete(first[0].id).unwrap();
        drop(notes);
        assert_eq!(
            Notes::open(&socket).history(&key, None).unwrap()[0].body,
            "2"
        );
    }

    #[test]
    fn infer_title_picks_first_heading_outside_code_fences() {
        let md = "```sh\n# not a heading\n```\n\n## Real Heading\nBody";
        assert_eq!(infer_title(md, Some("fallback.md")), "Real Heading");
        assert_eq!(
            infer_title("Plain paragraph", Some("review.md")),
            "review.md"
        );
        assert_eq!(infer_title("Plain paragraph", None), "Note");
    }

    #[test]
    fn scaled_eviction_preserves_bound_history_and_evicts_unbound_deterministically() {
        // Test-time parameter scaling (`cap = 3` vs prod `MAX_STORED_NOTES = 32`)
        // forces deep eviction & `older` promotion within 12 insertions.
        const SCALED_CAP: usize = 3;
        let mut store = Store::default();
        let key = "c".repeat(64);
        let mut total_evicted_unbound = 0usize;
        for i in 0..12u64 {
            let bound = i % 2 == 0;
            let note = Note {
                id: NoteId::new_v4(),
                title: format!("n-{i}"),
                body: format!("body-{i}"),
                prompt: None,
                session_id: None,
                conversation_key: bound.then(|| key.clone()),
                created_at: i,
                images: vec![],
            };
            let evicted = store.push_with_cap(note, SCALED_CAP);
            total_evicted_unbound += evicted.len();
            assert!(store.items.len() <= SCALED_CAP);
        }
        // 12 total -> 3 live + 9 dropped (5 bound promoted to `older` or live, 4+ unbound evicted).
        assert_eq!(store.items.len(), SCALED_CAP);
        assert_eq!(
            store.items.len() + store.older.len() + total_evicted_unbound,
            12
        );
        assert!(store.older.len() >= 4);
        assert!(total_evicted_unbound >= 4);
    }

    #[test]
    fn operator_fuzz_protocol_and_markdown_image_extractor_never_panics() {
        use retty_core::harness::Rng;
        let mut rng = Rng::new(0xF022_0016);
        for _ in 0..300 {
            let len = rng.gen_range(256);
            let bytes: Vec<u8> = (0..len).map(|_| (rng.next_u64() & 0xff) as u8).collect();
            crate::fuzz_wire_frame(&bytes);
            let text = String::from_utf8_lossy(&bytes);
            for src in extract_local_images(&text) {
                assert!(!src.is_empty());
                assert!(!src.chars().any(char::is_control));
            }
        }
    }
}
