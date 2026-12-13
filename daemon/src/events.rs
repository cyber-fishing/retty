//! Terminal requests that `vt100` reports through callbacks: title, OSC 7 cwd, OSC 52, bell.
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// Larger OSC 52 writes are ignored: every frame repeats the latest one.
pub(crate) const CLIPBOARD_LIMIT: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Events {
    pub(crate) title: String,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) clipboard: Option<(u64, String)>,
    pub(crate) bell: u64,
    pub(crate) program: crate::program::Reports,
}

impl vt100::Callbacks for Events {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.bell += 1;
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = String::from_utf8_lossy(title).into_owned();
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, _ty: &[u8], data: &[u8]) {
        let Some(bytes) = base64_decode(data) else {
            return;
        };
        if bytes.len() > CLIPBOARD_LIMIT {
            return;
        }
        let seq = self.clipboard.as_ref().map_or(0, |(seq, _)| *seq) + 1;
        self.clipboard = Some((seq, String::from_utf8_lossy(&bytes).into_owned()));
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        self.program.osc(params);
        if let [b"7", rest @ ..] = params
            && let Some(path) = osc7_path(&rest.join(&b';'))
        {
            self.cwd = Some(path);
        }
    }
}

/// `file://host/path` (host may be empty) or a bare absolute path, percent-decoded.
pub(crate) fn osc7_path(value: &[u8]) -> Option<PathBuf> {
    let path = match value.strip_prefix(b"file://") {
        Some(rest) => &rest[rest.iter().position(|&b| b == b'/')?..],
        None if value.starts_with(b"/") => value,
        None => return None,
    };
    let decoded = percent_decode(path);
    Some(PathBuf::from(OsString::from_vec(decoded)))
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                input.get(i + 1).copied().and_then(hex),
                input.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    out
}

/// Standard alphabet; padding optional; `None` on any other character.
pub(crate) fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let data = input
        .strip_suffix(b"==")
        .or_else(|| input.strip_suffix(b"="));
    let data = data.unwrap_or(input);
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in data {
        acc = acc << 6 | value(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vt100::Parser;

    #[test]
    fn decoders() {
        assert_eq!(base64_decode(b"aGVsbG8gd29ybGQ=").unwrap(), b"hello world");
        assert_eq!(base64_decode(b"aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode(b"aGk").unwrap(), b"hi");
        assert_eq!(base64_decode(b"").unwrap(), b"");
        assert_eq!(
            base64_decode("5L2g5aW9".as_bytes()).unwrap(),
            "你好".as_bytes()
        );
        assert!(base64_decode(b"a*b=").is_none());

        assert_eq!(
            osc7_path(b"file://host/tmp/a%20b").unwrap(),
            PathBuf::from("/tmp/a b")
        );
        assert_eq!(
            osc7_path(b"file:///x/%e4%bd%a0").unwrap(),
            PathBuf::from("/x/你")
        );
        assert_eq!(
            osc7_path(b"file:///bad%zz%2").unwrap(),
            PathBuf::from("/bad%zz%2")
        );
        assert_eq!(osc7_path(b"/plain").unwrap(), PathBuf::from("/plain"));
        assert!(osc7_path(b"file://hostonly").is_none());
        assert!(osc7_path(b"relative").is_none());
    }

    #[test]
    fn callbacks_record_requests() {
        let mut parser = Parser::new_with_callbacks(
            5.try_into().unwrap(),
            20.try_into().unwrap(),
            0,
            Events::default(),
        );
        parser.process(b"\x1b]7;file://h/tmp/a%20b;c\x07x\x07\x07");
        parser.process(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;c;d29ybGQ=\x1b\\");
        parser.process(b"\x1b]2;T\x07");
        let events = parser.callbacks();
        assert_eq!(events.cwd.as_deref(), Some("/tmp/a b;c".as_ref()));
        assert_eq!(events.clipboard, Some((2, "world".into())));
        assert_eq!(events.bell, 2, "BEL that ends an OSC is not a bell");
        assert_eq!(events.title, "T");
    }
}
