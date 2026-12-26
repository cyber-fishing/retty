use std::fmt::Write as _;

use alacritty_terminal::grid::Row;
use alacritty_terminal::index::Column;
use alacritty_terminal::term::cell::{Cell as AlacCell, Flags};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthChar as _;

use crate::capture::{BasicFormattedCaptureRange, BasicFormattedCaptureState, row_wrapped};
use crate::cell::{Attrs, CONTENT_BYTES, Cell, Color};
use crate::screen::{CursorStyle, MouseProtocolEncoding, MouseProtocolMode, Screen};

fn push_u8(buf: &mut String, n: u8) {
    let mut tmp = itoa::Buffer::new();
    buf.push_str(tmp.format(n));
}

fn push_u16(buf: &mut String, n: u16) {
    let mut tmp = itoa::Buffer::new();
    buf.push_str(tmp.format(n));
}

impl Attrs {
    /// Append minimal SGR escape sequence(s) to transition from `other` to `self`.
    pub(crate) fn write_escape_code_diff(self, buf: &mut String, other: &Self) {
        if self == *other {
            return;
        }

        let need_reset = (other.bold && !self.bold)
            || (other.dim && !self.dim)
            || (other.italic && !self.italic)
            || (other.underline_style != 0 && self.underline_style == 0)
            || (other.concealed && !self.concealed)
            || (other.strikethrough && !self.strikethrough)
            || (other.inverse && !self.inverse)
            || (other.fgcolor != Color::Default && self.fgcolor == Color::Default)
            || (other.bgcolor != Color::Default && self.bgcolor == Color::Default);

        let base = if need_reset {
            buf.push_str("\x1b[m");
            if self == Self::default() {
                return;
            }
            Self::default()
        } else {
            *other
        };

        let mut first = true;
        let mut sep = |buf: &mut String| {
            if first {
                buf.push_str("\x1b[");
                first = false;
            } else {
                buf.push(';');
            }
        };

        if self.fgcolor != base.fgcolor {
            sep(buf);
            match self.fgcolor {
                Color::Default => buf.push_str("39"),
                Color::Idx(i @ 0..=7) => push_u8(buf, 30 + i),
                Color::Idx(i @ 8..=15) => push_u8(buf, 90 + (i - 8)),
                Color::Idx(i) => {
                    buf.push_str("38;5;");
                    push_u8(buf, i);
                }
                Color::Rgb(r, g, b) => {
                    buf.push_str("38;2;");
                    push_u8(buf, r);
                    buf.push(';');
                    push_u8(buf, g);
                    buf.push(';');
                    push_u8(buf, b);
                }
            }
        }
        if self.bgcolor != base.bgcolor {
            sep(buf);
            match self.bgcolor {
                Color::Default => buf.push_str("49"),
                Color::Idx(i @ 0..=7) => push_u8(buf, 40 + i),
                Color::Idx(i @ 8..=15) => push_u8(buf, 100 + (i - 8)),
                Color::Idx(i) => {
                    buf.push_str("48;5;");
                    push_u8(buf, i);
                }
                Color::Rgb(r, g, b) => {
                    buf.push_str("48;2;");
                    push_u8(buf, r);
                    buf.push(';');
                    push_u8(buf, g);
                    buf.push(';');
                    push_u8(buf, b);
                }
            }
        }
        if self.bold && !base.bold {
            sep(buf);
            buf.push('1');
        }
        if self.dim && !base.dim {
            sep(buf);
            buf.push('2');
        }
        if self.italic && !base.italic {
            sep(buf);
            buf.push('3');
        }
        if self.underline_style != base.underline_style && self.underline_style != 0 {
            sep(buf);
            match self.underline_style {
                1 => buf.push('4'),
                n => {
                    buf.push_str("4:");
                    push_u8(buf, n);
                }
            }
        }
        if self.inverse && !base.inverse {
            sep(buf);
            buf.push('7');
        }
        if self.concealed && !base.concealed {
            sep(buf);
            buf.push('8');
        }
        if self.strikethrough && !base.strikethrough {
            sep(buf);
            buf.push('9');
        }
        if !first {
            buf.push('m');
        }
    }
}

fn push_cup(buf: &mut String, row: u16, col: u16) {
    buf.push_str("\x1b[");
    if row != 0 || col != 0 {
        push_u16(buf, row + 1);
        if col != 0 {
            buf.push(';');
            push_u16(buf, col + 1);
        }
    }
    buf.push('H');
}

fn would_extend_grapheme(prev: &str, next: char) -> bool {
    if prev.is_ascii() && next.is_ascii() {
        return false;
    }
    let needed = prev.len() + next.len_utf8();
    let mut stack = [0u8; CONTENT_BYTES + 8];
    if needed <= stack.len() {
        stack[..prev.len()].copy_from_slice(prev.as_bytes());
        next.encode_utf8(&mut stack[prev.len()..]);
        if let Ok(candidate) = std::str::from_utf8(&stack[..needed]) {
            let mut graphemes = candidate.graphemes(true);
            return graphemes.next().is_some() && graphemes.next().is_none();
        }
    }
    let mut candidate = String::with_capacity(needed);
    candidate.push_str(prev);
    candidate.push(next);
    let mut graphemes = candidate.graphemes(true);
    graphemes.next().is_some() && graphemes.next().is_none()
}

#[inline]
fn alac_is_default_blank(alac: &AlacCell) -> bool {
    let flags = alac.flags;
    if flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
        return !flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT | Flags::INVERSE)
            && Color::from_alac(alac.bg) == Color::Default;
    }
    let base = if alac.c == '\t' { ' ' } else { alac.c };
    base == ' '
        && alac.zerowidth().is_none_or(<[_]>::is_empty)
        && !flags.intersects(
            Flags::WIDE_CHAR
                | Flags::WIDE_CHAR_SPACER
                | Flags::ALL_UNDERLINES
                | Flags::STRIKEOUT
                | Flags::INVERSE,
        )
        && Color::from_alac(alac.bg) == Color::Default
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ModeSnapshot {
    hide_cursor: bool,
    cursor_style: CursorStyle,
    autowrap: bool,
    alternate_scroll: bool,
    report_focus: bool,
    report_color_scheme: bool,
    keyboard_flags: u16,
    modify_other_keys: u16,
    application_keypad: bool,
    application_cursor: bool,
    bracketed_paste: bool,
    mouse_mode: MouseProtocolMode,
    mouse_encoding: MouseProtocolEncoding,
    grapheme_cluster: bool,
    template_attrs: Attrs,
}

impl ModeSnapshot {
    fn capture(screen: &Screen) -> Self {
        Self {
            hide_cursor: screen.hide_cursor(),
            cursor_style: screen.cursor_style(),
            autowrap: screen.autowrap(),
            alternate_scroll: screen.alternate_scroll(),
            report_focus: screen.report_focus(),
            report_color_scheme: screen.report_color_scheme(),
            keyboard_flags: screen.keyboard_flags(),
            modify_other_keys: screen.modify_other_keys(),
            application_keypad: screen.application_keypad(),
            application_cursor: screen.application_cursor(),
            bracketed_paste: screen.bracketed_paste(),
            mouse_mode: screen.mouse_protocol_mode(),
            mouse_encoding: screen.mouse_protocol_encoding(),
            grapheme_cluster: screen.grapheme_cluster_mode(),
            template_attrs: screen.template_attrs(),
        }
    }
}

/// Per-stream snapshot used by [`Screen::state_formatted_incremental`] to emit
/// minimal row-level VT diffs instead of full screen snapshots.
#[derive(Clone, Debug, Default)]
pub struct IncrementalState {
    rows: u16,
    cols: u16,
    alternate_screen: bool,
    cursor: (u16, u16),
    row_hashes: Vec<u64>,
    row_wrapped: Vec<bool>,
    mode: ModeSnapshot,
}

impl IncrementalState {
    /// Clears cached row state so the next call emits a full snapshot.
    pub fn reset(&mut self) {
        self.row_hashes.clear();
        self.row_wrapped.clear();
    }
}

pub(crate) fn write_row_formatted_basic(
    row: &Row<AlacCell>,
    writer: &mut impl std::fmt::Write,
    attrs: &mut Attrs,
) -> std::fmt::Result {
    let wrapped = row_wrapped(row);
    let cols = row.len();
    let end = if wrapped {
        cols
    } else {
        let mut last = 0;
        for c in (0..cols).rev() {
            let cell = Cell::from_alac(&row[Column(c)]);
            if cell.has_contents() || cell.attrs().has_visible_style() {
                last = c + 1;
                break;
            }
        }
        last
    };

    let mut sgr = String::new();
    for c in 0..end {
        let alac = &row[Column(c)];
        if alac
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        let cell = Cell::from_alac(alac);
        let cell_attrs = cell.attrs();
        if cell_attrs != *attrs {
            sgr.clear();
            cell_attrs.write_escape_code_diff(&mut sgr, attrs);
            writer.write_str(&sgr)?;
            *attrs = cell_attrs;
        }
        if cell.has_contents() {
            writer.write_str(cell.contents())?;
        } else {
            writer.write_char(' ')?;
        }
    }
    Ok(())
}

impl Screen {
    fn needs_grapheme_cluster_for_replay(&self) -> bool {
        let cols = self.size().1.get();
        for row in self.visible_alac_rows() {
            for col in 0..row.len() {
                let alac = &row[Column(col)];
                if alac.zerowidth().is_some_and(|z| !z.is_empty())
                    && Cell::from_alac(alac).needs_grapheme_cluster(cols)
                {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn write_contents_formatted(&self, contents: &mut String) {
        let mut cur_grapheme =
            self.grapheme_cluster_mode() || self.needs_grapheme_cluster_for_replay();
        if cur_grapheme {
            contents.push_str("\x1b[?2027h");
        }
        contents.push_str(if self.hide_cursor() {
            "\x1b[?25l"
        } else {
            "\x1b[?25h"
        });
        contents.push_str("\x1b[m\x1b[H\x1b[J");

        let (rows, cols) = self.size();
        let (rows, cols) = (rows.get(), cols.get());

        let mut cur_row = 0u16;
        let mut cur_col = 0u16;
        let mut cur_pending_wrap = false;
        let mut cur_attrs = Attrs::default();
        let mut prev_wrapped = false;
        let mut prev_ended_with_wide_spacer = false;
        let mut prev_cell_text = String::new();

        for r in 0..rows {
            let Some(grid_row) = self.visible_row_ref(r) else {
                continue;
            };
            let wrapped = row_wrapped(grid_row);
            let row_ends_with_wide_spacer = wrapped
                && cols >= 2
                && grid_row[Column(usize::from(cols - 1))]
                    .flags
                    .contains(Flags::LEADING_WIDE_CHAR_SPACER);

            let end_col = if wrapped {
                if row_ends_with_wide_spacer {
                    cols - 1
                } else {
                    cols
                }
            } else {
                let mut last = 0u16;
                for c in (0..cols).rev() {
                    if !alac_is_default_blank(&grid_row[Column(usize::from(c))]) {
                        last = c + 1;
                        break;
                    }
                }
                last
            };

            let start_col = if prev_wrapped {
                0
            } else {
                let mut first = end_col;
                for c in 0..end_col {
                    if !alac_is_default_blank(&grid_row[Column(usize::from(c))]) {
                        first = c;
                        break;
                    }
                }
                first
            };

            if prev_wrapped {
                // Preserve soft-wrap flag on row r - 1 without issuing CUP in between.
                let mut spacer_wrapped_ready = false;
                if prev_ended_with_wide_spacer {
                    let first_char_is_wide = self
                        .cell(r, 0)
                        .and_then(|c| c.contents().chars().next())
                        .is_some_and(|ch| ch.width().unwrap_or(1) > 1);
                    if !first_char_is_wide {
                        // Row r - 1 ended with LEADING_WIDE_CHAR_SPACER | WRAPLINE at cols - 1,
                        // but row r no longer starts with a naturally wide leading char (e.g. it
                        // was overwritten or shrunk via U+FE0E). Emit a dummy wide char at
                        // (r - 1, cols - 1) to materialize the exact leading spacer + WRAPLINE,
                        // then erase the 2 placeholder cells on row r without touching row r - 1.
                        let pad_attrs = self
                            .cell(r - 1, cols - 1)
                            .map(|c| c.attrs())
                            .unwrap_or_default();
                        pad_attrs.write_escape_code_diff(contents, &cur_attrs);
                        cur_attrs = pad_attrs;
                        contents.push('中');
                        push_cup(contents, r, 0);
                        Attrs::default().write_escape_code_diff(contents, &cur_attrs);
                        cur_attrs = Attrs::default();
                        contents.push_str("\x1b[2X");
                        cur_row = r;
                        cur_col = 0;
                        cur_pending_wrap = false;
                        spacer_wrapped_ready = true;
                    }
                }
                if end_col == 0 {
                    if !spacer_wrapped_ready {
                        // Empty wrapped continuation row: write a single blank cell at (r, 0) so
                        // wrapline() marks row r - 1 as wrapped.
                        let blank_attrs = Attrs::from_alac(&grid_row[Column(0)]);
                        blank_attrs.write_escape_code_diff(contents, &cur_attrs);
                        cur_attrs = blank_attrs;
                        contents.push(' ');
                        cur_row = r;
                        cur_col = if cols > 1 { 1 } else { 0 };
                        cur_pending_wrap = cols == 1;
                    }
                    prev_wrapped = wrapped;
                    prev_ended_with_wide_spacer = row_ends_with_wide_spacer;
                    continue;
                }
            } else if start_col < end_col {
                if cur_row != r || cur_col != start_col || cur_pending_wrap {
                    push_cup(contents, r, start_col);
                    prev_cell_text.clear();
                }
            } else if wrapped && r + 1 < rows {
                // Blank soft-wrapped row: advance cursor to the end of row `r` so row `r + 1`
                // wraps cleanly from row `r` instead of continuing from an earlier row.
                let target_col = cols - 1;
                if cur_row != r || cur_col != target_col || cur_pending_wrap {
                    push_cup(contents, r, target_col);
                }
                if row_ends_with_wide_spacer {
                    cur_row = r;
                    cur_col = target_col;
                    cur_pending_wrap = false;
                } else {
                    Attrs::default().write_escape_code_diff(contents, &cur_attrs);
                    cur_attrs = Attrs::default();
                    contents.push(' ');
                    cur_row = r;
                    cur_col = target_col;
                    cur_pending_wrap = true;
                }
                prev_wrapped = true;
                prev_ended_with_wide_spacer = row_ends_with_wide_spacer;
                continue;
            } else {
                prev_wrapped = false;
                prev_ended_with_wide_spacer = false;
                continue;
            }

            let (next_col, next_pending) = self.write_row_cells(
                grid_row,
                r,
                cols,
                start_col,
                end_col,
                contents,
                &mut cur_attrs,
                &mut cur_grapheme,
                &mut prev_cell_text,
            );
            cur_row = r;
            cur_col = next_col;
            cur_pending_wrap = next_pending;

            prev_wrapped = wrapped;
            prev_ended_with_wide_spacer = row_ends_with_wide_spacer;
        }

        // Restore cursor position.
        self.write_cursor_restore(
            contents,
            cols,
            cur_row,
            cur_col,
            cur_pending_wrap,
            &mut cur_attrs,
            &mut cur_grapheme,
        );

        // Restore active template SGR attributes.
        let active_attrs = self.template_attrs();
        active_attrs.write_escape_code_diff(contents, &cur_attrs);

        if cur_grapheme != self.grapheme_cluster_mode() {
            contents.push_str(if self.grapheme_cluster_mode() {
                "\x1b[?2027h"
            } else {
                "\x1b[?2027l"
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write_row_cells(
        &self,
        grid_row: &Row<AlacCell>,
        r: u16,
        cols: u16,
        start_col: u16,
        end_col: u16,
        contents: &mut String,
        cur_attrs: &mut Attrs,
        cur_grapheme: &mut bool,
        prev_cell_text: &mut String,
    ) -> (u16, bool) {
        let mut cur_col = start_col;
        let mut cur_pending_wrap = false;
        let mut prev_ascii: Option<char> = None;
        let mut c = start_col;
        while c < end_col {
            let alac = &grid_row[Column(usize::from(c))];
            let flags = alac.flags;
            if flags.contains(Flags::WIDE_CHAR_SPACER) {
                c += 1;
                continue;
            }
            if alac.c.is_ascii()
                && alac.zerowidth().is_none_or(<[_]>::is_empty)
                && !flags.intersects(
                    Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
                )
            {
                let cell_attrs = Attrs::from_alac(alac);
                if cell_attrs != *cur_attrs {
                    cell_attrs.write_escape_code_diff(contents, cur_attrs);
                    *cur_attrs = cell_attrs;
                }
                let ch = if alac.c == '\t' { ' ' } else { alac.c };
                contents.push(ch);
                prev_ascii = (ch != ' ').then_some(ch);
                prev_cell_text.clear();
                if c + 1 >= cols {
                    cur_col = cols - 1;
                    cur_pending_wrap = true;
                } else {
                    cur_col = c + 1;
                    cur_pending_wrap = false;
                }
                c += 1;
                continue;
            }

            if let Some(ch) = prev_ascii.take() {
                prev_cell_text.clear();
                prev_cell_text.push(ch);
            }
            let cell = Cell::from_alac(alac);
            let cell_attrs = cell.attrs();
            if cell_attrs != *cur_attrs {
                cell_attrs.write_escape_code_diff(contents, cur_attrs);
                *cur_attrs = cell_attrs;
            }
            let text = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            let use_grapheme = cell.has_contents() && cell.needs_grapheme_cluster(cols);
            let shrunk_wide_at_edge = use_grapheme
                && !cell.is_wide()
                && cols >= 2
                && c + 1 == cols
                && cell
                    .contents()
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.width().unwrap_or(1) > 1);
            if shrunk_wide_at_edge {
                // A 2-column base char shrunk to width 1 (e.g. U+26A1 + U+FE0E) cannot
                // be emitted directly at the rightmost column because the leading base
                // char would wrap before U+FE0E arrives. Emit it at cols - 2, shift it
                // into cols - 1 with ICH, and restore the preceding cell.
                if *cur_grapheme {
                    contents.push_str("\x1b[?2027l");
                    *cur_grapheme = false;
                }
                push_cup(contents, r, cols - 2);
                contents.push_str("\x1b[?2027h");
                contents.push_str(text);
                contents.push_str("\x1b[?2027l");
                push_cup(contents, r, cols - 2);
                contents.push_str("\x1b[1@");
                if let Some(prev) = self.cell(r, cols - 2) {
                    if prev.is_wide_continuation() && cols >= 3 {
                        if let Some(lead) = self.cell(r, cols - 3) {
                            push_cup(contents, r, cols - 3);
                            let pa = lead.attrs();
                            pa.write_escape_code_diff(contents, cur_attrs);
                            *cur_attrs = pa;
                            let pg = lead.has_contents() && lead.needs_grapheme_cluster(cols);
                            if pg {
                                contents.push_str("\x1b[?2027h");
                            }
                            contents.push_str(if lead.has_contents() {
                                lead.contents()
                            } else {
                                " "
                            });
                            if pg {
                                contents.push_str("\x1b[?2027l");
                            }
                        }
                    } else {
                        let prev_shrunk_wide = prev.has_contents()
                            && !prev.is_wide()
                            && prev
                                .contents()
                                .chars()
                                .next()
                                .is_some_and(|ch| ch.width().unwrap_or(1) > 1);
                        if !prev_shrunk_wide {
                            push_cup(contents, r, cols - 2);
                            let pa = prev.attrs();
                            pa.write_escape_code_diff(contents, cur_attrs);
                            *cur_attrs = pa;
                            let pg = prev.has_contents() && prev.needs_grapheme_cluster(cols);
                            if pg {
                                contents.push_str("\x1b[?2027h");
                            }
                            contents.push_str(if prev.has_contents() {
                                prev.contents()
                            } else {
                                " "
                            });
                            if pg {
                                contents.push_str("\x1b[?2027l");
                            }
                        }
                    }
                }
                cur_col = cols - 1;
                cur_pending_wrap = false;
                prev_cell_text.clear();
                c += 1;
                continue;
            }
            let would_merge = !prev_cell_text.is_empty()
                && text
                    .chars()
                    .next()
                    .is_some_and(|ch| would_extend_grapheme(prev_cell_text, ch));
            if use_grapheme {
                if would_merge && *cur_grapheme {
                    // Break accidental cross-cell grapheme join before enabling 2027 for this cell.
                    push_cup(contents, r, c);
                }
                if !*cur_grapheme {
                    contents.push_str("\x1b[?2027h");
                    *cur_grapheme = true;
                }
            } else if *cur_grapheme && (cell.conflicts_with_grapheme_cluster(cols) || would_merge) {
                contents.push_str("\x1b[?2027l");
                *cur_grapheme = false;
            }
            contents.push_str(text);
            prev_cell_text.clear();
            if cell.has_contents() {
                prev_cell_text.push_str(text);
            }
            let width = if cell.is_wide() && c + 1 < cols { 2 } else { 1 };
            if c + width >= cols {
                cur_col = cols - 1;
                cur_pending_wrap = true;
            } else {
                cur_col = c + width;
                cur_pending_wrap = false;
            }
            c += width;
        }
        (cur_col, cur_pending_wrap)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_cursor_restore(
        &self,
        contents: &mut String,
        cols: u16,
        cur_row: u16,
        cur_col: u16,
        cur_pending_wrap: bool,
        cur_attrs: &mut Attrs,
        cur_grapheme: &mut bool,
    ) {
        let (target_row, target_col_raw) = self.cursor_position();
        if self.scrollback() > 0 {
            let target_col = target_col_raw.min(cols - 1);
            if cur_row != target_row || cur_col != target_col || cur_pending_wrap {
                push_cup(contents, target_row, target_col);
            }
        } else if target_col_raw >= cols {
            // Pending wrap on live screen.
            if cur_row != target_row || !cur_pending_wrap {
                let mut pos_col = cols - 1;
                if self
                    .cell(target_row, pos_col)
                    .is_some_and(|c| c.is_wide_continuation())
                {
                    pos_col = cols.saturating_sub(2);
                }
                let end_cell = self.cell(target_row, pos_col);
                if let Some(cell) = end_cell
                    && cell.has_contents()
                {
                    push_cup(contents, target_row, pos_col);
                    let cell_attrs = cell.attrs();
                    cell_attrs.write_escape_code_diff(contents, cur_attrs);
                    *cur_attrs = cell_attrs;
                    let use_grapheme = cell.needs_grapheme_cluster(cols);
                    if use_grapheme && !*cur_grapheme {
                        contents.push_str("\x1b[?2027h");
                        *cur_grapheme = true;
                    } else if !use_grapheme
                        && *cur_grapheme
                        && cell.conflicts_with_grapheme_cluster(cols)
                    {
                        contents.push_str("\x1b[?2027l");
                        *cur_grapheme = false;
                    }
                    contents.push_str(cell.contents());
                } else {
                    // Pending wrap over an empty rightmost cell: write a space to enter
                    // pending wrap, save cursor, erase that space via ECH, then restore cursor.
                    push_cup(contents, target_row, cols - 1);
                    let cell_attrs = self
                        .cell(target_row, cols - 1)
                        .map(|c| c.attrs())
                        .unwrap_or_default();
                    cell_attrs.write_escape_code_diff(contents, cur_attrs);
                    *cur_attrs = cell_attrs;
                    contents.push_str(" \x1b7\x1b[1X\x1b8");
                }
            }
        } else if cur_row != target_row || cur_col != target_col_raw || cur_pending_wrap {
            push_cup(contents, target_row, target_col_raw);
        }
    }

    /// Emits a minimal row-level VT diff from `state` when eligible (live screen,
    /// matching dimensions and alt-screen state, <= 50% dirty rows, and no dirty row
    /// participating in soft-wrapping). Otherwise emits full [`Self::state_formatted`].
    /// Returns `(vt_sequences, is_incremental)`.
    pub fn state_formatted_incremental(&self, state: &mut IncrementalState) -> (String, bool) {
        let (rows_nz, cols_nz) = self.size();
        let (rows, cols) = (rows_nz.get(), cols_nz.get());
        let rows_len = usize::from(rows);
        let alt = self.alternate_screen();
        let mode = ModeSnapshot::capture(self);
        let cursor = self.cursor_position();

        let mut cur_hashes = Vec::with_capacity(rows_len);
        let mut cur_wrapped = Vec::with_capacity(rows_len);
        for r in 0..rows {
            cur_hashes.push(self.visible_row_hash(r));
            cur_wrapped.push(self.row_wrapped(r));
        }

        let eligible = self.scrollback() == 0
            && state.rows == rows
            && state.cols == cols
            && state.alternate_screen == alt
            && state.row_hashes.len() == rows_len
            && state.row_wrapped.len() == rows_len;

        let mut dirty = Vec::new();
        let mut wrap_touched = false;
        if eligible {
            for r in 0..rows_len {
                if cur_hashes[r] != state.row_hashes[r] {
                    if cur_wrapped[r]
                        || state.row_wrapped[r]
                        || (r > 0 && (cur_wrapped[r - 1] || state.row_wrapped[r - 1]))
                    {
                        wrap_touched = true;
                        break;
                    }
                    dirty.push(r as u16);
                    if dirty.len() > rows_len / 2 {
                        break;
                    }
                }
            }
        }

        if !eligible || wrap_touched || dirty.len() > rows_len / 2 {
            let full = self.state_formatted();
            *state = IncrementalState {
                rows,
                cols,
                alternate_screen: alt,
                cursor,
                row_hashes: cur_hashes,
                row_wrapped: cur_wrapped,
                mode,
            };
            return (full, false);
        }

        let mut contents = String::with_capacity(dirty.len() * usize::from(cols) + 64);
        let mut cur_attrs = state.mode.template_attrs;
        let mut cur_grapheme = state.mode.grapheme_cluster;
        let mut cur_row = u16::MAX;
        let mut cur_col = 0u16;
        let mut cur_pending_wrap = false;
        let mut prev_cell_text = String::new();

        for &r in &dirty {
            let Some(grid_row) = self.visible_row_ref(r) else {
                continue;
            };
            let mut end_col = 0u16;
            for c in (0..cols).rev() {
                if !alac_is_default_blank(&grid_row[Column(usize::from(c))]) {
                    end_col = c + 1;
                    break;
                }
            }
            push_cup(&mut contents, r, 0);
            if cur_attrs != Attrs::default() {
                contents.push_str("\x1b[m");
                cur_attrs = Attrs::default();
            }
            contents.push_str("\x1b[2K");
            prev_cell_text.clear();
            if end_col > 0 {
                let (next_col, next_pending) = self.write_row_cells(
                    grid_row,
                    r,
                    cols,
                    0,
                    end_col,
                    &mut contents,
                    &mut cur_attrs,
                    &mut cur_grapheme,
                    &mut prev_cell_text,
                );
                cur_row = r;
                cur_col = next_col;
                cur_pending_wrap = next_pending;
            } else {
                cur_row = r;
                cur_col = 0;
                cur_pending_wrap = false;
            }
        }

        if mode.hide_cursor != state.mode.hide_cursor {
            contents.push_str(if mode.hide_cursor {
                "\x1b[?25l"
            } else {
                "\x1b[?25h"
            });
        }

        if !dirty.is_empty() || cursor != state.cursor {
            self.write_cursor_restore(
                &mut contents,
                cols,
                cur_row,
                cur_col,
                cur_pending_wrap,
                &mut cur_attrs,
                &mut cur_grapheme,
            );
        }

        mode.template_attrs
            .write_escape_code_diff(&mut contents, &cur_attrs);

        if cur_grapheme != mode.grapheme_cluster {
            contents.push_str(if mode.grapheme_cluster {
                "\x1b[?2027h"
            } else {
                "\x1b[?2027l"
            });
        }

        write_mode_diff_from_snapshot(&mut contents, &mode, &state.mode);

        state.cursor = cursor;
        state.row_hashes = cur_hashes;
        state.row_wrapped = cur_wrapped;
        state.mode = mode;
        (contents, true)
    }

    pub(crate) fn write_contents_diff(&self, contents: &mut String, _prev: &Self) {
        self.write_contents_formatted(contents);
    }

    pub(crate) fn write_attributes_formatted(&self, contents: &mut String) {
        contents.push_str("\x1b[m");
        let active = self.template_attrs();
        active.write_escape_code_diff(contents, &Attrs::default());
    }

    pub(crate) fn write_input_mode_formatted(&self, contents: &mut String) {
        if !self.alternate_scroll() {
            contents.push_str("\x1b[?1007l");
        }
        if self.report_focus() {
            contents.push_str("\x1b[?1004h");
        }
        if self.report_color_scheme() {
            contents.push_str("\x1b[?2031h");
        }
        if self.keyboard_flags() != 0 {
            let _ = write!(contents, "\x1b[={}u", self.keyboard_flags());
        }
        if self.modify_other_keys() != 0 {
            let _ = write!(contents, "\x1b[>4;{}m", self.modify_other_keys());
        }
        if !self.autowrap() {
            contents.push_str("\x1b[?7l");
        }
        if self.application_keypad() {
            contents.push_str("\x1b=");
        }
        if self.application_cursor() {
            contents.push_str("\x1b[?1h");
        }
        if self.bracketed_paste() {
            contents.push_str("\x1b[?2004h");
        }
        write_mouse_mode(
            contents,
            self.mouse_protocol_mode(),
            MouseProtocolMode::None,
        );
        write_mouse_encoding(
            contents,
            self.mouse_protocol_encoding(),
            MouseProtocolEncoding::Default,
        );
        write_cursor_style(contents, self.cursor_style(), CursorStyle::Default);
    }

    pub(crate) fn write_input_mode_diff(&self, contents: &mut String, prev: &Self) {
        if self.alternate_scroll() != prev.alternate_scroll() {
            contents.push_str(if self.alternate_scroll() {
                "\x1b[?1007h"
            } else {
                "\x1b[?1007l"
            });
        }
        if self.report_focus() != prev.report_focus() {
            contents.push_str(if self.report_focus() {
                "\x1b[?1004h"
            } else {
                "\x1b[?1004l"
            });
        }
        if self.report_color_scheme() != prev.report_color_scheme() {
            contents.push_str(if self.report_color_scheme() {
                "\x1b[?2031h"
            } else {
                "\x1b[?2031l"
            });
        }
        if self.keyboard_flags() != prev.keyboard_flags() {
            let _ = write!(contents, "\x1b[={}u", self.keyboard_flags());
        }
        if self.modify_other_keys() != prev.modify_other_keys() {
            let _ = write!(contents, "\x1b[>4;{}m", self.modify_other_keys());
        }
        if self.autowrap() != prev.autowrap() {
            contents.push_str(if self.autowrap() {
                "\x1b[?7h"
            } else {
                "\x1b[?7l"
            });
        }
        if self.application_keypad() != prev.application_keypad() {
            contents.push_str(if self.application_keypad() {
                "\x1b="
            } else {
                "\x1b>"
            });
        }
        if self.application_cursor() != prev.application_cursor() {
            contents.push_str(if self.application_cursor() {
                "\x1b[?1h"
            } else {
                "\x1b[?1l"
            });
        }
        if self.bracketed_paste() != prev.bracketed_paste() {
            contents.push_str(if self.bracketed_paste() {
                "\x1b[?2004h"
            } else {
                "\x1b[?2004l"
            });
        }
        write_mouse_mode(
            contents,
            self.mouse_protocol_mode(),
            prev.mouse_protocol_mode(),
        );
        write_mouse_encoding(
            contents,
            self.mouse_protocol_encoding(),
            prev.mouse_protocol_encoding(),
        );
        write_cursor_style(contents, self.cursor_style(), prev.cursor_style());
    }

    pub(crate) fn write_contents_formatted_basic_impl(
        &self,
        writer: &mut impl std::fmt::Write,
        range: BasicFormattedCaptureRange<'_>,
    ) -> std::fmt::Result {
        match range {
            BasicFormattedCaptureRange::Visible => {
                let mut state = BasicFormattedCaptureState::default();
                for row in self.visible_alac_rows() {
                    crate::capture::RowContents(row).write_formatted_basic(writer, &mut state)?;
                }
            }
            BasicFormattedCaptureRange::Full(state) => {
                for row in self.all_alac_rows() {
                    crate::capture::RowContents(row).write_formatted_basic(writer, state)?;
                }
            }
        }
        Ok(())
    }
}

fn write_mode_diff_from_snapshot(buf: &mut String, cur: &ModeSnapshot, prev: &ModeSnapshot) {
    if cur.alternate_scroll != prev.alternate_scroll {
        buf.push_str(if cur.alternate_scroll {
            "\x1b[?1007h"
        } else {
            "\x1b[?1007l"
        });
    }
    if cur.report_focus != prev.report_focus {
        buf.push_str(if cur.report_focus {
            "\x1b[?1004h"
        } else {
            "\x1b[?1004l"
        });
    }
    if cur.report_color_scheme != prev.report_color_scheme {
        buf.push_str(if cur.report_color_scheme {
            "\x1b[?2031h"
        } else {
            "\x1b[?2031l"
        });
    }
    if cur.keyboard_flags != prev.keyboard_flags {
        let _ = write!(buf, "\x1b[={}u", cur.keyboard_flags);
    }
    if cur.modify_other_keys != prev.modify_other_keys {
        let _ = write!(buf, "\x1b[>4;{}m", cur.modify_other_keys);
    }
    if cur.autowrap != prev.autowrap {
        buf.push_str(if cur.autowrap { "\x1b[?7h" } else { "\x1b[?7l" });
    }
    if cur.application_keypad != prev.application_keypad {
        buf.push_str(if cur.application_keypad {
            "\x1b="
        } else {
            "\x1b>"
        });
    }
    if cur.application_cursor != prev.application_cursor {
        buf.push_str(if cur.application_cursor {
            "\x1b[?1h"
        } else {
            "\x1b[?1l"
        });
    }
    if cur.bracketed_paste != prev.bracketed_paste {
        buf.push_str(if cur.bracketed_paste {
            "\x1b[?2004h"
        } else {
            "\x1b[?2004l"
        });
    }
    write_mouse_mode(buf, cur.mouse_mode, prev.mouse_mode);
    write_mouse_encoding(buf, cur.mouse_encoding, prev.mouse_encoding);
    write_cursor_style(buf, cur.cursor_style, prev.cursor_style);
}

fn write_mouse_mode(buf: &mut String, cur: MouseProtocolMode, prev: MouseProtocolMode) {
    if cur == prev {
        return;
    }
    match prev {
        MouseProtocolMode::None => {}
        MouseProtocolMode::Press => buf.push_str("\x1b[?9l"),
        MouseProtocolMode::PressRelease => buf.push_str("\x1b[?1000l"),
        MouseProtocolMode::ButtonMotion => buf.push_str("\x1b[?1002l"),
        MouseProtocolMode::AnyMotion => buf.push_str("\x1b[?1003l"),
    }
    match cur {
        MouseProtocolMode::None => {}
        MouseProtocolMode::Press => buf.push_str("\x1b[?9h"),
        MouseProtocolMode::PressRelease => buf.push_str("\x1b[?1000h"),
        MouseProtocolMode::ButtonMotion => buf.push_str("\x1b[?1002h"),
        MouseProtocolMode::AnyMotion => buf.push_str("\x1b[?1003h"),
    }
}

fn write_mouse_encoding(buf: &mut String, cur: MouseProtocolEncoding, prev: MouseProtocolEncoding) {
    if cur == prev {
        return;
    }
    match prev {
        MouseProtocolEncoding::Default => {}
        MouseProtocolEncoding::Utf8 => buf.push_str("\x1b[?1005l"),
        MouseProtocolEncoding::Sgr => buf.push_str("\x1b[?1006l"),
    }
    match cur {
        MouseProtocolEncoding::Default => {}
        MouseProtocolEncoding::Utf8 => buf.push_str("\x1b[?1005h"),
        MouseProtocolEncoding::Sgr => buf.push_str("\x1b[?1006h"),
    }
}

fn write_cursor_style(buf: &mut String, cur: CursorStyle, prev: CursorStyle) {
    if cur == prev {
        return;
    }
    let code = match cur {
        CursorStyle::Default => "\x1b[0 q",
        CursorStyle::BlinkBlock => "\x1b[1 q",
        CursorStyle::SteadyBlock => "\x1b[2 q",
        CursorStyle::BlinkUnderline => "\x1b[3 q",
        CursorStyle::SteadyUnderline => "\x1b[4 q",
        CursorStyle::BlinkVerticalBar => "\x1b[5 q",
        CursorStyle::SteadyVerticalBar => "\x1b[6 q",
    };
    buf.push_str(code);
}
