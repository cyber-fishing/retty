//! Turns a parsed VT screen into styled text for Rune.
//!
//! Each terminal row becomes one line of a single monospace text element. Colors, bold, italic,
//! underline, inverse video and the cursor are expressed as byte-range [`Span`]s over that text.

use rune::{Color, DecorationStyle, Span, TextDecoration};

/// Colors the renderer needs from the surrounding theme.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub foreground: u32,
    pub background: u32,
    pub cursor: u32,
    pub preedit: u32,
    pub selection: u32,
    pub search: u32,
    pub ansi: &'static [u32; 16],
}

impl Default for Palette {
    fn default() -> Self {
        Self::theme(true, false, 0xb5a2ff)
    }
}

impl Palette {
    pub fn from_appearance(
        appearance: &crate::appearance::Appearance,
        system_dark: bool,
    ) -> (bool, Self) {
        use crate::appearance::Theme;
        let dark = match appearance.theme {
            Theme::System => system_dark,
            Theme::Light => false,
            Theme::Dark | Theme::Forest => true,
        };
        (
            dark,
            Self::theme(
                dark,
                appearance.theme == Theme::Forest,
                appearance.accent.color(dark),
            ),
        )
    }

    pub fn colors(self) -> crate::queries::Colors {
        let mut output = [0; 19];
        output[..3].copy_from_slice(&[self.foreground, self.background, self.cursor]);
        output[3..].copy_from_slice(self.ansi);
        output
    }

    pub fn theme(dark: bool, forest: bool, cursor: u32) -> Self {
        let color = |night, day, pine| {
            if forest {
                pine
            } else if dark {
                night
            } else {
                day
            }
        };
        Self {
            foreground: color(0xebeaf5, 0x222535, 0xebece3),
            background: color(0x151620, 0xfcfcff, 0x111b1c),
            cursor,
            preedit: color(0x94bdfe, 0x20559d, 0x8fb8de),
            selection: color(0x484363, 0xdad7f9, 0x355154),
            search: color(0x735425, 0xffdf91, 0x775823),
            ansi: if dark { &ANSI } else { &LIGHT_ANSI },
        }
    }
}

/// The 16 ANSI colors, tuned to sit on Retty's dark background.
const ANSI: [u32; 16] = [
    0x35364b, 0xf390a0, 0x95d6a4, 0xedd093, 0x85b9fa, 0xbca6ff, 0x88d6de, 0xe3e4ec, //
    0x858aa7, 0xff9ca5, 0xa5eabf, 0xffdc9e, 0x8fc6ff, 0xcbadff, 0x99eee4, 0xfafaff,
];

const LIGHT_ANSI: [u32; 16] = [
    0x1a1d24, 0xb42a37, 0x18723e, 0x885800, 0x245cb0, 0x853ba0, 0x08727d, 0x616775, 0x686e7d,
    0xc7343a, 0x278348, 0x986007, 0x2e66cf, 0x924bbd, 0x127888, 0x333a48,
];

use crate::queries::indexed;

fn resolve(color: vt100::Color, palette: &Palette) -> Option<u32> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(index) => Some(indexed(index, palette.ansi)),
        vt100::Color::Rgb(r, g, b) => {
            Some((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Style {
    fg: Option<u32>,
    bg: Option<u32>,
    bold: bool,
    italic: bool,
    underline: u8,
    strikethrough: bool,
    concealed: bool,
}

impl Style {
    fn has_decoration(&self) -> bool {
        !self.concealed && (self.underline != 0 || self.strikethrough)
    }

    fn span(&self, start: usize, end: usize, palette: &Palette) -> Option<Span> {
        let solid_underline = self.underline == 1 && !self.concealed;
        if self.fg.is_none()
            && self.bg.is_none()
            && !self.bold
            && !self.italic
            && !solid_underline
            && !self.concealed
        {
            return None;
        }

        let mut span = Span::new(start, end);
        if let Some(fg) = self.fg {
            span = span.color(Color::srgb(fg));
        }
        if let Some(bg) = self.bg {
            span = span.bg(Color::srgb(bg), 0.0);
        }
        if self.bold {
            span = span.bold();
        }
        if self.italic {
            span = span.italic();
        }
        if solid_underline {
            span = span.underline(Color::srgb(self.fg.unwrap_or(palette.foreground)));
        }
        if self.concealed {
            // Preserve glyph advances and copyable text without painting ink.
            span = span.color(Color::srgba(0));
        }
        Some(span)
    }

    fn write_decorations(
        &self,
        start: usize,
        end: usize,
        palette: &Palette,
        decorations: &mut Vec<TextDecoration>,
    ) {
        if self.concealed {
            return;
        }
        let color = Color::srgb(self.fg.unwrap_or(palette.foreground));
        let underline = match self.underline {
            0 | 1 => None,
            2 => Some(DecorationStyle::Double),
            3 => Some(DecorationStyle::Wavy),
            4 => Some(DecorationStyle::Dotted),
            5 => Some(DecorationStyle::Dashed),
            _ => None,
        };
        if let Some(style) = underline {
            decorations.push(
                TextDecoration::underline(start..end)
                    .style(style)
                    .color(color),
            );
        }
        if self.strikethrough {
            decorations.push(TextDecoration::strikethrough(start..end).color(color));
        }
    }
}

/// Styled text ready for `text(..).spans(..).text_decorations(..)`.
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    pub text: String,
    pub spans: Vec<Span>,
    pub decorations: Vec<TextDecoration>,
    /// Geometry for cursor shapes that cannot be represented by a text span.
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

pub fn cursor_shape(style: vt100::CursorStyle) -> CursorShape {
    use vt100::CursorStyle as Style;
    match style {
        Style::Default | Style::BlinkBlock | Style::SteadyBlock => CursorShape::Block,
        Style::BlinkUnderline | Style::SteadyUnderline => CursorShape::Underline,
        Style::BlinkVerticalBar | Style::SteadyVerticalBar => CursorShape::Bar,
    }
}

pub fn cursor_blinks(style: vt100::CursorStyle) -> bool {
    use vt100::CursorStyle as Style;
    matches!(
        style,
        Style::Default | Style::BlinkBlock | Style::BlinkUnderline | Style::BlinkVerticalBar
    )
}

/// The visible terminal cursor's cell geometry and requested DECSCUSR style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    /// Width in terminal cells (two for a wide character).
    pub cells: u16,
    pub style: vt100::CursorStyle,
}

impl Cursor {
    pub fn shape(self) -> CursorShape {
        cursor_shape(self.style)
    }

    /// Rectangle in Rune points for a non-block cursor overlay.
    pub fn rect(self, cell_width: f32, line_height: f32) -> [f32; 4] {
        let x = f32::from(self.col) * cell_width;
        let y = f32::from(self.row) * line_height;
        let width = f32::from(self.cells) * cell_width;
        match self.shape() {
            CursorShape::Block => [x, y, width, line_height],
            CursorShape::Underline => [x, y + line_height - 2.0, width, 2.0],
            CursorShape::Bar => [x, y, 2.0, line_height],
        }
    }
}

/// A cell position in the viewport. Rows may lie outside it for selections that scroll away.
pub type Point = (i32, u16);

/// What to draw besides the screen itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct Overlay<'a> {
    /// Draw the terminal cursor at the screen's cursor position.
    pub cursor: bool,
    /// DECSCUSR style requested by the program.
    pub cursor_style: vt100::CursorStyle,
    /// Uncommitted input-method text, drawn at the cursor.
    pub preedit: &'a str,
    /// Selected cells from start to end inclusive, in reading order.
    pub selection: Option<(Point, Point)>,
    /// Highlight every case-insensitive occurrence of this text.
    pub search: &'a str,
}

fn selected(selection: Option<(Point, Point)>, row: i32, col: u16) -> bool {
    selection.is_some_and(|(start, end)| (row, col) >= start && (row, col) <= end)
}

/// A lowercase character can span multiple bytes or originate in a wide
/// cell. Track its column while matching and reuse scratch space across rows.
fn match_columns(
    screen: &vt100::Screen,
    row: u16,
    needle: &[char],
    chars: &mut Vec<(u16, char)>,
    highlighted: &mut [bool],
) {
    chars.clear();
    highlighted.fill(false);
    for col in 0..screen.size().1.get() {
        let Some(cell) = screen.cell(row, col) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let text = if cell.has_contents() {
            cell.contents()
        } else {
            " "
        };
        chars.extend(text.chars().flat_map(char::to_lowercase).map(|c| (col, c)));
    }
    let mut i = 0;
    while i + needle.len() <= chars.len() {
        let slice = &chars[i..i + needle.len()];
        if slice.iter().map(|(_, ch)| *ch).eq(needle.iter().copied()) {
            for &(col, _) in slice {
                highlighted[usize::from(col)] = true;
            }
            i += needle.len();
        } else {
            i += 1;
        }
    }
}

/// Renders the visible viewport of `screen` (honoring its scrollback offset).
pub fn render(screen: &vt100::Screen, palette: &Palette, overlay: Overlay<'_>) -> Rendered {
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let (cursor_row, cursor_col) = screen.cursor_position();
    // A pending wrap keeps the cursor in the last visible cell.
    let cursor_col = cursor_col.min(cols - 1);
    let cursor_col = if screen
        .cell(cursor_row, cursor_col)
        .is_some_and(vt100::Cell::is_wide_continuation)
    {
        cursor_col.saturating_sub(1)
    } else {
        cursor_col
    };
    let show_cursor = overlay.cursor && !screen.hide_cursor() && screen.scrollback() == 0;
    let shape = cursor_shape(overlay.cursor_style);
    let mut cursor = None;
    let mut out = Rendered::default();
    let mut cells: Vec<(&str, Style)> = Vec::with_capacity(cols as usize);
    let needle: Vec<_> = overlay
        .search
        .chars()
        .flat_map(char::to_lowercase)
        .collect();
    let mut chars = Vec::new();
    let mut matches = vec![
        false;
        if needle.is_empty() {
            0
        } else {
            usize::from(cols)
        }
    ];

    for row in 0..rows {
        cells.clear();
        let mut cursor_index = None;
        if !needle.is_empty() {
            match_columns(screen, row, &needle, &mut chars, &mut matches);
        }
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut fg = resolve(cell.fgcolor(), palette);
            let mut bg = resolve(cell.bgcolor(), palette);
            if cell.bold()
                && let vt100::Color::Idx(index @ 0..=7) = cell.fgcolor()
            {
                fg = Some(indexed(index + 8, palette.ansi));
            }
            if cell.dim() && fg.is_none() {
                fg = Some(palette.ansi[8]);
            }
            if cell.inverse() {
                let (f, b) = (
                    fg.unwrap_or(palette.foreground),
                    bg.unwrap_or(palette.background),
                );
                fg = Some(b);
                bg = Some(f);
            }
            if !matches.is_empty() && matches[usize::from(col)] {
                bg = Some(palette.search);
                fg = Some(palette.foreground);
            }
            if selected(overlay.selection, i32::from(row), col) {
                bg = Some(palette.selection);
            }
            let mut style = Style {
                fg,
                bg,
                bold: cell.bold(),
                italic: cell.italic(),
                underline: cell.underline_style(),
                strikethrough: cell.strikethrough(),
                concealed: cell.concealed(),
            };
            let at_cursor = row == cursor_row && col == cursor_col;
            if at_cursor && show_cursor {
                cursor_index = Some(cells.len());
                if !overlay.preedit.is_empty() {
                    cells.push((
                        overlay.preedit,
                        Style {
                            fg: Some(palette.preedit),
                            underline: 1,
                            ..Style::default()
                        },
                    ));
                } else {
                    cursor = Some(Cursor {
                        row,
                        col,
                        cells: if cell.is_wide() && col + 1 < cols {
                            2
                        } else {
                            1
                        },
                        style: overlay.cursor_style,
                    });
                    if shape == CursorShape::Block {
                        style.fg = Some(palette.background);
                        style.bg = Some(palette.cursor);
                    }
                }
            }
            let contents = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            cells.push((contents, style));
        }
        // Trailing blanks without a background or decoration carry no information.
        let keep = cells
            .iter()
            .rposition(|(text, style)| *text != " " || style.bg.is_some() || style.has_decoration())
            .map_or(0, |index| index + 1)
            .max(cursor_index.map_or(0, |index| index + 1));

        if row > 0 {
            out.text.push('\n');
        }
        let mut run: Option<(usize, Style)> = None;
        for (text, style) in &cells[..keep] {
            match run {
                Some((_, current)) if current == *style => {}
                _ => {
                    if let Some((start, current)) = run.take() {
                        if let Some(span) = current.span(start, out.text.len(), palette) {
                            out.spans.push(span);
                        }
                        current.write_decorations(
                            start,
                            out.text.len(),
                            palette,
                            &mut out.decorations,
                        );
                    }
                    run = Some((out.text.len(), *style));
                }
            }
            out.text.push_str(text);
        }
        if let Some((start, current)) = run {
            if let Some(span) = current.span(start, out.text.len(), palette) {
                out.spans.push(span);
            }
            current.write_decorations(start, out.text.len(), palette, &mut out.decorations);
        }
    }
    out.cursor = cursor;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(bytes: &[u8]) -> vt100::Parser {
        let mut parser = vt100::Parser::new(4.try_into().unwrap(), 20.try_into().unwrap(), 10);
        parser.process(bytes);
        parser
    }

    #[test]
    fn plain_text_has_no_spans_and_trims_trailing_blanks() {
        let parser = screen(b"hello\r\nworld");
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert_eq!(rendered.text, "hello\nworld\n\n");
        assert!(rendered.spans.is_empty());
    }

    #[test]
    fn colors_become_spans_over_the_right_bytes() {
        let parser = screen(b"a\x1b[31mred\x1b[0m b");
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert!(rendered.text.starts_with("ared b"));
        assert_eq!(rendered.spans.len(), 1);
        assert_eq!((rendered.spans[0].start, rendered.spans[0].end), (1, 4));
        assert_eq!(rendered.spans[0].color, Some(Color::srgb(ANSI[1])));
    }

    #[test]
    fn strike_and_conceal_render_and_clear_independently() {
        let parser = screen(b"a\x1b[9mb\x1b[8;4:3mc\x1b[29;28;24md");
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert!(rendered.text.starts_with("abcd"));

        assert_eq!(rendered.decorations.len(), 1);
        let strike = rendered.decorations[0];
        assert_eq!(strike.range(), 1..2);
        assert_eq!(
            strike.decoration_line(),
            rune::DecorationLine::Strikethrough
        );
        assert_eq!(strike.decoration_style(), DecorationStyle::Solid);

        assert_eq!(rendered.spans.len(), 1);
        let concealed = &rendered.spans[0];
        assert_eq!((concealed.start, concealed.end), (2, 3));
        assert_eq!(concealed.color, Some(Color::srgba(0)));
        assert!(concealed.underline.is_none());
    }

    #[test]
    fn underline_variants_render_with_their_exact_styles() {
        let parser = screen(b"\x1b[4mx");
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert_eq!(rendered.spans.len(), 1);
        assert!(rendered.spans[0].underline.is_some());
        assert!(rendered.decorations.is_empty());

        for (params, expected) in [
            ("4:2", DecorationStyle::Double),
            ("4:3", DecorationStyle::Wavy),
            ("4:4", DecorationStyle::Dotted),
            ("4:5", DecorationStyle::Dashed),
        ] {
            let parser = screen(format!("\x1b[{params}mx").as_bytes());
            let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
            assert!(rendered.spans.is_empty(), "SGR {params}");
            assert_eq!(rendered.decorations.len(), 1, "SGR {params}");
            let underline = rendered.decorations[0];
            assert_eq!(underline.range(), 0..1, "SGR {params}");
            assert_eq!(underline.decoration_line(), rune::DecorationLine::Underline);
            assert_eq!(underline.decoration_style(), expected, "SGR {params}");
        }
    }

    #[test]
    fn decorated_trailing_blanks_are_retained() {
        let parser = screen(b"x\x1b[4:5m ");
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert!(rendered.text.starts_with("x "));
        assert_eq!(rendered.decorations.len(), 1);
        assert_eq!(rendered.decorations[0].range(), 1..2);
    }

    #[test]
    fn cursor_is_drawn_after_the_prompt() {
        let parser = screen(b"$ ");
        let overlay = Overlay {
            cursor: true,
            ..Overlay::default()
        };
        let rendered = render(parser.screen(), &Palette::default(), overlay);
        assert!(rendered.text.starts_with("$  "));
        let span = &rendered.spans[0];
        assert_eq!((span.start, span.end), (2, 3));
        assert_eq!(span.bg, Some(Color::srgb(Palette::default().cursor)));
    }

    #[test]
    fn decscusr_styles_select_shape_and_blinking() {
        use vt100::CursorStyle as Style;
        let cases = [
            (0, Style::Default, CursorShape::Block, true),
            (1, Style::BlinkBlock, CursorShape::Block, true),
            (2, Style::SteadyBlock, CursorShape::Block, false),
            (3, Style::BlinkUnderline, CursorShape::Underline, true),
            (4, Style::SteadyUnderline, CursorShape::Underline, false),
            (5, Style::BlinkVerticalBar, CursorShape::Bar, true),
            (6, Style::SteadyVerticalBar, CursorShape::Bar, false),
        ];
        for (parameter, style, shape, blinking) in cases {
            let parser = screen(format!("\x1b[{parameter} q").as_bytes());
            assert_eq!(parser.screen().cursor_style(), style);
            assert_eq!(cursor_shape(style), shape);
            assert_eq!(cursor_blinks(style), blinking);
        }
    }

    #[test]
    fn beam_and_underline_have_rune_geometry_without_block_inversion() {
        let parser = screen(b"x\x1b[4 q");
        let rendered = render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                cursor: true,
                cursor_style: parser.screen().cursor_style(),
                ..Overlay::default()
            },
        );
        assert!(rendered.spans.is_empty());
        let cursor = rendered.cursor.unwrap();
        assert_eq!(cursor.shape(), CursorShape::Underline);
        assert_eq!(cursor.rect(10.0, 20.0), [10.0, 18.0, 10.0, 2.0]);

        let parser = screen(b"x\x1b[6 q");
        let rendered = render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                cursor: true,
                cursor_style: parser.screen().cursor_style(),
                ..Overlay::default()
            },
        );
        assert!(rendered.spans.is_empty());
        assert_eq!(
            rendered.cursor.unwrap().rect(10.0, 20.0),
            [10.0, 0.0, 2.0, 20.0]
        );
    }

    #[test]
    fn underline_covers_a_wide_character_and_stays_inside_the_right_edge() {
        let parser = screen("你\x1b[H\x1b[4 q".as_bytes());
        let rendered = render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                cursor: true,
                cursor_style: parser.screen().cursor_style(),
                ..Overlay::default()
            },
        );
        let cursor = rendered.cursor.unwrap();
        assert_eq!(cursor.cells, 2);
        assert_eq!(cursor.rect(10.0, 20.0), [0.0, 18.0, 20.0, 2.0]);

        let parser = screen(b"                    \x1b[6 q");
        let rendered = render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                cursor: true,
                cursor_style: parser.screen().cursor_style(),
                ..Overlay::default()
            },
        );
        assert_eq!(rendered.cursor.unwrap().col, 19);
    }

    #[test]
    fn preedit_is_inserted_at_the_cursor() {
        let parser = screen(b"$ ");
        let overlay = Overlay {
            cursor: true,
            preedit: "中文",
            ..Overlay::default()
        };
        let rendered = render(parser.screen(), &Palette::default(), overlay);
        assert!(rendered.text.starts_with("$ 中文"));
        assert!(rendered.spans[0].underline.is_some());
        assert!(rendered.cursor.is_none());
    }

    #[test]
    fn wide_characters_take_one_text_slot() {
        let parser = screen("你好x".as_bytes());
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert!(rendered.text.starts_with("你好x"));
    }

    #[test]
    fn selection_and_search_are_highlighted() {
        let parser = screen(b"find me here\r\nand me");
        let palette = Palette::default();
        let overlay = Overlay {
            selection: Some(((0, 5), (0, 6))),
            ..Overlay::default()
        };
        let rendered = render(parser.screen(), &palette, overlay);
        let span = &rendered.spans[0];
        assert_eq!((span.start, span.end), (5, 7));
        assert_eq!(span.bg, Some(Color::srgb(palette.selection)));

        let overlay = Overlay {
            search: "ME",
            ..Overlay::default()
        };
        let rendered = render(parser.screen(), &palette, overlay);
        let hits: Vec<&str> = rendered
            .spans
            .iter()
            .map(|span| &rendered.text[span.start as usize..span.end as usize])
            .collect();
        assert_eq!(hits, ["me", "me"]);
    }

    #[test]
    fn search_matches_wide_characters_by_cell() {
        let parser = screen("你好x".as_bytes());
        let mut highlighted = [false; 20];
        match_columns(
            parser.screen(),
            0,
            &['好', 'x'],
            &mut Vec::new(),
            &mut highlighted,
        );
        assert_eq!(&highlighted[..5], &[false, false, true, false, true]);
    }

    #[test]
    #[ignore = "release-mode render baseline"]
    fn perf_render() {
        let mut parser = vt100::Parser::new(40.try_into().unwrap(), 120.try_into().unwrap(), 1000);
        let line = format!("\x1b[32mINFO\x1b[0m 任务 {}\r\n", "output=42 ".repeat(10));
        parser.process(line.repeat(80).as_bytes());
        for search in ["", "output"] {
            let mut times = Vec::with_capacity(500);
            for _ in 0..500 {
                let start = std::time::Instant::now();
                let out = render(
                    parser.screen(),
                    &Palette::default(),
                    Overlay {
                        search,
                        ..Overlay::default()
                    },
                );
                std::hint::black_box(out);
                times.push(start.elapsed().as_nanos());
            }
            times.sort_unstable();
            eprintln!(
                "render 120x40 search={search:?} n=500 p50={}µs p95={}µs",
                times[250] / 1000,
                times[475] / 1000
            );
        }
    }

    #[test]
    fn indexed_palette_covers_cube_and_grays() {
        assert_eq!(indexed(16, &ANSI), 0x000000);
        assert_eq!(indexed(231, &ANSI), 0xffffff);
        assert_eq!(indexed(232, &ANSI), 0x080808);
    }
}
