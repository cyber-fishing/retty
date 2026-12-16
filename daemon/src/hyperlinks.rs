//! OSC 8 links belong to displayed cells, not to matching strings elsewhere.
//! retty-vt carries opaque hyperlink identifiers beside cells via alacritty_terminal.
use retty_vt::Screen;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const MAX_URL: usize = 8192;
const MAX_SPANS: usize = 128;
const MAX_BYTES: usize = 128 * 1024;

/// A single visible row, in terminal columns (end exclusive).
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Serialize, Deserialize)]
pub struct Hyperlink {
    row: u16,
    start: u16,
    end: u16,
    url: String,
}

// Frame debug output must not reveal hidden authorization URLs.
impl std::fmt::Debug for Hyperlink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hyperlink")
            .field("row", &self.row)
            .field("columns", &(self.start..self.end))
            .finish_non_exhaustive()
    }
}

fn allowed_file_rest(rest: &str) -> bool {
    let Some((host, path_and_more)) = rest.split_once('/') else {
        return false;
    };
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return false;
    }
    let raw_path = path_and_more.split(['?', '#']).next().unwrap_or("");
    if raw_path.is_empty() || raw_path.ends_with('/') {
        return false;
    }
    // Validate percent-encoding and forbid control characters or path separators
    // encoded inside the path (e.g. %00, %0a, %5c).
    let bytes = raw_path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2)) else {
                return false;
            };
            let (Some(hi), Some(lo)) = ((hi as char).to_digit(16), (lo as char).to_digit(16))
            else {
                return false;
            };
            decoded.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let Ok(path) = std::str::from_utf8(&decoded) else {
        return false;
    };
    !path.is_empty() && !path.ends_with('/') && !path.chars().any(|c| c.is_control() || c == '\\')
}

fn allowed(url: &str) -> bool {
    if url.len() > MAX_URL
        || url
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
        !rest.is_empty() && !rest.starts_with(['/', '?', '#'])
    } else if scheme.eq_ignore_ascii_case("file") {
        allowed_file_rest(rest)
    } else {
        false
    }
}

/// A published target. Row IDs may outlive this entry, but cannot resolve without it.
struct Span {
    id: u32,
    url: String,
}

impl Span {
    fn bytes(&self) -> usize {
        self.url.len()
    }
}

#[derive(Default)]
pub struct Links {
    /// A target is not resolvable until its OSC 8 terminator arrives.
    pending: Option<(bool, u32, String)>,
    next_id: u32,
    spans: VecDeque<Span>,
    bytes: usize,
}

impl Links {
    pub fn cancel(&mut self, screen: &mut Screen) {
        self.pending = None;
        screen.set_active_hyperlink(0);
    }

    fn next_id(&mut self) -> Option<u32> {
        // Never recycle an ID that could remain in old scrollback cells.
        self.next_id = self.next_id.checked_add(1)?;
        Some(self.next_id)
    }

    fn publish(&mut self, id: u32, url: String) {
        self.bytes += url.len();
        self.spans.push_back(Span { id, url });
        while self.spans.len() > MAX_SPANS || self.bytes > MAX_BYTES {
            self.bytes -= self.spans.pop_front().unwrap().bytes();
        }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn publish_new(&mut self, url: String) -> Option<u32> {
        let id = self.next_id()?;
        self.publish(id, url);
        Some(id)
    }

    pub fn osc(&mut self, screen: &mut Screen, params: &[&[u8]]) {
        let [b"8", ..] = params else { return };
        let previous = self.pending.take();
        // A new, closed, invalid, or truncated OSC 8 never extends its predecessor.
        screen.set_active_hyperlink(0);
        let [_, _, parts @ ..] = params else { return };
        // vte caps OSC at 16 fields. Never use a possibly truncated target.
        if params.len() >= 16
            || parts.is_empty()
            || parts.iter().map(|p| p.len()).sum::<usize>() > MAX_URL
        {
            return;
        }
        if matches!(parts, [b""]) {
            if let Some((was_alt, id, url)) = previous
                && was_alt == screen.alternate_screen()
            {
                self.publish(id, url);
            }
            return;
        }
        if let Ok(url) = String::from_utf8(parts.join(&b';'))
            && allowed(&url)
            && let Some(id) = self.next_id()
        {
            screen.set_active_hyperlink(id);
            self.pending = Some((screen.alternate_screen(), id, url));
        }
    }

    fn label_allows(screen: &Screen, row: u16, start: u16, end: u16, url: &str) -> bool {
        let mut label = String::new();
        for col in start..end {
            if let Some(cell) = screen.cell(row, col) {
                label.push_str(cell.contents());
            }
        }
        let label = label.trim();
        !allowed(label) || url.starts_with(label)
    }

    #[cfg(unix)]
    pub fn visible(&self, screen: &Screen) -> Vec<Hyperlink> {
        if self.spans.is_empty() {
            return Vec::new();
        }
        let mut links = Vec::new();
        let (rows, cols) = screen.size();
        'rows: for row in 0..rows.get() {
            let mut col = 0;
            while col < cols.get() {
                let id = screen.hyperlink(row, col);
                if id == 0 {
                    col += 1;
                    continue;
                }
                let start = col;
                col += 1;
                while col < cols.get() && screen.hyperlink(row, col) == id {
                    col += 1;
                }
                let Some(span) = self.spans.iter().find(|span| span.id == id) else {
                    continue;
                };
                links.push(Hyperlink {
                    row,
                    start,
                    end: col,
                    url: span.url.clone(),
                });
                if links.len() == MAX_SPANS {
                    break 'rows;
                }
            }
        }
        links
    }

    /// Restores links into row metadata so subsequent edits and resizes remain exact.
    #[cfg(unix)]
    pub fn restore_on(&mut self, screen: &mut Screen, links: &[Hyperlink]) {
        self.clear(screen);
        for link in links.iter().take(MAX_SPANS) {
            if !allowed(&link.url)
                || link.start >= link.end
                || link.end > screen.size().1.get()
                || link.row >= screen.size().0.get()
            {
                continue;
            }
            if let Some(id) = self.publish_new(link.url.clone()) {
                screen.set_hyperlink_range(link.row, link.start..link.end, id);
            }
        }
    }

    pub fn clear(&mut self, screen: &mut Screen) {
        // Visible rows may survive a history clear. Never reuse their IDs.
        self.cancel(screen);
        self.spans.clear();
        self.bytes = 0;
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn at(&self, screen: &Screen, row: u16, col: u16) -> Option<&str> {
        self.hit(screen, row, col).map(|(url, _)| url)
    }

    pub fn hit(&self, screen: &Screen, row: u16, col: u16) -> Option<(&str, std::ops::Range<u16>)> {
        let id = screen.hyperlink(row, col);
        if id != 0 {
            let span = self.spans.iter().find(|span| span.id == id)?;
            let mut start = col;
            while start > 0 && screen.hyperlink(row, start - 1) == id {
                start -= 1;
            }
            let mut end = col + 1;
            while end < screen.size().1.get() && screen.hyperlink(row, end) == id {
                end += 1;
            }
            return Self::label_allows(screen, row, start, end, &span.url)
                .then_some((span.url.as_str(), start..end));
        }
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::events::Events;
    fn parser() -> retty_vt::Parser<Events> {
        retty_vt::Parser::new_with_callbacks(
            3.try_into().unwrap(),
            12.try_into().unwrap(),
            2,
            Events::default(),
        )
    }

    #[test]
    fn osc8_preserves_semicolons_wide_cells_scroll_and_soft_wraps() {
        let mut p = parser();
        let url = "https://example.org/a;b?q=%2F&x=2!";
        for part in format!("  \x1b]8;id=1;{url}\x1b\\登录 12345more\x1b]8;;\x1b\\")
            .as_bytes()
            .chunks(3)
        {
            p.process(part);
        }
        for (row, col) in [(0, 2), (0, 3), (0, 11), (1, 3)] {
            assert_eq!(p.callbacks().links.at(p.screen(), row, col), Some(url));
        }
        assert!(p.callbacks().links.at(p.screen(), 0, 1).is_none());
        p.process(b"\r\n\r\n");
        p.screen_mut().set_scrollback(1);
        assert_eq!(p.callbacks().links.at(p.screen(), 0, 2), Some(url));
        p.screen_mut().set_scrollback(0);
        p.process(b"\r\n\r\n\r\n\r\n");
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
    }

    #[test]
    fn osc8_repaint_invalidates_links_and_replaces_changed_targets() {
        let mut p = parser();
        for url in ["https://one.example", "https://two.example"] {
            p.process(format!("\r\x1b]8;;{url}\x07login\x1b]8;;\x07").as_bytes());
            assert_eq!(p.callbacks().links.at(p.screen(), 0, 3), Some(url));
        }
        p.process(b"\r\x1b[2K");
        p.process(b"login");
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
    }

    #[test]
    fn cancelled_and_oversized_osc_never_open_a_prefix_or_swallow_the_next_query() {
        for end in [b"\x18".as_slice(), b"\x1a", b"\x1b[0m"] {
            let mut p = parser();
            p.process(b"\x1b]8;;https://example.org");
            for b in end {
                p.process(&[*b]);
            }
            p.process(b"login\x1b]8;;\x07");
            assert!(p.callbacks().links.visible(p.screen()).is_empty());
        }
        let mut p = parser();
        p.process(b"\x1b]8;;https://example.org\x07login\x1b]2;");
        for _ in 0..1024 {
            p.process(&[b'a'; 4096]);
        }
        p.process(b"\x1b");
        p.process(b"\\\x1b]8;;\x07\x1b[5nOK");
        assert!(p.callbacks().title.is_empty());
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
        assert_eq!(p.callbacks_mut().replies.take(), b"\x1b[0n");
        assert_eq!(p.screen().contents(), "loginOK");
    }

    #[test]
    fn osc8_bounded_and_rejects_untrusted_or_incomplete_targets() {
        let mut p = parser();
        for bad in [
            "javascript:alert(1)",
            "file://hostonly",
            "file:///",
            "file:///tmp/dir/",
            "file:///tmp/bad%zz",
            "file:///tmp/bad%00x",
            "file:///tmp/bad%0ax",
            "file://user@host/tmp/a",
            "https:///bad",
            "http://x y",
            "https://bad\\path",
            &format!("https://example.org/{}", "x".repeat(MAX_URL)),
            &format!("https://example.org/{}", ";".repeat(20)),
        ] {
            p.process(format!("\r\x1b]8;;{bad}\x07login\x1b]8;;\x07").as_bytes());
            assert!(p.callbacks().links.visible(p.screen()).is_empty(), "{bad}");
        }
        for good in [
            "file:///tmp/a.txt",
            "file://forgets/home/hw/main.tex#L8",
            "file:///tmp/my%20report.pdf",
        ] {
            p.process(format!("\r\x1b[2K\x1b]8;;{good}\x07doc\x1b]8;;\x07").as_bytes());
            assert_eq!(p.callbacks().links.at(p.screen(), 0, 1), Some(good));
        }
        // Spoofed label naming another URL or file destination is still rejected.
        p.process(b"\r\x1b[2K\x1b]8;;file:///etc/passwd\x07https://x\x1b]8;;\x07");
        assert!(p.callbacks().links.at(p.screen(), 0, 3).is_none());
        p.process(b"\r\x1b[2K\x1b]8;;https://other.example\x07https://x\x1b]8;;\x07");
        assert!(p.callbacks().links.at(p.screen(), 0, 3).is_none());
        p.process(b"\r\x1b[2K\x1b]8;;https://example.org\x07login");
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
        for _ in 0..1000 {
            p.process(b"\r\n\x1b]8;;https://example.org\x07login\x1b]8;;\x07");
        }
        assert!(p.callbacks().links.spans.len() <= MAX_SPANS);
        assert!(p.callbacks().links.bytes <= MAX_BYTES);
    }

    #[test]
    fn clearing_history_does_not_reassign_visible_links() {
        let mut p = parser();
        p.process(b"\x1b]8;;https://old.example\x07login\x1b]8;;\x07");
        let (screen, events) = p.screen_and_callbacks_mut();
        screen.clear_scrollback();
        events.links.clear(screen);
        p.process(b"\r\n\x1b]8;;https://new.example\x07login\x1b]8;;\x07");
        assert_eq!(p.callbacks().links.at(p.screen(), 0, 1), None);
        assert_eq!(
            p.callbacks().links.at(p.screen(), 1, 1),
            Some("https://new.example")
        );
    }

    #[test]
    fn osc8_same_label_without_a_target_cannot_reveal_the_old_url() {
        let mut p = parser();
        p.process(b"\x1b]8;;https://one.example\x07login\x1b]8;;\x07");
        assert_eq!(
            p.callbacks().links.at(p.screen(), 0, 2),
            Some("https://one.example")
        );
        p.process(b"\rlogin");
        assert!(p.callbacks().links.at(p.screen(), 0, 2).is_none());
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
        p.process(b"\r\x1b]8;;https://two.example\x07login\x1b]8;;\x07");
        assert_eq!(
            p.callbacks().links.at(p.screen(), 0, 2),
            Some("https://two.example")
        );
    }

    #[test]
    fn osc8_follows_cells_through_repeated_reflow() {
        let mut p = parser();
        let url = "https://example.org/reflow";
        p.process(format!("\x1b]8;;{url}\x07login12345\x1b]8;;\x07").as_bytes());
        for _ in 0..8 {
            p.set_size(3.try_into().unwrap(), 5.try_into().unwrap());
            for (row, col) in [(0, 0), (0, 4), (1, 0), (1, 4)] {
                assert_eq!(p.callbacks().links.at(p.screen(), row, col), Some(url));
            }
            p.set_size(3.try_into().unwrap(), 12.try_into().unwrap());
            for col in [0, 5, 9] {
                assert_eq!(p.callbacks().links.at(p.screen(), 0, col), Some(url));
            }
        }
        assert_eq!(p.callbacks().links.spans.len(), 1);
        assert_eq!(p.callbacks().links.visible(p.screen()).len(), 1);
        p.process(b"\rlogin12345");
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
    }

    #[test]
    fn osc8_scrolling_and_alternate_screens_keep_their_own_cells() {
        let mut p = parser();
        let primary = "https://primary.example";
        let alternate = "https://alternate.example";
        p.process(format!("\x1b]8;;{primary}\x07main\x1b]8;;\x07").as_bytes());
        p.process(b"\x1b[?47h");
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
        p.process(format!("\x1b]8;;{alternate}\x07alt\x1b]8;;\x07").as_bytes());
        assert_eq!(p.callbacks().links.at(p.screen(), 0, 1), Some(alternate));
        p.process(b"\r\n\r\n\r\n");
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
        p.process(b"\x1b[?47l");
        assert_eq!(p.callbacks().links.at(p.screen(), 0, 1), Some(primary));
        p.process(b"\x1b[?47h\x1b]8;;https://pending.example\x07bad");
        assert!(p.callbacks().links.visible(p.screen()).is_empty());
        p.process(b"\x1b[?47l\x1b]8;;\x07");
        assert_eq!(p.callbacks().links.at(p.screen(), 0, 1), Some(primary));
    }

    #[test]
    fn osc8_restored_rows_survive_reflow_and_same_label_overwrite() {
        let mut source = parser();
        let url = "https://example.org/restored";
        source.process(format!("\x1b]8;;{url}\x07login12345\x1b]8;;\x07").as_bytes());
        let saved = source.callbacks().links.visible(source.screen());
        let mut restored = parser();
        restored.process(b"login12345");
        let (screen, events) = restored.screen_and_callbacks_mut();
        events.links.restore_on(screen, &saved);
        assert_eq!(
            restored.callbacks().links.at(restored.screen(), 0, 4),
            Some(url)
        );
        restored.set_size(3.try_into().unwrap(), 5.try_into().unwrap());
        assert_eq!(
            restored.callbacks().links.at(restored.screen(), 1, 4),
            Some(url)
        );
        restored.process(b"\r\x1b[1;1Hlogin12345");
        assert!(
            restored
                .callbacks()
                .links
                .visible(restored.screen())
                .is_empty()
        );
    }
}
