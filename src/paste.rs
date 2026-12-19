//! Read on the desktop. The remote shell receives only the final, quoted paths.
#[cfg(unix)]
use crate::upload::{Cancellation, Target};
#[cfg(unix)]
use rune::{ClipboardContent, ClipboardImage};
#[cfg(unix)]
use std::path::{Path, PathBuf};

const PREVIEW_LINES: usize = 3;
const PREVIEW_CHARS: usize = 80;

fn sensitive_key(key: &str) -> bool {
    key.trim_matches(['\'', '"'])
        .trim_start_matches('-')
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| {
            matches!(
                part,
                "password" | "passwd" | "secret" | "token" | "apikey" | "credential"
            )
        })
}

/// Mask common secret assignments in the visual preview without changing the payload.
fn redact_preview(line: &str) -> String {
    let mut result = String::with_capacity(line.len());
    let mut copied = 0;
    let mut offset = 0;
    for token in line.split_whitespace() {
        let start = offset + line[offset..].find(token).unwrap_or(0);
        offset = start + token.len();
        let Some(equals) = token.find('=') else {
            continue;
        };
        if !sensitive_key(&token[..equals]) {
            continue;
        }
        let value = start + equals + 1;
        result.push_str(&line[copied..value]);
        result.push_str("••••••");
        copied = offset;
    }
    if copied == 0 {
        line.to_owned()
    } else {
        result.push_str(&line[copied..]);
        result
    }
}

/// A bounded, terminal-safe preview. This is the only paste text exposed to the dialog UI.
pub(crate) fn preview(text: &str) -> (Vec<String>, usize) {
    let lines = text.lines().count();
    let preview = text
        .lines()
        .take(PREVIEW_LINES)
        .map(|line| {
            let redacted = redact_preview(line);
            let mut chars = redacted.chars();
            let mut line = chars
                .by_ref()
                .take(PREVIEW_CHARS)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>();
            if chars.next().is_some() {
                line.push('…');
            }
            line
        })
        .collect();
    (preview, lines)
}

/// Simple paths are also usable by agents that don't understand shell quotes.
#[cfg(unix)]
pub fn path_argument(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .filter(|s| path.is_absolute() && !s.chars().any(char::is_control))
        .ok_or(tr!("upload.invalidFile"))?;
    if text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        Ok(text.to_owned())
    } else {
        Ok(retty_net::share::shell_quote(text))
    }
}

#[cfg(unix)]
pub enum Payload {
    Image(ClipboardImage),
    Files(Vec<PathBuf>),
    #[cfg(target_os = "linux")]
    NativeFallback,
}

#[cfg(unix)]
impl Payload {
    pub fn from_clipboard(content: &ClipboardContent) -> Option<Self> {
        // A file manager can also advertise a thumbnail. Preserve the source files.
        if !content.files().is_empty() {
            return Some(Self::Files(content.files().to_vec()));
        }
        #[cfg(target_os = "linux")]
        if content.is_empty() {
            return Some(Self::NativeFallback);
        }
        content.image().cloned().map(Self::Image)
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn prepare(self, target: Option<Target>) -> Result<String, String> {
        self.prepare_cancellable(target, &Cancellation::default())
    }

    pub(crate) fn prepare_cancellable(
        self,
        target: Option<Target>,
        cancel: &Cancellation,
    ) -> Result<String, String> {
        cancel.check()?;
        match self {
            Self::Image(image) => {
                let path = match target {
                    Some(target) => {
                        PathBuf::from(target.paste_image_cancellable(image.png(), cancel)?)
                    }
                    None => {
                        let path = retty_daemon::cache::put("clipboard.png", image.png())
                            .map_err(|e| e.to_string())?;
                        cancel.check()?;
                        path
                    }
                };
                path_argument(&path)
            }
            Self::Files(files) => {
                if files.len() > 256 {
                    return Err(tr!("upload.tooMany").into());
                }
                let mut paths = Vec::with_capacity(files.len());
                for file in files {
                    cancel.check()?;
                    let path = match &target {
                        Some(target) => {
                            PathBuf::from(target.send_file_cancellable(&file, false, cancel)?.0)
                        }
                        None => file,
                    };
                    paths.push(path_argument(&path)?);
                }
                cancel.check()?;
                Ok(paths.join(" "))
            }
            #[cfg(target_os = "linux")]
            Self::NativeFallback => {
                let result = linux::read(target);
                cancel.check()?;
                result
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) enum LinuxClipboardMedia {
    Files(Vec<PathBuf>),
    Png(Vec<u8>),
}

/// Reads clipboard files or PNG image bytes directly via `wl-paste`/`xclip` on Linux
/// when the windowing bridge reported an empty clipboard for image/file MIME types.
#[cfg(target_os = "linux")]
pub(crate) fn read_linux_clipboard_media() -> Option<LinuxClipboardMedia> {
    linux::read_media()
}

// Some Linux session bridges only implement a subset of clipboard MIME types.
// This fallback runs only on an empty Rune read, never on an ordinary text paste.
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::{Read, Seek};
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use wait_timeout::ChildExt;

    fn read_type(wayland: bool, mime: &str, limit: u64) -> Option<Vec<u8>> {
        let mut command = if wayland {
            let mut cmd = Command::new("wl-paste");
            cmd.args(["--no-newline", "--type", mime]);
            cmd
        } else {
            let mut cmd = Command::new("xclip");
            cmd.args(["-selection", "clipboard", "-t", mime, "-o"]);
            cmd
        };
        let mut file = tempfile::tempfile().ok()?;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(file.try_clone().ok()?)
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        match child.wait_timeout(Duration::from_secs(2)) {
            Ok(Some(status)) if status.success() => {}
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
        let size = file.metadata().ok()?.len();
        if size == 0 || size > limit {
            return None;
        }
        file.rewind().ok()?;
        let mut bytes = Vec::with_capacity(size as usize);
        file.take(limit).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }

    fn local_uri(line: &str) -> Option<PathBuf> {
        let path = line.strip_prefix("file://")?;
        let path = path.strip_prefix("localhost").unwrap_or(path);
        if !path.starts_with('/') {
            return None;
        }
        let mut bytes = path.bytes();
        let mut decoded = Vec::new();
        while let Some(byte) = bytes.next() {
            decoded.push(if byte == b'%' {
                let hi = (bytes.next()? as char).to_digit(16)?;
                let lo = (bytes.next()? as char).to_digit(16)?;
                (hi * 16 + lo) as u8
            } else {
                byte
            });
        }
        let path = String::from_utf8(decoded).ok()?;
        (!path.chars().any(char::is_control)).then(|| path.into())
    }

    pub(super) fn read_media() -> Option<LinuxClipboardMedia> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        if !wayland && std::env::var_os("DISPLAY").is_none() {
            return None;
        }
        if let Some(list) = read_type(wayland, "text/uri-list", 1024 * 1024)
            && let Ok(text) = std::str::from_utf8(&list)
        {
            let files: Vec<_> = text.lines().filter_map(local_uri).collect();
            if !files.is_empty() {
                return Some(LinuxClipboardMedia::Files(files));
            }
        }
        if let Some(bytes) = read_type(wayland, "image/png", 64 * 1024 * 1024)
            && ClipboardImage::from_png(bytes.clone()).is_some()
        {
            return Some(LinuxClipboardMedia::Png(bytes));
        }
        None
    }

    pub(super) fn read(target: Option<Target>) -> Result<String, String> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        if !wayland && std::env::var_os("DISPLAY").is_none() {
            return Err(tr!("paste.unavailable").into());
        }
        let read = |mime, limit| read_type(wayland, mime, limit);
        if let Some(list) = read("text/uri-list", 1024 * 1024)
            && let Ok(text) = std::str::from_utf8(&list)
        {
            let files: Vec<_> = text.lines().filter_map(local_uri).collect();
            if !files.is_empty() {
                return Payload::Files(files).prepare(target);
            }
        }
        if let Some(image) = read("image/png", 64 * 1024 * 1024).and_then(ClipboardImage::from_png)
        {
            return Payload::Image(image).prepare(target);
        }
        read(
            if wayland { "text/plain" } else { "UTF8_STRING" },
            16 * 1024 * 1024,
        )
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| tr!("paste.unavailable").to_owned())
    }

    #[test]
    fn only_absolute_local_uris_are_accepted() {
        assert_eq!(
            local_uri("file://localhost/tmp/a%20b"),
            Some("/tmp/a b".into())
        );
        assert_eq!(local_uri("file:///tmp/test"), Some("/tmp/test".into()));
        for bad in [
            "https://a/path",
            "file://remote/x",
            "file:///tmp/x%0Acommand",
            "file:///tmp/%zz",
        ] {
            assert!(local_uri(bad).is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiline_preview_is_bounded_control_safe_and_masks_secret_assignments() {
        let text = "echo ok\nexport GITHUB_TOKEN=not-for-display PASSWORD=also-private\nthird\nfourth\nfifth";
        let (preview, lines) = preview(text);
        assert_eq!(lines, 5);
        assert_eq!(preview.len(), 3);
        assert_eq!(preview[0], "echo ok");
        assert!(!preview[1].contains("not-for-display"));
        assert!(!preview[1].contains("also-private"));
        assert!(preview[1].contains("GITHUB_TOKEN=••••••"));
        assert!(preview[1].contains("PASSWORD=••••••"));
        assert_eq!(
            text.lines().nth(1),
            Some("export GITHUB_TOKEN=not-for-display PASSWORD=also-private")
        );

        let (preview, _) = crate::paste::preview("a\tb\u{7}\n");
        assert_eq!(preview[0], "a b ");
        let (preview, _) = crate::paste::preview(&format!("{}\nnext", "x".repeat(120)));
        assert_eq!(preview[0].chars().count(), 81);
        assert!(preview[0].ends_with('…'));
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_image_without_text_is_not_an_empty_clipboard() {
        let image =
            ClipboardImage::from_png(include_bytes!("../assets/tray-18.png").to_vec()).unwrap();
        let content = ClipboardContent::new("").with_image(image);
        assert!(matches!(
            Payload::from_clipboard(&content),
            Some(Payload::Image(_))
        ));
        assert!(Payload::from_clipboard(&ClipboardContent::new("text")).is_none());
        #[cfg(target_os = "linux")]
        assert!(matches!(
            Payload::from_clipboard(&ClipboardContent::new("")),
            Some(Payload::NativeFallback)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn files_win_over_thumbnail_and_paths_are_safe_for_a_shell() {
        let image =
            ClipboardImage::from_png(include_bytes!("../assets/tray-18.png").to_vec()).unwrap();
        let content = ClipboardContent::new("ignored")
            .with_image(image)
            .with_files([
                PathBuf::from("/tmp/a"),
                PathBuf::from("/tmp/b '$(test).png"),
            ]);
        let paths = Payload::from_clipboard(&content)
            .unwrap()
            .prepare(None)
            .unwrap();
        assert_eq!(paths, r#"/tmp/a '/tmp/b '\''$(test).png'"#);
        assert!(path_argument(Path::new("/tmp/x\rtest")).is_err());
        assert!(path_argument(Path::new("relative")).is_err());
    }
}
