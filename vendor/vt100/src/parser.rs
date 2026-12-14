use alloc::vec::Vec;

/// A parser for terminal output which produces an in-memory representation of
/// the terminal contents.
pub struct Parser<CB: crate::Callbacks = ()> {
    parser: vte::Parser,
    framing: Framing,
    graphics: Vec<u8>,
    sixel_params: [u16; 3],
    screen: crate::screen::WrappedScreen<CB>,
}

// vte with std stores OSC in a growable Vec, and dispatches the prefix
// even on CAN/SUB. Bound it before dispatch, including across PTY reads.
// Leave enough room for the base64 form of a 1 MiB clipboard write.
const OSC_LIMIT: usize = 2 * 1024 * 1024;

// Graphics are buffered until ST so cancellation or a malformed terminator
// cannot expose a partial command. This limit includes the DCS parameter
// prefix while its type is still being determined.
const GRAPHICS_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Framing {
    Text,
    Escape,
    Osc(usize),
    OscEscape,
    Apc,
    DcsPrefix,
    Query,
    QueryEscape,
    Kitty,
    KittyEscape,
    Sixel,
    SixelEscape,
    Discard,
    DiscardGraphics,
    DiscardGraphicsEscape,
}

impl Parser {
    /// The default number of rows used when creating a parser with
    /// [`Parser::default`].
    ///
    /// The value of this constant is 24.
    // `unwrap` is not `const` in this crate's MSRV.
    pub const DEFAULT_ROWS: core::num::NonZeroU16 =
        match core::num::NonZeroU16::new(24) {
            Some(n) => n,
            None => unreachable!(),
        };

    /// The default number of columns used when creating a parser with
    /// [`Parser::default`].
    ///
    /// The value of this constant is 80.
    pub const DEFAULT_COLS: core::num::NonZeroU16 =
        match core::num::NonZeroU16::new(80) {
            Some(n) => n,
            None => unreachable!(),
        };

    /// Creates a new terminal parser of the given size and with the given
    /// amount of scrollback.
    #[must_use]
    pub fn new(
        rows: core::num::NonZeroU16,
        cols: core::num::NonZeroU16,
        scrollback_capacity: usize,
    ) -> Self {
        Self::new_with_callbacks(rows, cols, scrollback_capacity, ())
    }
}

impl<CB: crate::Callbacks> Parser<CB> {
    /// Creates a new terminal parser of the given size and with the given
    /// amount of scrollback. Terminal events will be reported via method
    /// calls on the provided [`Callbacks`](crate::Callbacks) implementation.
    pub fn new_with_callbacks(
        rows: core::num::NonZeroU16,
        cols: core::num::NonZeroU16,
        scrollback_capacity: usize,
        callbacks: CB,
    ) -> Self {
        let screen = crate::screen::Screen::new(
            crate::grid::Size { rows, cols },
            scrollback_capacity,
        );
        Self {
            parser: vte::Parser::new(),
            framing: Framing::Text,
            graphics: Vec::new(),
            sixel_params: [0; 3],
            screen: crate::screen::WrappedScreen { screen, callbacks },
        }
    }

    /// Processes the contents of the given byte string, and updates the
    /// in-memory terminal state.
    pub fn process(&mut self, mut bytes: &[u8]) {
        // vte 0.15 may consume the ASCII byte after a split scalar when
        // the following scalar also straddles its four-byte UTF-8 buffer.
        // Finish a pending scalar one continuation at a time. Leave the
        // rest of a PTY read on the normal bulk path.
        if matches!(self.framing, Framing::Text) {
            for _ in 0..3 {
                if !matches!(bytes.first(), Some(0x80..=0xbf)) {
                    break;
                }
                self.parser.advance(&mut self.screen, &bytes[..1]);
                bytes = &bytes[1..];
            }
        }
        use Framing::*;
        while let Some(&first) = bytes.first() {
            match self.framing {
                Text => {
                    let n = bytes
                        .iter()
                        .position(|&b| b == 0x1b)
                        .map_or(bytes.len(), |i| i + 1);
                    self.parser.advance(&mut self.screen, &bytes[..n]);
                    if bytes[n - 1] == 0x1b {
                        self.framing = Escape;
                    }
                    bytes = &bytes[n..];
                }
                Escape => {
                    self.parser.advance(&mut self.screen, &bytes[..1]);
                    self.framing = match first {
                        b']' => Osc(0),
                        b'_' => {
                            self.graphics.clear();
                            Apc
                        }
                        b'P' => {
                            self.graphics.clear();
                            DcsPrefix
                        }
                        0x18 | 0x1a | 0x20..=0x7e => Text,
                        _ => Escape,
                    };
                    bytes = &bytes[1..];
                }
                Osc(_) | Discard => {
                    let n = bytes
                        .iter()
                        .position(|b| matches!(b, 7 | 0x18 | 0x1a | 0x1b))
                        .unwrap_or(bytes.len());
                    if let Osc(len) = self.framing {
                        if n > OSC_LIMIT - len {
                            self.cancel_osc();
                            self.framing = Discard;
                        } else {
                            self.parser.advance(&mut self.screen, &bytes[..n]);
                            self.framing = Osc(len + n);
                        }
                    }
                    let Some(&end) = bytes.get(n) else { break };
                    bytes = &bytes[n + 1..];
                    if matches!(self.framing, Discard) {
                        self.framing = Text;
                        if end == 0x1b {
                            self.parser.advance(&mut self.screen, b"\x1b");
                            self.framing = Escape;
                        }
                    } else if end == 0x1b {
                        // Wait for the second byte of ST, even across reads.
                        self.framing = OscEscape;
                    } else {
                        if end == 7 {
                            self.parser.advance(&mut self.screen, b"\x07");
                        } else {
                            self.cancel_osc();
                        }
                        self.framing = Text;
                    }
                }
                OscEscape => {
                    if first != b'\\' {
                        self.cancel_osc();
                    }
                    self.parser.advance(&mut self.screen, b"\x1b");
                    self.framing = Escape;
                }
                Apc => {
                    if first == b'G' {
                        // Do not let vte see any part of a captured command.
                        self.parser = vte::Parser::new();
                        self.graphics.clear();
                        self.framing = Kitty;
                    } else {
                        self.parser.advance(&mut self.screen, &bytes[..1]);
                        self.framing =
                            if first == 0x1b { Escape } else { Text };
                    }
                    bytes = &bytes[1..];
                }
                DcsPrefix => {
                    if matches!(first, b'+' | b'$') && self.graphics.is_empty()
                    {
                        self.parser = vte::Parser::new();
                        self.graphics.push(first);
                        self.framing = Query;
                        bytes = &bytes[1..];
                        continue;
                    }
                    if first == b'q' {
                        if let Some(params) = parse_sixel_params(&self.graphics)
                        {
                            self.sixel_params = params;
                            self.graphics.clear();
                            self.parser = vte::Parser::new();
                            self.framing = Sixel;
                            bytes = &bytes[1..];
                            continue;
                        }
                    }
                    match first {
                        b'0'..=b'9' | b';' if self.graphics.len() < 32 => {
                            self.graphics.push(first);
                        }
                        0x1b => {
                            self.forward_dcs_prefix(&[]);
                            self.parser.advance(&mut self.screen, b"\x1b");
                            self.framing = Escape;
                        }
                        _ => {
                            self.forward_dcs_prefix(&[first]);
                            self.framing = Text;
                        }
                    }
                    bytes = &bytes[1..];
                }
                Kitty | Sixel | Query => {
                    let n = bytes
                        .iter()
                        .position(|b| matches!(b, 0x18 | 0x1a | 0x1b | 0x9c))
                        .unwrap_or(bytes.len());
                    let limit = if matches!(self.framing, Query) {
                        1022
                    } else {
                        GRAPHICS_LIMIT
                    };
                    if n > limit - self.graphics.len() {
                        self.graphics.clear();
                        self.framing = DiscardGraphics;
                    } else {
                        self.graphics.extend_from_slice(&bytes[..n]);
                    }
                    let Some(&end) = bytes.get(n) else { break };
                    bytes = &bytes[n + 1..];
                    if end == 0x9c {
                        self.finish_payload();
                        self.framing = Text;
                    } else if end == 0x1b {
                        self.framing = match self.framing {
                            Query => QueryEscape,
                            Kitty => KittyEscape,
                            Sixel => SixelEscape,
                            DiscardGraphics => DiscardGraphicsEscape,
                            _ => unreachable!(),
                        };
                    } else {
                        self.cancel_graphics();
                        self.framing = Text;
                    }
                }
                KittyEscape
                | SixelEscape
                | QueryEscape
                | DiscardGraphicsEscape => {
                    if first == b'\\' {
                        self.finish_payload();
                        self.framing = Text;
                        bytes = &bytes[1..];
                    } else {
                        // ESC not followed by \\ starts a new escape sequence;
                        // the unterminated graphics command is abandoned.
                        self.cancel_graphics();
                        self.parser.advance(&mut self.screen, b"\x1b");
                        self.framing = Escape;
                    }
                }
                DiscardGraphics => {
                    let n = bytes
                        .iter()
                        .position(|b| matches!(b, 0x18 | 0x1a | 0x1b | 0x9c))
                        .unwrap_or(bytes.len());
                    let Some(&end) = bytes.get(n) else { break };
                    bytes = &bytes[n + 1..];
                    if end == 0x1b {
                        self.framing = DiscardGraphicsEscape;
                    } else {
                        self.cancel_graphics();
                        self.framing = Text;
                    }
                }
            }
        }
    }

    fn finish_payload(&mut self) {
        use Framing::*;
        match self.framing {
            Query | QueryEscape => {
                if let [kind, b'q', data @ ..] = self.graphics.as_slice() {
                    self.screen.callbacks.unhandled_dcs(
                        &mut self.screen.screen,
                        *kind,
                        data,
                    );
                }
            }
            Kitty | KittyEscape => {
                self.screen
                    .callbacks
                    .kitty_graphics(&mut self.screen.screen, &self.graphics);
            }
            Sixel | SixelEscape => {
                self.screen.callbacks.sixel(
                    &mut self.screen.screen,
                    &self.sixel_params,
                    &self.graphics,
                );
            }
            DiscardGraphics | DiscardGraphicsEscape => {}
            _ => unreachable!(),
        }
        self.graphics.clear();
    }

    fn forward_dcs_prefix(&mut self, suffix: &[u8]) {
        self.parser.advance(&mut self.screen, &self.graphics);
        self.graphics.clear();
        self.parser.advance(&mut self.screen, suffix);
    }

    fn cancel_graphics(&mut self) {
        self.parser = vte::Parser::new();
        self.graphics.clear();
    }

    fn cancel_osc(&mut self) {
        self.parser = vte::Parser::new();
        self.screen.callbacks.osc_cancelled(&mut self.screen.screen);
    }

    /// Resizes the terminal.
    ///
    /// When the screen height is decreased, this function does the following:
    ///
    /// * If the cursor is not at the bottom of the screen, rows from the
    ///   bottom are discarded until the cursor is at the bottom (or until the
    ///   desired height is reached, whichever is earlier).
    /// * If the screen is still too tall after that, rows from the top of the
    ///   screen are pushed into scrollback. If this would cause scrollback to
    ///   exceed the maximum size, rows from the top of scrollback are
    ///   discarded, and the [`on_scroll`] callback is called for each of them.
    ///
    /// When the screen height is increased, this function does the following:
    ///
    /// * Rows from the bottom of scrollback are pushed to the top of the
    ///   screen and removed from scrollback, until the desired height is
    ///   reached.[^1]
    /// * If, after pushing all scrollback to the top, the screen is still too
    ///   short, blank rows are added to the bottom of the screen until the
    ///   desired height is reached.
    ///
    /// Retty reflows primary grid and history on width changes (two or more
    /// columns). The alternate grid keeps the fixed-cell resize behavior.
    ///
    /// [^1]: The parser tracks how many rows of scrollback there *would* be if
    /// the scrollback capacity were unbounded. For the purposes of determining
    /// how many rows should be pushed to the top vs. the bottom, this
    /// *theoretical scrollback length* is used rather than the actual length
    /// of the scrollback buffer, which is capped at `scrollback_capacity`.
    /// Assuming a sufficiently large change in height, once the real
    /// scrollback buffer has been emptied, blank rows will continue to be
    /// pushed to the top of the screen until the theoretical scrollback length
    /// is reached, and only then will blank rows be added to the bottom until
    /// the desired height is reached. This behavior is intended to more
    /// closely match the behavior of a real terminal emulator that this parser
    /// might be mirroring.
    ///
    /// [`on_scroll`]: crate::Callbacks::on_scroll
    pub fn set_size(
        &mut self,
        rows: core::num::NonZeroU16,
        cols: core::num::NonZeroU16,
    ) {
        self.screen.set_size_with_cb(rows, cols);
    }

    /// Returns a reference to a [`Screen`](crate::Screen) object containing
    /// the terminal state.
    #[must_use]
    pub fn screen(&self) -> &crate::Screen {
        &self.screen.screen
    }

    /// Returns a mutable reference to a [`Screen`](crate::Screen) object
    /// containing the terminal state.
    #[must_use]
    pub fn screen_mut(&mut self) -> &mut crate::Screen {
        &mut self.screen.screen
    }

    /// Returns a reference to the [`Callbacks`](crate::Callbacks) state object
    /// passed into the constructor.
    pub fn callbacks(&self) -> &CB {
        &self.screen.callbacks
    }

    /// Returns a mutable reference to the [`Callbacks`](crate::Callbacks)
    /// state object passed into the constructor.
    pub fn callbacks_mut(&mut self) -> &mut CB {
        &mut self.screen.callbacks
    }

    /// Returns mutable references to both the [screen](Self::screen_mut) and
    /// [callbacks](Self::callbacks_mut).
    pub fn screen_and_callbacks_mut(
        &mut self,
    ) -> (&mut crate::Screen, &mut CB) {
        (&mut self.screen.screen, &mut self.screen.callbacks)
    }
}

fn parse_sixel_params(bytes: &[u8]) -> Option<[u16; 3]> {
    let mut params = [0; 3];
    for (i, param) in bytes.split(|&b| b == b';').enumerate() {
        if i == params.len() {
            return None;
        }
        let mut value = 0_u16;
        for &b in param {
            if !b.is_ascii_digit() {
                return None;
            }
            value = value.checked_mul(10)?.checked_add(u16::from(b - b'0'))?;
        }
        params[i] = value;
    }
    Some(params)
}

impl Default for Parser {
    /// Returns a parser with dimensions 80x24 and no scrollback.
    fn default() -> Self {
        Self::new(Self::DEFAULT_ROWS, Self::DEFAULT_COLS, 0)
    }
}

#[cfg(feature = "std")]
impl std::io::Write for Parser {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.process(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(feature = "embedded-io")]
impl embedded_io::ErrorType for Parser {
    type Error = core::convert::Infallible;
}

#[cfg(feature = "embedded-io")]
impl embedded_io::Write for Parser {
    fn write(
        &mut self,
        buf: &[u8],
    ) -> core::result::Result<usize, Self::Error> {
        self.process(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> core::result::Result<(), Self::Error> {
        Ok(())
    }
}

#[cfg(feature = "embedded-io")]
impl embedded_io::WriteReady for Parser {
    fn write_ready(&mut self) -> core::result::Result<bool, Self::Error> {
        Ok(true)
    }
}
