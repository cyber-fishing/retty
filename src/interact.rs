//! Pointer, wheel, selection, find and link handling for terminal panes.

use std::sync::Arc;

use retty_net::forward::{Connector, SshConnector, TcpConnector};
use retty_net::links::{self, Target};
use rune::{Drag, Phase, PointerEvent, TextEdit, Tx, WheelEvent};

use crate::app::{AppState, Search, SelectUnit, Selection};
use crate::terminal::KeyModes;
use crate::terminal::{CellText, MouseKind, cells_text, encode_key, encode_mouse, row_cells};

pub const SEARCH_FIELD: &str = "search-field";

fn is_word_char(text: &str) -> bool {
    text.chars()
        .all(|ch| ch.is_alphanumeric() || "_-./~:@%+#?=&".contains(ch))
}

/// Column range of the word around `col` in a row's cells.
fn word_bounds(cells: &[CellText], col: u16) -> (u16, u16) {
    let Some(index) = cells.iter().rposition(|(c, _)| *c <= col) else {
        return (col, col);
    };
    if !is_word_char(&cells[index].1) || cells[index].1 == " " {
        return (cells[index].0, cells[index].0);
    }
    let mut start = index;
    while start > 0 && is_word_char(&cells[start - 1].1) && cells[start - 1].1 != " " {
        start -= 1;
    }
    let mut end = index;
    while end + 1 < cells.len() && is_word_char(&cells[end + 1].1) && cells[end + 1].1 != " " {
        end += 1;
    }
    (cells[start].0, cells[end].0)
}

/// Follow soft wraps only. Notebook URLs commonly split across three or more
/// visual rows. A hard line break must never become part of the token.
fn link_at_cell(screen: &vt100::Screen, row: u16, col: u16) -> Option<links::Link> {
    let (rows, cols) = screen.size();
    let col = if screen.cell(row, col)?.is_wide_continuation() {
        col.checked_sub(1)?
    } else {
        col
    };
    if !screen.cell(row, col)?.has_contents() {
        return None;
    }
    let mut first = row;
    while first > 0 && screen.row_wrapped(first - 1) {
        first -= 1;
    }
    let mut line = String::new();
    let mut index = 0;
    let mut wraps = false;
    for r in first..rows.get() {
        for c in 0..cols.get() {
            let cell = screen.cell(r, c)?;
            if cell.is_wide_continuation()
                || (c + 1 == cols.get()
                    && !cell.has_contents()
                    && screen.row_wrapped(r)
                    && screen.cell(r + 1, 0).is_some_and(vt100::Cell::is_wide))
            {
                continue;
            }
            let value = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            if (r, c) < (row, col) {
                index += value.chars().count();
            }
            line.push_str(value);
        }
        wraps = screen.row_wrapped(r);
        if !wraps {
            break;
        }
    }
    // Discard the incomplete token before punctuation trimming could turn
    // e.g. a clipped "http://localhost:" into a link to the wrong port.
    if wraps {
        line.truncate(line.rfind(links::is_terminator)?);
    }
    let link = links::link_at(&line, index)?;
    let (scheme, _) = link.url.split_once(':')?;
    ["http", "https", "mailto"]
        .iter()
        .any(|s| scheme.eq_ignore_ascii_case(s))
        .then_some(link)
}

/// Explicit OSC 8 destinations survive hard-wrapped TUI labels. Never infer a
/// target by joining separate lines when the program did not supply one.
fn link_url(session: &crate::terminal::TerminalSession, row: u16, col: u16) -> Option<String> {
    session
        .hyperlink(row, col)
        .map(str::to_owned)
        .or_else(|| link_at_cell(session.screen(), row, col).map(|link| link.url))
}

impl AppState {
    fn pane_terminal(&self, slot: usize) -> Option<usize> {
        self.visible_ids().get(slot).copied()
    }

    /// The cell under a point in a pane's own coordinates.
    fn cell_at(&self, slot: usize, x: f32, y: f32) -> (u16, u16) {
        let (rows, cols) = self.grid.get(slot).copied().unwrap_or(self.grid[0]);
        let col = (x / self.cell_width)
            .floor()
            .clamp(0.0, f32::from(cols.saturating_sub(1)));
        let row = (y / self.line_height())
            .floor()
            .clamp(0.0, f32::from(rows.saturating_sub(1)));
        (row as u16, col as u16)
    }

    /// No-button pointer motion: report cell changes in DECSET 1003 mode only.
    pub fn pane_hover(&mut self, slot: usize, event: &PointerEvent, mods: rune::Mods) {
        // Shift retains terminal selection, and held buttons are handled by pane_drag.
        if event.pressing || event.touch() || mods.shift {
            return;
        }
        let Some(id) = self.pane_terminal(slot) else {
            return;
        };
        let (row, col) = self.cell_at(slot, event.x, event.y);
        if self.mouse_hover == Some((id, row, col)) {
            return;
        }
        let Some(session) = self.session(id) else {
            return;
        };
        if let Some(bytes) = encode_mouse(session.screen(), MouseKind::Motion, row, col, mods) {
            session.send(bytes);
            self.mouse_hover = Some((id, row, col));
        }
    }

    /// A later entry into the same cell is a new hover, not a duplicate pixel move.
    pub fn pane_hover_leave(&mut self, slot: usize) {
        let id = self.pane_terminal(slot);
        if id.is_none()
            || self
                .mouse_hover
                .is_some_and(|(hover_id, _, _)| Some(hover_id) == id)
        {
            self.mouse_hover = None;
        }
    }

    /// Mouse presses and drags in a pane: focus, links, mouse reporting, selection.
    pub fn pane_drag(&mut self, slot: usize, drag: &Drag, tx: &mut Tx) {
        let Some(id) = self.pane_terminal(slot) else {
            return;
        };
        let (row, col) = self.cell_at(slot, drag.x, drag.y);
        let mods = drag.press_mods();
        let shortcut = mods.cmd || (!cfg!(target_os = "macos") && mods.ctrl);
        if self.pressed_link.is_some()
            && (drag.cancelled()
                || drag.dx.hypot(drag.dy) > 4.0
                || self.cell_at(slot, drag.start_x, drag.start_y) != (row, col))
        {
            self.pressed_link = None;
        }
        match drag.phase {
            Phase::Down => {
                self.pressed_link = None;
                self.focus_slot(slot);
                tx.focus(crate::app::pane_name(slot), false);
                if let Some(session) = self.session(id)
                    && !shortcut
                    && !mods.shift
                    && let Some(bytes) =
                        encode_mouse(session.screen(), MouseKind::Press(0), row, col, mods)
                {
                    session.send(bytes);
                    self.mouse_hover = None;
                    self.mouse_report = Some((slot, 0));
                    return;
                }
                if drag.clicks == 1 && (mods == rune::Mods::NONE || shortcut) {
                    self.pressed_link = self
                        .session(id)
                        .and_then(|session| link_url(session, row, col))
                        .map(|url| (id, url));
                }
                if !shortcut {
                    self.start_selection(id, row, col, drag.clicks);
                }
            }
            Phase::Move => {
                if let Some((report_slot, button)) = self.mouse_report {
                    if report_slot == slot
                        && let Some(session) = self.session(id)
                        && let Some(bytes) =
                            encode_mouse(session.screen(), MouseKind::Drag(button), row, col, mods)
                    {
                        session.send(bytes);
                    }
                    return;
                }
                if !shortcut {
                    self.extend_selection(id, row, col);
                }
            }
            Phase::Up => {
                if let Some((report_slot, button)) = self.mouse_report.take() {
                    if report_slot == slot
                        && let Some(session) = self.session(id)
                        && let Some(bytes) = encode_mouse(
                            session.screen(),
                            MouseKind::Release(button),
                            row,
                            col,
                            mods,
                        )
                    {
                        session.send(bytes);
                    }
                    return;
                }
                if self.selections.get(&id).is_some_and(Selection::is_empty) {
                    self.selections.remove(&id);
                }
                // Output can scroll or change between press and release.
                if let Some((pressed_id, url)) = self.pressed_link.take()
                    && pressed_id == id
                    && let Some(session) = self.session(id)
                    && link_url(session, row, col).is_some_and(|current| current == url)
                {
                    self.open_link(id, &url, tx);
                }
            }
        }
    }

    fn start_selection(&mut self, id: usize, row: u16, col: u16, clicks: u32) {
        let Some(session) = self.session(id) else {
            return;
        };
        let line = session.top_line() + usize::from(row);
        let cols = session.size().1;
        let unit = match clicks {
            2 => SelectUnit::Word,
            n if n >= 3 => SelectUnit::Line,
            _ => SelectUnit::Cell,
        };
        let (start, end) = match unit {
            SelectUnit::Cell => (col, col),
            SelectUnit::Word => word_bounds(&row_cells(session.screen(), row), col),
            SelectUnit::Line => (0, cols.saturating_sub(1)),
        };
        self.selections.insert(
            id,
            Selection {
                anchor: (line, start),
                head: (line, if unit == SelectUnit::Cell { col } else { end }),
                anchor_end: (line, end),
                unit,
            },
        );
    }

    fn extend_selection(&mut self, id: usize, row: u16, col: u16) {
        let Some(session) = self.session(id) else {
            return;
        };
        let line = session.top_line() + usize::from(row);
        let cols = session.size().1;
        let cells = row_cells(session.screen(), row);
        let Some(selection) = self.selections.get_mut(&id) else {
            return;
        };
        let before = (line, col) < selection.anchor;
        selection.head = match selection.unit {
            SelectUnit::Cell => (line, col),
            SelectUnit::Word => {
                let (start, end) = word_bounds(&cells, col);
                (line, if before { start } else { end })
            }
            SelectUnit::Line => (line, if before { 0 } else { cols.saturating_sub(1) }),
        };
    }

    /// The selection of terminal `id` in that terminal's viewport coordinates.
    pub fn selection_in_view(&self, id: usize) -> Option<((i32, u16), (i32, u16))> {
        let selection = self.selections.get(&id).filter(|s| !s.is_empty())?;
        let top = self.session(id)?.top_line() as i64;
        let ((l0, c0), (l1, c1)) = selection.range();
        let row = |line: usize| (line as i64 - top).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        Some(((row(l0), c0), (row(l1), c1)))
    }

    /// Text of the current selection, lines joined with newlines.
    pub fn selected_text(&mut self) -> Option<String> {
        let id = self.focused_id()?;
        let selection = self.selections.get(&id).filter(|s| !s.is_empty())?;
        let ((l0, c0), (l1, c1)) = selection.range();
        let session = self.session_mut(id)?;
        // Direct terminals own their history. A daemon snapshot begins at
        // the viewport's top; offscreen selections use the history RPC.
        let base = session
            .top_line()
            .saturating_sub(session.screen().scrollback_len() - session.screen().scrollback());
        let range = ((l0.checked_sub(base)?, c0), (l1.checked_sub(base)?, c1));
        let lines = session.screen().history_text(Some(range), true);
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Selects the whole visible screen of the focused terminal.
    pub fn select_all(&mut self) {
        let Some(id) = self.focused_id() else { return };
        let Some(session) = self.session(id) else {
            return;
        };
        let top = session.top_line();
        let (rows, cols) = session.size();
        self.selections.insert(
            id,
            Selection {
                anchor: (top, 0),
                head: (top + usize::from(rows) - 1, cols - 1),
                anchor_end: (top, 0),
                unit: SelectUnit::Cell,
            },
        );
    }

    /// The last `count` non-empty lines of the focused terminal, history included.
    pub fn recent_output(&mut self, count: usize) -> Option<String> {
        let id = self.focused_id()?;
        let mut text = self.session(id)?.screen().history_text(None, true);
        while text.last().is_some_and(String::is_empty) {
            text.pop();
        }
        let start = text.len().saturating_sub(count);
        Some(text[start..].join("\n"))
    }

    /// ⌘K: forget history and redraw the prompt.
    pub fn clear_history(&mut self) {
        if let Some(id) = self.focused_id()
            && let Some(session) = self.session_mut(id)
        {
            session.clear_history();
            session.send(vec![0x0c]);
            self.selections.remove(&id);
        }
    }

    /// Wheel over a pane: program mouse reports, arrow keys in full-screen programs, or history.
    pub fn pane_wheel(&mut self, slot: usize, event: &WheelEvent) -> bool {
        let Some(id) = self.pane_terminal(slot) else {
            return false;
        };
        let line_height = self.line_height();
        self.wheel_accum += event.dy / line_height;
        let lines = self.wheel_accum.trunc() as i32;
        if lines == 0 {
            return true;
        }
        self.wheel_accum -= lines as f32;
        let (row, col) = self.cell_at(slot, event.x, event.y);
        let Some(session) = self.session_mut(id) else {
            return false;
        };
        let up = lines > 0;
        let kind = if up {
            MouseKind::WheelUp
        } else {
            MouseKind::WheelDown
        };
        if !event.mods.shift && encode_mouse(session.screen(), kind, row, col, event.mods).is_some()
        {
            for _ in 0..lines.unsigned_abs() {
                if let Some(bytes) = encode_mouse(session.screen(), kind, row, col, event.mods) {
                    session.send(bytes);
                }
            }
        } else if session.screen().alternate_screen() {
            if !session.screen().alternate_scroll() {
                return true;
            }
            let key = rune::KeyEvent::from(if up { rune::Key::Up } else { rune::Key::Down });
            if let Some(bytes) = encode_key(&key, KeyModes::of(session.screen())) {
                for _ in 0..lines.unsigned_abs() {
                    session.send(bytes.clone());
                }
            }
        } else {
            session.scroll_by(lines as isize);
        }
        true
    }

    // ---- links ---------------------------------------------------------------------------

    /// Forward remote loopback services only after a completed click.
    fn open_link(&mut self, id: usize, url: &str, tx: &mut Tx) {
        match self.resolve_link(id, url) {
            Ok(url) => {
                if let Err(error) = tx.open_url_redacted_then(&url, |s: &mut Self, result, _| {
                    if let Err(error) = result {
                        s.warn(tr!("links.open", error = error));
                    }
                }) {
                    self.warn(tr!("links.open", error = error));
                }
            }
            Err(error) => self.warn(error),
        }
    }

    /// The URL to open for a link printed in terminal `id`: remote loopback services get a
    /// local forward (reused when it exists) and the URL is rewritten to it.
    pub fn resolve_link(&mut self, id: usize, url: &str) -> Result<String, String> {
        let session = self.session(id).ok_or(tr!("terminal.missing"))?;
        let target = links::classify(url);
        let Target::Loopback { port, .. } = target else {
            return Ok(url.to_owned());
        };
        if !session.is_remote() {
            return Ok(url.to_owned());
        }
        let page = self
            .config
            .page(&session.page_id)
            .ok_or(tr!("workspace.missing"))?;
        let machine = self
            .config
            .machine(&page.machine_id)
            .ok_or(tr!("machine.missing"))?
            .clone();
        let connector: Arc<dyn Connector> = match machine.destination() {
            #[cfg(unix)]
            Some(_) if session.hosted_remote => self
                .hosts
                .network(&machine.id)
                .ok_or(tr!("session.disconnected"))?,
            Some(destination) => Arc::new(SshConnector {
                destination,
                port: machine.port,
                identity_file: machine.identity_file.clone(),
                control_path: machine.control_path(),
            }),
            None => Arc::new(TcpConnector),
        };
        let host = target.connect_host().unwrap_or("127.0.0.1").to_owned();
        let mapping = self
            .forwards
            .ensure(&machine.id, connector, &host, port)
            .map_err(|error| tr!("links.forwardError", error = error))?;
        let local = links::rewrite(&target, mapping.local_port).ok_or(tr!("links.rewrite"))?;
        self.forward_urls.insert(mapping.id, local.clone());
        self.acknowledge(tr!(
            "links.forwarded",
            name = machine.name,
            host = host,
            port = port,
            local = mapping.local_port
        ));
        Ok(local)
    }

    // ---- find ----------------------------------------------------------------------------

    /// ⌘F: show the find bar for the focused terminal.
    pub fn open_search(&mut self, tx: &mut Tx) {
        let Some(id) = self.focused_id() else { return };
        let text = self
            .search
            .as_ref()
            .map(|search| search.edit.text.clone())
            .or_else(|| self.selected_text().filter(|text| !text.contains('\n')))
            .unwrap_or_default();
        let mut edit = TextEdit::new(text.clone());
        edit.anchor = 0;
        edit.focus = text.len();
        self.focus_requested = false;
        self.search = Some(Search {
            terminal: id,
            edit,
            indexed: None,
            matches: Vec::new(),
            current: None,
        });
        tx.focus(SEARCH_FIELD, false);
    }

    pub fn close_search(&mut self) {
        if let Some(search) = self.search.take()
            && let Some(session) = self.session_mut(search.terminal)
        {
            session.scroll_to(0);
        }
        self.focus_requested = true;
    }

    /// Moves to the previous (older) or next match and scrolls it into view.
    pub fn search_step(&mut self, older: bool) {
        let Some(search) = self.search.as_ref() else {
            return;
        };
        let id = search.terminal;
        let query = search.edit.text.to_lowercase();
        if query.is_empty() {
            return;
        }
        if search.indexed.as_deref() != Some(query.as_str()) {
            #[cfg(unix)]
            if self.request_text(id, crate::history::Action::Find(query.clone(), older)) {
                return;
            }
            let Some(session) = self.session_mut(id) else {
                return;
            };
            let lines = session.all_lines();
            let matches: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, cells)| {
                    cells_text(cells, 0, u16::MAX)
                        .to_lowercase()
                        .contains(&query)
                })
                .map(|(index, _)| index)
                .collect();
            if let Some(search) = self.search.as_mut() {
                search.indexed = Some(query);
                search.matches = matches;
                // Start below the newest line so the first step finds the newest match.
                search.current = None;
            }
        }
        let Some(search) = self.search.as_mut() else {
            return;
        };
        if search.matches.is_empty() {
            return;
        }
        let last = search.matches.len() - 1;
        let next = match (search.current, older) {
            (None, _) => last,
            (Some(0), true) => last,
            (Some(i), true) => i - 1,
            (Some(i), false) if i >= last => 0,
            (Some(i), false) => i + 1,
        };
        search.current = Some(next);
        let line = search.matches[next];
        if let Some(session) = self.session_mut(id) {
            session.reveal_line(line);
        }
    }

    /// The query to highlight in terminal `id`, if the find bar is open for it.
    pub fn search_query(&self, id: usize) -> &str {
        match &self.search {
            Some(search) if search.terminal == id => search.edit.text.as_str(),
            _ => "",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_extend_over_paths_and_stop_at_spaces() {
        let cells: Vec<CellText> = "ls /tmp/a.txt now"
            .chars()
            .enumerate()
            .map(|(i, c)| (i as u16, c.to_string()))
            .collect();
        assert_eq!(word_bounds(&cells, 5), (3, 12));
        assert_eq!(word_bounds(&cells, 0), (0, 1));
        assert_eq!(word_bounds(&cells, 2), (2, 2));
    }

    #[test]
    fn wrapped_link_preserves_token_and_obeys_real_newlines() {
        let mut p = vt100::Parser::new(8.try_into().unwrap(), 22.try_into().unwrap(), 50);
        let url = "https://localhost:9999/lab/tree?token=abcdef123456#section";
        p.process(format!("地址 {url}\r\nnext").as_bytes());
        for (row, col) in [(0, 5), (1, 12), (2, 3)] {
            assert_eq!(link_at_cell(p.screen(), row, col).unwrap().url, url);
        }
        assert!(link_at_cell(p.screen(), 3, 1).is_none());
        let mut restored = vt100::Parser::new(8.try_into().unwrap(), 22.try_into().unwrap(), 0);
        restored.process(p.screen().state_formatted().as_bytes());
        assert_eq!(link_at_cell(restored.screen(), 1, 12).unwrap().url, url);
    }

    #[test]
    fn link_hit_testing_respects_wide_cells_and_grid_bounds() {
        let mut p = vt100::Parser::new(6.try_into().unwrap(), 40.try_into().unwrap(), 0);
        let url = "https://example.org/文";
        p.process(
            format!("中{url}。\r\n>\r\n)\r\nfile:///tmp/x\r\nmailto:a@example.org").as_bytes(),
        );
        let last = 2 + "https://example.org/".len() as u16;
        for col in [2, last, last + 1] {
            assert_eq!(link_at_cell(p.screen(), 0, col).unwrap().url, url);
        }
        for (row, col) in [
            (0, 1),
            (0, last + 2),
            (1, 0),
            (2, 0),
            (3, 0),
            (6, 0),
            (0, 40),
        ] {
            assert!(link_at_cell(p.screen(), row, col).is_none());
        }
        assert_eq!(
            link_at_cell(p.screen(), 4, 0).unwrap().url,
            "mailto:a@example.org"
        );
    }

    #[test]
    fn clipped_wrap_does_not_open_a_truncated_url() {
        for cols in [16u16, 17] {
            let mut p = vt100::Parser::new(2.try_into().unwrap(), cols.try_into().unwrap(), 10);
            p.process(b"first\r\nhttp://localhost:8888/lab");
            assert!(link_at_cell(p.screen(), 0, 0).is_some());
            p.screen_mut().set_scrollback(1);
            assert!(link_at_cell(p.screen(), 1, 0).is_none());
        }
    }
}
