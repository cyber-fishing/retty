//! Retty: resize the primary grid without replaying escape sequences.
//! Stream old cells once, carrying the active and saved cursor through line
//! breaks. Memory is bounded by old and new scrollback capacities.
use super::{Grid, Pos, Size};
use crate::{Cell, row::Row};
use alloc::collections::VecDeque;

struct Output<F> {
    rows: VecDeque<Row>,
    limit: usize,
    dropped: usize,
    on_row: F,
}

impl<F: FnMut(&Row)> Output<F> {
    fn push(&mut self, row: Row) {
        if self.rows.len() == self.limit {
            let old = self.rows.pop_front().unwrap();
            (self.on_row)(&old);
            self.dropped += 1;
        }
        self.rows.push_back(row);
    }
}

impl Grid {
    pub(super) fn reflow<F: FnMut(&Row)>(&mut self, size: Size, on_row: F) {
        let history = self.scrollback.as_mut().unwrap();
        let height = usize::from(size.rows());
        let width = size.cols();
        let mut out = Output {
            rows: VecDeque::new(),
            limit: history.capacity.saturating_add(height),
            dropped: 0,
            on_row,
        };
        let top = history.rows.len();
        let missing = history.unbounded_len.saturating_sub(top);
        let old_width = self.size.cols();
        let cursors = [self.pos, self.saved_pos];
        let mut mapped = [(0_usize, 0_u16); 2];
        // Empty space below either cursor is significant: the saved cursor
        // can be restored after the resize, even when it is below the active one.
        let used = self.rows.iter().rposition(|r| r.used() > 0).unwrap_or(0);
        self.rows.truncate(
            used.max(usize::from(self.pos.row))
                .max(usize::from(self.saved_pos.row))
                + 1,
        );
        let mut dest = Row::new(width);
        let mut x = 0;
        let mut continuation = false;
        let mut source = history
            .rows
            .drain(..)
            .chain(self.rows.drain(..))
            .enumerate()
            .peekable();
        while let Some((y, row)) = source.next() {
            // If the previous source row ended exactly at the new width, its
            // continuation starts a new output row even when that row is blank.
            if continuation && x == width {
                dest.wrap(true);
                out.push(core::mem::replace(&mut dest, Row::new(width)));
                x = 0;
            }
            // Every cell before a soft wrap is significant. In particular, a
            // wide glyph printed in the last column can leave an otherwise
            // blank wrapped row; only its final padding cell is dispensable.
            let mut len = if row.wrapped() { old_width } else { row.used() };
            if row.wrapped()
                && len > 0
                && row.get(len - 1).unwrap_or(&Cell::DEFAULT) == &Cell::DEFAULT
                && source.peek().is_some_and(|(_, next)| {
                    next.get(0).is_some_and(Cell::is_wide)
                })
            {
                len -= 1;
            }
            for cursor in cursors {
                if y == top + usize::from(cursor.row) {
                    // Preserve space up to the insertion point. Extending a line
                    // by another cell here can create a spurious empty row.
                    len = len.max(cursor.col);
                }
            }
            for col in 0..=len {
                let cell = row.get(col).unwrap_or(&Cell::DEFAULT);
                let wide = cell.is_wide();
                if col < len && (x == width || (wide && x == width - 1)) {
                    dest.wrap(true);
                    out.push(core::mem::replace(&mut dest, Row::new(width)));
                    x = 0;
                }
                for (i, cursor) in cursors.iter().enumerate() {
                    if y == top + usize::from(cursor.row) && cursor.col == col {
                        mapped[i] = (out.dropped + out.rows.len(), x);
                    }
                }
                if col < len {
                    dest.set_reflow_cell(x, cell.clone(), row.hyperlink(col));
                    x += 1;
                }
            }
            continuation = row.wrapped();
            if !continuation {
                out.push(core::mem::replace(&mut dest, Row::new(width)));
                x = 0;
            }
        }
        drop(source);
        if continuation {
            out.push(dest);
        }
        let first = out.rows.len().saturating_sub(height);
        // Growing into rows already lost from bounded history inserts their
        // blank placeholders at the top, not blank rows below the cursor.
        let prefix =
            missing
                .min(height.saturating_sub(
                    out.dropped.saturating_add(out.rows.len()),
                ));
        for cursor in &mut mapped {
            cursor.0 += prefix;
        }
        let map = |(line, col): (usize, u16)| Pos {
            row: line.saturating_sub(out.dropped + first).min(height - 1)
                as u16,
            col,
        };
        self.pos = map(mapped[0]);
        self.saved_pos = map(mapped[1]);
        self.rows.extend(out.rows.drain(first..));
        if prefix > 0 {
            self.rows.splice(
                0..0,
                core::iter::repeat_with(|| Row::new(width)).take(prefix),
            );
        }
        self.rows.resize_with(height, || Row::new(width));
        for row in &mut out.rows {
            row.trim();
        }
        history.unbounded_len = missing
            .saturating_sub(prefix)
            .saturating_add(out.dropped)
            .saturating_add(out.rows.len());
        history.rows = out.rows;
        history.offset = 0;
        self.scroll_top = 0;
        self.scroll_bottom = size.rows() - 1;
        self.size = size;
    }
}
