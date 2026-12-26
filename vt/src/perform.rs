use alacritty_terminal::grid::{Dimensions as _, Grid, Row};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell as AlacCell, Flags};
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, Color as AlacColor, Handler as _, LineClearMode, Mode,
    NamedColor, NamedMode, NamedPrivateMode, PrivateMode, Rgb, StandardCharset,
    TabulationClearMode,
};
use alacritty_terminal::vte::{Params, ParamsIter, Perform};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

use crate::Callbacks;
use crate::capture::RowContents;
use crate::cell::CONTENT_BYTES;
use crate::screen::{CursorStyle, Screen, sanitize_grid_wide_chars, sanitize_row_wide_chars};

const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/= \t\r\n";
const CLIPBOARD_SELECTOR: &[u8] = b"cpqs01234567";

enum Evicted {
    Count(usize),
    Rows(Vec<Row<AlacCell>>),
}

pub(crate) struct WrappedScreen<CB: Callbacks> {
    pub(crate) screen: Screen,
    pub(crate) callbacks: CB,
}

impl<CB: Callbacks> WrappedScreen<CB> {
    pub(crate) fn set_size_with_cb(
        &mut self,
        rows: std::num::NonZeroU16,
        cols: std::num::NonZeroU16,
    ) {
        let (old_rows_nz, old_cols_nz) = self.screen.size();
        let old_rows = usize::from(old_rows_nz.get());
        let old_cols = usize::from(old_cols_nz.get());
        let new_rows = usize::from(rows.get());
        let new_cols = usize::from(cols.get());

        if old_rows == new_rows && old_cols == new_cols {
            return;
        }

        let alt = self.screen.alternate_screen();
        let evicted = self.capture_resize_evictions(old_rows, old_cols, new_rows, new_cols);

        self.screen
            .resize_term_preserving_bottom_blanks(new_rows, new_cols);
        self.screen.scroll_regions = [(0, rows.get() - 1); 2];

        self.emit_evicted(evicted, alt);
    }

    fn capture_resize_evictions(
        &self,
        old_rows: usize,
        old_cols: usize,
        new_rows: usize,
        new_cols: usize,
    ) -> Evicted {
        let grid = self.screen.term.grid();
        let history = grid.history_size();
        let cap = self.screen.scrollback_capacity();

        if new_cols == old_cols && new_rows < old_rows {
            let cursor_line = grid.cursor.point.line.0.max(0) as usize;
            let required_scroll = (cursor_line + 1).saturating_sub(new_rows);
            let evicted = (history + required_scroll).saturating_sub(cap);
            return self.capture_top_evictions(evicted);
        }

        Evicted::Count(0)
    }

    fn capture_top_evictions(&self, count: usize) -> Evicted {
        if count == 0 {
            return Evicted::Count(0);
        }
        let grid = self.screen.term.grid();
        let max_lines = grid.total_lines();
        let n = count.min(max_lines);
        if !CB::CAPTURE_SCROLL_ROWS {
            return Evicted::Count(n);
        }
        let history = grid.history_size() as i32;
        let mut rows = Vec::with_capacity(n);
        for i in 0..n {
            rows.push(grid[Line(-history + i as i32)].clone());
        }
        Evicted::Rows(rows)
    }

    fn active_scroll_region(&self) -> (u16, u16) {
        self.screen.scroll_regions[usize::from(self.screen.alternate_screen())]
    }

    fn capture_scroll_up_evictions(&self, lines: usize) -> Evicted {
        let (top, bottom) = self.active_scroll_region();
        if top != 0 || lines == 0 {
            return Evicted::Count(0);
        }
        let region_height = usize::from(bottom - top) + 1;
        let actual = lines.min(region_height);
        let history = self.screen.term.grid().history_size();
        let cap = self.screen.scrollback_capacity();
        let free = cap.saturating_sub(history);
        let evicted = actual.saturating_sub(free);
        self.capture_top_evictions(evicted)
    }

    fn emit_evicted(&mut self, evicted: Evicted, alt: bool) {
        match evicted {
            Evicted::Count(0) => {}
            Evicted::Count(n) => {
                let empty = Row::new(1);
                for _ in 0..n {
                    self.callbacks.on_scroll(RowContents(&empty), alt);
                }
            }
            Evicted::Rows(rows) => {
                for row in &rows {
                    self.callbacks.on_scroll(RowContents(row), alt);
                }
            }
        }
    }

    fn do_linefeed(&mut self) {
        self.screen.last_char = None;
        self.screen.term.grid_mut().cursor.input_needs_wrap = false;
        let alt = self.screen.alternate_screen();
        let cursor_line = self.screen.term.grid().cursor.point.line.0.max(0) as u16;
        let (top, bottom) = self.active_scroll_region();
        let evicted = if top == 0 && cursor_line == bottom {
            self.capture_scroll_up_evictions(1)
        } else {
            Evicted::Count(0)
        };
        self.screen.term.linefeed();
        self.screen.clamp_display_offset();
        self.emit_evicted(evicted, alt);
    }

    fn do_scroll_up(&mut self, lines: usize) {
        self.screen.last_char = None;
        self.screen.term.grid_mut().cursor.input_needs_wrap = false;
        let alt = self.screen.alternate_screen();
        let evicted = self.capture_scroll_up_evictions(lines);
        self.screen.term.scroll_up(lines);
        self.screen.clamp_display_offset();
        self.emit_evicted(evicted, alt);
    }

    fn do_delete_lines(&mut self, lines: usize) {
        self.screen.last_char = None;
        self.screen.term.grid_mut().cursor.input_needs_wrap = false;
        let alt = self.screen.alternate_screen();
        let cursor_line = self.screen.term.grid().cursor.point.line.0.max(0) as u16;
        let (top, bottom) = self.active_scroll_region();
        let in_region = cursor_line >= top && cursor_line <= bottom;
        let evicted = if top == 0 && cursor_line == 0 && cursor_line <= bottom {
            let max_lines = usize::from(bottom) + 1;
            self.capture_scroll_up_evictions(lines.min(max_lines))
        } else {
            Evicted::Count(0)
        };
        self.screen.term.delete_lines(lines);
        if in_region {
            // Per VT102/xterm/Ghostty/Kitty, DL moves the cursor to the left margin.
            self.screen.term.grid_mut().cursor.point.column = Column(0);
        }
        self.screen.clamp_display_offset();
        self.emit_evicted(evicted, alt);
    }

    fn move_cursor_up(&mut self, lines: u16, carriage_return: bool) {
        self.screen.last_char = None;
        let (top, _) = self.active_scroll_region();
        let grid = self.screen.term.grid_mut();
        let cur = grid.cursor.point.line.0.max(0) as u16;
        let target = if cur >= top {
            cur.saturating_sub(lines).max(top)
        } else {
            cur.saturating_sub(lines)
        };
        grid.cursor.point.line = Line(i32::from(target));
        if carriage_return {
            grid.cursor.point.column = Column(0);
        }
        grid.cursor.input_needs_wrap = false;
    }

    fn move_cursor_down(&mut self, lines: u16, carriage_return: bool) {
        self.screen.last_char = None;
        let rows = self.screen.size().0.get();
        let (_, bottom) = self.active_scroll_region();
        let grid = self.screen.term.grid_mut();
        let cur = grid.cursor.point.line.0.max(0) as u16;
        let limit = if cur <= bottom { bottom } else { rows - 1 };
        let target = cur.saturating_add(lines).min(limit);
        grid.cursor.point.line = Line(i32::from(target));
        if carriage_return {
            grid.cursor.point.column = Column(0);
        }
        grid.cursor.input_needs_wrap = false;
    }

    fn move_cursor_col(&mut self, col: usize) {
        self.screen.last_char = None;
        let last_col = usize::from(self.screen.size().1.get()) - 1;
        let grid = self.screen.term.grid_mut();
        grid.cursor.point.column = Column(col.min(last_col));
        grid.cursor.input_needs_wrap = false;
    }

    fn do_clear_screen(&mut self, mode: ClearMode) {
        self.screen.last_char = None;
        self.screen.term.grid_mut().cursor.input_needs_wrap = false;
        let alt = self.screen.alternate_screen();
        match mode {
            ClearMode::Below => {
                let point = self.screen.term.grid().cursor.point;
                clean_wide_boundary(self.screen.term.grid_mut(), point.line, point.column.0);
                self.screen.term.clear_screen(mode);
            }
            ClearMode::Above => {
                let point = self.screen.term.grid().cursor.point;
                clean_wide_boundary(self.screen.term.grid_mut(), point.line, point.column.0);
                self.screen.term.clear_screen(mode);
                // Work around alacritty_terminal #9096 (`cursor.line > 1` instead of `> 0`),
                // which skips erasing row 0 when CSI 1 J runs on row 1.
                if point.line == Line(1) {
                    self.screen.term.grid_mut().reset_region(..Line(1));
                }
            }
            ClearMode::All => {
                let grid = self.screen.term.grid_mut();
                grid.reset_region(..);
                if grid.history_size() > 0 {
                    let cols = grid.columns();
                    if cols > 0 {
                        grid[Line(-1)][Column(cols - 1)]
                            .flags
                            .remove(Flags::WRAPLINE);
                    }
                }
                self.screen.term.selection = None;
                self.callbacks.clear_display(alt);
            }
            ClearMode::Saved => {
                self.screen.term.clear_screen(mode);
            }
        }
    }

    fn do_reset_state(&mut self) {
        self.screen.term.reset_state();
        let (rows, _) = self.screen.size();
        self.screen.scroll_regions = [(0, rows.get() - 1); 2];
        self.screen.keyboard = Default::default();
        self.screen.active_hyperlink = 0;
        self.screen.grapheme_cluster = false;
        self.screen.report_color_scheme = false;
        self.screen.mouse_press_mode = false;
        self.screen.cursor_style = CursorStyle::Default;
        self.screen.last_char = None;
        self.screen.saved_primary_cursor = None;
        self.screen.saved_alt_cursor = alacritty_terminal::grid::Cursor::default();
        self.screen.has_saved_cursor = false;
        self.callbacks.clear_display(false);
        self.callbacks.clear_display(true);
    }

    fn do_soft_reset(&mut self) {
        // DECSTR (CSI ! p): reset input/mouse/cursor/SGR modes without clearing the screen,
        // scrollback history, or exiting the alternate screen buffer.
        self.screen.term.unset_mode(Mode::Named(NamedMode::Insert));
        for mode in [
            NamedPrivateMode::Origin,
            NamedPrivateMode::CursorKeys,
            NamedPrivateMode::BracketedPaste,
            NamedPrivateMode::ReportFocusInOut,
            NamedPrivateMode::ReportMouseClicks,
            NamedPrivateMode::ReportCellMouseMotion,
            NamedPrivateMode::ReportAllMouseMotion,
            NamedPrivateMode::Utf8Mouse,
            NamedPrivateMode::SgrMouse,
        ] {
            set_named_private(&mut self.screen, mode, false);
        }
        self.screen.term.unset_keypad_application_mode();
        for mode in [
            NamedPrivateMode::ShowCursor,
            NamedPrivateMode::LineWrap,
            NamedPrivateMode::AlternateScroll,
        ] {
            set_named_private(&mut self.screen, mode, true);
        }
        self.screen.mouse_press_mode = false;
        self.screen.report_color_scheme = false;
        self.screen.grapheme_cluster = false;
        self.screen.set_active_hyperlink(0);
        self.screen.set_alac_cursor_style(CursorStyle::Default);
        self.screen.last_char = None;
        let slot = usize::from(self.screen.alternate_screen());
        self.screen.keyboard[slot] = Default::default();
        self.screen.term.terminal_attribute(Attr::Reset);
        let (rows, _) = self.screen.size();
        self.screen.scroll_regions[slot] = (0, rows.get() - 1);
        self.screen.term.set_scrolling_region(1, None);
        let grid = self.screen.term.grid_mut();
        grid.cursor.input_needs_wrap = false;
        grid.saved_cursor = alacritty_terminal::grid::Cursor::default();
        self.screen.has_saved_cursor = false;
        self.screen
            .term
            .configure_charset(CharsetIndex::G0, StandardCharset::Ascii);
        self.screen.term.set_active_charset(CharsetIndex::G0);
    }

    fn enter_alt_1049(&mut self) {
        self.screen.set_scrollback(0);
        self.screen.set_active_hyperlink(0);
        self.screen.last_char = None;
        self.screen.saved_primary_cursor = None;
        if !self.screen.alternate_screen() {
            self.screen.term.swap_alt();
        } else {
            self.screen.term.grid_mut().reset_region(..);
        }
        let (rows, _) = self.screen.size();
        self.screen.scroll_regions[1] = (0, rows.get() - 1);
        self.screen.term.set_scrolling_region(1, None);
        self.callbacks.clear_display(true);
    }

    fn restore_cursor_keeping_hyperlink(&mut self) {
        let active = self.screen.active_hyperlink;
        self.screen.term.restore_cursor_position();
        let (rows, cols) = self.screen.size();
        let autowrap = self.screen.autowrap();
        let grid = self.screen.term.grid_mut();
        grid.cursor.point.line = Line(grid.cursor.point.line.0.clamp(0, i32::from(rows.get()) - 1));
        grid.cursor.point.column =
            Column(grid.cursor.point.column.0.min(usize::from(cols.get()) - 1));
        if !autowrap {
            grid.cursor.input_needs_wrap = false;
        }
        self.screen.set_active_hyperlink(active);
    }

    fn exit_alt_1049(&mut self) {
        self.screen.set_active_hyperlink(0);
        self.screen.last_char = None;
        if self.screen.alternate_screen() {
            self.screen.term.swap_alt();
            self.restore_cursor_keeping_hyperlink();
            if let Some(mut saved) = self.screen.saved_primary_cursor.take() {
                let (rows, cols) = self.screen.size();
                saved.point.line = Line(saved.point.line.0.clamp(0, i32::from(rows.get()) - 1));
                saved.point.column = Column(saved.point.column.0.min(usize::from(cols.get()) - 1));
                self.screen.term.grid_mut().saved_cursor = saved;
            }
        }
    }

    fn enter_alt_1047(&mut self, clear_alt: bool) {
        self.screen.set_scrollback(0);
        self.screen.set_active_hyperlink(0);
        self.screen.last_char = None;
        if !self.screen.alternate_screen() {
            self.screen.saved_primary_cursor = Some(self.screen.term.grid().saved_cursor.clone());
            self.screen.term.swap_alt();
            if clear_alt {
                self.screen.term.grid_mut().reset_region(..);
                self.screen.term.grid_mut().cursor.point = Point::new(Line(0), Column(0));
                self.screen.term.grid_mut().cursor.input_needs_wrap = false;
            } else {
                let alt_cursor = self.screen.saved_alt_cursor.clone();
                let (rows, cols) = self.screen.size();
                let autowrap = self.screen.autowrap();
                let mut clamped = alt_cursor;
                clamped.point.line = Line(clamped.point.line.0.clamp(0, i32::from(rows.get()) - 1));
                clamped.point.column =
                    Column(clamped.point.column.0.min(usize::from(cols.get()) - 1));
                if !autowrap {
                    clamped.input_needs_wrap = false;
                }
                self.screen.term.grid_mut().cursor = clamped;
                sanitize_grid_wide_chars(self.screen.term.grid_mut());
            }
        }
    }

    fn exit_alt_1047(&mut self, clear_alt: bool) {
        self.screen.set_active_hyperlink(0);
        self.screen.last_char = None;
        if self.screen.alternate_screen() {
            self.screen.saved_alt_cursor = self.screen.term.grid().cursor.clone();
            if clear_alt {
                self.screen.term.grid_mut().reset_region(..);
                let (rows, _) = self.screen.size();
                self.screen.scroll_regions[1] = (0, rows.get() - 1);
                self.screen.saved_alt_cursor = alacritty_terminal::grid::Cursor::default();
                self.callbacks.clear_display(true);
            }
            self.screen.term.swap_alt();
            if !self.screen.autowrap() {
                self.screen.term.grid_mut().cursor.input_needs_wrap = false;
            }
            if let Some(mut saved) = self.screen.saved_primary_cursor.take() {
                let (rows, cols) = self.screen.size();
                saved.point.line = Line(saved.point.line.0.clamp(0, i32::from(rows.get()) - 1));
                saved.point.column = Column(saved.point.column.0.min(usize::from(cols.get()) - 1));
                self.screen.term.grid_mut().saved_cursor = saved;
            }
        }
    }

    fn try_extend_grapheme(&mut self, c: char) -> bool {
        let cols = self.screen.term.columns();
        let grid = self.screen.term.grid();
        let cursor = &grid.cursor;
        if cursor.point.column.0 == 0 && !cursor.input_needs_wrap {
            return false;
        }
        let line = cursor.point.line;
        let mut base_col = if cursor.input_needs_wrap {
            cursor.point.column.0
        } else {
            cursor.point.column.0 - 1
        };
        if grid[line][Column(base_col)]
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
        {
            if base_col == 0 {
                return false;
            }
            base_col -= 1;
        }
        let base_cell = &grid[line][Column(base_col)];
        if c.is_ascii() && base_cell.c.is_ascii() && base_cell.zerowidth().is_none() {
            return false;
        }
        if !cell_has_visible_content(base_cell) || !cell_extends_grapheme(base_cell, c) {
            return false;
        }
        if cols < 2 && cell_extended_grapheme_width(base_cell, c) > cols {
            // Never squeeze a 2-column grapheme cluster into a 1-column terminal:
            // drop zero-width widening selectors (e.g. VS16) and let printable chars
            // fall through to their own cell.
            return c.width().unwrap_or(1) == 0;
        }

        // Enforce the 22-byte per-cell grapheme cap without moving the cursor.
        let current_bytes = cell_utf8_len(base_cell);
        let was_wide = base_cell.flags.contains(Flags::WIDE_CHAR);
        if current_bytes + c.len_utf8() <= CONTENT_BYTES {
            self.screen.term.grid_mut()[line][Column(base_col)].push_zerowidth(c);
        }
        self.screen.last_char = None;

        let new_width = cell_grapheme_width(&self.screen.term.grid()[line][Column(base_col)]);
        let is_wide = cols >= 2 && new_width > 1;

        if !was_wide && is_wide {
            if base_col + 1 >= cols {
                // Widening at the rightmost column: move the full grapheme onto the next row
                // and mark the vacated rightmost cell as LEADING_WIDE_CHAR_SPACER | WRAPLINE.
                let mut moved = self.screen.term.grid()[line][Column(base_col)].clone();
                let link = moved.hyperlink();
                {
                    let grid = self.screen.term.grid_mut();
                    let pad = &mut grid[line][Column(base_col)];
                    *pad = AlacCell {
                        c: ' ',
                        bg: moved.bg,
                        fg: moved.fg,
                        flags: Flags::LEADING_WIDE_CHAR_SPACER | Flags::WRAPLINE,
                        extra: None,
                    };
                }
                let alt = self.screen.alternate_screen();
                let cursor_line = line.0.max(0) as u16;
                let (top, bottom) = self.active_scroll_region();
                let evicted = if top == 0 && cursor_line == bottom {
                    self.capture_scroll_up_evictions(1)
                } else {
                    Evicted::Count(0)
                };
                self.screen.term.linefeed();
                self.screen.clamp_display_offset();
                self.emit_evicted(evicted, alt);

                let new_line = self.screen.term.grid().cursor.point.line;
                let autowrap = self.screen.autowrap();
                {
                    let grid = self.screen.term.grid_mut();
                    clean_wide_boundary(grid, new_line, 0);
                    clean_wide_boundary(grid, new_line, 1);
                    moved.flags.insert(Flags::WIDE_CHAR);
                    grid[new_line][Column(0)] = moved;
                    let mut spacer = AlacCell {
                        c: ' ',
                        bg: grid[new_line][Column(0)].bg,
                        fg: grid[new_line][Column(0)].fg,
                        flags: Flags::WIDE_CHAR_SPACER,
                        extra: None,
                    };
                    spacer.set_hyperlink(link);
                    grid[new_line][Column(1)] = spacer;
                    if cols > 2 {
                        grid.cursor.point.column = Column(2);
                        grid.cursor.input_needs_wrap = false;
                    } else {
                        grid.cursor.point.column = Column(cols - 1);
                        grid.cursor.input_needs_wrap = autowrap;
                    }
                }
            } else {
                let autowrap = self.screen.autowrap();
                let grid = self.screen.term.grid_mut();
                clean_wide_boundary(grid, line, base_col + 1);
                let link = grid[line][Column(base_col)].hyperlink();
                let bg = grid[line][Column(base_col)].bg;
                let fg = grid[line][Column(base_col)].fg;
                grid[line][Column(base_col)].flags.insert(Flags::WIDE_CHAR);
                let mut spacer = AlacCell {
                    c: ' ',
                    bg,
                    fg,
                    flags: Flags::WIDE_CHAR_SPACER,
                    extra: None,
                };
                spacer.set_hyperlink(link);
                grid[line][Column(base_col + 1)] = spacer;
                if base_col + 2 < cols {
                    grid.cursor.point.column = Column(base_col + 2);
                    grid.cursor.input_needs_wrap = false;
                } else {
                    grid.cursor.point.column = Column(cols - 1);
                    grid.cursor.input_needs_wrap = autowrap;
                }
            }
        } else if was_wide && !is_wide {
            // Shrinking a wide grapheme (e.g. via U+FE0E) frees its continuation column and
            // pulls the cursor back by one cell.
            let grid = self.screen.term.grid_mut();
            let bg = grid.cursor.template.bg;
            grid[line][Column(base_col)].flags.remove(Flags::WIDE_CHAR);
            if base_col + 1 < cols {
                grid[line][Column(base_col + 1)] = bg.into();
            }
            grid.cursor.point.column = Column((base_col + 1).min(cols - 1));
            grid.cursor.input_needs_wrap = false;
        }

        true
    }

    pub(crate) fn text(&mut self, c: char) {
        if self.screen.grapheme_cluster && self.try_extend_grapheme(c) {
            return;
        }

        let cols = self.screen.term.columns();
        let width_opt = c.width();
        if width_opt.is_none() && u32::from(c) < 256 {
            return;
        }
        let width = width_opt.unwrap_or(1).min(2);
        if width > cols {
            return;
        }

        if width == 0 {
            let grid = self.screen.term.grid();
            if grid.cursor.point.column.0 == 0 && !grid.cursor.input_needs_wrap {
                return;
            }
            let line = grid.cursor.point.line;
            let mut col = if grid.cursor.input_needs_wrap {
                grid.cursor.point.column.0
            } else {
                grid.cursor.point.column.0 - 1
            };
            if grid[line][Column(col)]
                .flags
                .contains(Flags::WIDE_CHAR_SPACER)
            {
                col = col.saturating_sub(1);
            }
            if cell_utf8_len(&grid[line][Column(col)]) + c.len_utf8() <= CONTENT_BYTES {
                self.screen.term.input(c);
            }
            self.screen.last_char = None;
            return;
        }

        let alt = self.screen.alternate_screen();
        let autowrap = self.screen.autowrap();
        let (top, bottom) = self.active_scroll_region();
        let cursor = &self.screen.term.grid().cursor;
        let cur_line = cursor.point.line;
        let cur_col = cursor.point.column.0;
        let needs_wrap = cursor.input_needs_wrap;

        let wide_wraps_from_last_col = width == 2 && !needs_wrap && cur_col + 1 >= cols && autowrap;
        let will_wrap = autowrap && (needs_wrap || wide_wraps_from_last_col);
        let will_scroll = will_wrap && top == 0 && (cur_line.0.max(0) as u16) == bottom;
        let evicted = if will_scroll {
            self.capture_scroll_up_evictions(1)
        } else {
            Evicted::Count(0)
        };

        // Clean wide-char partner cells (including hyperlinks) before overwriting.
        if !needs_wrap {
            let grid = self.screen.term.grid_mut();
            clean_wide_boundary(grid, cur_line, cur_col);
            if width == 2 && cur_col + 1 < cols {
                clean_wide_boundary(grid, cur_line, cur_col + 1);
            }
        } else if !autowrap {
            // When autowrap is disabled, Alacritty overwrites the rightmost cell.
            let grid = self.screen.term.grid_mut();
            clean_wide_boundary(grid, cur_line, cur_col);
        }

        let insert_mode = self.screen.term.mode().contains(TermMode::INSERT);
        self.screen.term.input(c);
        if insert_mode {
            let written_line = self.screen.term.grid().cursor.point.line;
            let grid = self.screen.term.grid_mut();
            sanitize_row_wide_chars(&mut grid[written_line]);
        }
        if !autowrap {
            self.screen.term.grid_mut().cursor.input_needs_wrap = false;
        }
        self.screen.clamp_display_offset();

        // Clear hyperlink on any LEADING_WIDE_CHAR_SPACER emitted during a wide wrap.
        if wide_wraps_from_last_col {
            let spacer_line = if will_scroll {
                Line(cur_line.0 - 1)
            } else {
                cur_line
            };
            let grid = self.screen.term.grid_mut();
            if spacer_line.0 >= -(grid.history_size() as i32) {
                grid[spacer_line][Column(cols - 1)].set_hyperlink(None);
            }
        }

        self.screen.last_char = Some(c);
        self.emit_evicted(evicted, alt);
    }

    fn apply_sgr(&mut self, params: &Params) {
        if params.is_empty() {
            self.screen.term.terminal_attribute(Attr::Reset);
            return;
        }
        let mut iter = params.iter();
        while let Some(param) = iter.next() {
            let attr = match param {
                [0] => Some(Attr::Reset),
                [1] => Some(Attr::Bold),
                [2] => Some(Attr::Dim),
                [3] => Some(Attr::Italic),
                [4, 0] => Some(Attr::CancelUnderline),
                [4, 2] => Some(Attr::DoubleUnderline),
                [4, 3] => Some(Attr::Undercurl),
                [4, 4] => Some(Attr::DottedUnderline),
                [4, 5] => Some(Attr::DashedUnderline),
                [4, ..] => Some(Attr::Underline),
                [5] => Some(Attr::BlinkSlow),
                [6] => Some(Attr::BlinkFast),
                [7] => Some(Attr::Reverse),
                [8] => Some(Attr::Hidden),
                [9] => Some(Attr::Strike),
                [21] => Some(Attr::CancelBold),
                [22] => Some(Attr::CancelBoldDim),
                [23] => Some(Attr::CancelItalic),
                [24] => Some(Attr::CancelUnderline),
                [25] => Some(Attr::CancelBlink),
                [27] => Some(Attr::CancelReverse),
                [28] => Some(Attr::CancelHidden),
                [29] => Some(Attr::CancelStrike),
                [30] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Black))),
                [31] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Red))),
                [32] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Green))),
                [33] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Yellow))),
                [34] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Blue))),
                [35] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Magenta))),
                [36] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Cyan))),
                [37] => Some(Attr::Foreground(AlacColor::Named(NamedColor::White))),
                [38] => parse_sgr_color_iter(&mut iter).map(Attr::Foreground),
                [38, rest @ ..] => parse_colon_rgb(rest).map(Attr::Foreground),
                [39] => Some(Attr::Foreground(AlacColor::Named(NamedColor::Foreground))),
                [40] => Some(Attr::Background(AlacColor::Named(NamedColor::Black))),
                [41] => Some(Attr::Background(AlacColor::Named(NamedColor::Red))),
                [42] => Some(Attr::Background(AlacColor::Named(NamedColor::Green))),
                [43] => Some(Attr::Background(AlacColor::Named(NamedColor::Yellow))),
                [44] => Some(Attr::Background(AlacColor::Named(NamedColor::Blue))),
                [45] => Some(Attr::Background(AlacColor::Named(NamedColor::Magenta))),
                [46] => Some(Attr::Background(AlacColor::Named(NamedColor::Cyan))),
                [47] => Some(Attr::Background(AlacColor::Named(NamedColor::White))),
                [48] => parse_sgr_color_iter(&mut iter).map(Attr::Background),
                [48, rest @ ..] => parse_colon_rgb(rest).map(Attr::Background),
                [49] => Some(Attr::Background(AlacColor::Named(NamedColor::Background))),
                [58] => parse_sgr_color_iter(&mut iter).map(|c| Attr::UnderlineColor(Some(c))),
                [58, rest @ ..] => parse_colon_rgb(rest).map(|c| Attr::UnderlineColor(Some(c))),
                [59] => Some(Attr::UnderlineColor(None)),
                [90] => Some(Attr::Foreground(AlacColor::Named(NamedColor::BrightBlack))),
                [91] => Some(Attr::Foreground(AlacColor::Named(NamedColor::BrightRed))),
                [92] => Some(Attr::Foreground(AlacColor::Named(NamedColor::BrightGreen))),
                [93] => Some(Attr::Foreground(AlacColor::Named(NamedColor::BrightYellow))),
                [94] => Some(Attr::Foreground(AlacColor::Named(NamedColor::BrightBlue))),
                [95] => Some(Attr::Foreground(AlacColor::Named(
                    NamedColor::BrightMagenta,
                ))),
                [96] => Some(Attr::Foreground(AlacColor::Named(NamedColor::BrightCyan))),
                [97] => Some(Attr::Foreground(AlacColor::Named(NamedColor::BrightWhite))),
                [100] => Some(Attr::Background(AlacColor::Named(NamedColor::BrightBlack))),
                [101] => Some(Attr::Background(AlacColor::Named(NamedColor::BrightRed))),
                [102] => Some(Attr::Background(AlacColor::Named(NamedColor::BrightGreen))),
                [103] => Some(Attr::Background(AlacColor::Named(NamedColor::BrightYellow))),
                [104] => Some(Attr::Background(AlacColor::Named(NamedColor::BrightBlue))),
                [105] => Some(Attr::Background(AlacColor::Named(
                    NamedColor::BrightMagenta,
                ))),
                [106] => Some(Attr::Background(AlacColor::Named(NamedColor::BrightCyan))),
                [107] => Some(Attr::Background(AlacColor::Named(NamedColor::BrightWhite))),
                _ => None,
            };
            if let Some(attr) = attr {
                self.screen.term.terminal_attribute(attr);
            }
        }
    }

    fn reset_tabstops_every_8(&mut self) {
        let cols = self.screen.term.columns();
        let saved_col = self.screen.term.grid().cursor.point.column;
        let saved_wrap = self.screen.term.grid().cursor.input_needs_wrap;
        self.screen.term.clear_tabs(TabulationClearMode::All);
        for col in (0..cols).step_by(8) {
            self.screen.term.grid_mut().cursor.point.column = Column(col);
            self.screen.term.set_horizontal_tabstop();
        }
        let grid = self.screen.term.grid_mut();
        grid.cursor.point.column = saved_col;
        grid.cursor.input_needs_wrap = saved_wrap;
    }

    fn dispatch_decset(&mut self, params: &Params, enable: bool, intermediates: &[u8], op: char) {
        let mut had_unknown = false;
        for param in params {
            let &[code] = param else {
                had_unknown = true;
                continue;
            };
            match code {
                1 => set_named_private(&mut self.screen, NamedPrivateMode::CursorKeys, enable),
                3 => set_named_private(&mut self.screen, NamedPrivateMode::ColumnMode, enable),
                6 => set_named_private(&mut self.screen, NamedPrivateMode::Origin, enable),
                7 => {
                    set_named_private(&mut self.screen, NamedPrivateMode::LineWrap, enable);
                    if !enable {
                        self.screen.term.grid_mut().cursor.input_needs_wrap = false;
                    }
                }
                9 => {
                    if enable {
                        self.screen.term.unset_private_mode(PrivateMode::Named(
                            NamedPrivateMode::ReportMouseClicks,
                        ));
                        self.screen.term.unset_private_mode(PrivateMode::Named(
                            NamedPrivateMode::ReportCellMouseMotion,
                        ));
                        self.screen.term.unset_private_mode(PrivateMode::Named(
                            NamedPrivateMode::ReportAllMouseMotion,
                        ));
                        self.screen.mouse_press_mode = true;
                    } else {
                        self.screen.mouse_press_mode = false;
                    }
                }
                12 => {
                    set_named_private(&mut self.screen, NamedPrivateMode::BlinkingCursor, enable);
                }
                25 => set_named_private(&mut self.screen, NamedPrivateMode::ShowCursor, enable),
                47 => {
                    if enable {
                        self.enter_alt_1047(false);
                    } else {
                        self.exit_alt_1047(false);
                    }
                }
                66 => {
                    if enable {
                        self.screen.term.set_keypad_application_mode();
                    } else {
                        self.screen.term.unset_keypad_application_mode();
                    }
                }
                1000 => {
                    if enable {
                        self.screen.mouse_press_mode = false;
                    }
                    set_named_private(
                        &mut self.screen,
                        NamedPrivateMode::ReportMouseClicks,
                        enable,
                    );
                }
                1002 => {
                    if enable {
                        self.screen.mouse_press_mode = false;
                    }
                    set_named_private(
                        &mut self.screen,
                        NamedPrivateMode::ReportCellMouseMotion,
                        enable,
                    );
                }
                1003 => {
                    if enable {
                        self.screen.mouse_press_mode = false;
                    }
                    set_named_private(
                        &mut self.screen,
                        NamedPrivateMode::ReportAllMouseMotion,
                        enable,
                    );
                }
                1004 => {
                    set_named_private(&mut self.screen, NamedPrivateMode::ReportFocusInOut, enable);
                }
                1005 => set_named_private(&mut self.screen, NamedPrivateMode::Utf8Mouse, enable),
                1006 => set_named_private(&mut self.screen, NamedPrivateMode::SgrMouse, enable),
                1007 => {
                    set_named_private(&mut self.screen, NamedPrivateMode::AlternateScroll, enable);
                }
                1042 => {
                    set_named_private(&mut self.screen, NamedPrivateMode::UrgencyHints, enable);
                }
                1047 => {
                    if enable {
                        self.enter_alt_1047(true);
                    } else {
                        self.exit_alt_1047(true);
                    }
                }
                1048 => {
                    self.screen.last_char = None;
                    if enable {
                        self.screen.has_saved_cursor = true;
                        self.screen.term.save_cursor_position();
                    } else {
                        self.restore_cursor_keeping_hyperlink();
                    }
                }
                1049 => {
                    if enable {
                        self.enter_alt_1049();
                    } else {
                        self.exit_alt_1049();
                    }
                }
                2004 => {
                    set_named_private(&mut self.screen, NamedPrivateMode::BracketedPaste, enable);
                }
                2027 => self.screen.grapheme_cluster = enable,
                2031 => self.screen.report_color_scheme = enable,
                _ => {
                    had_unknown = true;
                }
            }
        }
        if had_unknown {
            let collected: Vec<&[u16]> = params.iter().collect();
            self.callbacks.unhandled_csi(
                &mut self.screen,
                intermediates.first().copied(),
                intermediates.get(1).copied(),
                &collected,
                op,
            );
        }
    }
}

impl<CB: Callbacks> Perform for WrappedScreen<CB> {
    fn print(&mut self, c: char) {
        if c == '\u{fffd}' || ('\u{80}'..'\u{a0}').contains(&c) {
            self.callbacks.unhandled_char(&mut self.screen, c);
        } else {
            self.text(c);
        }
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.callbacks.audible_bell(&mut self.screen),
            0x08 => {
                self.screen.last_char = None;
                self.screen.term.backspace();
            }
            0x09 => {
                self.screen.last_char = None;
                let grid = self.screen.term.grid_mut();
                if grid.cursor.input_needs_wrap {
                    // Per VT100/xterm/Ghostty/Kitty, HT at the right margin never wraps or
                    // scrolls; alacritty_terminal's `put_tab` otherwise triggers `wrapline()`.
                    grid.cursor.input_needs_wrap = false;
                } else {
                    self.screen.term.put_tab(1);
                }
            }
            0x0a..=0x0c => {
                if self
                    .screen
                    .term
                    .mode()
                    .contains(TermMode::LINE_FEED_NEW_LINE)
                {
                    self.do_linefeed();
                    self.screen.term.carriage_return();
                } else {
                    self.do_linefeed();
                }
            }
            0x0d => {
                self.screen.last_char = None;
                self.screen.term.carriage_return();
            }
            0x0e => self.screen.term.set_active_charset(CharsetIndex::G1),
            0x0f => self.screen.term.set_active_charset(CharsetIndex::G0),
            _ => self.callbacks.unhandled_control(&mut self.screen, byte),
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        match (intermediates, byte) {
            ([b'('], b'B') => self
                .screen
                .term
                .configure_charset(CharsetIndex::G0, StandardCharset::Ascii),
            ([b')'], b'B') => self
                .screen
                .term
                .configure_charset(CharsetIndex::G1, StandardCharset::Ascii),
            ([b'*'], b'B') => self
                .screen
                .term
                .configure_charset(CharsetIndex::G2, StandardCharset::Ascii),
            ([b'+'], b'B') => self
                .screen
                .term
                .configure_charset(CharsetIndex::G3, StandardCharset::Ascii),
            ([b'('], b'0') => self.screen.term.configure_charset(
                CharsetIndex::G0,
                StandardCharset::SpecialCharacterAndLineDrawing,
            ),
            ([b')'], b'0') => self.screen.term.configure_charset(
                CharsetIndex::G1,
                StandardCharset::SpecialCharacterAndLineDrawing,
            ),
            ([b'*'], b'0') => self.screen.term.configure_charset(
                CharsetIndex::G2,
                StandardCharset::SpecialCharacterAndLineDrawing,
            ),
            ([b'+'], b'0') => self.screen.term.configure_charset(
                CharsetIndex::G3,
                StandardCharset::SpecialCharacterAndLineDrawing,
            ),
            ([b'#'], b'8') => {
                self.screen.last_char = None;
                self.screen.term.decaln();
            }
            ([], b'7') => {
                self.screen.last_char = None;
                self.screen.has_saved_cursor = true;
                self.screen.term.save_cursor_position();
            }
            ([], b'8') => {
                self.screen.last_char = None;
                self.restore_cursor_keeping_hyperlink();
            }
            ([], b'=') => self.screen.term.set_keypad_application_mode(),
            ([], b'>') => self.screen.term.unset_keypad_application_mode(),
            ([], b'D') => self.do_linefeed(),
            ([], b'E') => {
                self.do_linefeed();
                self.screen.term.carriage_return();
            }
            ([], b'H') => self.screen.term.set_horizontal_tabstop(),
            ([], b'M') => {
                self.screen.last_char = None;
                self.screen.term.grid_mut().cursor.input_needs_wrap = false;
                self.screen.term.reverse_index();
            }
            ([], b'c') => self.do_reset_state(),
            ([], b'g') => self.callbacks.visual_bell(&mut self.screen),
            ([], b'\\') => {}
            _ => self.callbacks.unhandled_escape(
                &mut self.screen,
                intermediates.first().copied(),
                intermediates.get(1).copied(),
                byte,
            ),
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, c: char) {
        if ignore {
            return;
        }
        if let [prefix @ (b'>' | b'<' | b'=')] = intermediates {
            let slot = usize::from(self.screen.alternate_screen());
            if self.screen.keyboard[slot].set(*prefix, params, c) {
                return;
            }
        }

        let unhandled = |this: &mut Self| {
            let collected: Vec<&[u16]> = params.iter().collect();
            this.callbacks.unhandled_csi(
                &mut this.screen,
                intermediates.first().copied(),
                intermediates.get(1).copied(),
                &collected,
                c,
            );
        };

        match intermediates {
            [] => match c {
                '@' => {
                    self.screen.last_char = None;
                    let count = usize::from(param1(params, 1));
                    let cols = self.screen.term.columns();
                    let grid = self.screen.term.grid_mut();
                    grid.cursor.input_needs_wrap = false;
                    let point = grid.cursor.point;
                    if point.column.0 < cols
                        && grid[point.line][point.column]
                            .flags
                            .contains(Flags::WIDE_CHAR_SPACER)
                    {
                        clean_wide_boundary(grid, point.line, point.column.0);
                    }
                    self.screen.term.insert_blank(count);
                    let grid = self.screen.term.grid_mut();
                    if cols > 0
                        && grid[point.line][Column(cols - 1)]
                            .flags
                            .contains(Flags::WIDE_CHAR)
                    {
                        let bg = grid.cursor.template.bg;
                        grid[point.line][Column(cols - 1)] = bg.into();
                    }
                    sanitize_row_wide_chars(&mut grid[point.line]);
                }
                'A' | 'k' => self.move_cursor_up(param1(params, 1), false),
                'B' | 'e' => self.move_cursor_down(param1(params, 1), false),
                'C' | 'a' => {
                    self.screen.last_char = None;
                    self.screen
                        .term
                        .move_forward(usize::from(param1(params, 1)));
                }
                'D' | 'j' => {
                    self.screen.last_char = None;
                    self.screen
                        .term
                        .move_backward(usize::from(param1(params, 1)));
                }
                'E' => self.move_cursor_down(param1(params, 1), true),
                'F' => self.move_cursor_up(param1(params, 1), true),
                'G' | '`' => {
                    let col = usize::from(param1(params, 1)) - 1;
                    self.move_cursor_col(col);
                }
                'H' | 'f' => {
                    self.screen.last_char = None;
                    let (row, col) = param2(params, 1, 1);
                    self.screen
                        .term
                        .goto(i32::from(row) - 1, usize::from(col) - 1);
                }
                'I' => {
                    self.screen.last_char = None;
                    self.screen.term.grid_mut().cursor.input_needs_wrap = false;
                    self.screen.term.move_forward_tabs(param1(params, 1));
                }
                'J' => match param1(params, 0) {
                    0 => self.do_clear_screen(ClearMode::Below),
                    1 => self.do_clear_screen(ClearMode::Above),
                    2 => self.do_clear_screen(ClearMode::All),
                    3 => self.do_clear_screen(ClearMode::Saved),
                    _ => unhandled(self),
                },
                'K' => {
                    let mode = match param1(params, 0) {
                        0 => LineClearMode::Right,
                        1 => LineClearMode::Left,
                        2 => LineClearMode::All,
                        _ => {
                            unhandled(self);
                            return;
                        }
                    };
                    self.screen.last_char = None;
                    let cols = self.screen.term.columns();
                    let grid = self.screen.term.grid_mut();
                    grid.cursor.input_needs_wrap = false;
                    let point = grid.cursor.point;
                    match mode {
                        LineClearMode::Right => {
                            clean_wide_boundary(grid, point.line, point.column.0)
                        }
                        LineClearMode::Left => {
                            clean_wide_boundary(grid, point.line, point.column.0.min(cols - 1));
                        }
                        LineClearMode::All => {}
                    }
                    self.screen.term.clear_line(mode);
                }
                'L' => {
                    self.screen.last_char = None;
                    self.screen.term.grid_mut().cursor.input_needs_wrap = false;
                    let cursor_line = self.screen.term.grid().cursor.point.line.0.max(0) as u16;
                    let (top, bottom) = self.active_scroll_region();
                    let in_region = cursor_line >= top && cursor_line <= bottom;
                    self.screen
                        .term
                        .insert_blank_lines(usize::from(param1(params, 1)));
                    if in_region {
                        // Per VT102/xterm/Ghostty/Kitty, IL moves the cursor to the left margin.
                        self.screen.term.grid_mut().cursor.point.column = Column(0);
                    }
                }
                'M' => self.do_delete_lines(usize::from(param1(params, 1))),
                'P' => {
                    self.screen.last_char = None;
                    let cols = self.screen.term.columns();
                    let grid = self.screen.term.grid_mut();
                    grid.cursor.input_needs_wrap = false;
                    let point = grid.cursor.point;
                    // Clamp count to remaining columns on the row: alacritty_terminal's
                    // `delete_chars` clamps only to `cols`, which would otherwise erase
                    // cells to the left of the cursor when `col + count > cols`.
                    let count =
                        usize::from(param1(params, 1)).min(cols.saturating_sub(point.column.0));
                    if count > 0 {
                        clean_wide_boundary(grid, point.line, point.column.0);
                        let end = point.column.0 + count;
                        if end < cols {
                            clean_wide_boundary(grid, point.line, end - 1);
                        }
                        self.screen.term.delete_chars(count);
                        let grid = self.screen.term.grid_mut();
                        sanitize_row_wide_chars(&mut grid[point.line]);
                    }
                }
                'S' => self.do_scroll_up(usize::from(param1(params, 1))),
                'T' => {
                    self.screen.last_char = None;
                    self.screen.term.grid_mut().cursor.input_needs_wrap = false;
                    self.screen.term.scroll_down(usize::from(param1(params, 1)));
                }
                'X' => {
                    self.screen.last_char = None;
                    let count = usize::from(param1(params, 1));
                    let cols = self.screen.term.columns();
                    let grid = self.screen.term.grid_mut();
                    grid.cursor.input_needs_wrap = false;
                    let point = grid.cursor.point;
                    clean_wide_boundary(grid, point.line, point.column.0);
                    let end = (point.column.0 + count).min(cols);
                    if end > point.column.0 {
                        clean_wide_boundary(grid, point.line, end - 1);
                    }
                    self.screen.term.erase_chars(count);
                }
                'Z' => {
                    self.screen.last_char = None;
                    self.screen.term.grid_mut().cursor.input_needs_wrap = false;
                    self.screen.term.move_backward_tabs(param1(params, 1));
                }
                'b' => {
                    if let Some(ch) = self.screen.last_char {
                        let count = param1(params, 1);
                        for _ in 0..count {
                            self.text(ch);
                        }
                    }
                }
                'd' => {
                    self.screen.last_char = None;
                    let line = i32::from(param1(params, 1)) - 1;
                    self.screen.term.goto_line(line);
                }
                'g' => match param1(params, 0) {
                    0 => self.screen.term.clear_tabs(TabulationClearMode::Current),
                    3 => self.screen.term.clear_tabs(TabulationClearMode::All),
                    _ => unhandled(self),
                },
                'h' => {
                    let mut unknown = false;
                    for param in params {
                        match param {
                            [4] => self.screen.term.set_mode(Mode::Named(NamedMode::Insert)),
                            [20] => self
                                .screen
                                .term
                                .set_mode(Mode::Named(NamedMode::LineFeedNewLine)),
                            _ => unknown = true,
                        }
                    }
                    if unknown {
                        unhandled(self);
                    }
                }
                'l' => {
                    let mut unknown = false;
                    for param in params {
                        match param {
                            [4] => self.screen.term.unset_mode(Mode::Named(NamedMode::Insert)),
                            [20] => self
                                .screen
                                .term
                                .unset_mode(Mode::Named(NamedMode::LineFeedNewLine)),
                            _ => unknown = true,
                        }
                    }
                    if unknown {
                        unhandled(self);
                    }
                }
                'm' => self.apply_sgr(params),
                'r' => {
                    self.screen.last_char = None;
                    let rows = self.screen.size().0.get();
                    let (top, bottom) = param2(params, 1, rows);
                    let bottom_clamped = bottom.min(rows);
                    if top < bottom_clamped {
                        let slot = usize::from(self.screen.alternate_screen());
                        self.screen.scroll_regions[slot] = (top - 1, bottom_clamped - 1);
                        self.screen.term.set_scrolling_region(
                            usize::from(top),
                            Some(usize::from(bottom_clamped)),
                        );
                    }
                }
                's' if has_no_params(params) => {
                    self.screen.last_char = None;
                    self.screen.has_saved_cursor = true;
                    self.screen.term.save_cursor_position();
                }
                'u' if has_no_params(params) => {
                    self.screen.last_char = None;
                    self.restore_cursor_keeping_hyperlink();
                }
                't' => {
                    let mut iter = params.iter();
                    let op = iter.next().and_then(|x| x.first().copied());
                    if op == Some(8) {
                        let (screen_rows, screen_cols) = self.screen.size();
                        let rows = iter
                            .next()
                            .and_then(|p| p.first().copied())
                            .filter(|&v| v != 0)
                            .unwrap_or_else(|| screen_rows.get());
                        let cols = iter
                            .next()
                            .and_then(|p| p.first().copied())
                            .filter(|&v| v != 0)
                            .unwrap_or_else(|| screen_cols.get());
                        self.callbacks.resize(&mut self.screen, (rows, cols));
                    } else {
                        unhandled(self);
                    }
                }
                _ => unhandled(self),
            },
            [b' '] => match c {
                'q' => {
                    let style = match param1(params, 0) {
                        0 => CursorStyle::Default,
                        1 => CursorStyle::BlinkBlock,
                        2 => CursorStyle::SteadyBlock,
                        3 => CursorStyle::BlinkUnderline,
                        4 => CursorStyle::SteadyUnderline,
                        5 => CursorStyle::BlinkVerticalBar,
                        6 => CursorStyle::SteadyVerticalBar,
                        _ => {
                            unhandled(self);
                            return;
                        }
                    };
                    self.screen.set_alac_cursor_style(style);
                }
                _ => unhandled(self),
            },
            [b'!'] => match c {
                'p' => self.do_soft_reset(),
                _ => unhandled(self),
            },
            [b'?'] => match c {
                'J' => match param1(params, 0) {
                    0 => self.do_clear_screen(ClearMode::Below),
                    1 => self.do_clear_screen(ClearMode::Above),
                    2 => self.do_clear_screen(ClearMode::All),
                    3 => self.do_clear_screen(ClearMode::Saved),
                    _ => unhandled(self),
                },
                'K' => {
                    let mode = match param1(params, 0) {
                        0 => LineClearMode::Right,
                        1 => LineClearMode::Left,
                        2 => LineClearMode::All,
                        _ => {
                            unhandled(self);
                            return;
                        }
                    };
                    self.screen.last_char = None;
                    let cols = self.screen.term.columns();
                    let grid = self.screen.term.grid_mut();
                    grid.cursor.input_needs_wrap = false;
                    let point = grid.cursor.point;
                    match mode {
                        LineClearMode::Right => {
                            clean_wide_boundary(grid, point.line, point.column.0)
                        }
                        LineClearMode::Left => {
                            clean_wide_boundary(grid, point.line, point.column.0.min(cols - 1));
                        }
                        LineClearMode::All => {}
                    }
                    self.screen.term.clear_line(mode);
                }
                'W' => {
                    let mut iter = params.iter();
                    if matches!((iter.next(), iter.next()), (Some(&[5]), None)) {
                        self.reset_tabstops_every_8();
                    } else {
                        unhandled(self);
                    }
                }
                'h' => self.dispatch_decset(params, true, intermediates, c),
                'l' => self.dispatch_decset(params, false, intermediates, c),
                _ => unhandled(self),
            },
            _ => unhandled(self),
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bel_terminated: bool) {
        match params {
            [b"0", rest @ ..] if !rest.is_empty() => {
                if rest.len() == 1 {
                    self.callbacks
                        .set_window_icon_name(&mut self.screen, rest[0]);
                    self.callbacks.set_window_title(&mut self.screen, rest[0]);
                } else {
                    let joined = rest.join(&b';');
                    self.callbacks
                        .set_window_icon_name(&mut self.screen, &joined);
                    self.callbacks.set_window_title(&mut self.screen, &joined);
                }
            }
            [b"1", rest @ ..] if !rest.is_empty() => {
                if rest.len() == 1 {
                    self.callbacks
                        .set_window_icon_name(&mut self.screen, rest[0]);
                } else {
                    let joined = rest.join(&b';');
                    self.callbacks
                        .set_window_icon_name(&mut self.screen, &joined);
                }
            }
            [b"2", rest @ ..] if !rest.is_empty() => {
                if rest.len() == 1 {
                    self.callbacks.set_window_title(&mut self.screen, rest[0]);
                } else {
                    let joined = rest.join(&b';');
                    self.callbacks.set_window_title(&mut self.screen, &joined);
                }
            }
            [b"52", ty, data] => match (ty.iter().all(|c| CLIPBOARD_SELECTOR.contains(c)), *data) {
                (true, b"?") => self.callbacks.paste_from_clipboard(&mut self.screen, ty),
                (true, data) if !data.is_empty() && data.iter().all(|c| BASE64.contains(c)) => {
                    self.callbacks.copy_to_clipboard(&mut self.screen, ty, data);
                }
                _ => self.callbacks.unhandled_osc(&mut self.screen, params),
            },
            _ => self.callbacks.unhandled_osc(&mut self.screen, params),
        }
    }
}

fn set_named_private(screen: &mut Screen, mode: NamedPrivateMode, enable: bool) {
    if enable {
        screen.term.set_private_mode(PrivateMode::Named(mode));
    } else {
        screen.term.unset_private_mode(PrivateMode::Named(mode));
    }
}

fn clean_wide_boundary(grid: &mut Grid<AlacCell>, line: Line, col: usize) {
    let cols = grid.columns();
    if col >= cols {
        return;
    }
    let flags = grid[line][Column(col)].flags;
    if flags.contains(Flags::WIDE_CHAR_SPACER) {
        if col > 0 {
            let prev = &mut grid[line][Column(col - 1)];
            prev.clear_wide();
            prev.set_hyperlink(None);
        }
        let cur = &mut grid[line][Column(col)];
        cur.flags.remove(Flags::WIDE_CHAR_SPACER);
        cur.c = ' ';
        cur.set_hyperlink(None);
    } else if flags.contains(Flags::WIDE_CHAR) && col + 1 < cols {
        let next = &mut grid[line][Column(col + 1)];
        next.flags.remove(Flags::WIDE_CHAR_SPACER);
        next.c = ' ';
        next.set_hyperlink(None);
    }
}

fn cell_has_visible_content(cell: &AlacCell) -> bool {
    !cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        && ((cell.c != ' ' && cell.c != '\t')
            || cell.zerowidth().is_some_and(|z| !z.is_empty())
            || cell.flags.contains(Flags::WIDE_CHAR))
}

fn cell_utf8_len(cell: &AlacCell) -> usize {
    let mut len = cell.c.len_utf8();
    if let Some(extra) = cell.zerowidth() {
        for &ch in extra {
            len += ch.len_utf8();
        }
    }
    len
}

fn cell_grapheme_width(cell: &AlacCell) -> usize {
    let mut buf = [0u8; CONTENT_BYTES + 4];
    let mut len = 0usize;
    let n = cell.c.len_utf8();
    if n <= buf.len() {
        cell.c.encode_utf8(&mut buf[..]);
        len = n;
    }
    if let Some(extra) = cell.zerowidth() {
        for &ch in extra {
            let k = ch.len_utf8();
            if len + k > buf.len() {
                break;
            }
            ch.encode_utf8(&mut buf[len..]);
            len += k;
        }
    }
    std::str::from_utf8(&buf[..len])
        .map(str::width)
        .unwrap_or(1)
}

fn cell_extended_grapheme_width(cell: &AlacCell, c: char) -> usize {
    let mut buf = [0u8; CONTENT_BYTES + 8];
    let mut len = 0usize;
    let n = cell.c.len_utf8();
    if n <= CONTENT_BYTES {
        cell.c.encode_utf8(&mut buf[..]);
        len += n;
    }
    if let Some(extra) = cell.zerowidth() {
        for &ch in extra {
            let k = ch.len_utf8();
            if len + k > CONTENT_BYTES {
                break;
            }
            ch.encode_utf8(&mut buf[len..]);
            len += k;
        }
    }
    let k = c.len_utf8();
    if len + k <= buf.len() {
        c.encode_utf8(&mut buf[len..]);
        len += k;
    }
    std::str::from_utf8(&buf[..len])
        .map(str::width)
        .unwrap_or(1)
}

fn cell_extends_grapheme(cell: &AlacCell, c: char) -> bool {
    let mut buf = [0u8; CONTENT_BYTES + 8];
    let mut len = 0usize;
    let n = cell.c.len_utf8();
    if n > CONTENT_BYTES {
        return false;
    }
    cell.c.encode_utf8(&mut buf[..]);
    len += n;
    if let Some(extra) = cell.zerowidth() {
        for &ch in extra {
            let k = ch.len_utf8();
            if len + k > CONTENT_BYTES {
                break;
            }
            ch.encode_utf8(&mut buf[len..]);
            len += k;
        }
    }
    let k = c.len_utf8();
    if len + k > buf.len() {
        return false;
    }
    c.encode_utf8(&mut buf[len..]);
    len += k;
    let Ok(candidate) = std::str::from_utf8(&buf[..len]) else {
        return false;
    };
    let mut graphemes = candidate.graphemes(true);
    graphemes.next().is_some() && graphemes.next().is_none()
}

fn has_no_params(params: &Params) -> bool {
    let mut iter = params.iter();
    matches!((iter.next(), iter.next()), (None, _) | (Some(&[0]), None))
}

fn param1(params: &Params, default: u16) -> u16 {
    let first = params.iter().next().map_or(0, |x| *x.first().unwrap_or(&0));
    if first == 0 { default } else { first }
}

fn param2(params: &Params, default1: u16, default2: u16) -> (u16, u16) {
    let mut iter = params.iter();
    let first = iter.next().map_or(0, |x| *x.first().unwrap_or(&0));
    let first = if first == 0 { default1 } else { first };
    let second = iter.next().map_or(0, |x| *x.first().unwrap_or(&0));
    let second = if second == 0 { default2 } else { second };
    (first, second)
}

fn parse_sgr_color_iter(params: &mut ParamsIter<'_>) -> Option<AlacColor> {
    let mut iter = params.map(|p| p[0]);
    parse_sgr_color(&mut iter)
}

fn parse_colon_rgb(params: &[u16]) -> Option<AlacColor> {
    let rgb_start = if params.len() > 4 { 2 } else { 1 };
    let rgb_iter = params.get(rgb_start..)?.iter().copied();
    let mut iter = std::iter::once(*params.first()?).chain(rgb_iter);
    parse_sgr_color(&mut iter)
}

fn parse_sgr_color(params: &mut dyn Iterator<Item = u16>) -> Option<AlacColor> {
    match params.next() {
        Some(2) => Some(AlacColor::Spec(Rgb {
            r: u8::try_from(params.next()?).ok()?,
            g: u8::try_from(params.next()?).ok()?,
            b: u8::try_from(params.next()?).ok()?,
        })),
        Some(5) => Some(AlacColor::Indexed(u8::try_from(params.next()?).ok()?)),
        _ => None,
    }
}
