//! Terminal requests that `retty-vt` reports through callbacks: title, OSC 7 cwd, OSC 52,
//! OSC 133 command boundaries, bell.
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// Larger OSC 52 writes are ignored: every frame repeats the latest one.
pub(crate) const CLIPBOARD_LIMIT: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Events {
    #[cfg(unix)]
    pub(crate) graphics: crate::graphics::Graphics,
    pub(crate) links: crate::hyperlinks::Links,
    pub(crate) replies: crate::queries::Replies,
    pub(crate) title: String,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) clipboard: Option<(u64, String)>,
    pub(crate) bell: u64,
    pub(crate) program: crate::program::Reports,
    pub(crate) shell: crate::shell::Commands,
}

impl retty_vt::Callbacks for Events {
    fn audible_bell(&mut self, _: &mut retty_vt::Screen) {
        self.bell += 1;
    }

    fn set_window_title(&mut self, _: &mut retty_vt::Screen, title: &[u8]) {
        self.title = String::from_utf8_lossy(title).into_owned();
    }

    fn copy_to_clipboard(&mut self, _: &mut retty_vt::Screen, _ty: &[u8], data: &[u8]) {
        let Some(bytes) = base64_decode(data) else {
            return;
        };
        if bytes.is_empty() || bytes.len() > CLIPBOARD_LIMIT {
            return;
        }
        let seq = self.clipboard.as_ref().map_or(0, |(seq, _)| *seq) + 1;
        self.clipboard = Some((seq, String::from_utf8_lossy(&bytes).into_owned()));
    }

    fn paste_from_clipboard(&mut self, _: &mut retty_vt::Screen, _ty: &[u8]) {
        // Clipboard reads are deliberately never answered.
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut retty_vt::Screen,
        a: Option<u8>,
        b: Option<u8>,
        params: &[&[u16]],
        op: char,
    ) {
        self.replies.csi(screen, a, b, params, op);
    }

    fn unhandled_dcs(&mut self, screen: &mut retty_vt::Screen, kind: u8, data: &[u8]) {
        self.replies.dcs(screen, kind, data);
    }

    fn on_scroll(&mut self, _: retty_vt::capture::RowContents<'_>, alternate_screen: bool) {
        self.shell.scroll(alternate_screen);
        #[cfg(unix)]
        self.graphics.scroll(alternate_screen, 1);
    }

    #[cfg(unix)]
    fn clear_display(&mut self, alternate: bool) {
        self.graphics.clear(alternate);
    }

    #[cfg(unix)]
    fn kitty_graphics(&mut self, screen: &mut retty_vt::Screen, data: &[u8]) {
        self.graphics.kitty(screen, data, &mut self.replies);
    }

    #[cfg(unix)]
    fn sixel(&mut self, screen: &mut retty_vt::Screen, params: &[u16], data: &[u8]) {
        self.graphics.sixel(screen, params, data);
    }

    fn osc_cancelled(&mut self, screen: &mut retty_vt::Screen) {
        self.links.cancel(screen);
    }

    fn unhandled_osc(&mut self, screen: &mut retty_vt::Screen, params: &[&[u8]]) {
        #[cfg(unix)]
        self.graphics.osc(screen, params);
        self.links.osc(screen, params);
        self.replies.osc(params);
        self.program.osc(params);
        self.shell.osc(screen, params);
        if is_osc_notification(params) {
            self.bell += 1;
        }
        if let [b"7", rest @ ..] = params
            && let Some(path) = osc7_path(&rest.join(&b';'))
        {
            self.cwd = Some(path);
        }
    }
}

/// Recognizes standard terminal desktop-notification sequences (`OSC 9`, `OSC 777`, `OSC 99`)
/// as typed attention events without allowing untrusted terminal text into UI chrome.
pub(crate) fn is_osc_notification(params: &[&[u8]]) -> bool {
    match params {
        // iTerm2 / Codex / Claude Code / Gemini CLI / OpenCode `OSC 9;<msg>` (excluding `OSC 9;4;...` progress).
        [b"9", first, ..] => *first != b"4" && !first.is_empty(),
        // urxvt / Ghostty / Claude Code / Gemini CLI `OSC 777;notify;<title>;<body>`.
        [b"777", kind, ..] => kind.eq_ignore_ascii_case(b"notify"),
        // Kitty notification protocol `OSC 99;<meta>;<body>` (ignore capability queries and intermediate chunks).
        [b"99", meta, ..] => {
            !meta.is_empty()
                && !meta
                    .split(|&b| b == b':')
                    .any(|kv| kv == b"d=0" || kv == b"p=?")
        }
        _ => false,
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
        if c.is_ascii_whitespace() {
            continue;
        }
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
    use retty_vt::Parser;

    #[test]
    fn decoders() {
        assert_eq!(base64_decode(b"aGVsbG8gd29ybGQ=").unwrap(), b"hello world");
        assert_eq!(base64_decode(b"aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode(b"aGk").unwrap(), b"hi");
        assert_eq!(base64_decode(b"").unwrap(), b"");
        assert_eq!(base64_decode(b"aGVs\r\n bG8=").unwrap(), b"hello");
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
        parser.process(b"\x1b]52;c;\x07");
        parser.process(b"\x1b]2;T\x07");
        let events = parser.callbacks();
        assert_eq!(events.cwd.as_deref(), Some("/tmp/a b;c".as_ref()));
        assert_eq!(events.clipboard, Some((2, "world".into())));
        parser.process(b"\x1b]52;c;aGVs\n bG8=\x07");
        assert_eq!(parser.callbacks().clipboard, Some((3, "hello".into())));
        let events = parser.callbacks();
        assert_eq!(events.bell, 2, "BEL that ends an OSC is not a bell");
        assert_eq!(events.title, "T");

        // OSC 9;4 progress updates `program` state without incrementing `bell`.
        parser.process(b"\x1b]9;4;4;0\x1b\\");
        assert_eq!(
            parser.callbacks().program.current().map(|(_, s)| s),
            Some(crate::program::State::Blocked)
        );
        assert_eq!(parser.callbacks().bell, 2);

        // Standard terminal notification sequences (`OSC 9`, `OSC 777`, `OSC 99`) count as attention.
        parser.process(b"\x1b]9;Approval needed\x07");
        parser.process(b"\x1b]777;notify;Agent;Done\x1b\\");
        // Kitty intermediate chunk (`d=0`) and capability query (`p=?`) do not ring; final chunk does.
        parser.process(b"\x1b]99;i=1:p=?;\x1b\\");
        parser.process(b"\x1b]99;i=1:d=0:p=title;Title\x1b\\");
        parser.process(b"\x1b]99;i=1:d=1:p=body;Body\x1b\\");
        assert_eq!(parser.callbacks().bell, 5);
    }

    #[test]
    fn callbacks_record_shell_commands_and_ignore_clipboard_reads() {
        let mut parser = Parser::new_with_callbacks(
            5.try_into().unwrap(),
            20.try_into().unwrap(),
            10,
            Events::default(),
        );
        parser.process(b"\x1b]52;c;?\x07");
        assert!(parser.callbacks_mut().replies.take().is_empty());
        parser.process(
            b"\x1b]133;A\x07prompt$ \x1b]133;B\x07secret\r\n\x1b]133;C\x07ok\r\n\x1b]133;D;17\x07",
        );
        let state = parser.callbacks().shell.state().unwrap();
        assert_eq!(state.commands.len(), 1);
        let command = state.commands[0];
        assert_eq!(
            command.prompt,
            crate::shell::Position { line: 0, column: 0 }
        );
        assert_eq!(command.exit_code, Some(17));
        assert_eq!(
            command.end,
            Some(crate::shell::Position { line: 2, column: 0 })
        );
        assert!(!serde_json::to_string(&state).unwrap().contains("secret"));
    }
}
