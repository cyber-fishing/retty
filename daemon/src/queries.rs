//! Terminal replies are generated exactly where the PTY output is parsed.
//! The UI and read-only observers never answer a replayed frame.
use retty_vt::{MouseProtocolEncoding as Encoding, MouseProtocolMode as Mouse, Screen};
use std::io::Write;
use std::time::{Duration, Instant};

// At most one foreground frame. A cursor return 5 ms after the status line
// must not cost a full frame at the wrong column. Completed redraws release
// immediately, even when the application writes in several small pieces.
const INLINE_REDRAW_LIMIT: Duration = Duration::from_millis(16);

/// Foreground, background, cursor and the first 16 palette entries, in sRGB.
pub type Colors = [u32; 19];
pub const DARK: Colors = [
    0xebeaf5, 0x151620, 0xb5a2ff, 0x35364b, 0xf390a0, 0x95d6a4, 0xedd093, 0x85b9fa, 0xbca6ff,
    0x88d6de, 0xe3e4ec, 0x858aa7, 0xff9ca5, 0xa5eabf, 0xffdc9e, 0x8fc6ff, 0xcbadff, 0x99eee4,
    0xfafaff,
];

pub fn indexed(i: u8, ansi: &[u32; 16]) -> u32 {
    match i {
        0..=15 => ansi[i as usize],
        16..=231 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + u32::from(v) * 40 };
            (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
        }
        232..=255 => (8 + u32::from(i - 232) * 10) * 0x010101,
    }
}

#[derive(Default)]
pub struct Replies {
    pub colors: Option<Colors>,
    pending: Vec<u8>,
    frozen: Option<(Instant, Box<Screen>)>,
    /// Brief presentation hold for a fragmented inline redraw. This is not
    /// DEC 2026 and must never affect terminal replies (including DECRQM).
    redraw: Option<(Instant, Box<Screen>)>,
    /// Released snapshots may be reused only while one parser batch is atomic to observers.
    reusable: Option<Box<Screen>>,
    parsing: bool,
    #[cfg(test)]
    viewport_copies: usize,
}

/// Some inline TUIs omit synchronized output when capability negotiation
/// fails. A read beginning with CUU (often after CR) or DECTCEM reset can be
/// just the first part of a redraw, even if it is only a few dozen bytes.
fn starts_inline_redraw(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\r").unwrap_or(bytes);
    let Some(csi) = bytes.strip_prefix(b"\x1b[") else {
        return false;
    };
    csi.starts_with(b"?25l") || csi.iter().find(|b| !b.is_ascii_digit()) == Some(&b'A')
}

fn inline_redraw_finished(before: &Screen, screen: &Screen) -> bool {
    if screen.alternate_screen() {
        return true;
    }
    let (row, col) = screen.cursor_position();
    let (old_row, old_col) = before.cursor_position();
    if screen.hide_cursor() || row != old_row {
        return false;
    }
    // Showing the cursor can precede the final column restore. On an
    // unchanged input row wait for that restore, but let actual typing
    // and deletion through as soon as the edited cell is visible.
    let edit = old_col.min(col);
    col == old_col || screen.cell(row, edit) != before.cell(row, edit)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn hex_pair(pair: &[u8]) -> Option<u8> {
    Some(hex_digit(pair[0])? << 4 | hex_digit(pair[1])?)
}

fn valid_hex_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len().is_multiple_of(2)
        && name
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| hex_pair(pair).is_some())
}

fn hex_name(name: &[u8], plain: &[u8]) -> bool {
    name.len() == plain.len() * 2
        && name
            .as_chunks::<2>()
            .0
            .iter()
            .zip(plain)
            .all(|(pair, byte)| hex_pair(pair) == Some(*byte))
}

fn termcap_value(name: &[u8]) -> Option<&'static [u8]> {
    if hex_name(name, b"TN") {
        Some(b"787465726d2d323536636f6c6f72") // xterm-256color
    } else if hex_name(name, b"Co") {
        Some(b"323536") // 256
    } else if hex_name(name, b"RGB") {
        Some(b"382f382f38") // 8/8/8
    } else {
        None
    }
}

fn private_mode(s: &Screen, code: u16) -> u8 {
    let enabled = match code {
        1 => s.application_cursor(),
        6 => s.origin().is_some(),
        7 => s.autowrap(),
        9 => s.mouse_protocol_mode() == Mouse::Press,
        25 => !s.hide_cursor(),
        47 | 1047 | 1049 => s.alternate_screen(),
        66 => s.application_keypad(),
        1000 => s.mouse_protocol_mode() == Mouse::PressRelease,
        1002 => s.mouse_protocol_mode() == Mouse::ButtonMotion,
        1003 => s.mouse_protocol_mode() == Mouse::AnyMotion,
        1004 => s.report_focus(),
        1007 => s.alternate_scroll(),
        1005 => s.mouse_protocol_encoding() == Encoding::Utf8,
        1006 => s.mouse_protocol_encoding() == Encoding::Sgr,
        2004 => s.bracketed_paste(),
        2031 => s.report_color_scheme(),
        2027 => s.grapheme_cluster_mode(),
        _ => return 0,
    };
    if enabled { 1 } else { 2 }
}

impl Replies {
    /// Return the actual deadline, including an elapsed one. The direct UI
    /// must schedule a wake even if time ran out after the last drain.
    pub fn deadline(&self) -> Option<Instant> {
        self.frozen
            .as_ref()
            .or(self.redraw.as_ref())
            .map(|(d, _)| *d)
    }

    /// Only expire at a frame boundary. Rechecking the clock here could
    /// give cursor geometry and text different screens in the same draw.
    pub fn frozen(&self) -> Option<&Screen> {
        self.frozen
            .as_ref()
            .or(self.redraw.as_ref())
            .map(|(_, s)| s.as_ref())
    }

    fn synchronized(&self) -> bool {
        self.frozen
            .as_ref()
            .is_some_and(|(until, _)| *until > Instant::now())
    }

    /// Parse a PTY read atomically on both the direct and daemon paths.
    /// Keep the deadline absolute so a busy program cannot starve the view.
    pub fn process<CB: retty_vt::Callbacks>(
        parser: &mut retty_vt::Parser<CB>,
        bytes: &[u8],
        replies: fn(&mut CB) -> &mut Self,
    ) {
        let (screen, events) = parser.screen_and_callbacks_mut();
        let state = replies(events);
        state.begin_batch();
        if state.frozen.is_none()
            && state.redraw.is_none()
            && !screen.alternate_screen()
            && !screen.hide_cursor()
            && screen.scrollback() == 0
            && starts_inline_redraw(bytes)
        {
            state.redraw = Some((
                Instant::now() + INLINE_REDRAW_LIMIT,
                Box::new(screen.viewport()),
            ));
        }
        parser.process(bytes);
        let (screen, events) = parser.screen_and_callbacks_mut();
        let state = replies(events);
        state.end_batch();
        if let Some((_, before)) = &state.redraw
            && inline_redraw_finished(before, screen)
        {
            state.redraw = None;
        }
    }

    /// Parser output is atomic to the UI and daemon while a batch is being processed.
    /// Reuse the last frozen image for closed/reopened updates in that batch instead of
    /// copying the viewport for every DECSET 2026. A later batch must capture anew.
    pub fn begin_batch(&mut self) {
        self.expire();
        self.reusable = None;
        self.parsing = true;
    }

    pub fn end_batch(&mut self) {
        self.reusable = None;
        self.parsing = false;
    }

    pub fn release(&mut self) {
        self.frozen = None;
        self.redraw = None;
        self.reusable = None;
    }

    pub fn expire(&mut self) -> bool {
        self.deadline().is_some() && self.expire_at(Instant::now())
    }

    pub(crate) fn expire_at(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|until| until <= now) {
            self.release();
            return true;
        }
        false
    }

    // Bound the expansion of each parser batch. A malformed query never
    // causes a partial reply or copies arbitrary escape data into stdin.
    fn ready(&self) -> bool {
        self.pending.len() < 8192 - 128
    }

    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }

    fn color_scheme_reply(&self) -> &'static [u8] {
        let background = self.colors.as_ref().unwrap_or(&DARK)[1];
        let r = (background >> 16) & 0xff;
        let g = (background >> 8) & 0xff;
        let b = background & 0xff;
        // Perceived sRGB brightness, with equal-weight colors split at 50%.
        if 299 * r + 587 * g + 114 * b < 128_000 {
            b"\x1b[?997;1n"
        } else {
            b"\x1b[?997;2n"
        }
    }

    /// Updates the theme and reports only an actual dark/light transition.
    pub fn set_colors(&mut self, s: &Screen, colors: Colors) {
        let previous = self.color_scheme_reply();
        self.colors = Some(colors);
        if s.report_color_scheme() && previous != self.color_scheme_reply() {
            let reply = self.color_scheme_reply();
            self.status(reply);
        }
    }

    pub fn status(&mut self, reply: &[u8]) {
        if reply.len() <= 8192 - self.pending.len() {
            self.pending.extend_from_slice(reply);
        }
    }

    pub fn csi(&mut self, s: &Screen, a: Option<u8>, b: Option<u8>, params: &[&[u16]], op: char) {
        if a == Some(b'?') && b.is_none() && params.contains(&&[2026][..]) {
            if matches!(op, 'h' | 'l') {
                self.redraw = None;
            }
            match op {
                'h' if !self.synchronized() => {
                    let snapshot = if let Some(snapshot) = self.reusable.take() {
                        snapshot
                    } else {
                        #[cfg(test)]
                        {
                            self.viewport_copies += 1;
                        }
                        Box::new(s.viewport())
                    };
                    self.frozen = Some((Instant::now() + Duration::from_millis(250), snapshot));
                }
                'l' => {
                    if let Some((deadline, snapshot)) = self.frozen.take()
                        && self.parsing
                        && deadline > Instant::now()
                    {
                        self.reusable = Some(snapshot);
                    }
                }
                _ => {}
            }
        }
        if !self.ready() {
            return;
        }
        let &[&[n]] = params else { return };
        let color_scheme = self.color_scheme_reply();
        let sync = self.synchronized();
        let out = &mut self.pending;
        match (a, b, n, op) {
            (None, None, 5, 'n') => out.extend_from_slice(b"\x1b[0n"),
            (Some(b'?'), None, 996, 'n') => out.extend_from_slice(color_scheme),
            (None | Some(b'?'), None, 6, 'n') => {
                let (r, c) = s.cursor_position();
                let row = r.saturating_sub(s.origin().unwrap_or(0)) + 1;
                let col = c.min(s.size().1.get() - 1) + 1;
                let prefix = if a.is_some() { "?" } else { "" };
                let _ = write!(out, "\x1b[{prefix}{row};{col}R");
            }
            (None, None, 0, 'c') => out.extend_from_slice(b"\x1b[?1;0c"),
            (Some(b'>'), None, 0, 'c') => out.extend_from_slice(b"\x1b[>0;1;0c"),
            (Some(b'>'), None, 0, 'q') => {
                let _ = write!(out, "\x1bP>|retty {}\x1b\\", env!("CARGO_PKG_VERSION"));
            }
            (None, None, 18, 't') => {
                let (rows, cols) = s.size();
                let _ = write!(out, "\x1b[8;{rows};{cols}t");
            }
            (Some(b'?'), Some(b'$'), _, 'p') => {
                let status = if n == 2026 {
                    if sync { 1 } else { 2 }
                } else {
                    private_mode(s, n)
                };
                let _ = write!(out, "\x1b[?{n};{status}$y");
            }
            (Some(b'$'), None, _, 'p') => {
                let _ = write!(out, "\x1b[{n};0$y");
            }
            (Some(b'?'), None, 0, 'u') => {
                let _ = write!(out, "\x1b[?{}u", s.keyboard_flags());
            }
            (Some(b'?'), None, 4, 'm') => {
                let _ = write!(out, "\x1b[>4;{}m", s.modify_other_keys());
            }
            _ => {}
        }
    }

    pub fn dcs(&mut self, s: &Screen, kind: u8, data: &[u8]) {
        if !self.ready() {
            return;
        }
        let mut reply = Vec::new();
        match kind {
            b'+' => {
                if data
                    .split(|&byte| byte == b';')
                    .any(|name| !valid_hex_name(name))
                {
                    return;
                }
                let known = data
                    .split(|&byte| byte == b';')
                    .all(|name| termcap_value(name).is_some());
                if known {
                    reply.extend_from_slice(b"\x1bP1+r");
                    for (i, name) in data.split(|&byte| byte == b';').enumerate() {
                        if i != 0 {
                            reply.push(b';');
                        }
                        reply.extend_from_slice(name);
                        reply.push(b'=');
                        reply.extend_from_slice(termcap_value(name).unwrap());
                    }
                } else {
                    reply.extend_from_slice(b"\x1bP0+r");
                    reply.extend_from_slice(data);
                }
            }
            b'$' => {
                if data.is_empty() || !data.iter().all(|byte| (0x20..=0x7e).contains(byte)) {
                    return;
                }
                match data {
                    b"m" => {
                        let formatted = s.attributes_formatted();
                        let Some(current) = formatted.strip_prefix("\x1b[m") else {
                            return;
                        };
                        reply.extend_from_slice(b"\x1bP1$r0");
                        if !current.is_empty() {
                            let Some(params) = current
                                .strip_prefix("\x1b[")
                                .and_then(|value| value.strip_suffix('m'))
                            else {
                                return;
                            };
                            reply.push(b';');
                            reply.extend_from_slice(params.as_bytes());
                        }
                        reply.push(b'm');
                    }
                    b"r" => {
                        let (top, bottom) = s.vertical_margins();
                        let _ = write!(reply, "\x1bP1$r{top};{bottom}r");
                    }
                    _ => {
                        reply.extend_from_slice(b"\x1bP0$r");
                        reply.extend_from_slice(data);
                    }
                }
            }
            _ => return,
        }
        reply.extend_from_slice(b"\x1b\\");
        self.status(&reply);
    }

    pub fn osc(&mut self, params: &[&[u8]]) {
        fn parse_index(index: &[u8]) -> Option<u8> {
            if index.is_empty() || index.len() > 3 || !index.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let value = index
                .iter()
                .fold(0u16, |n, digit| n * 10 + u16::from(*digit - b'0'));
            value.try_into().ok()
        }

        fn reply(out: &mut Vec<u8>, selector: &str, rgb: u32) {
            let v = |shift: u32| ((rgb >> shift) & 255) * 257;
            let _ = write!(
                out,
                "\x1b]{selector};rgb:{:04x}/{:04x}/{:04x}\x1b\\",
                v(16),
                v(8),
                v(0)
            );
        }

        if !self.ready() {
            return;
        }
        let palette = self.colors.as_ref().unwrap_or(&DARK);
        let mut response = Vec::new();
        match params {
            [b"4", queries @ ..] => {
                if queries.is_empty() || !queries.len().is_multiple_of(2) {
                    return;
                }
                for pair in queries.as_chunks::<2>().0 {
                    if pair[1] != b"?" || parse_index(pair[0]).is_none() {
                        return;
                    }
                }
                let ansi: &[u32; 16] = palette[3..].try_into().unwrap();
                for pair in queries.as_chunks::<2>().0 {
                    let i = parse_index(pair[0]).unwrap();
                    reply(&mut response, &format!("4;{i}"), indexed(i, ansi));
                    if response.len() > 8192 - self.pending.len() {
                        return;
                    }
                }
            }
            [cmd @ (b"10" | b"11" | b"12"), queries @ ..] => {
                let first = usize::from(cmd[1] - b'0');
                if queries.is_empty()
                    || queries.len() > 3 - first
                    || !queries.iter().all(|query| *query == b"?")
                {
                    return;
                }
                for (n, &rgb) in palette.iter().enumerate().skip(first).take(queries.len()) {
                    reply(&mut response, &(10 + n).to_string(), rgb);
                }
            }
            _ => return,
        }
        self.pending.extend_from_slice(&response);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::events::Events;

    fn parser() -> retty_vt::Parser<Events> {
        retty_vt::Parser::new_with_callbacks(
            5.try_into().unwrap(),
            20.try_into().unwrap(),
            20,
            Events::default(),
        )
    }

    fn process_batch(p: &mut retty_vt::Parser<Events>, bytes: &[u8]) {
        Replies::process(p, bytes, |events| &mut events.replies);
    }

    #[test]
    fn inline_status_redraw_does_not_publish_the_column_before_backtab() {
        // agy 1.5.31, 104x32, 25.362 s (100 ms after the previous read).
        // One 68-byte PTY read. Split before CBT, and exercise the same
        // redraw without the negotiated DEC 2026 envelope.
        let redraw = "\r\x1b[3A⣾  \x1b[90mRunning command...\x1b[94m 11s\x1b[m\n\n\n";
        for (start, end) in [("\x1b[?2026h", "\x1b[?2026l"), ("", "")] {
            let mut p = retty_vt::Parser::new_with_callbacks(
                8.try_into().unwrap(),
                48.try_into().unwrap(),
                0,
                Events::default(),
            );
            process_batch(&mut p, b"\x1b[?5W\x1b[?2027h\x1b[6;1H> /usage");
            let started = Instant::now();
            process_batch(&mut p, format!("{start}{redraw}").as_bytes());
            assert_eq!(p.screen().cursor_position(), (5, 25));
            // Check the snapshot at the read boundary, even if the test
            // thread was descheduled for longer than the hold.
            let replies = &p.callbacks().replies;
            let (deadline, visible) = if start.is_empty() {
                replies.redraw.as_ref().unwrap()
            } else {
                replies.frozen.as_ref().unwrap()
            };
            assert!(*deadline > started);
            assert_eq!(visible.cursor_position(), (5, 8));
            assert!(!visible.hide_cursor());
            process_batch(&mut p, format!("\x1b[3Z{end}").as_bytes());
            let replies = &p.callbacks().replies;
            assert!(replies.frozen.is_none() && replies.redraw.is_none());
            assert_eq!(p.screen().cursor_position(), (5, 8));
            assert!(p.screen().contents().contains("Running command... 11s"));
        }
    }

    #[test]
    fn inline_redraw_does_not_delay_prompt_edits_or_publish_an_early_show() {
        let mut p = parser();
        process_batch(&mut p, b"\x1b[4;1H> ");
        process_batch(&mut p, "\x1b[?25l中\x1b[?25h".as_bytes());
        assert_eq!(p.screen().cursor_position(), (3, 4));
        assert!(p.callbacks().replies.deadline().is_none());
        process_batch(&mut p, b"\x1b[?25l\x1b[2D\x1b[K\x1b[?25h");
        assert_eq!(p.screen().cursor_position(), (3, 2));
        assert!(p.callbacks().replies.deadline().is_none());

        process_batch(&mut p, b"\x1b[?25l\r\x1b[2Aupdating\n\n\x1b[?25h");
        assert_eq!(p.screen().cursor_position(), (3, 8));
        let replies = &mut p.callbacks_mut().replies;
        assert_eq!(replies.frozen().unwrap().cursor_position(), (3, 2));
        // Passing the deadline between text and cursor paint cannot
        // switch screens until the next explicit expiry check.
        replies.redraw.as_mut().unwrap().0 = Instant::now();
        assert_eq!(replies.frozen().unwrap().cursor_position(), (3, 2));
        assert!(replies.expire());
        assert!(replies.frozen().is_none());
    }

    #[test]
    fn inline_redraw_hold_is_bounded_and_does_not_change_replies() {
        let mut p = parser();
        process_batch(&mut p, b"\x1b[4;1H> ");
        process_batch(&mut p, b"x");
        assert!(p.callbacks().replies.deadline().is_none());
        process_batch(&mut p, b"\x1b[?25l\x1b[2A\x1b[?2026$p\x1b[6n");
        let replies = &mut p.callbacks_mut().replies;
        assert_eq!(replies.take(), b"\x1b[?2026;2$y\x1b[2;4R");
        let (_, before) = replies.redraw.as_ref().unwrap();
        assert!(!before.hide_cursor());
        assert_eq!(before.cursor_position(), (3, 3));
        process_batch(&mut p, b"\x1b[2B\x1b[?25h");
        assert!(p.callbacks().replies.redraw.is_none());

        // A deliberate CUU, with no subsequent output, must still be shown.
        process_batch(&mut p, b"\x1b[A");
        let replies = &mut p.callbacks_mut().replies;
        replies.redraw.as_mut().unwrap().0 = Instant::now();
        assert!(replies.expire());
        assert!(replies.frozen().is_none());
        assert_eq!(p.screen().cursor_position(), (2, 3));

        process_batch(&mut p, b"\x1b[?1049h");
        process_batch(&mut p, b"\x1b[?25l\x1b[A");
        assert!(p.callbacks().replies.redraw.is_none());
    }

    #[test]
    fn fragmented_queries_use_the_position_when_received_and_bound_replies() {
        let mut p = parser();
        for byte in b"\x1b[3;7H\x1b[6n\x1b[H\x1b[5n\x1b[?2027$p" {
            p.process(&[*byte]);
        }
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[3;7R\x1b[0n\x1b[?2027;2$y"
        );
        p.process(&b"\x1b[5n".repeat(10_000));
        let responses = p.callbacks_mut().replies.take();
        assert!(!responses.is_empty() && responses.len() <= 8192);
        assert!(responses.chunks(4).all(|x| x == b"\x1b[0n"));
    }

    #[test]
    fn dec_2027_queries_track_mode_and_legacy_remains_the_default() {
        let mut p = parser();
        p.process("👩\u{200d}💻".as_bytes());
        assert_eq!(p.screen().cell(0, 0).unwrap().contents(), "👩\u{200d}");
        assert_eq!(p.screen().cell(0, 2).unwrap().contents(), "💻");
        assert_eq!(p.screen().cursor_position(), (0, 4));
        assert!(!p.screen().grapheme_cluster_mode());
        assert!(!p.screen().state_formatted().contains("2027"));

        p.process(b"\x1b[?2027h\x1b[?2027$p\x1b[?2027l\x1b[?2027$p");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[?2027;1$y\x1b[?2027;2$y"
        );
        assert!(!p.screen().grapheme_cluster_mode());

        p.process(b"\x1b[?1047$p\x1b[?1047h\x1b[?1047$p\x1b[?1047l\x1b[?1047$p");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[?1047;2$y\x1b[?1047;1$y\x1b[?1047;2$y"
        );
        assert!(!p.screen().alternate_screen());
    }

    #[test]
    fn dec_2027_preserves_graphemes_copy_cursor_and_snapshot_replay() {
        let mut p = parser();
        let text = "e\u{301}👩\u{200d}💻🇫🇷❤️";
        p.process(b"\x1b[?2027h");
        p.process(text.as_bytes());

        for (col, contents, wide) in [
            (0, "e\u{301}", false),
            (1, "👩\u{200d}💻", true),
            (3, "🇫🇷", true),
            (5, "❤️", true),
        ] {
            let cell = p.screen().cell(0, col).unwrap();
            assert_eq!(cell.contents(), contents);
            assert_eq!(cell.is_wide(), wide);
            if wide {
                assert!(p.screen().cell(0, col + 1).unwrap().is_wide_continuation());
            }
        }
        assert_eq!(p.screen().cursor_position(), (0, 7));
        assert_eq!(p.screen().contents_between(0, 0, 0, 7), text);

        let snapshot = p.screen().viewport().state_formatted();
        assert!(snapshot.starts_with("\x1b[?2027h"));
        let mut restored = parser();
        restored.process(snapshot.as_bytes());
        assert!(restored.screen().grapheme_cluster_mode());
        assert_eq!(restored.screen().contents_between(0, 0, 0, 7), text);
        assert_eq!(restored.screen().cursor_position(), (0, 7));
        assert_eq!(
            restored.screen().cell(0, 1).unwrap().contents(),
            "👩\u{200d}💻"
        );
        assert_eq!(restored.screen().cell(0, 3).unwrap().contents(), "🇫🇷");

        p.process(b"\x1b[?2027l");
        let snapshot = p.screen().viewport().state_formatted();
        assert!(snapshot.starts_with("\x1b[?2027h"));
        let mut restored = parser();
        restored.process(snapshot.as_bytes());
        assert!(!restored.screen().grapheme_cluster_mode());
        assert_eq!(restored.screen().contents_between(0, 0, 0, 7), text);
        assert_eq!(
            restored.screen().cell(0, 1).unwrap().contents(),
            "👩\u{200d}💻"
        );
        assert_eq!(restored.screen().cell(0, 3).unwrap().contents(), "🇫🇷");

        let blank = parser();
        let diff = p.screen().state_diff(blank.screen());
        assert!(diff.starts_with("\x1b[?2027h"));
        let mut restored = parser();
        restored.process(diff.as_bytes());
        assert!(!restored.screen().grapheme_cluster_mode());
        assert_eq!(restored.screen().contents_between(0, 0, 0, 7), text);
        assert_eq!(
            restored.screen().cell(0, 1).unwrap().contents(),
            "👩\u{200d}💻"
        );
    }

    #[test]
    fn dec_2027_vs16_at_right_edge_and_reflow_keep_cells_intact() {
        let mut p = retty_vt::Parser::new_with_callbacks(
            4.try_into().unwrap(),
            4.try_into().unwrap(),
            20,
            Events::default(),
        );
        p.process(b"\x1b[?2027h");
        let text = "abc❤️Z";
        p.process(text.as_bytes());
        assert!(!p.screen().cell(0, 3).unwrap().has_contents());
        assert_eq!(p.screen().cell(1, 0).unwrap().contents(), "❤️");
        assert!(p.screen().cell(1, 0).unwrap().is_wide());
        assert!(p.screen().cell(1, 1).unwrap().is_wide_continuation());
        assert_eq!(p.screen().cell(1, 2).unwrap().contents(), "Z");
        assert_eq!(p.screen().cursor_position(), (1, 3));
        assert_eq!(p.screen().contents_between(1, 0, 1, 3), "❤️Z");
        assert!(p.screen().row_wrapped(0));
        assert_eq!(p.screen().history_text(None, true)[0], text);
        p.set_size(4.try_into().unwrap(), 20.try_into().unwrap());
        assert_eq!(p.screen().contents(), text);
        assert_eq!(p.screen().cursor_position(), (0, 6));

        let mut p = parser();
        let text = "ab👩\u{200d}💻c🇫🇷d";
        p.process(b"\x1b[?2027h");
        p.process(text.as_bytes());
        for (width, cursor) in [(5, (1, 3)), (9, (0, 8)), (4, (1, 4)), (20, (0, 8))] {
            p.set_size(5.try_into().unwrap(), width.try_into().unwrap());
            assert_eq!(p.screen().history_text(None, true)[0], text);
            assert_eq!(p.screen().cursor_position(), cursor);
        }
    }

    #[test]
    fn dec_2027_bounds_grapheme_storage_without_moving_the_cursor() {
        let mut p = parser();
        p.process(b"\x1b[?2027h");
        p.process("e".as_bytes());
        p.process("\u{301}".repeat(1024).as_bytes());
        let cell = p.screen().cell(0, 0).unwrap();
        let contents = cell.contents();
        assert!(contents.starts_with('e'));
        assert!(contents.len() <= 22);
        assert_eq!(p.screen().cursor_position(), (0, 1));
        p.process(b"x");
        assert_eq!(p.screen().cell(0, 1).unwrap().contents(), "x");
        assert_eq!(p.screen().cursor_position(), (0, 2));
    }

    #[test]
    fn xtgettcap_reports_supported_values_and_rejects_unknown_names() {
        let mut p = parser();
        p.process(b"\x1bP+q544E;436F;524742\x1b\\\x1bP+q464f4f\x1b\\\x1bP+q544e;464f4f\x1b\\");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1bP1+r544E=787465726d2d323536636f6c6f72;436F=323536;524742=382f382f38\x1b\\\x1bP0+r464f4f\x1b\\\x1bP0+r544e;464f4f\x1b\\"
        );
    }

    #[test]
    fn decrqss_reports_current_sgr_and_active_vertical_margins() {
        let mut p = parser();
        p.process(b"\x1bP$qm\x1b\\\x1bP$qr\x1b\\");
        p.process(b"\x1b[1;31m\x1bP$qm\x1b\\\x1b[m");
        p.process(b"\x1b[2;4r\x1bP$qr\x1b\\");
        p.process(b"\x1b[?1049h\x1bP$qr\x1b\\\x1b[3;5r\x1bP$qr\x1b\\");
        p.process(b"\x1b[?1049l\x1bP$qr\x1b\\");
        p.set_size(6.try_into().unwrap(), 20.try_into().unwrap());
        p.process(b"\x1bP$qr\x1b\\\x1bP$qx\x1b\\");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1bP1$r0m\x1b\\\x1bP1$r1;5r\x1b\\\x1bP1$r0;31;1m\x1b\\\x1bP1$r2;4r\x1b\\\x1bP1$r1;5r\x1b\\\x1bP1$r3;5r\x1b\\\x1bP1$r2;4r\x1b\\\x1bP1$r1;6r\x1b\\\x1bP0$rx\x1b\\"
        );
    }

    #[test]
    fn split_dcs_queries_keep_reply_order_and_support_c1_st() {
        let mut p = parser();
        for byte in b"\x1b[31m\x1bP$qm\x1b\\\x1bP+q436f\x9c\x1b[5n" {
            p.process(&[*byte]);
        }
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1bP1$r0;31m\x1b\\\x1bP1+r436f=323536\x1b\\\x1b[0n"
        );
    }

    #[test]
    fn malformed_and_cancelled_dcs_queries_never_reply() {
        let mut p = parser();
        p.process(
            b"\x1bP+q\x1b\\\x1bP+q5\x1b\\\x1bP+qzz\x1b\\\x1bP+q;544e\x1b\\\x1bP0+q544e\x1b\\\x1bP$q\x1b\\\x1bP$qm\x07\x1b\\",
        );
        p.process(b"\x1bP+q544e\x18\x1bP$qm\x1a");
        p.process(b"\x1bP+q544e\x1b[5n\x1bP+q436f\x1b\\");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[0n\x1bP1+r436f=323536\x1b\\"
        );
    }

    #[test]
    fn oversized_dcs_is_discarded_and_replies_remain_atomic() {
        let mut p = parser();
        let mut oversized = b"\x1bP+q".to_vec();
        oversized.resize(16 * 1024, b'4');
        oversized.extend_from_slice(b"\x1b\\\x1bP+q436f\x1b\\");
        for chunk in oversized.chunks(17) {
            p.process(chunk);
        }
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1bP1+r436f=323536\x1b\\"
        );

        let mut query = b"\x1bP+q".to_vec();
        query.extend_from_slice(&[b'4'; 600]);
        query.extend_from_slice(b"\x1b\\");
        p.process(&query.repeat(100));
        let replies = p.callbacks_mut().replies.take();
        assert!(!replies.is_empty() && replies.len() <= 8192);
        assert!(replies.ends_with(b"\x1b\\"));
        assert!(replies.windows(3).any(|window| window == b"\x1bP0"));
    }

    #[test]
    fn keyboard_modes_restore_per_screen_and_ignore_unknown_flags() {
        let mut p = parser();
        p.process(b"\x1b[>7u\x1b[?u\x1b[?1049h\x1b[?u\x1b[>5u\x1b[>2u\x1b[?u\x1b[<u\x1b[?u\x1b[<u\x1b[?1049l\x1b[?u\x1b[<u\x1b[?u");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[?1u\x1b[?0u\x1b[?0u\x1b[?1u\x1b[?1u\x1b[?0u"
        );
    }

    #[test]
    fn repeated_synchronized_pairs_copy_once_per_parser_batch() {
        let mut p = parser();
        process_batch(&mut p, b"before");
        let pairs = "\x1b[?2026h\x1b[H\x1b[Jx\x1b[?2026l".repeat(64);
        process_batch(&mut p, pairs.as_bytes());
        assert_eq!(p.callbacks().replies.viewport_copies, 1);
        assert!(p.callbacks().replies.frozen().is_none());
        assert_eq!(p.screen().contents(), "x");

        // Reuse never crosses a batch, where the newly opened update must
        // freeze the screen that was committed by the preceding batch.
        process_batch(&mut p, b"\x1b[H\x1b[Jnext\x1b[?2026h");
        assert_eq!(p.callbacks().replies.viewport_copies, 2);
        assert_eq!(p.callbacks().replies.frozen().unwrap().contents(), "next");
    }

    #[test]
    fn synchronized_updates_expire_without_further_output() {
        let mut p = parser();
        p.process(b"before\x1b[?2026h\x1b[Hchange\x1b[?2026$p");
        assert_eq!(p.callbacks_mut().replies.take(), b"\x1b[?2026;1$y");
        assert_eq!(p.callbacks().replies.frozen().unwrap().contents(), "before");
        assert_eq!(p.screen().contents(), "change");
        let replies = &mut p.callbacks_mut().replies;
        replies.frozen.as_mut().unwrap().0 = Instant::now();
        assert!(replies.expire() && replies.frozen().is_none());
        p.process(b"\x1b[?2026hmore\x1b[?2026l");
        assert!(p.callbacks().replies.frozen().is_none());
    }

    #[test]
    fn color_queries_use_current_theme_and_never_answer_clipboard_reads() {
        let mut p = parser();
        p.process(b"\x1b]11;?\x07");
        let mut palette = DARK;
        palette[1] = 0xfcfcff;
        p.callbacks_mut().replies.colors = Some(palette);
        p.process(b"\x1b]11;?\x1b\\\x1b]4;256;?\x07\x1b]52;c;?\x07");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b]11;rgb:1515/1616/2020\x1b\\\x1b]11;rgb:fcfc/fcfc/ffff\x1b\\"
        );
    }

    #[test]
    fn fragmented_multi_color_queries_support_bel_st_and_current_colors() {
        let mut p = parser();
        let mut palette = DARK;
        palette[0] = 0x010203;
        palette[1] = 0x112233;
        palette[2] = 0xa0b0c0;
        palette[3] = 0x0a0b0c;
        palette[4] = 0xd0e0f0;
        p.callbacks_mut().replies.colors = Some(palette);
        for byte in b"\x1b]4;0;?;1;?;16;?;255;?\x1b\\\x1b]10;?;?;?\x07" {
            p.process(&[*byte]);
        }
        assert_eq!(
            p.callbacks_mut().replies.take(),
            concat!(
                "\x1b]4;0;rgb:0a0a/0b0b/0c0c\x1b\\",
                "\x1b]4;1;rgb:d0d0/e0e0/f0f0\x1b\\",
                "\x1b]4;16;rgb:0000/0000/0000\x1b\\",
                "\x1b]4;255;rgb:eeee/eeee/eeee\x1b\\",
                "\x1b]10;rgb:0101/0202/0303\x1b\\",
                "\x1b]11;rgb:1111/2222/3333\x1b\\",
                "\x1b]12;rgb:a0a0/b0b0/c0c0\x1b\\",
            )
            .as_bytes()
        );
    }

    #[test]
    fn malformed_multi_color_queries_do_not_produce_partial_replies() {
        let mut p = parser();
        for query in [
            "\x1b]4;0;?;256;?\x07",
            "\x1b]4;0;?;+1;?\x1b\\",
            "\x1b]4;0;?;;?\x07",
            "\x1b]4;0;?;1\x07",
            "\x1b]4;0;?;1;red\x07",
            "\x1b]4;0000;?\x07",
            "\x1b]10;?;?;?;?\x07",
        ] {
            p.process(query.as_bytes());
            assert!(
                p.callbacks_mut().replies.take().is_empty(),
                "unexpected reply to {query:?}"
            );
        }
    }

    #[test]
    fn color_scheme_queries_and_notifications_track_dec_2031() {
        fn set_colors(p: &mut retty_vt::Parser<Events>, colors: Colors) -> Vec<u8> {
            let (screen, events) = p.screen_and_callbacks_mut();
            events.replies.set_colors(screen, colors);
            events.replies.take()
        }

        let mut p = parser();
        p.process(b"\x1b[?996n\x1b[?2031$p");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[?997;1n\x1b[?2031;2$y"
        );

        let mut light = DARK;
        light[1] = 0xfcfcff;
        assert!(set_colors(&mut p, light).is_empty(), "mode is disabled");
        p.process(b"\x1b[?2031h\x1b[?2031$p\x1b[?996n");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[?2031;1$y\x1b[?997;2n"
        );

        let snapshot = p.screen().state_formatted();
        assert!(snapshot.contains("\x1b[?2031h"));
        let mut replay = parser();
        replay.process(snapshot.as_bytes());
        assert!(replay.screen().report_color_scheme());
        assert!(replay.callbacks_mut().replies.take().is_empty());

        let mut dark = DARK;
        dark[1] = 0x101010;
        assert_eq!(set_colors(&mut p, dark), b"\x1b[?997;1n");
        let mut other_dark = dark;
        other_dark[0] = 0;
        other_dark[1] = 0x202020;
        assert!(set_colors(&mut p, other_dark).is_empty());
        assert_eq!(set_colors(&mut p, light), b"\x1b[?997;2n");
        assert!(set_colors(&mut p, light).is_empty());

        p.process(b"\x1b[?2031l");
        assert!(set_colors(&mut p, dark).is_empty());
        p.process(b"\x1b[?996n\x1b[?2031$p");
        assert_eq!(
            p.callbacks_mut().replies.take(),
            b"\x1b[?997;1n\x1b[?2031;2$y"
        );
    }

    #[test]
    fn reflow_preserves_wide_glyphs_styles_and_hard_breaks_across_history() {
        let mut p = parser();
        let text = "123456789中xyz";
        p.process(format!("\x1b[31m{text}\r\nend").as_bytes());
        for width in [10u16, 20, 10] {
            p.set_size(2.try_into().unwrap(), width.try_into().unwrap());
            assert_eq!(p.screen().history_text(None, true), [text, "end"]);
            let start = if width == 10 { 0 } else { 9 };
            let glyph = p.screen().cell(0, start).unwrap();
            assert!(glyph.is_wide());
            assert_eq!(glyph.fgcolor(), retty_vt::Color::Idx(1));
        }
        p.process(b"\x1b[H\x1b[2J");
        p.process(text.as_bytes());
        assert!(p.screen().row_wrapped(0));
        assert_eq!(p.screen().history_text(None, true).last().unwrap(), text);
    }

    #[test]
    fn xtversion_reports_retty_version() {
        let mut p = parser();
        p.process(b"\x1b[>q\x1b[>0q");
        let expected = format!(
            "\x1bP>|retty {v}\x1b\\\x1bP>|retty {v}\x1b\\",
            v = env!("CARGO_PKG_VERSION")
        );
        assert_eq!(p.callbacks_mut().replies.take(), expected.as_bytes());
    }
}
