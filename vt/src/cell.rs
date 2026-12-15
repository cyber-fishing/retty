use alacritty_terminal::term::cell::{Cell as AlacCell, Flags};
use alacritty_terminal::vte::ansi::{Color as AlacColor, NamedColor, Rgb};
use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

/// Maximum UTF-8 byte length retained in a single cell (matches Retty's DEC 2027 bound).
pub(crate) const CONTENT_BYTES: usize = 22;

/// Terminal color value for a cell or active SGR attribute.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub enum Color {
    #[default]
    Default,
    Idx(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    #[must_use]
    pub(crate) fn from_alac(color: AlacColor) -> Self {
        match color {
            AlacColor::Named(named) => match named {
                NamedColor::Black => Self::Idx(0),
                NamedColor::Red => Self::Idx(1),
                NamedColor::Green => Self::Idx(2),
                NamedColor::Yellow => Self::Idx(3),
                NamedColor::Blue => Self::Idx(4),
                NamedColor::Magenta => Self::Idx(5),
                NamedColor::Cyan => Self::Idx(6),
                NamedColor::White => Self::Idx(7),
                NamedColor::BrightBlack => Self::Idx(8),
                NamedColor::BrightRed => Self::Idx(9),
                NamedColor::BrightGreen => Self::Idx(10),
                NamedColor::BrightYellow => Self::Idx(11),
                NamedColor::BrightBlue => Self::Idx(12),
                NamedColor::BrightMagenta => Self::Idx(13),
                NamedColor::BrightCyan => Self::Idx(14),
                NamedColor::BrightWhite => Self::Idx(15),
                NamedColor::DimBlack => Self::Idx(0),
                NamedColor::DimRed => Self::Idx(1),
                NamedColor::DimGreen => Self::Idx(2),
                NamedColor::DimYellow => Self::Idx(3),
                NamedColor::DimBlue => Self::Idx(4),
                NamedColor::DimMagenta => Self::Idx(5),
                NamedColor::DimCyan => Self::Idx(6),
                NamedColor::DimWhite => Self::Idx(7),
                NamedColor::Foreground
                | NamedColor::Background
                | NamedColor::Cursor
                | NamedColor::BrightForeground
                | NamedColor::DimForeground => Self::Default,
            },
            AlacColor::Indexed(idx) => Self::Idx(idx),
            AlacColor::Spec(Rgb { r, g, b }) => Self::Rgb(r, g, b),
        }
    }
}

/// Compact SGR attribute snapshot extracted from an Alacritty cell.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default)]
pub(crate) struct Attrs {
    pub(crate) fgcolor: Color,
    pub(crate) bgcolor: Color,
    pub(crate) bold: bool,
    pub(crate) dim: bool,
    pub(crate) italic: bool,
    pub(crate) underline_style: u8,
    pub(crate) concealed: bool,
    pub(crate) strikethrough: bool,
    pub(crate) inverse: bool,
}

impl Attrs {
    #[must_use]
    pub(crate) fn from_alac(cell: &AlacCell) -> Self {
        let flags = cell.flags;
        let underline_style = if flags.contains(Flags::DOUBLE_UNDERLINE) {
            2
        } else if flags.contains(Flags::UNDERCURL) {
            3
        } else if flags.contains(Flags::DOTTED_UNDERLINE) {
            4
        } else if flags.contains(Flags::DASHED_UNDERLINE) {
            5
        } else if flags.contains(Flags::UNDERLINE) {
            1
        } else {
            0
        };
        Self {
            fgcolor: Color::from_alac(cell.fg),
            bgcolor: Color::from_alac(cell.bg),
            bold: flags.contains(Flags::BOLD),
            dim: flags.contains(Flags::DIM),
            italic: flags.contains(Flags::ITALIC),
            underline_style,
            concealed: flags.contains(Flags::HIDDEN),
            strikethrough: flags.contains(Flags::STRIKEOUT),
            inverse: flags.contains(Flags::INVERSE),
        }
    }

    #[must_use]
    pub(crate) fn has_visible_style(self) -> bool {
        self.bgcolor != Color::Default
            || self.underline_style != 0
            || self.inverse
            || self.strikethrough
    }
}

/// Snapshot of a single terminal cell projected from `alacritty_terminal`.
#[derive(Copy, Clone, Debug, Eq)]
pub struct Cell {
    contents: [u8; CONTENT_BYTES],
    len: u8,
    has_contents: bool,
    is_wide: bool,
    is_wide_continuation: bool,
    is_leading_wide_spacer: bool,
    attrs: Attrs,
}

impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len
            && self.has_contents == other.has_contents
            && self.is_wide == other.is_wide
            && self.is_wide_continuation == other.is_wide_continuation
            && self.is_leading_wide_spacer == other.is_leading_wide_spacer
            && self.attrs == other.attrs
            && self.contents[..usize::from(self.len)] == other.contents[..usize::from(other.len)]
    }
}

impl Cell {
    #[must_use]
    pub(crate) fn from_alac(cell: &AlacCell) -> Self {
        let attrs = Attrs::from_alac(cell);
        let is_wide = cell.flags.contains(Flags::WIDE_CHAR);
        let is_wide_continuation = cell.flags.contains(Flags::WIDE_CHAR_SPACER);
        let is_leading_wide_spacer = cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER);

        let mut contents = [0u8; CONTENT_BYTES];
        let mut len = 0usize;

        if is_wide_continuation || is_leading_wide_spacer {
            return Self {
                contents,
                len: 0,
                has_contents: false,
                is_wide: false,
                is_wide_continuation,
                is_leading_wide_spacer,
                attrs,
            };
        }

        let zerowidth = cell.zerowidth().unwrap_or(&[]);
        let base = if cell.c == '\t' { ' ' } else { cell.c };
        let has_contents = base != ' ' || !zerowidth.is_empty() || is_wide;

        let base_len = base.len_utf8();
        if base_len <= CONTENT_BYTES {
            base.encode_utf8(&mut contents[..]);
            len = base_len;
        }
        for &extra in zerowidth {
            let n = extra.len_utf8();
            if len + n > CONTENT_BYTES {
                break;
            }
            extra.encode_utf8(&mut contents[len..]);
            len += n;
        }

        Self {
            contents,
            len: len as u8,
            has_contents,
            is_wide,
            is_wide_continuation,
            is_leading_wide_spacer,
            attrs,
        }
    }

    /// UTF-8 text contents of this cell.
    #[must_use]
    pub fn contents(&self) -> &str {
        std::str::from_utf8(&self.contents[..usize::from(self.len)]).unwrap_or("")
    }

    /// Whether this cell carries non-blank glyph content.
    #[must_use]
    pub fn has_contents(&self) -> bool {
        self.has_contents
    }

    /// Whether this cell is the leading half of a double-width character.
    #[must_use]
    pub fn is_wide(&self) -> bool {
        self.is_wide
    }

    /// Whether this cell is the trailing spacer half of a double-width character.
    #[must_use]
    pub fn is_wide_continuation(&self) -> bool {
        self.is_wide_continuation
    }

    #[must_use]
    pub(crate) fn is_leading_wide_spacer(&self) -> bool {
        self.is_leading_wide_spacer
    }

    #[must_use]
    pub(crate) fn attrs(&self) -> Attrs {
        self.attrs
    }

    /// Whether replaying this cell requires DEC 2027 grapheme cluster mode to
    /// reproduce both its text and its occupied cell width (`1` vs `2`).
    #[must_use]
    pub(crate) fn needs_grapheme_cluster(&self, cols: u16) -> bool {
        let mut chars = self.contents().chars();
        let Some(first) = chars.next() else {
            return false;
        };
        let first_wide = cols >= 2 && first.width().unwrap_or(1) > 1;
        let mut has_extra = false;
        for c in chars {
            has_extra = true;
            if c.width().unwrap_or(0) > 0 {
                return true;
            }
        }
        has_extra && self.is_wide != first_wide
    }

    /// Whether replaying this cell with DEC 2027 enabled would alter its occupied
    /// width compared to the stored cell (e.g. `⚠\u{fe0f}` written in legacy mode).
    #[must_use]
    pub(crate) fn conflicts_with_grapheme_cluster(&self, cols: u16) -> bool {
        if !self.has_contents {
            return false;
        }
        let grapheme_wide = cols >= 2 && self.contents().width() > 1;
        grapheme_wide != self.is_wide
    }

    #[must_use]
    pub fn fgcolor(&self) -> Color {
        self.attrs.fgcolor
    }

    #[must_use]
    pub fn bgcolor(&self) -> Color {
        self.attrs.bgcolor
    }

    #[must_use]
    pub fn bold(&self) -> bool {
        self.attrs.bold
    }

    #[must_use]
    pub fn dim(&self) -> bool {
        self.attrs.dim
    }

    #[must_use]
    pub fn italic(&self) -> bool {
        self.attrs.italic
    }

    #[must_use]
    pub fn underline(&self) -> bool {
        self.attrs.underline_style != 0
    }

    #[must_use]
    pub fn underline_style(&self) -> u8 {
        self.attrs.underline_style
    }

    #[must_use]
    pub fn concealed(&self) -> bool {
        self.attrs.concealed
    }

    #[must_use]
    pub fn strikethrough(&self) -> bool {
        self.attrs.strikethrough
    }

    #[must_use]
    pub fn inverse(&self) -> bool {
        self.attrs.inverse
    }
}
