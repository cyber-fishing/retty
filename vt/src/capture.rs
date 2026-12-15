//! Capturing formatted terminal rows (including scrollback evictions).

use alacritty_terminal::grid::Row;
use alacritty_terminal::index::Column;
use alacritty_terminal::term::cell::{Cell as AlacCell, Flags};

use crate::cell::Attrs;

/// Which rows to capture in [`crate::Screen::write_contents_formatted_basic`].
#[derive(Debug)]
pub enum BasicFormattedCaptureRange<'a> {
    Full(&'a mut BasicFormattedCaptureState),
    Visible,
}

/// Streaming state for capturing rows with SGR sequences.
#[derive(Debug, Default, Clone)]
pub struct BasicFormattedCaptureState {
    pub(crate) attrs: Attrs,
    pub(crate) newline_pending: bool,
}

impl BasicFormattedCaptureState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Borrowed terminal row passed to [`crate::Callbacks::on_scroll`].
pub struct RowContents<'a>(pub(crate) &'a Row<AlacCell>);

impl RowContents<'_> {
    /// Write this row in basic formatted form (only SGR escapes and `\n`).
    pub fn write_formatted_basic(
        &self,
        writer: &mut impl std::fmt::Write,
        state: &mut BasicFormattedCaptureState,
    ) -> std::fmt::Result {
        if state.newline_pending {
            writer.write_char('\n')?;
        }
        crate::format::write_row_formatted_basic(self.0, writer, &mut state.attrs)?;
        let wrapped = row_wrapped(self.0);
        state.newline_pending = !wrapped;
        Ok(())
    }
}

pub(crate) fn row_wrapped(row: &Row<AlacCell>) -> bool {
    let len = row.len();
    len > 0 && row[Column(len - 1)].flags.contains(Flags::WRAPLINE)
}
