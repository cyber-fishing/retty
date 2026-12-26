use std::num::NonZeroU16;

use alacritty_terminal::vte;

use crate::Callbacks;
use crate::perform::WrappedScreen;
use crate::screen::Screen;

/// Bounded OSC payload limit (leaves room for base64 form of a 1 MiB clipboard write).
const OSC_LIMIT: usize = 2 * 1024 * 1024;

/// Bounded graphics payload limit (Kitty APC / Sixel DCS).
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

/// Streaming VT parser that drives `alacritty_terminal::Term` with bounded OSC/APC/DCS framing.
pub struct Parser<CB: Callbacks = ()> {
    parser: vte::Parser,
    framing: Framing,
    graphics: Vec<u8>,
    sixel_params: [u16; 3],
    screen: WrappedScreen<CB>,
}

impl Parser {
    pub const DEFAULT_ROWS: NonZeroU16 = match NonZeroU16::new(24) {
        Some(n) => n,
        None => unreachable!(),
    };

    pub const DEFAULT_COLS: NonZeroU16 = match NonZeroU16::new(80) {
        Some(n) => n,
        None => unreachable!(),
    };

    #[must_use]
    pub fn new(rows: NonZeroU16, cols: NonZeroU16, scrollback_capacity: usize) -> Self {
        Self::new_with_callbacks(rows, cols, scrollback_capacity, ())
    }
}

impl Default for Parser {
    fn default() -> Self {
        Self::new(Self::DEFAULT_ROWS, Self::DEFAULT_COLS, 0)
    }
}

impl<CB: Callbacks> Parser<CB> {
    #[must_use]
    pub fn new_with_callbacks(
        rows: NonZeroU16,
        cols: NonZeroU16,
        scrollback_capacity: usize,
        callbacks: CB,
    ) -> Self {
        Self {
            parser: vte::Parser::new(),
            framing: Framing::Text,
            graphics: Vec::new(),
            sixel_params: [0; 3],
            screen: WrappedScreen {
                screen: Screen::new(rows, cols, scrollback_capacity),
                callbacks,
            },
        }
    }

    /// Process PTY output bytes into the terminal state.
    pub fn process(&mut self, mut bytes: &[u8]) {
        // vte 0.15 may consume the ASCII byte after a split scalar when the
        // following scalar also straddles its four-byte UTF-8 buffer. Finish a
        // pending scalar one continuation byte at a time.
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
                        self.parser = vte::Parser::new();
                        self.graphics.clear();
                        self.framing = Kitty;
                    } else {
                        self.parser.advance(&mut self.screen, &bytes[..1]);
                        self.framing = if first == 0x1b { Escape } else { Text };
                    }
                    bytes = &bytes[1..];
                }
                DcsPrefix => {
                    if matches!(first, b'+' | b'$') && self.graphics.is_empty() {
                        self.parser = vte::Parser::new();
                        self.graphics.push(first);
                        self.framing = Query;
                        bytes = &bytes[1..];
                        continue;
                    }
                    if first == b'q'
                        && let Some(params) = parse_sixel_params(&self.graphics)
                    {
                        self.sixel_params = params;
                        self.graphics.clear();
                        self.parser = vte::Parser::new();
                        self.framing = Sixel;
                        bytes = &bytes[1..];
                        continue;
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
                KittyEscape | SixelEscape | QueryEscape | DiscardGraphicsEscape => {
                    if first == b'\\' {
                        self.finish_payload();
                        self.framing = Text;
                        bytes = &bytes[1..];
                    } else {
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
                    self.screen
                        .callbacks
                        .unhandled_dcs(&mut self.screen.screen, *kind, data);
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

    /// Reset parser framing and screen state for a full-frame replay, reusing
    /// the backing grid allocation when dimensions and zero scrollback match.
    pub fn reset_for_frame(&mut self, rows: NonZeroU16, cols: NonZeroU16) {
        self.parser = vte::Parser::new();
        self.framing = Framing::Text;
        self.graphics.clear();
        self.sixel_params = [0; 3];
        if self.screen.screen.size() == (rows, cols) && self.screen.screen.scrollback_capacity == 0
        {
            self.screen.screen.reset_in_place();
        } else {
            self.screen.screen = Screen::new(rows, cols, 0);
        }
    }

    /// Resize the terminal, invoking `on_scroll` for any evicted scrollback rows.
    pub fn set_size(&mut self, rows: NonZeroU16, cols: NonZeroU16) {
        self.screen.set_size_with_cb(rows, cols);
    }

    #[must_use]
    pub fn screen(&self) -> &Screen {
        &self.screen.screen
    }

    #[must_use]
    pub fn screen_mut(&mut self) -> &mut Screen {
        &mut self.screen.screen
    }

    /// Consume the parser and return its owned [`Screen`].
    #[must_use]
    pub fn into_screen(self) -> Screen {
        self.screen.screen
    }

    pub fn callbacks(&self) -> &CB {
        &self.screen.callbacks
    }

    pub fn callbacks_mut(&mut self) -> &mut CB {
        &mut self.screen.callbacks
    }

    pub fn screen_and_callbacks_mut(&mut self) -> (&mut Screen, &mut CB) {
        (&mut self.screen.screen, &mut self.screen.callbacks)
    }
}

fn parse_sixel_params(bytes: &[u8]) -> Option<[u16; 3]> {
    let mut params = [0; 3];
    for (i, param) in bytes.split(|&b| b == b';').enumerate() {
        if i == params.len() {
            return None;
        }
        let mut value = 0u16;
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

impl std::io::Write for Parser {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.process(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
