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
pub use parser::Parser;
pub use screen::{CursorStyle, MouseProtocolEncoding, MouseProtocolMode, Screen};
