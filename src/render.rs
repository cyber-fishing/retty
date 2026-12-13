//! Turns a parsed VT screen into styled text for Rune.
//!
//! Each terminal row becomes one line of a single monospace text element. Colors, bold, italic,
//! underline, inverse video and the cursor are expressed as byte-range [`Span`]s over that text.

use rune::{Color, Span};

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
        Self::theme(true, false, 0x8cb5ff)
    }
}

impl Palette {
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
            foreground: color(0xe3e4e9, 0x222632, 0xe6e4da),
            background: color(0x101114, 0xffffff, 0x0d1110),
            cursor,
            preedit: color(0x94bdfe, 0x20559d, 0x8fb8de),
            selection: color(0x364861, 0xc8defe, 0x3a4f63),
            search: color(0x735425, 0xffdf91, 0x775823),
            ansi: if dark { &ANSI } else { &LIGHT_ANSI },
        }
    }
}

/// The 16 ANSI colors, tuned to sit on Retty's dark background.
const ANSI: [u32; 16] = [
    0x1d2321, 0xe06c66, 0x8fc28b, 0xe2c27a, 0x6fa3d9, 0xc493d6, 0x6cc4bf, 0xc9c7bd, //
    0x5a6460, 0xff8a80, 0xb3e0a6, 0xf5d991, 0x93c2f2, 0xdcb3ea, 0x92dfd8, 0xf4f2e8,
];

const LIGHT_ANSI: [u32; 16] = [
    0x1a1d24, 0xb42a37, 0x18723e, 0x885800, 0x245cb0, 0x853ba0, 0x08727d, 0x616775, 0x686e7d,
    0xc7343a, 0x278348, 0x986007, 0x2e66cf, 0x924bbd, 0x127888, 0x333a48,
];

/// Only the first 16 indexed colors depend on the theme.
fn indexed(index: u8, ansi: &[u32; 16]) -> u32 {
    match index {
        0..=15 => ansi[index as usize],
        16..=231 => {
            let i = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + u32::from(v) * 40 };
            (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
        }
        232..=255 => {
            let v = 8 + u32::from(index - 232) * 10;
            (v << 16) | (v << 8) | v
        }
    }
}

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
    underline: bool,
}

impl Style {
    fn is_plain(&self) -> bool {
        *self == Style::default()
    }

    fn span(&self, start: usize, end: usize, palette: &Palette) -> Span {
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
        if self.underline {
            span = span.underline(Color::srgb(self.fg.unwrap_or(palette.foreground)));
        }
        span
    }
}

/// Styled text ready for `text(..).spans(..)`.
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    pub text: String,
    pub spans: Vec<Span>,
}

/// A cell position in the viewport. Rows may lie outside it for selections that scroll away.
pub type Point = (i32, u16);

/// What to draw besides the screen itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct Overlay<'a> {
    /// Draw a block cursor at the screen's cursor position.
    pub cursor: bool,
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
    let show_cursor = overlay.cursor && !screen.hide_cursor() && screen.scrollback() == 0;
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
                underline: cell.underline(),
            };
            let at_cursor = row == cursor_row && col == cursor_col;
            if at_cursor && show_cursor && !overlay.preedit.is_empty() {
                cursor_index = Some(cells.len());
                cells.push((
                    overlay.preedit,
                    Style {
                        fg: Some(palette.preedit),
                        underline: true,
                        ..Style::default()
                    },
                ));
            }
            if at_cursor && show_cursor && overlay.preedit.is_empty() {
                cursor_index = Some(cells.len());
                style.fg = Some(palette.background);
                style.bg = Some(palette.cursor);
            }
            let contents = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            cells.push((contents, style));
        }
        if row == cursor_row && show_cursor && cursor_col >= cols {
            cursor_index = Some(cells.len());
            cells.push((
                " ",
                Style {
                    fg: Some(palette.background),
                    bg: Some(palette.cursor),
                    ..Style::default()
                },
            ));
        }

        // Trailing blanks without a background carry no information.
        let keep = cells
            .iter()
            .rposition(|(text, style)| *text != " " || style.bg.is_some())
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
                    if let Some((start, current)) = run.take()
                        && !current.is_plain()
                    {
                        out.spans.push(current.span(start, out.text.len(), palette));
                    }
                    run = Some((out.text.len(), *style));
                }
            }
            out.text.push_str(text);
        }
        if let Some((start, current)) = run
            && !current.is_plain()
        {
            out.spans.push(current.span(start, out.text.len(), palette));
        }
    }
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
