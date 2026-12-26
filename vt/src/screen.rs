use std::fmt;
use std::num::NonZeroU16;
use std::ops::Range;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Cursor, Dimensions, Row, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell as AlacCell, Flags, Hyperlink as AlacHyperlink};
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    CursorShape as AlacCursorShape, CursorStyle as AlacCursorStyle, Handler as _,
    Hyperlink as VteHyperlink, NamedPrivateMode, PrivateMode,
};

use unicode_width::UnicodeWidthChar as _;

use crate::capture::{BasicFormattedCaptureRange, row_wrapped};
use crate::cell::{Attrs, Cell, Color};

/// Rune's logical key events support disambiguation, report-all and associated
/// text, but not alternate key codes or reliable press/repeat/release types.
const SUPPORTED_KEYBOARD_FLAGS: u16 = 0b0001_1001;

#[derive(Copy, Clone, Debug)]
pub(crate) struct TermSize {
    pub(crate) rows: usize,
    pub(crate) cols: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Keyboard {
    pub(crate) flags: u16,
    pub(crate) modify: u16,
    stack: Vec<u16>,
}

impl Keyboard {
    pub(crate) fn set(
        &mut self,
        prefix: u8,
        params: &alacritty_terminal::vte::Params,
        op: char,
    ) -> bool {
        let mut fields = params.iter();
        let (Some(&[first]), second, None) = (fields.next(), fields.next(), fields.next()) else {
            return false;
        };
        let enabled = first & SUPPORTED_KEYBOARD_FLAGS;
        match (prefix, op, second) {
            (b'>', 'u', None) => {
                if self.stack.len() == 32 {
                    self.stack.remove(0);
                }
                self.stack.push(self.flags);
                self.flags = enabled;
            }
            (b'<', 'u', None) => {
                let n = self
                    .stack
                    .len()
                    .saturating_sub(usize::from(first.max(1)) - 1);
                self.stack.truncate(n);
                self.flags = self.stack.pop().unwrap_or_default();
            }
            (b'=', 'u', None | Some([1])) => self.flags = enabled,
            (b'=', 'u', Some([2])) => self.flags |= enabled,
            (b'=', 'u', Some([3])) => self.flags &= !enabled,
            (b'>', 'm', Some([level @ 0..=2])) if first == 4 => {
                self.modify = *level;
            }
            (b'>', 'm', None) if first == 4 => self.modify = 0,
            _ => return false,
        }
        true
    }
}

/// The xterm mouse handling mode currently in use.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolMode {
    #[default]
    None,
    Press,
    PressRelease,
    ButtonMotion,
    AnyMotion,
}

/// The encoding to use for the enabled [`MouseProtocolMode`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolEncoding {
    #[default]
    Default,
    Utf8,
    Sgr,
}

/// The cursor's visual style (DECSCUSR).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum CursorStyle {
    #[default]
    Default,
    BlinkBlock,
    SteadyBlock,
    BlinkUnderline,
    SteadyUnderline,
    BlinkVerticalBar,
    SteadyVerticalBar,
}

/// Terminal screen state backed by `alacritty_terminal::Term`.
pub struct Screen {
    pub(crate) term: Term<VoidListener>,
    pub(crate) scrollback_capacity: usize,
    /// Zero-based DECSTBM margins `(top, bottom)` per screen `[normal, alt]`.
    pub(crate) scroll_regions: [(u16, u16); 2],
    pub(crate) keyboard: [Keyboard; 2],
    pub(crate) active_hyperlink: u32,
    pub(crate) grapheme_cluster: bool,
    pub(crate) report_color_scheme: bool,
    pub(crate) mouse_press_mode: bool,
    pub(crate) cursor_style: CursorStyle,
    pub(crate) last_char: Option<char>,
    /// Saved primary cursor preserved across `CSI ? 1047 h/l` when `1048h` preceded `1047h`.
    pub(crate) saved_primary_cursor: Option<Cursor<AlacCell>>,
    /// Alternate screen cursor preserved across `CSI ? 47 h/l`.
    pub(crate) saved_alt_cursor: Cursor<AlacCell>,
    /// Whether `DECSC` / `SCOSC` / `1048h` explicitly saved a cursor position.
    pub(crate) has_saved_cursor: bool,
}

impl fmt::Debug for Screen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (rows, cols) = self.size();
        f.debug_struct("Screen")
            .field("rows", &rows.get())
            .field("cols", &cols.get())
            .field("scrollback_len", &self.scrollback_len())
            .field("scrollback", &self.scrollback())
            .field("alternate_screen", &self.alternate_screen())
            .field("cursor", &self.cursor_position())
            .finish()
    }
}

impl Screen {
    #[must_use]
    pub(crate) fn new(rows: NonZeroU16, cols: NonZeroU16, scrollback_capacity: usize) -> Self {
        let config = TermConfig {
            scrolling_history: scrollback_capacity,
            ..TermConfig::default()
        };
        let size = TermSize {
            rows: usize::from(rows.get()),
            cols: usize::from(cols.get()),
        };
        let term = Term::new(config, &size, VoidListener);
        Self {
            term,
            scrollback_capacity,
            scroll_regions: [(0, rows.get() - 1); 2],
            keyboard: [Keyboard::default(), Keyboard::default()],
            active_hyperlink: 0,
            grapheme_cluster: false,
            report_color_scheme: false,
            mouse_press_mode: false,
            cursor_style: CursorStyle::Default,
            last_char: None,
            saved_primary_cursor: None,
            saved_alt_cursor: Cursor::default(),
            has_saved_cursor: false,
        }
    }

    /// Resize the screen without firing `on_scroll` callbacks.
    pub fn set_size(&mut self, rows: NonZeroU16, cols: NonZeroU16) {
        let resized = self.size() != (rows, cols);
        self.resize_term_preserving_bottom_blanks(usize::from(rows.get()), usize::from(cols.get()));
        if resized {
            self.scroll_regions = [(0, rows.get() - 1); 2];
        }
    }

    pub(crate) fn resize_term_preserving_bottom_blanks(
        &mut self,
        new_rows: usize,
        new_cols: usize,
    ) {
        let old_rows = self.term.screen_lines();
        let old_cols = self.term.columns();
        if old_rows == new_rows && old_cols == new_cols {
            return;
        }
        let alt = self.alternate_screen();
        if new_cols == 1 && old_cols > 1 {
            // Alacritty's `Grid::shrink_columns` with `reflow = true` loops infinitely
            // if a 2-cell wide glyph is reflowed into a 1-column grid. Strip wide cells
            // from both screens before shrinking to width 1 (a 1-column terminal cannot
            // hold wide glyphs).
            if alt {
                let saved_rows: Vec<Row<AlacCell>> = (0..old_rows)
                    .map(|r| self.term.grid()[Line(r as i32)].clone())
                    .collect();
                let alt_cursor = self.term.grid().cursor.clone();
                let alt_saved = self.term.grid().saved_cursor.clone();
                self.term.swap_alt();
                let primary_saved = self.term.grid().saved_cursor.clone();
                if self.saved_primary_cursor.is_none() {
                    self.saved_primary_cursor = Some(primary_saved);
                }
                strip_all_wide_from_grid(self.term.grid_mut());
                self.term.swap_alt();
                let grid = self.term.grid_mut();
                for (r, row) in saved_rows.into_iter().enumerate() {
                    grid[Line(r as i32)] = row;
                }
                grid.cursor = alt_cursor;
                grid.saved_cursor = alt_saved;
                strip_all_wide_from_grid(grid);
            } else {
                strip_all_wide_from_grid(self.term.grid_mut());
            }
        }
        if !alt && new_cols < old_cols {
            let (used_rows, extra_wrapped) = self.estimate_shrink_wrap(old_rows, new_cols);
            let blank_bottom = old_rows.saturating_sub(used_rows);
            let old_history = self.term.grid().history_size();
            let absorb = if old_history == 0 {
                blank_bottom
            } else {
                blank_bottom.min(extra_wrapped)
            };
            if absorb > 0 {
                let cap = self.scrollback_capacity;
                let saved_cursor = self.term.grid().saved_cursor.clone();
                let temp_rows = (old_rows - absorb).max(1);
                let needed_cap = cap.max(old_history + absorb + extra_wrapped + new_rows);
                if needed_cap > cap {
                    self.term.grid_mut().update_history(needed_cap);
                }
                self.term.resize(TermSize {
                    rows: temp_rows,
                    cols: old_cols,
                });
                self.term.resize(TermSize {
                    rows: temp_rows,
                    cols: new_cols,
                });
                self.term.resize(TermSize {
                    rows: new_rows,
                    cols: new_cols,
                });
                if needed_cap > cap {
                    self.term.grid_mut().update_history(cap);
                }
                let mut restored_saved = saved_cursor;
                restored_saved.point.line = Line(
                    restored_saved
                        .point
                        .line
                        .0
                        .clamp(0, (new_rows.saturating_sub(1)) as i32),
                );
                restored_saved.point.column = Column(
                    restored_saved
                        .point
                        .column
                        .0
                        .min(new_cols.saturating_sub(1)),
                );
                self.term.grid_mut().saved_cursor = restored_saved;
                self.clamp_saved_cursors(new_rows, new_cols);
                sanitize_grid_wide_chars(self.term.grid_mut());
                self.fix_cursor_after_wide_wrap_shrink(new_cols);
                if !self.autowrap() {
                    self.term.grid_mut().cursor.input_needs_wrap = false;
                }
                self.clamp_display_offset();
                return;
            }
        }
        self.term.resize(TermSize {
            rows: new_rows,
            cols: new_cols,
        });
        self.clamp_saved_cursors(new_rows, new_cols);
        if new_cols < old_cols {
            sanitize_grid_wide_chars(self.term.grid_mut());
        }
        if !alt && new_cols < old_cols {
            self.fix_cursor_after_wide_wrap_shrink(new_cols);
        }
        if !self.autowrap() {
            self.term.grid_mut().cursor.input_needs_wrap = false;
        }
        self.clamp_display_offset();
    }

    fn clamp_saved_cursors(&mut self, rows: usize, cols: usize) {
        let max_line = (rows.saturating_sub(1)) as i32;
        let max_col = cols.saturating_sub(1);
        if let Some(saved) = self.saved_primary_cursor.as_mut() {
            saved.point.line = Line(saved.point.line.0.clamp(0, max_line));
            saved.point.column = Column(saved.point.column.0.min(max_col));
        }
        self.saved_alt_cursor.point.line =
            Line(self.saved_alt_cursor.point.line.0.clamp(0, max_line));
        self.saved_alt_cursor.point.column =
            Column(self.saved_alt_cursor.point.column.0.min(max_col));
    }

    fn fix_cursor_after_wide_wrap_shrink(&mut self, cols: usize) {
        let grid = self.term.grid_mut();
        let point = grid.cursor.point;
        if !grid.cursor.input_needs_wrap
            && point.line.0 >= 0
            && point.column.0 < cols
            && grid[point.line][point.column]
                .flags
                .contains(Flags::WIDE_CHAR_SPACER)
        {
            if point.column.0 + 1 < cols {
                grid.cursor.point.column += 1;
            } else {
                grid.cursor.input_needs_wrap = true;
            }
        }
    }

    fn estimate_shrink_wrap(&self, old_rows: usize, new_cols: usize) -> (usize, usize) {
        let grid = self.term.grid();
        let cursor_line = grid.cursor.point.line.0.max(0) as usize;
        let saved_line = if self.has_saved_cursor {
            grid.saved_cursor.point.line.0.max(0) as usize
        } else {
            0
        };
        let mut used_rows = (cursor_line + 1)
            .max(if self.has_saved_cursor {
                saved_line + 1
            } else {
                0
            })
            .min(old_rows);
        for r in (used_rows..old_rows).rev() {
            if !row_is_blank(&grid[Line(r as i32)]) {
                used_rows = r + 1;
                break;
            }
        }
        let mut extra = 0usize;
        let mut logical_len = 0usize;
        for r in 0..used_rows {
            let row = &grid[Line(r as i32)];
            let wrapped = row_wrapped(row);
            let mut row_len = row_occupied_len(row, wrapped);
            if r == cursor_line {
                let cursor_col =
                    grid.cursor.point.column.0 + usize::from(grid.cursor.input_needs_wrap);
                row_len = row_len.max(cursor_col);
            }
            logical_len += row_len;
            if !wrapped {
                let new_physical = logical_len.div_ceil(new_cols.max(1)).max(1);
                extra += new_physical.saturating_sub(1);
                logical_len = 0;
            }
        }
        if logical_len > 0 {
            let new_physical = logical_len.div_ceil(new_cols.max(1)).max(1);
            extra += new_physical.saturating_sub(1);
        }
        (used_rows, extra)
    }

    /// Current terminal size as `(rows, cols)`.
    #[must_use]
    pub fn size(&self) -> (NonZeroU16, NonZeroU16) {
        let rows = NonZeroU16::new(self.term.screen_lines().clamp(1, usize::from(u16::MAX)) as u16)
            .expect("screen_lines >= 1");
        let cols = NonZeroU16::new(self.term.columns().clamp(1, usize::from(u16::MAX)) as u16)
            .expect("columns >= 1");
        (rows, cols)
    }

    /// Number of retained rows currently in scrollback history.
    #[must_use]
    pub fn scrollback_len(&self) -> usize {
        self.term.grid().history_size()
    }

    /// Configured maximum scrollback capacity.
    #[must_use]
    pub fn scrollback_capacity(&self) -> usize {
        if self.alternate_screen() {
            0
        } else {
            self.scrollback_capacity
        }
    }

    /// Scroll the viewport `rows` lines back into history (`0` = live screen).
    pub fn set_scrollback(&mut self, rows: usize) {
        let target = rows.min(self.scrollback_len());
        let current = self.term.grid().display_offset();
        if target != current {
            // Alacritty's Scroll::Delta clamps against history_size(), so passing
            // -(current as i32) + target as i32 always lands cleanly on `target`.
            if target == 0 {
                self.term.scroll_display(Scroll::Bottom);
            } else {
                self.term.scroll_display(Scroll::Bottom);
                self.term
                    .scroll_display(Scroll::Delta(target.min(i32::MAX as usize) as i32));
            }
        }
    }

    /// Clear retained scrollback history and return to the live viewport.
    pub fn clear_scrollback(&mut self) {
        self.term.grid_mut().clear_history();
    }

    /// Current viewport scrollback offset (`0` = live screen).
    #[must_use]
    pub fn scrollback(&self) -> usize {
        let grid = self.term.grid();
        grid.display_offset().min(grid.history_size())
    }

    pub(crate) fn clamp_display_offset(&mut self) {
        let history = self.term.grid().history_size();
        if self.term.grid().display_offset() > history {
            self.set_scrollback(history);
        }
    }

    #[inline]
    pub(crate) fn visible_line(&self, row: u16) -> Option<Line> {
        let rows = self.term.screen_lines();
        if usize::from(row) >= rows {
            return None;
        }
        let offset = self.scrollback() as i32;
        Some(Line(i32::from(row) - offset))
    }

    pub(crate) fn visible_alac_rows(&self) -> impl Iterator<Item = &Row<AlacCell>> {
        let grid = self.term.grid();
        let rows = grid.screen_lines();
        let offset = grid.display_offset().min(grid.history_size()) as i32;
        (0..rows).map(move |r| &grid[Line(r as i32 - offset)])
    }

    pub(crate) fn all_alac_rows(&self) -> impl Iterator<Item = &Row<AlacCell>> {
        let grid = self.term.grid();
        let history = grid.history_size() as i32;
        let rows = grid.screen_lines() as i32;
        (-history..rows).map(move |l| &grid[Line(l)])
    }

    /// Plain text contents of the visible viewport (soft-wrapped rows joined, trailing newlines trimmed).
    #[must_use]
    pub fn contents(&self) -> String {
        let mut contents = String::new();
        let (rows, cols) = self.size();
        let rows = usize::from(rows.get());
        let cols = cols.get();
        let mut wrapping = false;
        for (idx, row) in self.visible_alac_rows().enumerate() {
            let is_wrapped = row_wrapped(row);
            let keep_trailing = is_wrapped && idx + 1 < rows;
            write_row_plain(row, &mut contents, 0, cols, wrapping, keep_trailing);
            if !is_wrapped {
                contents.push('\n');
            }
            wrapping = is_wrapped;
        }
        while contents.ends_with('\n') {
            contents.pop();
        }
        contents
    }

    /// Extract a range of absolute physical rows (history followed by live grid).
    /// Endpoints are inclusive. Joins terminal soft-wraps when `logical` is true.
    #[must_use]
    pub fn history_text(
        &self,
        range: Option<((usize, u16), (usize, u16))>,
        logical: bool,
    ) -> Vec<String> {
        let ((start, first), (end, last)) = range.unwrap_or(((0, 0), (usize::MAX, u16::MAX)));
        let mut result = Vec::new();
        let mut text = String::new();
        let cols = self.size().1.get();
        let mut continuing = false;
        for (i, row) in self.all_alac_rows().enumerate().skip(start) {
            if i > end {
                break;
            }
            let from = if i == start { first } else { 0 };
            let to = if i == end {
                last.saturating_add(1).min(cols)
            } else {
                cols
            };
            let is_wrapped = row_wrapped(row);
            let keep_trailing_for_wrap = logical && is_wrapped && i < end && to == cols;
            write_row_plain(
                row,
                &mut text,
                from,
                to.saturating_sub(from),
                false,
                keep_trailing_for_wrap,
            );
            continuing = logical && is_wrapped && i < end;
            if !continuing {
                text.truncate(text.trim_end().len());
                result.push(std::mem::take(&mut text));
            }
        }
        if continuing {
            result.push(text);
        }
        result
    }

    /// Plain text of each visible row restricted to `start..start + width`.
    pub fn rows(&self, start: u16, width: u16) -> impl Iterator<Item = String> + '_ {
        self.visible_alac_rows().map(move |row| {
            let mut contents = String::new();
            write_row_plain(row, &mut contents, start, width, false, false);
            contents
        })
    }

    /// Plain text between `(start_row, start_col)` and `(end_row, end_col)` (`end_col` exclusive).
    #[must_use]
    pub fn contents_between(
        &self,
        start_row: u16,
        start_col: u16,
        end_row: u16,
        end_col: u16,
    ) -> String {
        match start_row.cmp(&end_row) {
            std::cmp::Ordering::Less => {
                let cols = self.size().1.get();
                let mut contents = String::new();
                for (i, row) in self
                    .visible_alac_rows()
                    .enumerate()
                    .skip(usize::from(start_row))
                    .take(usize::from(end_row) - usize::from(start_row) + 1)
                {
                    let is_wrapped = row_wrapped(row);
                    if i == usize::from(start_row) {
                        write_row_plain(
                            row,
                            &mut contents,
                            start_col,
                            cols.saturating_sub(start_col),
                            false,
                            is_wrapped,
                        );
                        if !is_wrapped {
                            contents.push('\n');
                        }
                    } else if i == usize::from(end_row) {
                        write_row_plain(row, &mut contents, 0, end_col, false, false);
                    } else {
                        write_row_plain(row, &mut contents, 0, cols, false, is_wrapped);
                        if !is_wrapped {
                            contents.push('\n');
                        }
                    }
                }
                contents
            }
            std::cmp::Ordering::Equal => {
                if start_col < end_col {
                    self.rows(start_col, end_col - start_col)
                        .nth(usize::from(start_row))
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            }
            std::cmp::Ordering::Greater => String::new(),
        }
    }

    /// Escape sequences reproducing the visible contents and input modes of this screen.
    #[must_use]
    pub fn state_formatted(&self) -> String {
        let (rows, cols) = self.size();
        let mut contents =
            String::with_capacity(usize::from(rows.get()) * usize::from(cols.get()) / 2 + 256);
        self.write_contents_formatted(&mut contents);
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    /// Resets terminal state in place without reallocating the backing grid.
    pub(crate) fn reset_in_place(&mut self) {
        self.term.reset_state();
        let (rows, _) = self.size();
        self.scroll_regions = [(0, rows.get() - 1); 2];
        self.keyboard = Default::default();
        self.active_hyperlink = 0;
        self.grapheme_cluster = false;
        self.report_color_scheme = false;
        self.mouse_press_mode = false;
        self.cursor_style = CursorStyle::Default;
        self.last_char = None;
        self.saved_primary_cursor = None;
        self.saved_alt_cursor = Cursor::default();
        self.has_saved_cursor = false;
    }

    /// Clears OSC 8 hyperlink IDs from all currently visible cells without altering glyphs/attrs.
    pub fn clear_visible_hyperlinks(&mut self) {
        let grid = self.term.grid_mut();
        let rows = grid.screen_lines();
        let cols = grid.columns();
        let offset = grid.display_offset().min(grid.history_size()) as i32;
        for r in 0..rows {
            let row = &mut grid[Line(r as i32 - offset)];
            for c in 0..cols {
                row[Column(c)].set_hyperlink(None);
            }
        }
    }

    pub(crate) fn visible_row_ref(&self, row: u16) -> Option<&Row<AlacCell>> {
        let line = self.visible_line(row)?;
        Some(&self.term.grid()[line])
    }

    /// Escape sequences turning `prev` into `self`.
    #[must_use]
    pub fn state_diff(&self, prev: &Self) -> String {
        let mut contents = String::new();
        self.write_contents_diff(&mut contents, prev);
        self.write_input_mode_diff(&mut contents, prev);
        contents
    }

    /// Escape sequences reproducing visible contents, cursor, and active attributes.
    #[must_use]
    pub fn contents_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_contents_formatted(&mut contents);
        contents
    }

    /// Basic SGR + `\n` representation of the visible screen.
    #[must_use]
    pub fn contents_formatted_basic(&self) -> String {
        let mut contents = String::new();
        let _ =
            self.write_contents_formatted_basic(&mut contents, BasicFormattedCaptureRange::Visible);
        contents
    }

    /// Write basic formatted capture into `writer`.
    pub fn write_contents_formatted_basic(
        &self,
        writer: &mut impl std::fmt::Write,
        range: BasicFormattedCaptureRange<'_>,
    ) -> std::fmt::Result {
        self.write_contents_formatted_basic_impl(writer, range)
    }

    /// Escape sequences for input modes.
    #[must_use]
    pub fn input_mode_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    /// Escape sequences for active drawing attributes.
    #[must_use]
    pub fn attributes_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_attributes_formatted(&mut contents);
        contents
    }

    /// Advance cursor to column 0 and down `rows` after drawing an inline image.
    pub fn advance_image(&mut self, rows: u16) {
        self.term.grid_mut().cursor.input_needs_wrap = false;
        self.term.carriage_return();
        for _ in 0..rows {
            self.term.linefeed();
        }
    }

    /// Current live cursor position as `(row, col)`. When pending wrap is active at the
    /// right margin, `col` equals `cols`.
    #[must_use]
    pub fn cursor_position(&self) -> (u16, u16) {
        let cursor = &self.term.grid().cursor;
        let row = cursor.point.line.0.max(0) as u16;
        let col = cursor.point.column.0 as u16 + u16::from(cursor.input_needs_wrap);
        (row, col)
    }

    /// Snapshot of the cell at visible `(row, col)` (honoring scrollback offset).
    #[must_use]
    pub fn cell(&self, row: u16, col: u16) -> Option<Cell> {
        let line = self.visible_line(row)?;
        let cols = self.term.columns();
        if usize::from(col) >= cols {
            return None;
        }
        Some(Cell::from_alac(
            &self.term.grid()[line][Column(usize::from(col))],
        ))
    }

    /// Fast FNV-1a content+style fingerprint of visible `row` (honoring scrollback offset).
    #[must_use]
    pub fn visible_row_hash(&self, row: u16) -> u64 {
        #[inline]
        fn mix(h: &mut u64, v: u64) {
            *h ^= v;
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        #[inline]
        fn mix_color(h: &mut u64, color: alacritty_terminal::vte::ansi::Color) {
            use alacritty_terminal::vte::ansi::Color as C;
            match color {
                C::Named(n) => mix(h, 0x100 | u64::from(n as u16)),
                C::Indexed(i) => mix(h, 0x200 | u64::from(i)),
                C::Spec(rgb) => {
                    mix(
                        h,
                        0x1_000_000
                            | (u64::from(rgb.r) << 16)
                            | (u64::from(rgb.g) << 8)
                            | u64::from(rgb.b),
                    );
                }
            }
        }
        let Some(line) = self.visible_line(row) else {
            return 0;
        };
        let grid_row = &self.term.grid()[line];
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        mix(&mut h, u64::from(row_wrapped(grid_row)));
        mix(&mut h, grid_row.len() as u64);
        for c in 0..grid_row.len() {
            let cell = &grid_row[Column(c)];
            mix(&mut h, u64::from(cell.c as u32));
            mix(&mut h, u64::from(cell.flags.bits()));
            mix_color(&mut h, cell.fg);
            mix_color(&mut h, cell.bg);
            if let Some(extra) = cell.zerowidth() {
                mix(&mut h, extra.len() as u64);
                for &zw in extra {
                    mix(&mut h, u64::from(zw as u32));
                }
            }
        }
        h
    }

    /// Returns `true` if any visible cell carries an OSC 8 hyperlink attachment.
    #[must_use]
    pub fn has_visible_hyperlinks(&self) -> bool {
        let cols = self.term.columns();
        for row in self.visible_alac_rows() {
            for col in 0..cols {
                let cell = &row[Column(col)];
                if !cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                    && cell.hyperlink().is_some()
                {
                    return true;
                }
            }
        }
        false
    }

    /// Collects contiguous visible OSC 8 hyperlink runs as `(row, start, end, id)`.
    #[must_use]
    pub fn visible_hyperlink_runs(&self, max_spans: usize) -> Vec<(u16, u16, u16, u32)> {
        let mut runs = Vec::new();
        let cols = self.term.columns();
        'rows: for (row_idx, row) in self.visible_alac_rows().enumerate() {
            let mut col = 0usize;
            while col < cols {
                let cell = &row[Column(col)];
                let id = if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                    0
                } else {
                    cell.hyperlink()
                        .and_then(|link| link.id().parse::<u32>().ok())
                        .unwrap_or(0)
                };
                if id == 0 {
                    col += 1;
                    continue;
                }
                let start = col;
                col += 1;
                while col < cols {
                    let next = &row[Column(col)];
                    let next_id = if next.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                        0
                    } else {
                        next.hyperlink()
                            .and_then(|link| link.id().parse::<u32>().ok())
                            .unwrap_or(0)
                    };
                    if next_id != id {
                        break;
                    }
                    col += 1;
                }
                runs.push((row_idx as u16, start as u16, col as u16, id));
                if runs.len() == max_spans {
                    break 'rows;
                }
            }
        }
        runs
    }

    /// Set opaque application-owned OSC 8 hyperlink ID applied to newly written cells (`0` clears).
    pub fn set_active_hyperlink(&mut self, id: u32) {
        self.active_hyperlink = id;
        let link = (id != 0).then(|| VteHyperlink {
            id: Some(id.to_string()),
            uri: String::new(),
        });
        self.term.set_hyperlink(link);
    }

    /// Return the opaque OSC 8 hyperlink ID at visible `(row, col)`, or `0` if unlinked.
    #[must_use]
    pub fn hyperlink(&self, row: u16, col: u16) -> u32 {
        let Some(line) = self.visible_line(row) else {
            return 0;
        };
        if usize::from(col) >= self.term.columns() {
            return 0;
        }
        let cell = &self.term.grid()[line][Column(usize::from(col))];
        if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
            return 0;
        }
        cell.hyperlink()
            .and_then(|link| link.id().parse::<u32>().ok())
            .unwrap_or(0)
    }

    /// Restore an OSC 8 hyperlink ID across visible `range` on `row`.
    pub fn set_hyperlink_range(&mut self, row: u16, range: Range<u16>, id: u32) {
        if range.start >= range.end {
            return;
        }
        let Some(line) = self.visible_line(row) else {
            return;
        };
        let cols = self.term.columns();
        let link = (id != 0).then(|| AlacHyperlink::new(Some(id), String::new()));
        let grid_row = &mut self.term.grid_mut()[line];
        for col in usize::from(range.start)..usize::from(range.end).min(cols) {
            grid_row[Column(col)].set_hyperlink(link.clone());
        }
    }

    /// Whether visible `row` soft-wraps onto the next row.
    #[must_use]
    pub fn row_wrapped(&self, row: u16) -> bool {
        let Some(line) = self.visible_line(row) else {
            return false;
        };
        row_wrapped(&self.term.grid()[line])
    }

    #[must_use]
    pub fn alternate_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    #[must_use]
    pub fn application_keypad(&self) -> bool {
        self.term.mode().contains(TermMode::APP_KEYPAD)
    }

    #[must_use]
    pub fn application_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    #[must_use]
    pub fn hide_cursor(&self) -> bool {
        !self.term.mode().contains(TermMode::SHOW_CURSOR)
    }

    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    #[must_use]
    pub fn grapheme_cluster_mode(&self) -> bool {
        self.grapheme_cluster
    }

    #[must_use]
    pub fn mouse_protocol_mode(&self) -> MouseProtocolMode {
        let mode = *self.term.mode();
        if mode.contains(TermMode::MOUSE_MOTION) {
            MouseProtocolMode::AnyMotion
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            MouseProtocolMode::ButtonMotion
        } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            MouseProtocolMode::PressRelease
        } else if self.mouse_press_mode {
            MouseProtocolMode::Press
        } else {
            MouseProtocolMode::None
        }
    }

    #[must_use]
    pub fn mouse_protocol_encoding(&self) -> MouseProtocolEncoding {
        let mode = *self.term.mode();
        if mode.contains(TermMode::SGR_MOUSE) {
            MouseProtocolEncoding::Sgr
        } else if mode.contains(TermMode::UTF8_MOUSE) {
            MouseProtocolEncoding::Utf8
        } else {
            MouseProtocolEncoding::Default
        }
    }

    #[must_use]
    pub fn cursor_style(&self) -> CursorStyle {
        self.cursor_style
    }

    #[must_use]
    pub(crate) fn template_attrs(&self) -> Attrs {
        Attrs::from_alac(&self.term.grid().cursor.template)
    }

    #[must_use]
    pub fn fgcolor(&self) -> Color {
        self.template_attrs().fgcolor
    }

    #[must_use]
    pub fn bgcolor(&self) -> Color {
        self.template_attrs().bgcolor
    }

    #[must_use]
    pub fn bold(&self) -> bool {
        self.template_attrs().bold
    }

    #[must_use]
    pub fn dim(&self) -> bool {
        self.template_attrs().dim
    }

    #[must_use]
    pub fn italic(&self) -> bool {
        self.template_attrs().italic
    }

    #[must_use]
    pub fn underline(&self) -> bool {
        self.template_attrs().underline_style != 0
    }

    #[must_use]
    pub fn underline_style(&self) -> u8 {
        self.template_attrs().underline_style
    }

    #[must_use]
    pub fn concealed(&self) -> bool {
        self.template_attrs().concealed
    }

    #[must_use]
    pub fn strikethrough(&self) -> bool {
        self.template_attrs().strikethrough
    }

    #[must_use]
    pub fn inverse(&self) -> bool {
        self.template_attrs().inverse
    }

    #[must_use]
    pub fn alternate_scroll(&self) -> bool {
        self.term.mode().contains(TermMode::ALTERNATE_SCROLL)
    }

    #[must_use]
    pub fn report_focus(&self) -> bool {
        self.term.mode().contains(TermMode::FOCUS_IN_OUT)
    }

    #[must_use]
    pub fn report_color_scheme(&self) -> bool {
        self.report_color_scheme
    }

    #[must_use]
    pub fn keyboard_flags(&self) -> u16 {
        self.keyboard[usize::from(self.alternate_screen())].flags
    }

    #[must_use]
    pub fn modify_other_keys(&self) -> u16 {
        self.keyboard[usize::from(self.alternate_screen())].modify
    }

    #[must_use]
    pub fn autowrap(&self) -> bool {
        self.term.mode().contains(TermMode::LINE_WRAP)
    }

    /// Zero-based vertical origin offset when DEC origin mode (DECOM) is enabled.
    #[must_use]
    pub fn origin(&self) -> Option<u16> {
        self.term
            .mode()
            .contains(TermMode::ORIGIN)
            .then(|| self.scroll_regions[usize::from(self.alternate_screen())].0)
    }

    /// One-based vertical scroll margins `(top, bottom)` for DECRQSS.
    #[must_use]
    pub fn vertical_margins(&self) -> (u16, u16) {
        let (top, bottom) = self.scroll_regions[usize::from(self.alternate_screen())];
        (top + 1, bottom + 1)
    }

    /// Render-only copy of the visible viewport (for DEC 2026 synchronized output).
    #[must_use]
    pub fn viewport(&self) -> Self {
        let (rows, cols) = self.size();
        let mut copy = Self::new(rows, cols, 0);
        let alt = self.alternate_screen();
        if alt {
            copy.term.swap_alt();
        }

        // Copy visible rows (honoring clamped display_offset) directly.
        let src_grid = self.term.grid();
        let offset = src_grid.display_offset().min(src_grid.history_size()) as i32;
        for r in 0..usize::from(rows.get()) {
            copy.term.grid_mut()[Line(r as i32)] = src_grid[Line(r as i32 - offset)].clone();
        }
        copy.term.grid_mut().cursor = src_grid.cursor.clone();
        copy.term.grid_mut().saved_cursor = src_grid.saved_cursor.clone();

        // Sync active modes onto copy.term.
        let sync_private =
            |term: &mut Term<VoidListener>, mode: NamedPrivateMode, enabled: bool| {
                if enabled {
                    term.set_private_mode(PrivateMode::Named(mode));
                } else {
                    term.unset_private_mode(PrivateMode::Named(mode));
                }
            };
        sync_private(
            &mut copy.term,
            NamedPrivateMode::ShowCursor,
            !self.hide_cursor(),
        );
        sync_private(
            &mut copy.term,
            NamedPrivateMode::CursorKeys,
            self.application_cursor(),
        );
        sync_private(
            &mut copy.term,
            NamedPrivateMode::BracketedPaste,
            self.bracketed_paste(),
        );
        sync_private(&mut copy.term, NamedPrivateMode::LineWrap, self.autowrap());
        sync_private(
            &mut copy.term,
            NamedPrivateMode::AlternateScroll,
            self.alternate_scroll(),
        );
        sync_private(
            &mut copy.term,
            NamedPrivateMode::ReportFocusInOut,
            self.report_focus(),
        );
        if self.application_keypad() {
            copy.term.set_keypad_application_mode();
        }
        match self.mouse_protocol_mode() {
            MouseProtocolMode::None => {}
            MouseProtocolMode::Press => copy.mouse_press_mode = true,
            MouseProtocolMode::PressRelease => {
                copy.term
                    .set_private_mode(PrivateMode::Named(NamedPrivateMode::ReportMouseClicks));
            }
            MouseProtocolMode::ButtonMotion => {
                copy.term
                    .set_private_mode(PrivateMode::Named(NamedPrivateMode::ReportCellMouseMotion));
            }
            MouseProtocolMode::AnyMotion => {
                copy.term
                    .set_private_mode(PrivateMode::Named(NamedPrivateMode::ReportAllMouseMotion));
            }
        }
        match self.mouse_protocol_encoding() {
            MouseProtocolEncoding::Default => {}
            MouseProtocolEncoding::Utf8 => {
                copy.term
                    .set_private_mode(PrivateMode::Named(NamedPrivateMode::Utf8Mouse));
            }
            MouseProtocolEncoding::Sgr => {
                copy.term
                    .set_private_mode(PrivateMode::Named(NamedPrivateMode::SgrMouse));
            }
        }
        let (top, bottom) = self.scroll_regions[usize::from(alt)];
        copy.term
            .set_scrolling_region(usize::from(top) + 1, Some(usize::from(bottom) + 1));
        if self.origin().is_some() {
            copy.term
                .set_private_mode(PrivateMode::Named(NamedPrivateMode::Origin));
        }
        // Re-apply cursor after set_scrolling_region/Origin moved it to (0, 0).
        copy.term.grid_mut().cursor = src_grid.cursor.clone();

        copy.scroll_regions = self.scroll_regions;
        copy.keyboard = self.keyboard.clone();
        copy.active_hyperlink = self.active_hyperlink;
        copy.grapheme_cluster = self.grapheme_cluster;
        copy.report_color_scheme = self.report_color_scheme;
        copy.cursor_style = self.cursor_style;
        copy.set_alac_cursor_style(self.cursor_style);
        copy
    }

    pub(crate) fn set_alac_cursor_style(&mut self, style: CursorStyle) {
        self.cursor_style = style;
        let alac = match style {
            CursorStyle::Default => None,
            CursorStyle::BlinkBlock => Some(AlacCursorStyle {
                shape: AlacCursorShape::Block,
                blinking: true,
            }),
            CursorStyle::SteadyBlock => Some(AlacCursorStyle {
                shape: AlacCursorShape::Block,
                blinking: false,
            }),
            CursorStyle::BlinkUnderline => Some(AlacCursorStyle {
                shape: AlacCursorShape::Underline,
                blinking: true,
            }),
            CursorStyle::SteadyUnderline => Some(AlacCursorStyle {
                shape: AlacCursorShape::Underline,
                blinking: false,
            }),
            CursorStyle::BlinkVerticalBar => Some(AlacCursorStyle {
                shape: AlacCursorShape::Beam,
                blinking: true,
            }),
            CursorStyle::SteadyVerticalBar => Some(AlacCursorStyle {
                shape: AlacCursorShape::Beam,
                blinking: false,
            }),
        };
        self.term.set_cursor_style(alac);
    }
}

fn row_is_blank(row: &Row<AlacCell>) -> bool {
    if row_wrapped(row) {
        return false;
    }
    for c in 0..row.len() {
        let cell = &row[Column(c)];
        if cell.c != ' '
            || cell.zerowidth().is_some_and(|z| !z.is_empty())
            || cell.flags.intersects(
                Flags::WIDE_CHAR
                    | Flags::WIDE_CHAR_SPACER
                    | Flags::LEADING_WIDE_CHAR_SPACER
                    | Flags::INVERSE
                    | Flags::ALL_UNDERLINES
                    | Flags::STRIKEOUT,
            )
            || Attrs::from_alac(cell).bgcolor != Color::Default
        {
            return false;
        }
    }
    true
}

fn row_occupied_len(row: &Row<AlacCell>, wrapped: bool) -> usize {
    let cols = row.len();
    if wrapped {
        if cols >= 1
            && row[Column(cols - 1)]
                .flags
                .contains(Flags::LEADING_WIDE_CHAR_SPACER)
        {
            return cols - 1;
        }
        return cols;
    }
    for c in (0..cols).rev() {
        let cell = &row[Column(c)];
        if cell.c != ' '
            || cell.zerowidth().is_some_and(|z| !z.is_empty())
            || cell.flags.contains(Flags::WIDE_CHAR)
        {
            return c + 1;
        }
    }
    0
}

fn write_row_plain(
    row: &Row<AlacCell>,
    contents: &mut String,
    start: u16,
    width: u16,
    wrapping: bool,
    keep_trailing_spaces: bool,
) {
    let cols = row.len();
    let start_idx = usize::from(start).min(cols);
    let end_idx = start_idx.saturating_add(usize::from(width)).min(cols);

    let effective_end = if keep_trailing_spaces {
        end_idx
    } else {
        let mut last = start_idx;
        for col in (start_idx..end_idx).rev() {
            let cell = Cell::from_alac(&row[Column(col)]);
            if cell.has_contents() {
                last = col + 1;
                break;
            }
        }
        last
    };

    let mut wrote_any = false;
    let mut col = start_idx;
    while col < effective_end {
        let alac = &row[Column(col)];
        if alac
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            col += 1;
            continue;
        }
        let cell = Cell::from_alac(alac);
        if cell.has_contents() {
            contents.push_str(cell.contents());
        } else {
            contents.push(' ');
        }
        wrote_any = true;
        col += if cell.is_wide() { 2 } else { 1 };
    }

    if !wrote_any && wrapping {
        contents.push('\n');
    }
}

pub(crate) fn sanitize_row_wide_chars(row: &mut Row<AlacCell>) {
    let cols = row.len();
    if cols == 0 {
        return;
    }
    if cols == 1 {
        let cell = &mut row[Column(0)];
        if cell.flags.intersects(
            Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
        ) || cell.c.width().unwrap_or(1) > 1
        {
            cell.clear_wide();
            cell.flags
                .remove(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
            cell.c = ' ';
            cell.set_hyperlink(None);
        }
        return;
    }
    let mut c = 0;
    while c < cols {
        let flags = row[Column(c)].flags;
        if flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            && (c + 1 < cols || !flags.contains(Flags::WRAPLINE))
        {
            let cell = &mut row[Column(c)];
            cell.flags.remove(Flags::LEADING_WIDE_CHAR_SPACER);
            if !cell
                .flags
                .intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER)
            {
                cell.c = ' ';
            }
            cell.set_hyperlink(None);
        }
        let flags = row[Column(c)].flags;
        if flags.contains(Flags::WIDE_CHAR) {
            if c + 1 < cols && row[Column(c + 1)].flags.contains(Flags::WIDE_CHAR_SPACER) {
                c += 2;
            } else {
                let cell = &mut row[Column(c)];
                cell.clear_wide();
                cell.set_hyperlink(None);
                c += 1;
            }
        } else if flags.contains(Flags::WIDE_CHAR_SPACER) {
            let cell = &mut row[Column(c)];
            cell.flags.remove(Flags::WIDE_CHAR_SPACER);
            cell.c = ' ';
            cell.set_hyperlink(None);
            c += 1;
        } else {
            c += 1;
        }
    }
}

pub(crate) fn sanitize_grid_wide_chars(grid: &mut alacritty_terminal::grid::Grid<AlacCell>) {
    let history = grid.history_size() as i32;
    let rows = grid.screen_lines() as i32;
    for l in -history..rows {
        sanitize_row_wide_chars(&mut grid[Line(l)]);
    }
}

fn strip_all_wide_from_grid(grid: &mut alacritty_terminal::grid::Grid<AlacCell>) {
    let history = grid.history_size() as i32;
    let rows = grid.screen_lines() as i32;
    let cols = grid.columns();
    for l in -history..rows {
        let row = &mut grid[Line(l)];
        for c in 0..cols {
            let cell = &mut row[Column(c)];
            if cell.flags.intersects(
                Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
            ) || cell.c.width().unwrap_or(1) > 1
            {
                cell.clear_wide();
                cell.flags
                    .remove(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
                cell.c = ' ';
                cell.set_hyperlink(None);
            }
        }
    }
}
