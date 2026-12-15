//! Temporary grid cells for IME composition. Never feed these into the VT parser.
use std::collections::VecDeque;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Default)]
pub(super) enum Mark<'a> {
    #[default]
    Unmarked,
    /// A wide grapheme could not fit in the final cell.
    Blank,
    Text(&'a str, u16),
    Continuation,
}

#[derive(Default)]
pub(super) struct Layout<'a> {
    lines: VecDeque<Vec<Mark<'a>>>,
    /// Number of screen rows temporarily pushed out of view, capped at screen height.
    pub(super) shift: u16,
    pub(super) caret: Option<(u16, u16)>,
}

impl<'a> Layout<'a> {
    pub(super) fn new(screen: &retty_vt::Screen, text: &'a str, cursor: Option<usize>) -> Self {
        let mut layout = Self::default();
        if text.is_empty() || screen.scrollback() != 0 {
            return layout;
        }
        let (rows, cols) = screen.size();
        let (rows, cols) = (rows.get(), cols.get());
        let (row, col) = super::cursor_cell(screen);
        layout.lines.resize_with(usize::from(row) + 1, Vec::new);
        // After a write to the right margin the next printable glyph wraps.
        let start = if screen.cursor_position().1 == cols {
            cols
        } else {
            col
        };
        layout
            .lines
            .back_mut()
            .unwrap()
            .resize(start.into(), Mark::Unmarked);

        let cursor = cursor.unwrap_or(text.len());
        for (index, cluster) in text.grapheme_indices(true) {
            // Unicode segmentation treats CRLF as one grapheme. Resolve hard
            // breaks before pending soft wraps to avoid an extra empty line.
            let newline = matches!(cluster, "\r" | "\n" | "\r\n" | "\u{2028}" | "\u{2029}");
            let width = retty_vt::display_width(cluster).min(2) as u16;
            if !newline && (width == 0 || cluster.chars().any(char::is_control)) {
                continue;
            }
            if !newline && layout.col() > cols.saturating_sub(width) {
                layout
                    .lines
                    .back_mut()
                    .unwrap()
                    .resize(cols.into(), Mark::Blank);
                if !layout.next_line(rows) {
                    break;
                }
            }
            // A host offset inside a grapheme snaps to its leading edge.
            if layout.caret.is_none() && cursor < index + cluster.len() {
                layout.caret = Some(layout.position());
            }
            if newline {
                if !layout.next_line(rows) {
                    break;
                }
            } else {
                let line = layout.lines.back_mut().unwrap();
                if width > cols {
                    line.push(Mark::Blank);
                } else {
                    line.push(Mark::Text(cluster, width));
                    if width == 2 {
                        line.push(Mark::Continuation);
                    }
                }
            }
        }
        if layout.caret.is_none() {
            layout.caret = Some(layout.position());
        }
        layout
    }

    fn col(&self) -> u16 {
        self.lines.back().unwrap().len() as u16
    }

    fn position(&self) -> (u16, u16) {
        (self.lines.len() as u16 - 1, self.col())
    }

    // Keep at most one viewport, recycling rows for long transcripts. Stop
    // laying out the suffix when another row would scroll the caret away.
    fn next_line(&mut self, rows: u16) -> bool {
        let mut next = Vec::new();
        if self.lines.len() == usize::from(rows) {
            if let Some((row, _)) = &mut self.caret {
                if *row == 0 {
                    return false;
                }
                *row -= 1;
            }
            self.shift = self.shift.saturating_add(1).min(rows);
            next = self.lines.pop_front().unwrap();
            next.clear();
        }
        self.lines.push_back(next);
        true
    }

    pub(super) fn line(&self, row: u16) -> &[Mark<'a>] {
        self.lines.get(usize::from(row)).map_or(&[], Vec::as_slice)
    }
}
