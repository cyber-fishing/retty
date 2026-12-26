#![forbid(unsafe_code)]

//! Retty's terminal emulation layer, backed by `alacritty_terminal`.

mod callbacks;
pub mod capture;
mod cell;
mod format;
mod parser;
mod perform;
mod screen;

pub use callbacks::Callbacks;
pub use cell::{Cell, Color};
pub use format::IncrementalState;
pub use parser::Parser;
pub use screen::{CursorStyle, MouseProtocolEncoding, MouseProtocolMode, Screen};

/// Terminal display width of `text` in grid columns, using the same Unicode width table as the VT
/// parser.
#[must_use]
pub fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}
