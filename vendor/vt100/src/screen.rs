use crate::term::BufWrite as _;
use alloc::{string::String, string::ToString as _};
use unicode_width::UnicodeWidthChar as _;

const MODE_APPLICATION_KEYPAD: u8 = 0b0000_0001;
const MODE_APPLICATION_CURSOR: u8 = 0b0000_0010;
const MODE_HIDE_CURSOR: u8 = 0b0000_0100;
const MODE_ALTERNATE_SCREEN: u8 = 0b0000_1000;
const MODE_BRACKETED_PASTE: u8 = 0b0001_0000;
const MODE_GRAPHEME_CLUSTER: u8 = 0b0010_0000;

/// The xterm mouse handling mode currently in use.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolMode {
    /// Mouse handling is disabled.
    #[default]
    None,

    /// Mouse button events should be reported on button press. Also known as
    /// X10 mouse mode.
    Press,

    /// Mouse button events should be reported on button press and release.
    /// Also known as VT200 mouse mode.
    PressRelease,

    // Highlight,
    /// Mouse button events should be reported on button press and release, as
    /// well as when the mouse moves between cells while a button is held
    /// down.
    ButtonMotion,

    /// Mouse button events should be reported on button press and release,
    /// and mouse motion events should be reported when the mouse moves
    /// between cells regardless of whether a button is held down or not.
    AnyMotion,
    // DecLocator,
}

/// The encoding to use for the enabled [`MouseProtocolMode`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum MouseProtocolEncoding {
    /// Default single-printable-byte encoding.
    #[default]
    Default,

    /// UTF-8-based encoding.
    Utf8,

    /// SGR-like encoding.
    Sgr,
    // Urxvt,
}

/// The cursor's visual style.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum CursorStyle {
    /// The cursor should match the terminal's default.
    #[default]
    Default,

    /// The cursor should be a blinking block.
    BlinkBlock,

    /// The cursor should be a steady block.
    SteadyBlock,

    /// The cursor should be a blinking underline.
    BlinkUnderline,

    /// The cursor should be a steady underline.
    SteadyUnderline,

    /// The cursor should be a blinking vertical bar.
    BlinkVerticalBar,

    /// The cursor should be a steady vertical bar.
    SteadyVerticalBar,
}

/// Represents the overall terminal state.
#[derive(Clone, Debug)]
pub struct Screen {
    grid: crate::grid::Grid,
    alternate_grid: crate::grid::Grid,
    // Zero-based DECSTBM state is exposed for DECRQSS without changing Grid.
    scroll_regions: [(u16, u16); 2],

    attrs: crate::attrs::Attrs,
    saved_attrs: crate::attrs::Attrs,
    /// Application-owned OSC 8 identifier applied to newly printed cells.
    hyperlink: u32,

    modes: u8,
    mouse_protocol_mode: MouseProtocolMode,
    mouse_protocol_encoding: MouseProtocolEncoding,
    cursor_style: CursorStyle,

    report_focus: bool,
    report_color_scheme: bool,
    alternate_scroll: bool,
    no_wrap: bool,
    pub(crate) graphics: [bool; 2],
    pub(crate) shift: usize,
    saved_charset: ([bool; 2], usize),
    last_char: Option<char>,
}

impl Screen {
    pub(crate) fn new(
        size: crate::grid::Size,
        scrollback_capacity: usize,
    ) -> Self {
        let mut grid = crate::grid::Grid::new(
            size,
            crate::grid::Scrollback::Enabled {
                capacity: scrollback_capacity,
            },
        );
        grid.allocate_rows();
        Self {
            grid,
            alternate_grid: crate::grid::Grid::new(
                size,
                crate::grid::Scrollback::Disabled,
            ),
            scroll_regions: [(0, size.rows() - 1); 2],

            attrs: crate::attrs::Attrs::default(),
            saved_attrs: crate::attrs::Attrs::default(),
            hyperlink: 0,

            modes: 0,
            mouse_protocol_mode: MouseProtocolMode::default(),
            mouse_protocol_encoding: MouseProtocolEncoding::default(),
            cursor_style: CursorStyle::default(),

            report_focus: false,
            report_color_scheme: false,
            alternate_scroll: true,
            no_wrap: false,
            graphics: [false; 2],
            shift: 0,
            saved_charset: ([false; 2], 0),
            last_char: None,
        }
    }

    /// Resizes the screen **without calling** the [`on_scroll`] callback.
    ///
    /// This method behaves the same as [`Parser::set_size`] but does not call
    /// the [`on_scroll`] callback. If you want that, use [`Parser::set_size`].
    ///
    /// [`on_scroll`]: crate::Callbacks::on_scroll
    /// [`Parser::set_size`]: crate::Parser::set_size
    pub fn set_size(
        &mut self,
        rows: core::num::NonZeroU16,
        cols: core::num::NonZeroU16,
    ) {
        let resized = self.size() != (rows, cols);
        self.grid.set_size(crate::grid::Size { rows, cols }, |_| {});
        self.alternate_grid
            .set_size(crate::grid::Size { rows, cols }, |_| {});
        if resized {
            self.scroll_regions = [(0, rows.get() - 1); 2];
        }
    }

    /// Returns the current size of the terminal.
    ///
    /// The return value will be (rows, cols).
    #[must_use]
    pub fn size(&self) -> (core::num::NonZeroU16, core::num::NonZeroU16) {
        let size = self.grid().size();
        (size.rows, size.cols)
    }

    /// Returns the number of lines in the scrollback.
    #[must_use]
    pub fn scrollback_len(&self) -> usize {
        self.grid().scrollback_len()
    }

    /// Returns the maximum capacity of the scrollback.
    #[must_use]
    pub fn scrollback_capacity(&self) -> usize {
        self.grid().scrollback_capacity()
    }

    /// Scrolls to the given position in the scrollback.
    ///
    /// This position indicates the offset from the top of the screen, and
    /// should be `0` to put the normal screen in view.
    ///
    /// This affects the return values of methods called on the screen: for
    /// instance, `screen.cell(0, 0)` will return the top left corner of the
    /// screen after taking the scrollback offset into account.
    ///
    /// The value given will be clamped to the actual size of the scrollback.
    pub fn set_scrollback(&mut self, rows: usize) {
        self.grid_mut().set_scrollback(rows);
    }

    /// Clears the scrollback history for the active screen and returns the
    /// scrollback position to the live viewport.
    ///
    /// This does not erase the visible screen contents, reset terminal
    /// modes, or call the `on_row` callback. To model a terminal action that
    /// clears both the visible display and scrollback history, process both
    /// `CSI 2 J` and `CSI 3 J`.
    pub fn clear_scrollback(&mut self) {
        self.grid_mut().erase_all_scrollback(|_| {});
    }

    /// Returns the current position in the scrollback.
    ///
    /// This position indicates the offset from the top of the screen, and is
    /// `0` when the normal screen is in view.
    #[must_use]
    pub fn scrollback(&self) -> usize {
        self.grid().scrollback()
    }

    /// Returns the text contents of the terminal.
    ///
    /// This will not include any formatting information, and will be in plain
    /// text format.
    #[must_use]
    pub fn contents(&self) -> String {
        let mut contents = String::new();
        self.write_contents(&mut contents);
        contents
    }

    fn write_contents(&self, contents: &mut String) {
        self.grid().write_contents(contents);
    }

    /// Copy a range of absolute physical rows (history followed by live grid).
    /// Endpoints are inclusive. Join only terminal-generated wraps when logical
    /// text is requested. Do not insert spaces for wide-character padding.
    #[must_use]
    pub fn history_text(
        &self,
        range: Option<((usize, u16), (usize, u16))>,
        logical: bool,
    ) -> alloc::vec::Vec<String> {
        let ((start, first), (end, last)) =
            range.unwrap_or(((0, 0), (usize::MAX, u16::MAX)));
        let mut result = alloc::vec::Vec::new();
        let mut text = String::new();
        let cols = self.size().1.get();
        let mut continuing = false;
        for (i, row) in self.grid().all_rows().enumerate().skip(start) {
            if i > end {
                break;
            }
            let from = if i == start { first } else { 0 };
            let to = if i == end {
                last.saturating_add(1).min(cols)
            } else {
                cols
            };
            row.write_contents(&mut text, from, to.saturating_sub(from), false);
            continuing = logical && row.wrapped() && i < end;
            if !continuing {
                text.truncate(text.trim_end().len());
                result.push(core::mem::take(&mut text));
            }
        }
        if continuing {
            result.push(text);
        }
        result
    }

    /// Returns the text contents of the terminal by row, restricted to the
    /// given subset of columns.
    ///
    /// This will not include any formatting information, and will be in plain
    /// text format.
    ///
    /// Newlines will not be included.
    pub fn rows(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = String> + '_ {
        self.grid().visible_rows().map(move |row| {
            let mut contents = String::new();
            row.write_contents(&mut contents, start, width, false);
            contents
        })
    }

    /// Returns the text contents of the terminal logically between two cells.
    /// This will include the remainder of the starting row after `start_col`,
    /// followed by the entire contents of the rows between `start_row` and
    /// `end_row`, followed by the beginning of the `end_row` up until
    /// `end_col`. This is useful for things like determining the contents of
    /// a clipboard selection.
    #[must_use]
    pub fn contents_between(
        &self,
        start_row: u16,
        start_col: u16,
        end_row: u16,
        end_col: u16,
    ) -> String {
        match start_row.cmp(&end_row) {
            core::cmp::Ordering::Less => {
                let (_, cols) = self.size();
                let cols = cols.get();
                let mut contents = String::new();
                for (i, row) in self
                    .grid()
                    .visible_rows()
                    .enumerate()
                    .skip(usize::from(start_row))
                    .take(usize::from(end_row) - usize::from(start_row) + 1)
                {
                    if i == usize::from(start_row) {
                        row.write_contents(
                            &mut contents,
                            start_col,
                            cols - start_col,
                            false,
                        );
                        if !row.wrapped() {
                            contents.push('\n');
                        }
                    } else if i == usize::from(end_row) {
                        row.write_contents(&mut contents, 0, end_col, false);
                    } else {
                        row.write_contents(&mut contents, 0, cols, false);
                        if !row.wrapped() {
                            contents.push('\n');
                        }
                    }
                }
                contents
            }
            core::cmp::Ordering::Equal => {
                if start_col < end_col {
                    self.rows(start_col, end_col - start_col)
                        .nth(usize::from(start_row))
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            }
            core::cmp::Ordering::Greater => String::new(),
        }
    }

    /// Return escape codes sufficient to reproduce the entire contents of the
    /// current terminal state. This is a convenience wrapper around
    /// [`contents_formatted`](Self::contents_formatted) and
    /// [`input_mode_formatted`](Self::input_mode_formatted).
    #[must_use]
    pub fn state_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_contents_formatted(&mut contents);
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    /// Return escape codes sufficient to turn the terminal state of the
    /// screen `prev` into the current terminal state. This is a convenience
    /// wrapper around [`contents_diff`](Self::contents_diff) and
    /// [`input_mode_diff`](Self::input_mode_diff).
    #[must_use]
    pub fn state_diff(&self, prev: &Self) -> String {
        let mut contents = String::new();
        self.write_contents_diff(&mut contents, prev);
        self.write_input_mode_diff(&mut contents, prev);
        contents
    }

    /// Returns the formatted visible contents of the terminal.
    ///
    /// Formatting information will be included inline as terminal escape
    /// codes. The result will be suitable for feeding directly to a raw
    /// terminal parser, and will result in the same visual output.
    #[must_use]
    pub fn contents_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_contents_formatted(&mut contents);
        contents
    }

    fn needs_grapheme_cluster_for_replay(&self) -> bool {
        let cols = self.grid().size().cols();
        self.grid().visible_rows().any(|row| {
            (0..cols).any(|col| {
                row.get(col)
                    .is_some_and(crate::Cell::needs_grapheme_cluster)
            })
        })
    }

    fn write_contents_formatted(&self, contents: &mut String) {
        // Clustering must be active before replaying any multi-scalar cell.
        // Cells retain their graphemes if the mode was subsequently disabled.
        let grapheme_cluster = self.mode(MODE_GRAPHEME_CLUSTER)
            || self.needs_grapheme_cluster_for_replay();
        if grapheme_cluster {
            contents.push_str("\x1b[?2027h");
        }
        crate::term::HideCursor::new(self.hide_cursor()).write_buf(contents);
        let prev_attrs = self.grid().write_contents_formatted(contents);
        self.attrs.write_escape_code_diff(contents, &prev_attrs);
        if grapheme_cluster && !self.mode(MODE_GRAPHEME_CLUSTER) {
            contents.push_str("\x1b[?2027l");
        }
    }

    /// Returns the formatted visible contents of the terminal in a "basic"
    /// format.
    ///
    /// The contents will contain no escape sequences except SGR sequences,
    /// and no control characters except `'\n'`.
    ///
    /// A newline will be inserted after each row that does not wrap onto the
    /// next line, except the last. Trailing whitespace will not be trimmed
    /// from the string; a blank terminal *n* rows tall will result in a string
    /// with *n* - 1 newlines.
    ///
    /// Terminal attributes should be reset before and after displaying the
    /// returned string; it will not begin or end with a reset sequence.
    #[must_use]
    pub fn contents_formatted_basic(&self) -> String {
        let mut contents = String::new();
        // Writing to a `String` cannot fail.
        #[allow(clippy::missing_panics_doc)]
        self.write_contents_formatted_basic(
            &mut contents,
            crate::capture::BasicFormattedCaptureRange::Visible,
        )
        .unwrap();
        contents
    }

    /// Like [`Self::contents_formatted_basic`] but writes into the provided
    /// writer.
    ///
    /// For the `range` parameter, if you used the callback to write terminal
    /// data into this writer in a streaming fashion, pass
    /// [`BasicFormattedCaptureRange::Full`][full] with your existing
    /// [`BasicFormattedCaptureState`][state]. Otherwise, if you want the same
    /// result as [`Self::contents_formatted_basic`], pass
    /// [`BasicFormattedCaptureRange::Visible`][visible].
    ///
    /// [`on_scroll`]: crate::Callbacks::on_scroll
    /// [full]: crate::capture::BasicFormattedCaptureRange::Full
    /// [state]: crate::capture::BasicFormattedCaptureState
    /// [visible]: crate::capture::BasicFormattedCaptureRange::Visible
    ///
    /// # Errors
    ///
    /// If the writer returns an error, this method will forward that error.
    /// Otherwise, this method will not return any errors of its own.
    pub fn write_contents_formatted_basic(
        &self,
        writer: &mut impl alloc::fmt::Write,
        range: crate::capture::BasicFormattedCaptureRange<'_>,
    ) -> alloc::fmt::Result {
        self.grid().write_contents_formatted_basic(writer, range)
    }

    /// Returns the formatted visible contents of the terminal by row,
    /// restricted to the given subset of columns.
    ///
    /// Formatting information will be included inline as terminal escape
    /// codes. The result will be suitable for feeding directly to a raw
    /// terminal parser, and will result in the same visual output.
    ///
    /// You are responsible for positioning the cursor before printing each
    /// row, and the final cursor position after displaying each row is
    /// unspecified.
    // the unwraps in this method shouldn't be reachable
    #[allow(clippy::missing_panics_doc)]
    pub fn rows_formatted(
        &self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = String> + '_ {
        let mut wrapping = false;
        self.grid().visible_rows().enumerate().map(move |(i, row)| {
            // number of rows in a grid is stored in a u16 (see Size), so
            // visible_rows can never return enough rows to overflow here
            let i = i.try_into().unwrap();
            let mut contents = String::new();
            row.write_contents_formatted(
                &mut contents,
                start,
                width,
                i,
                wrapping,
                None,
                None,
            );
            if start == 0 && width == self.grid.size().cols() {
                wrapping = row.wrapped();
            }
            contents
        })
    }

    /// Returns a string containing escape sequences sufficient to turn the
    /// visible contents of the screen described by `prev` into the visible
    /// contents of the screen described by `self`.
    ///
    /// The result of rendering `prev.contents_formatted()` followed by
    /// `self.contents_diff(prev)` should be equivalent to the result of
    /// rendering `self.contents_formatted()`. This is primarily useful when
    /// you already have a terminal parser whose state is described by `prev`,
    /// since the diff will likely require less memory and cause less
    /// flickering than redrawing the entire screen contents.
    #[must_use]
    pub fn contents_diff(&self, prev: &Self) -> String {
        let mut contents = String::new();
        self.write_contents_diff(&mut contents, prev);
        contents
    }

    fn write_contents_diff(&self, contents: &mut String, prev: &Self) {
        let grapheme_cluster = self.mode(MODE_GRAPHEME_CLUSTER)
            || self.needs_grapheme_cluster_for_replay();
        if grapheme_cluster != prev.mode(MODE_GRAPHEME_CLUSTER) {
            contents.push_str(if grapheme_cluster {
                "\x1b[?2027h"
            } else {
                "\x1b[?2027l"
            });
        }
        if self.hide_cursor() != prev.hide_cursor() {
            crate::term::HideCursor::new(self.hide_cursor())
                .write_buf(contents);
        }
        let prev_attrs =
            self.grid()
                .write_contents_diff(contents, prev.grid(), prev.attrs);
        self.attrs.write_escape_code_diff(contents, &prev_attrs);
        if grapheme_cluster != self.mode(MODE_GRAPHEME_CLUSTER) {
            contents.push_str(if self.mode(MODE_GRAPHEME_CLUSTER) {
                "\x1b[?2027h"
            } else {
                "\x1b[?2027l"
            });
        }
    }

    /// Returns a sequence of strings containing escape sequences sufficient to
    /// turn the visible contents of the subset of each row from `prev` (as
    /// described by `start` and `width`) into the visible contents of the
    /// corresponding row subset in `self`.
    ///
    /// You are responsible for positioning the cursor before printing each
    /// row, and the final cursor position after displaying each row is
    /// unspecified.
    // the unwraps in this method shouldn't be reachable
    #[allow(clippy::missing_panics_doc)]
    pub fn rows_diff<'a>(
        &'a self,
        prev: &'a Self,
        start: u16,
        width: u16,
    ) -> impl Iterator<Item = String> + 'a {
        self.grid()
            .visible_rows()
            .zip(prev.grid().visible_rows())
            .enumerate()
            .map(move |(i, (row, prev_row))| {
                // number of rows in a grid is stored in a u16 (see Size), so
                // visible_rows can never return enough rows to overflow here
                let i = i.try_into().unwrap();
                let mut contents = String::new();
                row.write_contents_diff(
                    &mut contents,
                    prev_row,
                    start,
                    width,
                    i,
                    false,
                    false,
                    crate::grid::Pos { row: i, col: start },
                    crate::attrs::Attrs::default(),
                );
                contents
            })
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// terminal's input modes.
    ///
    /// Supported modes are:
    /// * application keypad
    /// * application cursor
    /// * bracketed paste
    /// * xterm mouse support
    #[must_use]
    pub fn input_mode_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_input_mode_formatted(&mut contents);
        contents
    }

    fn write_input_mode_formatted(&self, contents: &mut String) {
        use core::fmt::Write as _;
        if !self.alternate_scroll {
            contents.push_str("\x1b[?1007l");
        }
        if self.report_focus {
            contents.push_str("\x1b[?1004h");
        }
        if self.report_color_scheme {
            contents.push_str("\x1b[?2031h");
        }
        if self.keyboard_flags() != 0 {
            let _ = write!(contents, "\x1b[={}u", self.keyboard_flags());
        }
        if self.modify_other_keys() != 0 {
            let _ = write!(contents, "\x1b[>4;{}m", self.modify_other_keys());
        }
        if self.no_wrap {
            contents.push_str("\x1b[?7l");
        }
        crate::term::ApplicationKeypad::new(self.mode(MODE_APPLICATION_KEYPAD))
            .write_buf(contents);
        crate::term::ApplicationCursor::new(self.mode(MODE_APPLICATION_CURSOR))
            .write_buf(contents);
        crate::term::BracketedPaste::new(self.mode(MODE_BRACKETED_PASTE))
            .write_buf(contents);
        crate::term::MouseProtocolMode::new(
            self.mouse_protocol_mode,
            MouseProtocolMode::None,
        )
        .write_buf(contents);
        crate::term::MouseProtocolEncoding::new(
            self.mouse_protocol_encoding,
            MouseProtocolEncoding::Default,
        )
        .write_buf(contents);
        crate::term::CursorStyle::new(self.cursor_style, CursorStyle::Default)
            .write_buf(contents);
    }

    /// Returns terminal escape sequences sufficient to change the previous
    /// terminal's input modes to the input modes enabled in the current
    /// terminal.
    #[must_use]
    pub fn input_mode_diff(&self, prev: &Self) -> String {
        let mut contents = String::new();
        self.write_input_mode_diff(&mut contents, prev);
        contents
    }

    fn write_input_mode_diff(&self, contents: &mut String, prev: &Self) {
        use core::fmt::Write as _;
        if self.keyboard_flags() != prev.keyboard_flags() {
            let _ = write!(contents, "\x1b[={}u", self.keyboard_flags());
        }
        if self.modify_other_keys() != prev.modify_other_keys() {
            let _ = write!(contents, "\x1b[>4;{}m", self.modify_other_keys());
        }
        if self.mode(MODE_APPLICATION_KEYPAD)
            != prev.mode(MODE_APPLICATION_KEYPAD)
        {
            crate::term::ApplicationKeypad::new(
                self.mode(MODE_APPLICATION_KEYPAD),
            )
            .write_buf(contents);
        }
        if self.mode(MODE_APPLICATION_CURSOR)
            != prev.mode(MODE_APPLICATION_CURSOR)
        {
            crate::term::ApplicationCursor::new(
                self.mode(MODE_APPLICATION_CURSOR),
            )
            .write_buf(contents);
        }
        if self.mode(MODE_BRACKETED_PASTE) != prev.mode(MODE_BRACKETED_PASTE) {
            crate::term::BracketedPaste::new(self.mode(MODE_BRACKETED_PASTE))
                .write_buf(contents);
        }
        crate::term::MouseProtocolMode::new(
            self.mouse_protocol_mode,
            prev.mouse_protocol_mode,
        )
        .write_buf(contents);
        crate::term::MouseProtocolEncoding::new(
            self.mouse_protocol_encoding,
            prev.mouse_protocol_encoding,
        )
        .write_buf(contents);
        crate::term::CursorStyle::new(self.cursor_style, prev.cursor_style)
            .write_buf(contents);
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// terminal's drawing attributes.
    ///
    /// Supported drawing attributes are:
    /// * fgcolor
    /// * bgcolor
    /// * bold
    /// * dim
    /// * italic
    /// * underline (single, double, curly, dotted, or dashed)
    /// * concealed
    /// * strikethrough
    /// * inverse
    ///
    /// This is not typically necessary, since
    /// [`contents_formatted`](Self::contents_formatted) will leave
    /// the current active drawing attributes in the correct state, but this
    /// can be useful in the case of drawing additional things on top of a
    /// terminal output, since you will need to restore the terminal state
    /// without the terminal contents necessarily being the same.
    #[must_use]
    pub fn attributes_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_attributes_formatted(&mut contents);
        contents
    }

    fn write_attributes_formatted(&self, contents: &mut String) {
        crate::term::ClearAttrs.write_buf(contents);
        self.attrs
            .write_escape_code_diff(contents, &crate::attrs::Attrs::default());
    }

    /// Moves the cursor to column zero and down by `rows` after drawing an
    /// image, scrolling at the bottom of the active scroll region and
    /// preserving scrolled rows in history when history is enabled.
    pub fn advance_image(&mut self, rows: u16) {
        self.grid_mut().col_set(0);
        self.grid_mut().row_inc_scroll(rows, |_| {});
    }

    /// Returns the current cursor position of the terminal.
    ///
    /// The return value will be (row, col).
    #[must_use]
    pub fn cursor_position(&self) -> (u16, u16) {
        let pos = self.grid().pos();
        (pos.row, pos.col)
    }

    /// Returns terminal escape sequences sufficient to set the current
    /// cursor state of the terminal.
    ///
    /// This is not typically necessary, since
    /// [`contents_formatted`](Self::contents_formatted) will leave
    /// the cursor in the correct state, but this can be useful in the case of
    /// drawing additional things on top of a terminal output, since you will
    /// need to restore the terminal state without the terminal contents
    /// necessarily being the same.
    ///
    /// Note that the string returned by this function may alter the active
    /// drawing attributes, because it may require redrawing existing cells in
    /// order to position the cursor correctly (for instance, in the case
    /// where the cursor is past the end of a row). Therefore, you should
    /// ensure to reset the active drawing attributes if necessary after
    /// processing this data, for instance by using
    /// [`attributes_formatted`](Self::attributes_formatted).
    #[must_use]
    pub fn cursor_state_formatted(&self) -> String {
        let mut contents = String::new();
        self.write_cursor_state_formatted(&mut contents);
        contents
    }

    fn write_cursor_state_formatted(&self, contents: &mut String) {
        crate::term::HideCursor::new(self.hide_cursor()).write_buf(contents);
        self.grid()
            .write_cursor_position_formatted(contents, None, None);

        // we don't just call write_attributes_formatted here, because that
        // would still be confusing - consider the case where the user sets
        // their own unrelated drawing attributes (on a different parser
        // instance) and then calls cursor_state_formatted. just documenting
        // it and letting the user handle it on their own is more
        // straightforward.
    }

    /// Returns the [`Cell`](crate::Cell) object at the given location in the
    /// terminal, if it exists.
    #[must_use]
    pub fn cell(&self, row: u16, col: u16) -> Option<&crate::Cell> {
        self.grid().visible_cell(crate::grid::Pos { row, col })
    }

    /// Sets the application-owned OSC 8 identifier for subsequently printed cells.
    /// Zero disables hyperlink tagging. Identifiers are opaque to this crate.
    pub fn set_active_hyperlink(&mut self, id: u32) {
        self.hyperlink = id;
    }

    /// Returns the OSC 8 identifier at a visible cell, or zero if it is unlinked.
    #[must_use]
    pub fn hyperlink(&self, row: u16, col: u16) -> u32 {
        self.grid()
            .visible_row(row)
            .map_or(0, |line| line.hyperlink(col))
    }

    /// Restores an OSC 8 identifier over an existing visible cell range.
    pub fn set_hyperlink_range(
        &mut self,
        row: u16,
        range: core::ops::Range<u16>,
        id: u32,
    ) {
        if range.start >= range.end {
            return;
        }
        if let Some(line) = self.grid_mut().visible_row_mut(row) {
            line.set_hyperlink(range, id);
        }
    }

    /// Returns whether the text in row `row` should wrap to the next line.
    #[must_use]
    pub fn row_wrapped(&self, row: u16) -> bool {
        self.grid()
            .visible_row(row)
            .is_some_and(crate::row::Row::wrapped)
    }

    /// Returns whether the alternate screen is currently in use.
    #[must_use]
    pub fn alternate_screen(&self) -> bool {
        self.mode(MODE_ALTERNATE_SCREEN)
    }

    /// Returns whether the terminal should be in application keypad mode.
    #[must_use]
    pub fn application_keypad(&self) -> bool {
        self.mode(MODE_APPLICATION_KEYPAD)
    }

    /// Returns whether the terminal should be in application cursor mode.
    #[must_use]
    pub fn application_cursor(&self) -> bool {
        self.mode(MODE_APPLICATION_CURSOR)
    }

    /// Returns whether the terminal should be in hide cursor mode.
    #[must_use]
    pub fn hide_cursor(&self) -> bool {
        self.mode(MODE_HIDE_CURSOR)
    }

    /// Returns whether the terminal should be in bracketed paste mode.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.mode(MODE_BRACKETED_PASTE)
    }

    /// Returns whether DEC mode 2027 grapheme clustering is enabled.
    #[must_use]
    pub fn grapheme_cluster_mode(&self) -> bool {
        self.mode(MODE_GRAPHEME_CLUSTER)
    }

    /// Returns the currently active [`MouseProtocolMode`].
    #[must_use]
    pub fn mouse_protocol_mode(&self) -> MouseProtocolMode {
        self.mouse_protocol_mode
    }

    /// Returns the currently active [`MouseProtocolEncoding`].
    #[must_use]
    pub fn mouse_protocol_encoding(&self) -> MouseProtocolEncoding {
        self.mouse_protocol_encoding
    }

    /// Returns the currently active [`CursorStyle`].
    #[must_use]
    pub fn cursor_style(&self) -> CursorStyle {
        self.cursor_style
    }

    /// Returns the currently active foreground color.
    #[must_use]
    pub fn fgcolor(&self) -> crate::Color {
        self.attrs.fgcolor
    }

    /// Returns the currently active background color.
    #[must_use]
    pub fn bgcolor(&self) -> crate::Color {
        self.attrs.bgcolor
    }

    /// Returns whether newly drawn text should be rendered with the bold text
    /// attribute.
    #[must_use]
    pub fn bold(&self) -> bool {
        self.attrs.bold()
    }

    /// Returns whether newly drawn text should be rendered with the dim text
    /// attribute.
    #[must_use]
    pub fn dim(&self) -> bool {
        self.attrs.dim()
    }

    /// Returns whether newly drawn text should be rendered with the italic
    /// text attribute.
    #[must_use]
    pub fn italic(&self) -> bool {
        self.attrs.italic()
    }

    /// Returns whether newly drawn text should be rendered with the
    /// underlined text attribute.
    #[must_use]
    pub fn underline(&self) -> bool {
        self.attrs.underline()
    }

    /// Returns the underline style for newly drawn text as an SGR `4:n`
    /// subparameter: 0 is none, 1 is single, 2 is double, 3 is curly, 4 is
    /// dotted, and 5 is dashed.
    #[must_use]
    pub fn underline_style(&self) -> u8 {
        self.attrs.underline_style()
    }

    /// Returns whether newly drawn text should be concealed.
    #[must_use]
    pub fn concealed(&self) -> bool {
        self.attrs.concealed()
    }

    /// Returns whether newly drawn text should be rendered with a
    /// strikethrough.
    #[must_use]
    pub fn strikethrough(&self) -> bool {
        self.attrs.strikethrough()
    }

    /// Returns whether newly drawn text should be rendered with the inverse
    /// text attribute.
    #[must_use]
    pub fn inverse(&self) -> bool {
        self.attrs.inverse()
    }

    pub(crate) fn grid(&self) -> &crate::grid::Grid {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            &self.alternate_grid
        } else {
            &self.grid
        }
    }

    /// Render-only copy for synchronized output. Excludes scrollback and
    /// the inactive grid to keep cost proportional to visible screen size.
    #[must_use]
    pub fn viewport(&self) -> Self {
        let mut copy = Self::new(self.grid().size(), 0);
        copy.modes = self.modes;
        *copy.grid_mut() = self.grid().viewport();
        copy.scroll_regions = self.scroll_regions;
        copy.attrs = self.attrs;
        copy.report_focus = self.report_focus;
        copy.report_color_scheme = self.report_color_scheme;
        copy.alternate_scroll = self.alternate_scroll;
        copy.mouse_protocol_mode = self.mouse_protocol_mode;
        copy.mouse_protocol_encoding = self.mouse_protocol_encoding;
        copy.cursor_style = self.cursor_style;
        copy.no_wrap = self.no_wrap;
        copy
    }

    /// Whether the wheel should produce arrow keys on the alternate screen.
    #[must_use]
    pub fn alternate_scroll(&self) -> bool {
        self.alternate_scroll
    }

    /// Whether DEC focus event reporting is enabled.
    #[must_use]
    pub fn report_focus(&self) -> bool {
        self.report_focus
    }

    /// Whether DEC color scheme change notifications are enabled.
    #[must_use]
    pub fn report_color_scheme(&self) -> bool {
        self.report_color_scheme
    }

    /// Active Kitty keyboard flags, limited to implemented capabilities.
    #[must_use]
    pub fn keyboard_flags(&self) -> u16 {
        self.grid().keyboard.flags
    }

    /// Active xterm modifyOtherKeys level.
    #[must_use]
    pub fn modify_other_keys(&self) -> u16 {
        self.grid().keyboard.modify
    }

    /// Whether output wraps at the right margin.
    #[must_use]
    pub fn autowrap(&self) -> bool {
        !self.no_wrap
    }

    /// Vertical origin for cursor reports in DEC origin mode.
    #[must_use]
    pub fn origin(&self) -> Option<u16> {
        self.grid().origin()
    }

    /// One-based vertical margins for DECRQSS on the active screen.
    #[must_use]
    pub fn vertical_margins(&self) -> (u16, u16) {
        let (top, bottom) =
            self.scroll_regions[usize::from(self.alternate_screen())];
        (top + 1, bottom + 1)
    }

    pub(crate) fn grid_mut(&mut self) -> &mut crate::grid::Grid {
        if self.mode(MODE_ALTERNATE_SCREEN) {
            &mut self.alternate_grid
        } else {
            &mut self.grid
        }
    }

    fn enter_alternate_grid(&mut self) {
        self.grid_mut().set_scrollback(0);
        self.set_active_hyperlink(0);
        self.last_char = None;
        self.set_mode(MODE_ALTERNATE_SCREEN);
        self.alternate_grid.allocate_rows();
    }

    fn exit_alternate_grid(&mut self) {
        self.set_active_hyperlink(0);
        self.last_char = None;
        self.clear_mode(MODE_ALTERNATE_SCREEN);
    }

    fn save_cursor(&mut self) {
        self.grid_mut().save_cursor();
        self.saved_attrs = self.attrs;
        self.saved_charset = (self.graphics, self.shift);
    }

    fn restore_cursor(&mut self) {
        self.grid_mut().restore_cursor();
        self.attrs = self.saved_attrs;
        (self.graphics, self.shift) = self.saved_charset;
    }

    fn set_mode(&mut self, mode: u8) {
        self.modes |= mode;
    }

    fn clear_mode(&mut self, mode: u8) {
        self.modes &= !mode;
    }

    fn mode(&self, mode: u8) -> bool {
        self.modes & mode != 0
    }

    fn set_mouse_mode(&mut self, mode: MouseProtocolMode) {
        self.mouse_protocol_mode = mode;
    }

    fn clear_mouse_mode(&mut self, mode: MouseProtocolMode) {
        if self.mouse_protocol_mode == mode {
            self.mouse_protocol_mode = MouseProtocolMode::default();
        }
    }

    fn set_mouse_encoding(&mut self, encoding: MouseProtocolEncoding) {
        self.mouse_protocol_encoding = encoding;
    }

    fn clear_mouse_encoding(&mut self, encoding: MouseProtocolEncoding) {
        if self.mouse_protocol_encoding == encoding {
            self.mouse_protocol_encoding = MouseProtocolEncoding::default();
        }
    }

    fn set_cursor_style(&mut self, style: CursorStyle) {
        self.cursor_style = style;
    }

    // In mode 2027, a new scalar may extend the preceding cell even when that
    // scalar is printable and wide on its own (for example after an emoji ZWJ).
    fn extends_preceding_grapheme(&self, c: char) -> bool {
        let pos = self.grid().pos();
        if pos.col == 0 {
            return false;
        }
        let mut base_pos = crate::grid::Pos {
            row: pos.row,
            col: pos.col - 1,
        };
        if self
            .grid()
            .drawing_cell(base_pos)
            .is_some_and(|cell| cell.is_wide_continuation())
        {
            let Some(col) = base_pos.col.checked_sub(1) else {
                return false;
            };
            base_pos.col = col;
        }
        self.grid()
            .drawing_cell(base_pos)
            .is_some_and(|cell| cell.has_contents() && cell.extends_grapheme(c))
    }

    // determine the width of the character we're about to draw, and whether
    // it makes sense to even attempt to draw a character of that width.
    fn calculate_width(&self, c: char) -> Option<u16> {
        let pos = self.grid().pos();
        let size = self.grid().size();

        let width = c.width();
        if width.is_none() && (u32::from(c)) < 256 {
            // don't even try to draw control characters
            return None;
        }
        let width = u16::try_from(width.unwrap_or(1))
            // char::width() can only return 0, 1, 2, or 3
            .unwrap();
        // TODO: this is invalid for U+17D8 which has a width of 3 for some
        // reason, but adding triple width characters is going to be a
        // massive pain just for this one character
        let width = width.min(2);

        // if the character is wider than the screen, we can't draw it, so
        // just ignore it
        if width > size.cols() {
            return None;
        }

        // a continuation character without a base character before it is
        // meaningless
        if width == 0 && pos.col == 0 {
            return None;
        }

        Some(width)
    }

    // if this is the initial codepoint in a new cell, we need to determine
    // whether wrapping that character to the next row should set the row's
    // wrapping flag
    fn new_character_should_wrap(&self, width: u16) -> bool {
        let pos = self.grid().pos();
        let size = self.grid().size();

        // A wide glyph can leave one unused padding column before a
        // soft wrap. Retain that boundary for reflow and selection.
        if width == 2 && pos.col == size.cols() - 1 {
            return true;
        }
        let mut wrap = false;
        if pos.col + width > size.cols() {
            let last_cell = self
                .grid()
                .drawing_cell(crate::grid::Pos {
                    row: pos.row,
                    col: size.cols() - 1,
                })
                // pos.row is valid, since it comes directly from
                // self.grid().pos() which we assume to always have a
                // valid row value. size.cols - 1 is also always a valid
                // column.
                .unwrap();
            if last_cell.has_contents() || last_cell.is_wide_continuation() {
                wrap = true;
            }
        }

        wrap
    }

    // once we have drawn a character, clean up the wide character state of
    // nearby cells that may have been disrupted.
    fn text_cleanup(
        &mut self,
        base_pos: crate::grid::Pos,
        cell_was_wide: bool,
        cell_is_wide: bool,
    ) {
        let size = self.grid().size();
        let attrs = self.attrs;

        if base_pos.col > 0 {
            let prev_cell = self
                .grid_mut()
                .drawing_cell_mut(crate::grid::Pos {
                    row: base_pos.row,
                    col: base_pos.col - 1,
                })
                // pos.row is assumed valid, and pos.col was just
                // checked to be greater than 0.
                .unwrap();
            if prev_cell.is_wide() {
                prev_cell.clear(*prev_cell.attrs());
                self.grid_mut()
                    .drawing_row_mut(base_pos.row)
                    .unwrap()
                    .set_hyperlink(base_pos.col - 1..base_pos.col, 0);
            }
        }

        if cell_was_wide && !cell_is_wide {
            let next_cell = self
                .grid_mut()
                .drawing_cell_mut(crate::grid::Pos {
                    row: base_pos.row,
                    col: base_pos.col + 1,
                })
                // base_pos.row is assumed valid, and this cell previously
                // was wide, so there must have been a continuation cell
                // after it.
                .unwrap();
            next_cell.set(' ', attrs);
            self.grid_mut()
                .drawing_row_mut(base_pos.row)
                .unwrap()
                .set_hyperlink(base_pos.col + 1..base_pos.col + 2, 0);
        }

        if !cell_was_wide && cell_is_wide {
            let next_cell = self
                .grid_mut()
                .drawing_cell_mut(crate::grid::Pos {
                    row: base_pos.row,
                    col: base_pos.col + 1,
                })
                // base_pos.row is assumed valid, and the cell at base_pos
                // has become wide, so it must have a cell after it (if it
                // didn't, we would have wrapped earlier when widening the
                // cell).
                .unwrap();
            let next_cell_was_wide = next_cell.is_wide();
            next_cell.clear(crate::attrs::Attrs::default());
            next_cell.set_wide_continuation(true);
            if next_cell_was_wide {
                let next_next_cell = self
                    .grid_mut()
                    .drawing_cell_mut(crate::grid::Pos {
                        row: base_pos.row,
                        col: base_pos.col + 2,
                    })
                    // the cell at base_pos.col + 1 was previously wide, so
                    // it must have had a continuation cell after it.
                    .unwrap();
                next_next_cell.clear(attrs);
                self.grid_mut()
                    .drawing_row_mut(base_pos.row)
                    .unwrap()
                    .set_hyperlink(base_pos.col + 2..base_pos.col + 3, 0);
                if base_pos.col + 2 == size.cols() - 1 {
                    self.grid_mut()
                        .drawing_row_mut(base_pos.row)
                        .unwrap()
                        .wrap(false);
                }
            }
        }
    }
}

pub struct WrappedScreen<CB: crate::Callbacks> {
    pub screen: Screen,
    pub callbacks: CB,
}

impl<CB: crate::Callbacks> WrappedScreen<CB> {
    /// Gets the `on_row` callback for methods like
    /// [`crate::grid::Grid::scroll_up`].
    fn on_row<'cb>(
        screen: &Screen,
        callbacks: &'cb mut CB,
    ) -> impl FnMut(&crate::row::Row) + 'cb {
        let is_alternate = screen.mode(MODE_ALTERNATE_SCREEN);
        move |row| {
            callbacks.on_scroll(crate::capture::RowContents(row), is_alternate);
        }
    }

    /// Resizes the screen, calling [`on_scroll`] for each row that is pushed
    /// off the top of the screen's scrollback.
    ///
    /// [`on_scroll`]: crate::Callbacks::on_scroll
    pub fn set_size_with_cb(
        &mut self,
        rows: core::num::NonZeroU16,
        cols: core::num::NonZeroU16,
    ) {
        let resized = self.screen.size() != (rows, cols);
        let callbacks = &mut self.callbacks;
        self.screen
            .grid
            .set_size(crate::grid::Size { rows, cols }, |row| {
                callbacks.on_scroll(crate::capture::RowContents(row), false);
            });
        self.screen.alternate_grid.set_size(
            crate::grid::Size { rows, cols },
            |row| {
                callbacks.on_scroll(crate::capture::RowContents(row), true);
            },
        );
        if resized {
            self.screen.scroll_regions = [(0, rows.get() - 1); 2];
        }
    }

    pub fn text(&mut self, c: char) {
        let screen = &mut self.screen;
        let pos = screen.grid().pos();
        let attrs = screen.attrs;

        let grapheme_cluster = screen.mode(MODE_GRAPHEME_CLUSTER);
        let extends_grapheme =
            grapheme_cluster && screen.extends_preceding_grapheme(c);
        let Some(width) = (if extends_grapheme {
            Some(0)
        } else {
            screen.calculate_width(c)
        }) else {
            return;
        };

        // base_pos will always be set to a valid cell, so
        // .drawing_cell(base_pos).unwrap() will always be valid
        let mut base_pos;
        let cell_was_wide;

        if width > 0 {
            if screen.no_wrap && pos.col > screen.grid().size().cols() - width {
                let last = screen.grid().size().cols() - width;
                screen.grid_mut().col_set(last);
            }
            let wrap = screen.new_character_should_wrap(width);
            let on_row = Self::on_row(screen, &mut self.callbacks);
            screen.grid_mut().col_wrap(width, wrap, on_row);
            // col_wrap always sets self.grid().pos() to a valid cell
            base_pos = screen.grid().pos();
            cell_was_wide =
                screen.grid().drawing_cell(base_pos).unwrap().is_wide();

            screen
                .grid_mut()
                .drawing_cell_mut(base_pos)
                .unwrap()
                .set(c, attrs);
            screen.last_char = Some(c);
            if screen.no_wrap {
                screen.grid_mut().col_inc_clamp(width);
            } else {
                screen.grid_mut().col_inc(width);
            }
        } else {
            // pos.row is valid, since it comes directly from
            // self.grid().pos() which we assume to always have a
            // valid row value. pos.col - 1 is valid because we just
            // returned early if pos.col == 0.
            base_pos = crate::grid::Pos {
                row: pos.row,
                col: pos.col - 1,
            };
            if screen
                .grid_mut()
                .drawing_cell_mut(base_pos)
                .unwrap()
                .is_wide_continuation()
            {
                // pos.row is valid, since it comes directly from
                // self.grid().pos() which we assume to always have a
                // valid row value. we know pos.col - 2 is valid
                // because the cell at pos.col - 1 is a wide
                // continuation character, which means there must be
                // the first half of the wide character before it.
                base_pos = crate::grid::Pos {
                    row: pos.row,
                    col: pos.col - 2,
                };
            }
            cell_was_wide =
                screen.grid().drawing_cell(base_pos).unwrap().is_wide();

            let cell = screen.grid_mut().drawing_cell_mut(base_pos).unwrap();
            if grapheme_cluster {
                cell.append_grapheme(c);
            } else {
                cell.append(c);
            }
            screen.last_char = None;
            if screen.grid().size().cols() < 2 {
                screen
                    .grid_mut()
                    .drawing_cell_mut(base_pos)
                    .unwrap()
                    .set_wide(false);
            }
            let cell_is_wide =
                screen.grid().drawing_cell(base_pos).unwrap().is_wide();
            if !cell_was_wide && cell_is_wide {
                if base_pos.col + 1 >= screen.grid().size().cols() {
                    // Extract and clear the rightmost cell before wrapping so a
                    // bottom-row scroll (including on a 1-row grid) never reads
                    // the wrong row or leaves an orphaned wide cell behind.
                    let hyperlink = screen
                        .grid()
                        .drawing_row(base_pos.row)
                        .unwrap()
                        .hyperlink(base_pos.col);
                    let (contents, cell_attrs) = {
                        let cell = screen.grid().drawing_cell(base_pos).unwrap();
                        (cell.contents().to_string(), *cell.attrs())
                    };
                    screen
                        .grid_mut()
                        .drawing_cell_mut(base_pos)
                        .unwrap()
                        .clear(cell_attrs);
                    screen
                        .grid_mut()
                        .drawing_row_mut(base_pos.row)
                        .unwrap()
                        .set_hyperlink(base_pos.col..base_pos.col + 1, 0);
                    let on_row = Self::on_row(screen, &mut self.callbacks);
                    screen.grid_mut().col_wrap(1, grapheme_cluster, on_row);
                    let new_pos = screen.grid().pos();
                    screen
                        .grid_mut()
                        .drawing_cell_mut(new_pos)
                        .unwrap()
                        .set_contents(&contents, cell_attrs);
                    screen
                        .grid_mut()
                        .drawing_row_mut(new_pos.row)
                        .unwrap()
                        .set_hyperlink(new_pos.col..new_pos.col + 1, hyperlink);
                    screen.grid_mut().col_inc(2);
                    base_pos = new_pos;
                } else {
                    screen.grid_mut().col_inc(1);
                }
            }
        }

        let cell_is_wide =
            screen.grid().drawing_cell(base_pos).unwrap().is_wide();

        screen.text_cleanup(base_pos, cell_was_wide, cell_is_wide);
        if width == 0 && cell_was_wide && !cell_is_wide {
            // Shrinking a wide grapheme (for example via U+FE0E) releases its
            // trailing continuation column and pulls the cursor back by one.
            screen
                .grid_mut()
                .drawing_cell_mut(crate::grid::Pos {
                    row: base_pos.row,
                    col: base_pos.col + 1,
                })
                .unwrap()
                .clear(attrs);
            screen.grid_mut().col_set(base_pos.col + 1);
        }
        let hyperlink = if width == 0 {
            screen
                .grid()
                .drawing_row(base_pos.row)
                .unwrap()
                .hyperlink(base_pos.col)
        } else {
            screen.hyperlink
        };
        let cell_width = if cell_is_wide { 2 } else { 1 };
        screen
            .grid_mut()
            .drawing_row_mut(base_pos.row)
            .unwrap()
            .set_hyperlink(base_pos.col..base_pos.col + cell_width, hyperlink);
    }

    // control codes

    pub fn bs(&mut self) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_dec(1);
    }

    pub fn tab(&mut self) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_tab();
    }

    pub fn lf(&mut self) {
        self.screen.last_char = None;
        let on_row = Self::on_row(&self.screen, &mut self.callbacks);
        self.screen.grid_mut().row_inc_scroll(1, on_row);
    }

    pub fn vt(&mut self) {
        self.lf();
    }

    pub fn ff(&mut self) {
        self.lf();
    }

    pub fn cr(&mut self) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_set(0);
    }

    // escape codes

    // ESC 7
    pub fn decsc(&mut self) {
        self.screen.last_char = None;
        self.screen.save_cursor();
    }

    // ESC 8
    pub fn decrc(&mut self) {
        self.screen.last_char = None;
        self.screen.restore_cursor();
    }

    // ESC =
    pub fn deckpam(&mut self) {
        self.screen.set_mode(MODE_APPLICATION_KEYPAD);
    }

    // ESC >
    pub fn deckpnm(&mut self) {
        self.screen.clear_mode(MODE_APPLICATION_KEYPAD);
    }

    // ESC M
    pub fn ri(&mut self) {
        self.screen.last_char = None;
        self.screen.grid_mut().row_dec_scroll(1);
    }

    // ESC c
    pub fn ris(&mut self) {
        self.callbacks.clear_display(false);
        self.callbacks.clear_display(true);
        self.screen = Screen::new(
            self.screen.grid.size(),
            self.screen.grid.scrollback_capacity(),
        );
    }

    // csi codes

    // CSI SP
    pub(crate) fn decscusr(
        &mut self,
        cursor_style: u16,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        match cursor_style {
            0 => self.screen.set_cursor_style(CursorStyle::Default),
            1 => self.screen.set_cursor_style(CursorStyle::BlinkBlock),
            2 => self.screen.set_cursor_style(CursorStyle::SteadyBlock),
            3 => self.screen.set_cursor_style(CursorStyle::BlinkUnderline),
            4 => self.screen.set_cursor_style(CursorStyle::SteadyUnderline),
            5 => self.screen.set_cursor_style(CursorStyle::BlinkVerticalBar),
            6 => self.screen.set_cursor_style(CursorStyle::SteadyVerticalBar),
            _ => unhandled(self),
        }
    }

    // CSI @
    pub fn ich(&mut self, count: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().insert_cells(count);
    }

    // CSI A
    pub fn cuu(&mut self, offset: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().row_dec_clamp(offset);
    }

    // CSI B
    pub fn cud(&mut self, offset: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().row_inc_clamp(offset);
    }

    // CSI C
    pub fn cuf(&mut self, offset: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_inc_clamp(offset);
    }

    // CSI D
    pub fn cub(&mut self, offset: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_dec(offset);
    }

    // CSI E
    pub fn cnl(&mut self, offset: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_set(0);
        self.screen.grid_mut().row_inc_clamp(offset);
    }

    // CSI F
    pub fn cpl(&mut self, offset: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_set(0);
        self.screen.grid_mut().row_dec_clamp(offset);
    }

    // CSI G
    pub fn cha(&mut self, col: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_set(col - 1);
    }

    // CSI `  (HPA - Horizontal Position Absolute, equivalent to CHA)
    pub(crate) fn hpa(&mut self, col: u16) {
        self.cha(col);
    }

    // CSI a (HPR - Horizontal Position Relative, equivalent to CUF)
    pub(crate) fn hpr(&mut self, offset: u16) {
        self.cuf(offset);
    }

    // CSI e (VPR - Vertical Position Relative, equivalent to CUD)
    pub(crate) fn vpr(&mut self, offset: u16) {
        self.cud(offset);
    }

    // CSI j (HPB - Character Position Backward, equivalent to CUB)
    pub(crate) fn hpb(&mut self, offset: u16) {
        self.cub(offset);
    }

    // CSI k (VPB - Line Position Backward, equivalent to CUU)
    pub(crate) fn vpb(&mut self, offset: u16) {
        self.cuu(offset);
    }

    // CSI I (CHT - Cursor Forward Tabulation)
    pub(crate) fn cht(&mut self, count: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_tab_forward(count);
    }

    // CSI Z (CBT - Cursor Backward Tabulation)
    pub(crate) fn cbt(&mut self, count: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().col_tab_backward(count);
    }

    // CSI b (REP - Repeat last printed character)
    pub(crate) fn rep(&mut self, count: u16) {
        if let Some(c) = self.screen.last_char {
            for _ in 0..count {
                self.text(c);
            }
        }
    }

    // CSI H
    pub fn cup(&mut self, (row, col): (u16, u16)) {
        self.screen.last_char = None;
        self.screen.grid_mut().set_pos(crate::grid::Pos {
            row: row - 1,
            col: col - 1,
        });
    }

    // CSI J
    pub fn ed(&mut self, mode: u16, mut unhandled: impl FnMut(&mut Self)) {
        self.screen.last_char = None;
        if mode == 2 || (mode == 0 && self.screen.cursor_position() == (0, 0)) {
            self.callbacks.clear_display(self.screen.alternate_screen());
        }
        let attrs = self.screen.attrs;
        match mode {
            0 => self.screen.grid_mut().erase_all_forward(attrs),
            1 => self.screen.grid_mut().erase_all_backward(attrs),
            2 => self.screen.grid_mut().erase_all(attrs),
            3 => {
                let on_row = Self::on_row(&self.screen, &mut self.callbacks);
                self.screen.grid_mut().erase_all_scrollback(on_row);
            }
            _ => unhandled(self),
        }
    }

    // CSI ? J
    pub fn decsed(&mut self, mode: u16, unhandled: impl FnMut(&mut Self)) {
        self.ed(mode, unhandled);
    }

    // CSI K
    pub fn el(&mut self, mode: u16, mut unhandled: impl FnMut(&mut Self)) {
        self.screen.last_char = None;
        let attrs = self.screen.attrs;
        match mode {
            0 => self.screen.grid_mut().erase_row_forward(attrs),
            1 => self.screen.grid_mut().erase_row_backward(attrs),
            2 => self.screen.grid_mut().erase_row(attrs),
            _ => unhandled(self),
        }
    }

    // CSI ? K
    pub fn decsel(&mut self, mode: u16, unhandled: impl FnMut(&mut Self)) {
        self.el(mode, unhandled);
    }

    // CSI L
    pub fn il(&mut self, count: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().insert_lines(count);
    }

    // CSI M
    pub fn dl(&mut self, count: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().delete_lines(count);
    }

    // CSI P
    pub fn dch(&mut self, count: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().delete_cells(count);
    }

    // CSI S
    pub fn su(&mut self, count: u16) {
        self.screen.last_char = None;
        let on_row = Self::on_row(&self.screen, &mut self.callbacks);
        self.screen.grid_mut().scroll_up(count, on_row);
    }

    // CSI T
    pub fn sd(&mut self, count: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().scroll_down(count);
    }

    // CSI X
    pub fn ech(&mut self, count: u16) {
        self.screen.last_char = None;
        let attrs = self.screen.attrs;
        self.screen.grid_mut().erase_cells(count, attrs);
    }

    // CSI d
    pub fn vpa(&mut self, row: u16) {
        self.screen.last_char = None;
        self.screen.grid_mut().row_set(row - 1);
    }

    // CSI ? h
    pub fn decset(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            let screen = &mut self.screen;
            match param {
                [1] => screen.set_mode(MODE_APPLICATION_CURSOR),
                [6] => screen.grid_mut().set_origin_mode(true),
                [7] => screen.no_wrap = false,
                [9] => screen.set_mouse_mode(MouseProtocolMode::Press),
                [25] => screen.clear_mode(MODE_HIDE_CURSOR),
                [47] => screen.enter_alternate_grid(),
                [1000] => {
                    screen.set_mouse_mode(MouseProtocolMode::PressRelease);
                }
                [1002] => {
                    screen.set_mouse_mode(MouseProtocolMode::ButtonMotion);
                }
                [1003] => screen.set_mouse_mode(MouseProtocolMode::AnyMotion),
                [1004] => screen.report_focus = true,
                [1007] => screen.alternate_scroll = true,
                [1005] => {
                    screen.set_mouse_encoding(MouseProtocolEncoding::Utf8);
                }
                [1006] => {
                    screen.set_mouse_encoding(MouseProtocolEncoding::Sgr);
                }
                [1047] => screen.enter_alternate_grid(),
                [1048] => self.decsc(),
                [1049] => {
                    self.decsc();
                    self.callbacks.clear_display(true);
                    self.screen.alternate_grid.clear();
                    self.screen.scroll_regions[1] =
                        (0, self.screen.alternate_grid.size().rows() - 1);
                    self.screen.enter_alternate_grid();
                }
                [2004] => screen.set_mode(MODE_BRACKETED_PASTE),
                [2031] => screen.report_color_scheme = true,
                [2027] => screen.set_mode(MODE_GRAPHEME_CLUSTER),
                _ => unhandled(self),
            }
        }
    }

    // CSI ? l
    pub fn decrst(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        for param in params {
            let screen = &mut self.screen;
            match param {
                [1] => screen.clear_mode(MODE_APPLICATION_CURSOR),
                [6] => screen.grid_mut().set_origin_mode(false),
                [7] => {
                    screen.no_wrap = true;
                    let col = screen.grid().pos().col;
                    screen.grid_mut().col_set(col);
                }
                [9] => screen.clear_mouse_mode(MouseProtocolMode::Press),
                [25] => screen.set_mode(MODE_HIDE_CURSOR),
                [47] => {
                    screen.exit_alternate_grid();
                }
                [1000] => {
                    screen.clear_mouse_mode(MouseProtocolMode::PressRelease);
                }
                [1002] => {
                    screen.clear_mouse_mode(MouseProtocolMode::ButtonMotion);
                }
                [1003] => {
                    screen.clear_mouse_mode(MouseProtocolMode::AnyMotion);
                }
                [1004] => screen.report_focus = false,
                [1007] => screen.alternate_scroll = false,
                [1005] => {
                    screen.clear_mouse_encoding(MouseProtocolEncoding::Utf8);
                }
                [1006] => {
                    screen.clear_mouse_encoding(MouseProtocolEncoding::Sgr);
                }
                [1047] => {
                    if self.screen.alternate_screen() {
                        self.callbacks.clear_display(true);
                        self.screen.alternate_grid.clear();
                        self.screen.scroll_regions[1] =
                            (0, self.screen.alternate_grid.size().rows() - 1);
                        self.screen.exit_alternate_grid();
                    }
                }
                [1048] => self.decrc(),
                [1049] => {
                    screen.exit_alternate_grid();
                    self.decrc();
                }
                [2004] => screen.clear_mode(MODE_BRACKETED_PASTE),
                [2031] => screen.report_color_scheme = false,
                [2027] => screen.clear_mode(MODE_GRAPHEME_CLUSTER),
                _ => unhandled(self),
            }
        }
    }

    // CSI m
    pub fn sgr(
        &mut self,
        params: &vte::Params,
        mut unhandled: impl FnMut(&mut Self),
    ) {
        // XXX really i want to just be able to pass in a default Params
        // instance with a 0 in it, but vte doesn't allow creating new Params
        // instances
        if params.is_empty() {
            self.screen.attrs = crate::attrs::Attrs::default();
            return;
        }

        let mut iter = params.iter();

        macro_rules! next_param {
            () => {
                match iter.next() {
                    Some(n) => n,
                    _ => return,
                }
            };
        }

        macro_rules! to_u8 {
            ($n:expr) => {
                if let Some(n) = u16_to_u8($n) {
                    n
                } else {
                    return;
                }
            };
        }

        macro_rules! next_param_u8 {
            () => {
                if let &[n] = next_param!() {
                    to_u8!(n)
                } else {
                    return;
                }
            };
        }

        loop {
            let screen = &mut self.screen;
            match next_param!() {
                [0] => screen.attrs = crate::attrs::Attrs::default(),
                [1] => screen.attrs.set_bold(),
                [2] => screen.attrs.set_dim(),
                [3] => screen.attrs.set_italic(true),
                [4] => screen.attrs.set_underline(true),
                [4, style @ 0..=5] => {
                    screen.attrs.set_underline_style(to_u8!(*style));
                }
                [7] => screen.attrs.set_inverse(true),
                [8] => screen.attrs.set_concealed(true),
                [9] => screen.attrs.set_strikethrough(true),
                [22] => screen.attrs.set_normal_intensity(),
                [23] => screen.attrs.set_italic(false),
                [24] => screen.attrs.set_underline(false),
                [27] => screen.attrs.set_inverse(false),
                [28] => screen.attrs.set_concealed(false),
                [29] => screen.attrs.set_strikethrough(false),
                [n] if (30..=37).contains(n) => {
                    screen.attrs.fgcolor = crate::Color::Idx(to_u8!(*n) - 30);
                }
                [38, 2, r, g, b] => {
                    screen.attrs.fgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [38, 5, i] => {
                    screen.attrs.fgcolor = crate::Color::Idx(to_u8!(*i));
                }
                [38] => match next_param!() {
                    [2] => {
                        let r = next_param_u8!();
                        let g = next_param_u8!();
                        let b = next_param_u8!();
                        screen.attrs.fgcolor = crate::Color::Rgb(r, g, b);
                    }
                    [5] => {
                        screen.attrs.fgcolor =
                            crate::Color::Idx(next_param_u8!());
                    }
                    _ => {
                        unhandled(self);
                        return;
                    }
                },
                [39] => {
                    screen.attrs.fgcolor = crate::Color::Default;
                }
                [n] if (40..=47).contains(n) => {
                    screen.attrs.bgcolor = crate::Color::Idx(to_u8!(*n) - 40);
                }
                [48, 2, r, g, b] => {
                    screen.attrs.bgcolor =
                        crate::Color::Rgb(to_u8!(*r), to_u8!(*g), to_u8!(*b));
                }
                [48, 5, i] => {
                    screen.attrs.bgcolor = crate::Color::Idx(to_u8!(*i));
                }
                [48] => match next_param!() {
                    [2] => {
                        let r = next_param_u8!();
                        let g = next_param_u8!();
                        let b = next_param_u8!();
                        screen.attrs.bgcolor = crate::Color::Rgb(r, g, b);
                    }
                    [5] => {
                        screen.attrs.bgcolor =
                            crate::Color::Idx(next_param_u8!());
                    }
                    _ => {
                        unhandled(self);
                        return;
                    }
                },
                [49] => {
                    screen.attrs.bgcolor = crate::Color::Default;
                }
                [n] if (90..=97).contains(n) => {
                    screen.attrs.fgcolor = crate::Color::Idx(to_u8!(*n) - 82);
                }
                [n] if (100..=107).contains(n) => {
                    screen.attrs.bgcolor = crate::Color::Idx(to_u8!(*n) - 92);
                }
                _ => unhandled(self),
            }
        }
    }

    // CSI r
    pub fn decstbm(&mut self, (top, bottom): (u16, u16)) {
        self.screen.last_char = None;
        let rows = self.screen.grid().size().rows();
        let top = top - 1;
        let bottom = (bottom - 1).min(rows - 1);
        let active = usize::from(self.screen.alternate_screen());
        self.screen.scroll_regions[active] = if top < bottom {
            (top, bottom)
        } else {
            (0, rows - 1)
        };
        self.screen.grid_mut().set_scroll_region(top, bottom);
    }
}

fn u16_to_u8(i: u16) -> Option<u8> {
    if i > u16::from(u8::MAX) {
        None
    } else {
        // safe because we just ensured that the value fits in a u8
        Some(i.try_into().unwrap())
    }
}

#[cfg(test)]
mod tests {
    fn parser(bytes: &[u8]) -> crate::Parser {
        let mut parser = crate::Parser::new(
            2.try_into().unwrap(),
            16.try_into().unwrap(),
            0,
        );
        parser.process(bytes);
        parser
    }

    fn cell_style(screen: &crate::Screen, col: u16) -> (u8, bool, bool) {
        let cell = screen.cell(0, col).unwrap();
        (
            cell.underline_style(),
            cell.concealed(),
            cell.strikethrough(),
        )
    }

    fn active_style(screen: &crate::Screen) -> (u8, bool, bool) {
        (
            screen.underline_style(),
            screen.concealed(),
            screen.strikethrough(),
        )
    }

    #[test]
    fn sgr_text_styles_clear_independently() {
        let parser = parser(b"\x1b[4:2;8;9mab\x1b[24mc\x1b[28md\x1b[29me");
        let screen = parser.screen();
        assert_eq!(cell_style(screen, 0), (2, true, true));
        assert_eq!(cell_style(screen, 1), (2, true, true));
        assert_eq!(cell_style(screen, 2), (0, true, true));
        assert_eq!(cell_style(screen, 3), (0, false, true));
        assert_eq!(cell_style(screen, 4), (0, false, false));
        assert_eq!(active_style(screen), (0, false, false));
    }

    #[test]
    fn sgr_underline_variants_and_resets() {
        for (params, expected) in [
            ("4", 1),
            ("4:0", 0),
            ("4:1", 1),
            ("4:2", 2),
            ("4:3", 3),
            ("4:4", 4),
            ("4:5", 5),
        ] {
            let parser = parser(format!("\x1b[{params}mx").as_bytes());
            let cell = parser.screen().cell(0, 0).unwrap();
            assert_eq!(cell.underline_style(), expected, "SGR {params}");
            assert_eq!(cell.underline(), expected != 0, "SGR {params}");
        }

        let reset = parser(b"\x1b[4:5;8;9m\x1b[0mx");
        assert_eq!(cell_style(reset.screen(), 0), (0, false, false));
        let cleared = parser(b"\x1b[4:5m\x1b[4:0mx");
        assert_eq!(cell_style(cleared.screen(), 0), (0, false, false));
    }

    #[test]
    fn dec_save_restore_preserves_text_styles() {
        let parser = parser(b"\x1b[4:3;8;9m\x1b7\x1b[4:5;28;29m\x1b8x");
        assert_eq!(cell_style(parser.screen(), 0), (3, true, true));
        assert_eq!(active_style(parser.screen()), (3, true, true));
    }

    #[test]
    fn formatted_snapshots_and_diffs_preserve_text_styles() {
        let mut original = parser(
            concat!(
                "\x1b[4:2;8;9mA",
                "\x1b[4:3;28mB",
                "\x1b[4:4;29mC",
                "\x1b[4:5mD",
                "\x1b[24mE",
                "\x1b[4:3;8;9m"
            )
            .as_bytes(),
        );
        let snapshot = original.screen().contents_formatted();
        let mut restored = parser(snapshot.as_bytes());
        for col in 0..5 {
            assert_eq!(
                cell_style(restored.screen(), col),
                cell_style(original.screen(), col),
                "snapshot column {col}"
            );
        }
        assert_eq!(
            active_style(restored.screen()),
            active_style(original.screen())
        );

        let previous = original.screen().clone();
        original.process(
            concat!(
                "\x1b[H\x1b[0m",
                "\x1b[4:5;9mF",
                "\x1b[4:0;29mG",
                "\x1b[8;4:4mH",
                "\x1b[28;4:2mI",
                "\x1b[24mJ",
                "\x1b[4;9m"
            )
            .as_bytes(),
        );
        let diff = original.screen().contents_diff(&previous);
        restored = parser(previous.contents_formatted().as_bytes());
        restored.process(diff.as_bytes());
        for col in 0..5 {
            assert_eq!(
                cell_style(restored.screen(), col),
                cell_style(original.screen(), col),
                "diff column {col}"
            );
        }
        assert_eq!(
            active_style(restored.screen()),
            active_style(original.screen())
        );
    }
}
