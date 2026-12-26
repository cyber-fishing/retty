//! Turns a parsed VT screen into styled text for Rune.
//!
//! Each terminal row becomes one line of a single monospace text element. Colors, bold, italic,
//! underline, inverse video and the cursor are expressed as byte-range [`Span`]s over that text.

mod preedit;

use preedit::Mark;
#[cfg(test)]
use rune::SpanStyle;
use rune::{Color, DecorationStyle, GridRow, Span, TextDecoration, TextStyle};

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

fn resolve(color: retty_vt::Color, palette: &Palette) -> Option<u32> {
    match color {
        retty_vt::Color::Default => None,
        retty_vt::Color::Idx(index) => Some(indexed(index, palette.ansi)),
        retty_vt::Color::Rgb(r, g, b) => {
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
        if self.fg.is_none() && !self.bold && !self.italic && !solid_underline && !self.concealed {
            return None;
        }

        let mut span = Span::new(start, end);
        if let Some(fg) = self.fg {
            span = span.color(Color::srgb(fg));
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

/// A horizontal run of terminal cells sharing one resolved background color.
///
/// Unlike a text-span background, this covers the complete terminal row height and is not tied to
/// font metrics. Adjacent runs derive their shared edge from the same cell coordinate.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellBackground {
    pub row: u16,
    pub col: u16,
    pub cells: u16,
    pub color: u32,
}

#[cfg(test)]
impl CellBackground {
    pub fn rect(self, cell_width: f32, line_height: f32) -> [f32; 4] {
        [
            f32::from(self.col) * cell_width,
            f32::from(self.row) * line_height,
            f32::from(self.cells) * cell_width,
            line_height,
        ]
    }
}

#[cfg(test)]
fn push_background(
    backgrounds: &mut Vec<CellBackground>,
    row: u16,
    col: u16,
    cells: u16,
    color: u32,
) {
    if let Some(last) = backgrounds.last_mut()
        && last.row == row
        && last.col + last.cells == col
        && last.color == color
    {
        last.cells += cells;
        return;
    }
    backgrounds.push(CellBackground {
        row,
        col,
        cells,
        color,
    });
}

/// Styled text and cell-precise backgrounds ready for a terminal canvas and text element.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    pub text: String,
    pub spans: Vec<Span>,
    pub span_styles: Vec<SpanStyle>,
    pub decorations: Vec<TextDecoration>,
    /// Draw these in one square-cornered canvas below the glyphs.
    pub backgrounds: Vec<CellBackground>,
    /// Geometry for cursor shapes that cannot be represented by a text span.
    pub cursor: Option<Cursor>,
    /// Visible insertion point in the IME composition. At the right edge, col can equal cols.
    pub preedit_caret: Option<(u16, u16)>,
    /// Temporary vertical offset of the screen under a multiline composition.
    pub row_shift: u16,
}

#[cfg(test)]
impl Rendered {
    /// Batches every horizontal run into one Rune shape. `Shape::rect` uses the same window-space
    /// device-pixel snapping as ordinary box fills, so shared row and column edges meet exactly.
    pub fn background_shape(&self, cell_width: f32, line_height: f32) -> rune::Shape {
        let mut shape = rune::Shape::with_capacity(self.backgrounds.len());
        for background in &self.backgrounds {
            shape = shape.rect(
                background.rect(cell_width, line_height),
                Color::srgb(background.color),
            );
        }
        shape
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

pub fn cursor_shape(style: retty_vt::CursorStyle) -> CursorShape {
    use retty_vt::CursorStyle as Style;
    match style {
        Style::Default | Style::BlinkBlock | Style::SteadyBlock => CursorShape::Block,
        Style::BlinkUnderline | Style::SteadyUnderline => CursorShape::Underline,
        Style::BlinkVerticalBar | Style::SteadyVerticalBar => CursorShape::Bar,
    }
}

pub fn cursor_blinks(style: retty_vt::CursorStyle) -> bool {
    use retty_vt::CursorStyle as Style;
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
    pub style: retty_vt::CursorStyle,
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
    /// When true, the block cursor fill is rendered by Rune's animated cursor layer
    /// instead of a static grid cell background.
    pub cursor_layer: bool,
    /// Invert foreground ink on the block cursor cell while the animated cursor is bright.
    pub cursor_invert: bool,
    /// DECSCUSR style requested by the program.
    pub cursor_style: retty_vt::CursorStyle,
    /// Uncommitted input-method text, drawn at the cursor.
    pub preedit: &'a str,
    pub preedit_cursor: Option<usize>,
    /// Selected cells from start to end inclusive, in reading order.
    pub selection: Option<(Point, Point)>,
    /// A transient OSC 133 command-block location, without changing the real selection.
    pub command: Option<(Point, Point)>,
    /// Highlight every case-insensitive occurrence of this text.
    pub search: &'a str,
    /// Per-glyph letter spacing (in logical points) applied to wide CJK cells so each spans
    /// exactly `2.0 * cell_width` instead of drifting at the fallback CJK font's natural advance.
    #[cfg_attr(not(test), allow(dead_code))]
    pub wide_letter_spacing: f32,
    /// Measured monospace single-cell advance in logical points, used to pad bundled single-cell
    /// glyphs whose Unicode display width is 2 (such as `⚡`, `｛`, `｝`) to `2.0 * cell_width`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub cell_width: f32,
}

#[cfg(test)]
fn selected(selection: Option<(Point, Point)>, row: i32, col: u16) -> bool {
    selection.is_some_and(|(start, end)| (row, col) >= start && (row, col) <= end)
}

/// A lowercase character can span multiple bytes or originate in a wide
/// cell. Track its column while matching and reuse scratch space across rows.
fn match_columns(
    screen: &retty_vt::Screen,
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

/// Cursor cell shared by cursor painting and the IME candidate anchor.
/// A pending wrap stays in the last cell, and a cursor on the second half of a
/// wide grapheme is painted at its base cell.
pub fn cursor_cell(screen: &retty_vt::Screen) -> (u16, u16) {
    let (cursor_row, cursor_col) = screen.cursor_position();
    let cursor_col = cursor_col.min(screen.size().1.get() - 1);
    let cursor_col = if screen
        .cell(cursor_row, cursor_col)
        .is_some_and(|cell| cell.is_wide_continuation())
    {
        cursor_col.saturating_sub(1)
    } else {
        cursor_col
    };
    (cursor_row, cursor_col)
}

enum RenderCell<'a> {
    Cell(retty_vt::Cell),
    Literal(&'a str, #[cfg_attr(not(test), allow(dead_code))] u16),
}

impl RenderCell<'_> {
    fn as_str(&self) -> &str {
        match self {
            Self::Cell(cell) if cell.has_contents() => cell.contents(),
            Self::Cell(_) => " ",
            Self::Literal(text, _) => text,
        }
    }

    #[cfg(test)]
    fn wide_spacing(&self, overlay: &Overlay<'_>) -> Option<f32> {
        let text = match self {
            Self::Cell(cell) if cell.is_wide() => cell.contents(),
            Self::Literal(text, 2) => *text,
            _ => return None,
        };
        let mut chars = text.chars();
        let ch = chars.next()?;
        let has_vs16 = chars.any(|c| c == '\u{FE0F}');
        // East Asian Wide/Fullwidth codepoints present directly in bundled JetBrainsMonoNL
        // render at `1.0 * cell_width` unless VS16 selects a color emoji fallback; pad them
        // by one full cell so the following glyphs stay locked to the terminal column grid.
        if !has_vs16 && matches!(ch, '\u{26A1}' | '\u{FE62}' | '\u{FF5B}' | '\u{FF5D}') {
            return (overlay.cell_width.is_finite() && overlay.cell_width > 0.05)
                .then_some(overlay.cell_width);
        }
        if !overlay.wide_letter_spacing.is_finite() || overlay.wide_letter_spacing.abs() <= 0.05 {
            return None;
        }
        matches!(
            ch,
            '\u{1100}'..='\u{115F}'
                | '\u{2E80}'..='\u{303E}'
                | '\u{3040}'..='\u{33FF}'
                | '\u{3400}'..='\u{4DBF}'
                | '\u{4E00}'..='\u{9FFF}'
                | '\u{A000}'..='\u{A4CF}'
                | '\u{A960}'..='\u{A97F}'
                | '\u{AC00}'..='\u{D7A3}'
                | '\u{F900}'..='\u{FAFF}'
                | '\u{FE10}'..='\u{FE19}'
                | '\u{FE30}'..='\u{FE6F}'
                | '\u{FF01}'..='\u{FF60}'
                | '\u{FFE0}'..='\u{FFE6}'
                | '\u{20000}'..='\u{3FFFF}'
        )
        .then_some(overlay.wide_letter_spacing)
    }
}

/// Renders the visible viewport of `screen` (honoring its scrollback offset).
#[cfg(test)]
pub fn render(screen: &retty_vt::Screen, palette: &Palette, overlay: Overlay<'_>) -> Rendered {
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let (cursor_row, cursor_col) = cursor_cell(screen);
    let layout = preedit::Layout::new(screen, overlay.preedit, overlay.preedit_cursor);
    let show_cursor = overlay.cursor
        && layout.caret.is_none()
        && !screen.hide_cursor()
        && screen.scrollback() == 0;
    let shape = cursor_shape(overlay.cursor_style);
    let mut cursor = None;
    let mut out = Rendered {
        preedit_caret: layout.caret,
        row_shift: layout.shift,
        ..Rendered::default()
    };
    let mut cells: Vec<(RenderCell<'_>, Style)> = Vec::with_capacity(cols as usize);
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
        let source = row.saturating_add(layout.shift);
        let marks = layout.line(row);
        if !needle.is_empty() && source < rows {
            match_columns(screen, source, &needle, &mut chars, &mut matches);
        }
        for col in 0..cols {
            // Replace only the grid cells occupied by the composition. Cells
            // after it keep their column and the VT screen remains untouched.
            match marks.get(usize::from(col)) {
                Some(Mark::Text(text, width)) => {
                    cells.push((
                        RenderCell::Literal(text, *width),
                        Style {
                            fg: Some(palette.preedit),
                            underline: 1,
                            ..Style::default()
                        },
                    ));
                    continue;
                }
                Some(Mark::Continuation) => continue,
                Some(Mark::Blank) => {
                    cells.push((RenderCell::Literal(" ", 1), Style::default()));
                    continue;
                }
                Some(Mark::Unmarked) | None => {}
            }
            let Some(cell) = screen.cell(source, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                // A one-cell preedit may cover only the left half of a wide
                // terminal glyph. Leave a blank under its former right half.
                if usize::from(col) == marks.len()
                    && matches!(marks.last(), Some(Mark::Text(..) | Mark::Continuation))
                {
                    cells.push((RenderCell::Literal(" ", 1), Style::default()));
                }
                continue;
            }
            let mut fg = resolve(cell.fgcolor(), palette);
            let mut bg = resolve(cell.bgcolor(), palette);
            if cell.bold()
                && let retty_vt::Color::Idx(index @ 0..=7) = cell.fgcolor()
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
            if selected(
                overlay.selection.or(overlay.command),
                i32::from(source),
                col,
            ) {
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
                    if !overlay.cursor_layer {
                        style.fg = Some(palette.background);
                        style.bg = Some(palette.cursor);
                    } else if overlay.cursor_invert {
                        style.fg = Some(palette.background);
                    }
                }
            }
            let width = if cell.is_wide() && col + 1 < cols {
                2
            } else {
                1
            };
            if let Some(bg) = style.bg {
                push_background(&mut out.backgrounds, row, col, width, bg);
            }
            cells.push((RenderCell::Cell(cell), style));
        }
        // Trailing blanks without a background or decoration carry no information.
        let keep = cells
            .iter()
            .rposition(|(text, style)| {
                text.as_str() != " " || style.bg.is_some() || style.has_decoration()
            })
            .map_or(0, |index| index + 1)
            .max(cursor_index.map_or(0, |index| index + 1));

        if row > 0 {
            out.text.push('\n');
        }
        let mut run: Option<(usize, Style)> = None;
        let mut wide_run: Option<(usize, f32)> = None;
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
            match (wide_run, text.wide_spacing(&overlay)) {
                (Some((_, active)), Some(spacing)) if (active - spacing).abs() <= 0.001 => {}
                (prev, next) => {
                    if let Some((start, spacing)) = prev {
                        out.span_styles
                            .push(SpanStyle::new(start, out.text.len()).letter_spacing(spacing));
                    }
                    wide_run = next.map(|spacing| (out.text.len(), spacing));
                }
            }
            out.text.push_str(text.as_str());
        }
        if let Some((start, current)) = run {
            if let Some(span) = current.span(start, out.text.len(), palette) {
                out.spans.push(span);
            }
            current.write_decorations(start, out.text.len(), palette, &mut out.decorations);
        }
        if let Some((start, spacing)) = wide_run {
            out.span_styles
                .push(SpanStyle::new(start, out.text.len()).letter_spacing(spacing));
        }
    }
    out.cursor = cursor;
    out
}

/// Per-pane memoized `rune::GridRow` cache so unchanged rows and 1-line scrolls reuse
/// the same `Rc<GridRow>` (keeping Rune's shaped layout and GPU draw instances intact).
#[derive(Default)]
pub struct GridRenderCache {
    style_sig: [u64; 9],
    rows: Vec<(u64, std::rc::Rc<GridRow>)>,
}

/// Output of [`render_grid`] ready to mount in `rune::grid`.
pub struct RenderedGrid {
    pub rows: Vec<std::rc::Rc<GridRow>>,
    pub cursor: Option<Cursor>,
    pub preedit_caret: Option<(u16, u16)>,
    pub row_shift: u16,
    pub blank: bool,
}

#[inline]
fn hash_u64(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0000_0100_0000_01b3);
}

#[inline]
fn hash_str(h: &mut u64, s: &str) {
    for &b in s.as_bytes() {
        hash_u64(h, u64::from(b));
    }
    hash_u64(h, 0xff);
}

fn is_pinned_special_width(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    let has_vs16 = chars.any(|c| c == '\u{FE0F}');
    !has_vs16 && matches!(ch, '\u{26A1}' | '\u{FE62}' | '\u{FF5B}' | '\u{FF5D}')
}

fn write_cell_style_decorations(
    style: &Style,
    start: usize,
    end: usize,
    palette: &Palette,
    decorations: &mut Vec<TextDecoration>,
) {
    style.write_decorations(start, end, palette, decorations);
}

fn pinned_text_style(base: TextStyle, style: &Style) -> TextStyle {
    let mut out = base;
    if style.bold {
        out.weight = 700.0;
    }
    if style.italic {
        out = out.italic();
    }
    out
}

fn push_pinned_cell(
    grid_row: GridRow,
    col: u16,
    width: u16,
    text: &str,
    style: &Style,
    base_font: TextStyle,
    palette: &Palette,
) -> GridRow {
    let fg = if style.concealed {
        Color::srgba(0)
    } else {
        Color::srgb(style.fg.unwrap_or(palette.foreground))
    };
    let mut row = grid_row.cell(col, width, text, pinned_text_style(base_font, style), fg);
    if !style.concealed {
        let len = text.len();
        let color = Color::srgb(style.fg.unwrap_or(palette.foreground));
        let underline = match style.underline {
            1 => Some(DecorationStyle::Solid),
            2 => Some(DecorationStyle::Double),
            3 => Some(DecorationStyle::Wavy),
            4 => Some(DecorationStyle::Dotted),
            5 => Some(DecorationStyle::Dashed),
            _ => None,
        };
        if let Some(ds) = underline {
            row = row.cell_decoration(
                col,
                TextDecoration::underline(0..len).style(ds).color(color),
            );
        }
        if style.strikethrough {
            row = row.cell_decoration(col, TextDecoration::strikethrough(0..len).color(color));
        }
    }
    row
}

fn selection_cols_for_row(
    selection: Option<(Point, Point)>,
    row: i32,
    cols: u16,
) -> Option<(u16, u16)> {
    let (start, end) = selection?;
    if row < start.0 || row > end.0 {
        return None;
    }
    let from = if row == start.0 { start.1 } else { 0 };
    let to = if row == end.0 {
        end.1.min(cols.saturating_sub(1))
    } else {
        cols.saturating_sub(1)
    };
    (from <= to).then_some((from, to))
}

/// Renders the visible viewport of `screen` as memoized `rune::GridRow` entries.
pub fn render_grid(
    screen: &retty_vt::Screen,
    palette: &Palette,
    font: TextStyle,
    overlay: Overlay<'_>,
    cache: &mut GridRenderCache,
) -> RenderedGrid {
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let style_sig = [
        u64::from(palette.foreground),
        u64::from(palette.background),
        u64::from(palette.cursor),
        u64::from(palette.preedit),
        u64::from(palette.selection),
        u64::from(palette.search),
        palette.ansi.as_ptr() as u64,
        (u64::from(font.size.to_bits()) << 32) | u64::from(font.line_height.to_bits()),
        u64::from(cols),
    ];
    if cache.style_sig != style_sig {
        cache.style_sig = style_sig;
        cache.rows.clear();
    }
    let (cursor_row, cursor_col) = cursor_cell(screen);
    let layout = preedit::Layout::new(screen, overlay.preedit, overlay.preedit_cursor);
    let show_cursor = overlay.cursor
        && layout.caret.is_none()
        && !screen.hide_cursor()
        && screen.scrollback() == 0;
    let shape = cursor_shape(overlay.cursor_style);
    let active_selection = overlay.selection.or(overlay.command);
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
    let mut cells: Vec<(RenderCell<'_>, Style, u16, u16)> = Vec::with_capacity(cols as usize);
    let mut cursor = None;
    let mut blank = true;
    let prev_rows = std::mem::take(&mut cache.rows);
    let mut next_rows = Vec::with_capacity(usize::from(rows));
    let mut out_rows = Vec::with_capacity(usize::from(rows));

    for row in 0..rows {
        let source = row.saturating_add(layout.shift);
        let marks = layout.line(row);
        let has_preedit = marks.iter().any(|m| !matches!(m, Mark::Unmarked));
        let sel_span = selection_cols_for_row(active_selection, i32::from(source), cols);
        let cursor_on_row = show_cursor && row == cursor_row;

        if cursor_on_row {
            let cells_wide = if screen
                .cell(source, cursor_col)
                .is_some_and(|c| c.is_wide() && cursor_col + 1 < cols)
            {
                2
            } else {
                1
            };
            cursor = Some(Cursor {
                row,
                col: cursor_col,
                cells: cells_wide,
                style: overlay.cursor_style,
            });
        }

        let mut key = 0xcbf2_9ce4_8422_2325_u64;
        let row_hash = if source < rows {
            screen.visible_row_hash(source)
        } else {
            0
        };
        hash_u64(&mut key, row_hash);
        if cursor_on_row {
            hash_u64(&mut key, 0x01);
            hash_u64(&mut key, u64::from(cursor_col));
            hash_u64(&mut key, shape as u64);
            hash_u64(
                &mut key,
                u64::from(overlay.cursor_layer) | (u64::from(overlay.cursor_invert) << 1),
            );
        }
        if let Some((from, to)) = sel_span {
            hash_u64(&mut key, 0x02);
            hash_u64(&mut key, (u64::from(from) << 16) | u64::from(to));
        }
        if has_preedit {
            hash_u64(&mut key, 0x03);
            hash_str(&mut key, overlay.preedit);
            hash_u64(
                &mut key,
                overlay.preedit_cursor.unwrap_or(usize::MAX) as u64,
            );
            hash_u64(&mut key, u64::from(row));
        }
        if !needle.is_empty() && source < rows {
            hash_u64(&mut key, 0x04);
            hash_str(&mut key, overlay.search);
        }

        let cached = prev_rows
            .get(usize::from(row))
            .filter(|(k, _)| *k == key)
            .or_else(|| {
                prev_rows
                    .get(usize::from(row) + 1)
                    .filter(|(k, _)| *k == key)
            })
            .or_else(|| prev_rows.iter().find(|(k, _)| *k == key));

        if let Some((_, rc)) = cached {
            if blank && (!rc.text().trim().is_empty() || rc.cell_count() > 0 || rc.fill_count() > 0)
            {
                blank = false;
            }
            next_rows.push((key, std::rc::Rc::clone(rc)));
            out_rows.push(std::rc::Rc::clone(rc));
            continue;
        }

        cells.clear();
        if !needle.is_empty() && source < rows {
            match_columns(screen, source, &needle, &mut chars, &mut matches);
        }
        let mut cursor_index = None;
        let mut fills: Vec<(u16, u16, u32)> = Vec::new();
        for col in 0..cols {
            match marks.get(usize::from(col)) {
                Some(Mark::Text(text, width)) => {
                    cells.push((
                        RenderCell::Literal(text, *width),
                        Style {
                            fg: Some(palette.preedit),
                            underline: 1,
                            ..Style::default()
                        },
                        col,
                        *width,
                    ));
                    continue;
                }
                Some(Mark::Continuation) => continue,
                Some(Mark::Blank) => {
                    cells.push((RenderCell::Literal(" ", 1), Style::default(), col, 1));
                    continue;
                }
                Some(Mark::Unmarked) | None => {}
            }
            let Some(cell) = screen.cell(source, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                if usize::from(col) == marks.len()
                    && matches!(marks.last(), Some(Mark::Text(..) | Mark::Continuation))
                {
                    cells.push((RenderCell::Literal(" ", 1), Style::default(), col, 1));
                }
                continue;
            }
            let mut fg = resolve(cell.fgcolor(), palette);
            let mut bg = resolve(cell.bgcolor(), palette);
            if cell.bold()
                && let retty_vt::Color::Idx(index @ 0..=7) = cell.fgcolor()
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
            if sel_span.is_some_and(|(from, to)| col >= from && col <= to) {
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
            let width = if cell.is_wide() && col + 1 < cols {
                2
            } else {
                1
            };
            let at_cursor = cursor_on_row && col == cursor_col;
            if at_cursor {
                cursor_index = Some(cells.len());
                if shape == CursorShape::Block {
                    if !overlay.cursor_layer {
                        style.fg = Some(palette.background);
                        style.bg = Some(palette.cursor);
                    } else {
                        // Let the animated cursor element below `rune::grid` show through.
                        style.bg = None;
                        if overlay.cursor_invert {
                            style.fg = Some(palette.background);
                        }
                    }
                }
            }
            if let Some(bg) = style.bg {
                if let Some(last) = fills.last_mut()
                    && last.1 == col
                    && last.2 == bg
                {
                    last.1 = col + width;
                } else {
                    fills.push((col, col + width, bg));
                }
            }
            cells.push((RenderCell::Cell(cell), style, col, width));
        }

        let keep = cells
            .iter()
            .rposition(|(text, style, _, _)| {
                text.as_str() != " " || style.bg.is_some() || style.has_decoration()
            })
            .map_or(0, |index| index + 1)
            .max(cursor_index.map_or(0, |index| index + 1));

        let mut line_text = String::with_capacity(usize::from(cols));
        let mut spans = Vec::new();
        let mut decorations = Vec::new();
        let mut pinned: Vec<(u16, u16, &str, Style)> = Vec::new();
        let mut run: Option<(usize, Style)> = None;

        for (cell_ref, style, col, width) in &cells[..keep] {
            let text = cell_ref.as_str();
            let pin = *width == 2 || !text.is_ascii() || is_pinned_special_width(text);
            if pin {
                if let Some((start, current)) = run.take() {
                    if let Some(span) = current.span(start, line_text.len(), palette) {
                        spans.push(span);
                    }
                    write_cell_style_decorations(
                        &current,
                        start,
                        line_text.len(),
                        palette,
                        &mut decorations,
                    );
                }
                for _ in 0..*width {
                    line_text.push(' ');
                }
                pinned.push((*col, *width, text, *style));
            } else {
                match run {
                    Some((_, current)) if current == *style => {}
                    _ => {
                        if let Some((start, current)) = run.take() {
                            if let Some(span) = current.span(start, line_text.len(), palette) {
                                spans.push(span);
                            }
                            write_cell_style_decorations(
                                &current,
                                start,
                                line_text.len(),
                                palette,
                                &mut decorations,
                            );
                        }
                        run = Some((line_text.len(), *style));
                    }
                }
                line_text.push_str(text);
            }
        }
        if let Some((start, current)) = run {
            if let Some(span) = current.span(start, line_text.len(), palette) {
                spans.push(span);
            }
            write_cell_style_decorations(
                &current,
                start,
                line_text.len(),
                palette,
                &mut decorations,
            );
        }

        let wraps = source < rows && screen.row_wrapped(source);
        let mut grid_row = GridRow::new(line_text, spans, font)
            .color(Color::srgb(palette.foreground))
            .byte_order(true)
            .wraps(wraps);
        if !decorations.is_empty() {
            grid_row = grid_row.text_decorations(decorations);
        }
        for (start, end, bg) in fills {
            grid_row = grid_row.fill(start, end, Color::srgb(bg));
        }
        for (col, width, text, style) in pinned {
            grid_row = push_pinned_cell(grid_row, col, width, text, &style, font, palette);
        }
        if blank
            && (!grid_row.text().trim().is_empty()
                || grid_row.cell_count() > 0
                || grid_row.fill_count() > 0)
        {
            blank = false;
        }
        let rc = std::rc::Rc::new(grid_row);
        next_rows.push((key, std::rc::Rc::clone(&rc)));
        out_rows.push(rc);
    }

    cache.rows = next_rows;
    RenderedGrid {
        rows: out_rows,
        cursor,
        preedit_caret: layout.caret,
        row_shift: layout.shift,
        blank,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(bytes: &[u8]) -> retty_vt::Parser {
        let mut parser = retty_vt::Parser::new(4.try_into().unwrap(), 20.try_into().unwrap(), 10);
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
    fn ansi_backgrounds_are_full_cell_runs_not_text_span_backgrounds() {
        let parser = screen(
            b"\x1b[48;2;49;49;58m                    \r\n> input             \r\n                    \x1b[0m",
        );
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert!(rendered.spans.is_empty());
        assert_eq!(rendered.backgrounds.len(), 3);
        for (row, background) in rendered.backgrounds.iter().enumerate() {
            assert_eq!(background.row, row as u16);
            assert_eq!(background.col, 0);
            assert_eq!(background.cells, 20);
            assert_eq!(background.color, 0x31313a);
        }

        let shape = rendered.background_shape(7.3, 19.5);
        assert_eq!(shape.ops.len(), 3);
        let mut previous_bottom = None;
        for op in &shape.ops {
            let rune::shape::Op::Rect {
                rect,
                radius,
                color,
            } = op
            else {
                panic!("terminal backgrounds must be rectangle primitives");
            };
            assert_eq!(*radius, 0.0);
            assert_eq!(*color, Color::srgb(0x31313a));
            assert_eq!(rect[0], 0.0);
            assert_eq!(rect[2], 20.0 * 7.3);
            if let Some(bottom) = previous_bottom {
                assert_eq!(rect[1], bottom, "adjacent rows must share an edge");
            }
            previous_bottom = Some(rect[1] + rect[3]);
        }
    }

    #[test]
    fn background_runs_cover_wide_characters_and_trailing_spaces() {
        let parser = screen("\x1b[41m你\x1b[42m  ".as_bytes());
        let rendered = render(parser.screen(), &Palette::default(), Overlay::default());
        assert_eq!(rendered.text, "你  \n\n\n");
        assert!(rendered.spans.is_empty());
        assert_eq!(
            rendered.backgrounds,
            [
                CellBackground {
                    row: 0,
                    col: 0,
                    cells: 2,
                    color: ANSI[1],
                },
                CellBackground {
                    row: 0,
                    col: 2,
                    cells: 2,
                    color: ANSI[2],
                },
            ]
        );
        let red = rendered.backgrounds[0].rect(9.75, 20.25);
        let green = rendered.backgrounds[1].rect(9.75, 20.25);
        assert_eq!(red[2], 19.5);
        assert_eq!(red[0] + red[2], green[0]);
        assert_eq!(green[0] + green[2], 39.0);
    }

    #[test]
    fn inverse_video_is_a_cell_background() {
        let parser = screen(b"\x1b[7m \x1b[0m");
        let palette = Palette::default();
        let rendered = render(parser.screen(), &palette, Overlay::default());
        assert_eq!(rendered.backgrounds.len(), 1);
        assert_eq!(rendered.backgrounds[0].color, palette.foreground);
        assert_eq!(rendered.backgrounds[0].cells, 1);
        assert_eq!(
            rendered.spans[0].color,
            Some(Color::srgb(palette.background))
        );
        assert!(rendered.spans.iter().all(|span| span.bg.is_none()));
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
        assert_eq!(span.bg, None);
        assert_eq!(span.color, Some(Color::srgb(Palette::default().background)));
        assert_eq!(
            rendered.backgrounds,
            [CellBackground {
                row: 0,
                col: 2,
                cells: 1,
                color: Palette::default().cursor,
            }]
        );
    }

    #[test]
    fn decscusr_styles_select_shape_and_blinking() {
        use retty_vt::CursorStyle as Style;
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
    fn preedit_is_independent_of_cursor_blink_and_visibility() {
        let parser = screen(b"$ \x1b[?25l");
        let rendered = render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                cursor: false,
                preedit: "e\u{301}👩\u{200d}💻",
                ..Overlay::default()
            },
        );
        assert!(rendered.text.starts_with("$ e\u{301}👩\u{200d}💻"));
        assert!(rendered.spans[0].underline.is_some());
        assert!(rendered.cursor.is_none());
    }

    #[test]
    fn cursor_cell_shares_wide_continuation_and_right_edge_rules() {
        let parser = screen("你\x1b[H\x1b[C".as_bytes());
        assert_eq!(parser.screen().cursor_position(), (0, 1));
        assert_eq!(cursor_cell(parser.screen()), (0, 0));

        let parser = screen(b"                    ");
        assert_eq!(cursor_cell(parser.screen()), (0, 19));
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
        assert!(rendered.spans.is_empty());
        assert_eq!(
            rendered.backgrounds,
            [CellBackground {
                row: 0,
                col: 5,
                cells: 2,
                color: palette.selection,
            }]
        );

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
        assert_eq!(
            rendered.backgrounds,
            [
                CellBackground {
                    row: 0,
                    col: 5,
                    cells: 2,
                    color: palette.search,
                },
                CellBackground {
                    row: 1,
                    col: 4,
                    cells: 2,
                    color: palette.search,
                },
            ]
        );
        assert!(rendered.spans.iter().all(|span| span.bg.is_none()));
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
        let mut parser =
            retty_vt::Parser::new(40.try_into().unwrap(), 120.try_into().unwrap(), 1000);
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

    #[test]
    fn cjk_wide_runs_receive_pinning_letter_spacing_only_for_cjk_cells() {
        let parser = screen("ab中文，x─🚀⚡｛好".as_bytes());
        let rendered = render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                wide_letter_spacing: 2.6,
                cell_width: 8.4,
                ..Overlay::default()
            },
        );
        let pinned: Vec<(&str, Option<f32>)> = rendered
            .span_styles
            .iter()
            .map(|style| (&rendered.text[style.range()], style.span_letter_spacing()))
            .collect();
        assert_eq!(
            pinned,
            [
                ("中文，", Some(2.6)),
                ("⚡｛", Some(8.4)),
                ("好", Some(2.6)),
            ]
        );

        // Strict 2:1 dual-width fonts need zero CJK overrides, while bundled 1-cell EAW-wide
        // glyphs (`⚡`, `｛`) still receive one cell width of padding.
        let unpinned = render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                wide_letter_spacing: 0.0,
                cell_width: 8.4,
                ..Overlay::default()
            },
        );
        let unpinned_runs: Vec<(&str, Option<f32>)> = unpinned
            .span_styles
            .iter()
            .map(|style| (&unpinned.text[style.range()], style.span_letter_spacing()))
            .collect();
        assert_eq!(unpinned_runs, [("⚡｛", Some(8.4))]);
    }

    fn compose(parser: &retty_vt::Parser, text: &str, cursor: Option<usize>) -> Rendered {
        render(
            parser.screen(),
            &Palette::default(),
            Overlay {
                cursor: true,
                preedit: text,
                preedit_cursor: cursor,
                wide_letter_spacing: 2.6,
                ..Overlay::default()
            },
        )
    }

    #[test]
    fn preedit_wraps_whole_graphemes_and_tracks_byte_offsets() {
        let parser = screen(b"\x1b[1;19H");
        let text = "e\u{301}中👩\u{200d}💻🇨🇳";
        let preview = compose(&parser, text, None);
        assert_eq!(
            preview.text,
            format!("{}e\u{301}\n中👩\u{200d}💻🇨🇳\n\n", " ".repeat(18))
        );
        assert_eq!(preview.preedit_caret, Some((1, 6)));
        assert_eq!(preview.span_styles.len(), 1);
        assert_eq!(&preview.text[preview.span_styles[0].range()], "中");
        for (index, position) in [
            (0, (0, 18)),
            (1, (0, 18)),
            (3, (1, 0)),
            (6, (1, 2)),
            (usize::MAX, (1, 6)),
        ] {
            assert_eq!(
                compose(&parser, text, Some(index)).preedit_caret,
                Some(position)
            );
        }
        assert_eq!(parser.screen().cursor_position(), (0, 18));
    }

    #[test]
    fn preedit_hard_breaks_do_not_double_wrap_and_pending_wrap_keeps_last_glyph() {
        let parser = screen(b"12345678901234567890");
        assert_eq!(parser.screen().cursor_position(), (0, 20));
        let preview = compose(&parser, "中", None);
        assert_eq!(preview.text, "12345678901234567890\n中\n\n");
        assert_eq!(preview.preedit_caret, Some((1, 2)));
        let parser = screen(b"123456789012345678");
        for br in ["\r", "\n", "\r\n"] {
            let text = format!("中{br}次{br}{br}尾");
            let preview = compose(&parser, &text, None);
            assert_eq!(preview.text, "123456789012345678中\n次\n\n尾");
            assert_eq!(preview.preedit_caret, Some((3, 2)));
            assert_eq!(preview.row_shift, 0);
        }
        assert_eq!(compose(&parser, "中", None).preedit_caret, Some((0, 20)));
        assert_eq!(compose(&parser, "中\n", None).preedit_caret, Some((1, 0)));
    }

    #[test]
    fn preedit_scrolls_only_the_view_and_restores_cells_on_shrink_or_cancel() {
        let parser = screen(b"top\r\n\x1b[41mred\x1b[0m\r\nmiddle\r\n> ");
        let before = compose(&parser, "", None);
        let preview = compose(&parser, "第一段\r\n第二段", None);
        assert_eq!(preview.text, "red\nmiddle\n> 第一段\n第二段");
        assert_eq!(preview.row_shift, 1);
        assert_eq!(preview.preedit_caret, Some((3, 6)));
        assert_eq!(preview.backgrounds[0].row, 0);
        assert_eq!(preview.backgrounds[0].cells, 3);
        let short = compose(&parser, "a", None);
        assert_eq!(short.text, "top\nred\nmiddle\n> a");
        assert_eq!(short.row_shift, 0);
        assert_eq!(short.backgrounds[0].row, 1);
        let after = compose(&parser, "", None);
        assert_eq!(before.text, after.text);
        assert_eq!(before.backgrounds, after.backgrounds);
        assert_eq!(after.preedit_caret, None);
        assert_eq!(parser.screen().cursor_position(), (3, 2));
        assert_eq!(parser.screen().scrollback(), 0);
    }

    #[test]
    fn preedit_reflows_after_resize_without_changing_history() {
        let mut parser = screen(b"prompt> ");
        let text = "test中文";
        assert_eq!(compose(&parser, text, None).preedit_caret, Some((0, 16)));
        parser.set_size(4.try_into().unwrap(), 13.try_into().unwrap());
        let narrow = compose(&parser, text, None);
        assert_eq!(narrow.text, "prompt> test\n中文\n\n");
        assert_eq!(narrow.preedit_caret, Some((1, 4)));
        parser.set_size(4.try_into().unwrap(), 20.try_into().unwrap());
        assert_eq!(compose(&parser, text, None).text, "prompt> test中文\n\n\n");
        parser.process(b"\r\n1\r\n2\r\n3\r\n4");
        let count = parser.screen().scrollback_len();
        parser.screen_mut().set_scrollback(1);
        let scrolled = compose(&parser, text, None);
        assert_eq!(scrolled.preedit_caret, None);
        assert!(!scrolled.text.contains(text));
        assert_eq!(parser.screen().scrollback_len(), count);
        assert_eq!(parser.screen().scrollback(), 1);
    }

    #[test]
    fn preedit_longer_than_viewport_keeps_insertion_point_visible() {
        let parser = screen(b"\x1b[4;1H");
        let text = format!("a\nb\nc\nd\ne\n{}尾", "x\n".repeat(10_000));
        let preview = compose(&parser, &text, None);
        assert_eq!(preview.text, "x\nx\nx\n尾");
        assert_eq!(preview.preedit_caret, Some((3, 2)));
        let earlier = compose(&parser, &text, Some(2));
        assert_eq!(earlier.text, "b\nc\nd\ne");
        assert_eq!(earlier.preedit_caret, Some((0, 0)));
        assert_eq!(compose(&parser, "", None).text, "\n\n\n ");
    }

    #[test]
    fn preedit_covers_cells_without_moving_following_text_or_leaving_half_a_glyph() {
        let parser = screen("a中bc\x1b[1;2H".as_bytes());
        assert_eq!(compose(&parser, "x", None).text, "ax bc\n\n\n");
        assert_eq!(compose(&parser, "宽", None).text, "a宽bc\n\n\n");
        assert_eq!(compose(&parser, "yz", None).text, "ayzbc\n\n\n");
        assert_eq!(compose(&parser, "", None).text, "a中bc\n\n\n");
    }

    #[test]
    fn render_grid_reuses_unchanged_rows_and_pins_wide_cells() {
        let mut parser = retty_vt::Parser::new(4.try_into().unwrap(), 20.try_into().unwrap(), 10);
        parser.process("hello\r\n\x1b[41;32m你\x1b[0m end\r\nrow3\r\nrow4".as_bytes());
        let palette = Palette::default();
        let font = TextStyle::new(13.0, 400.0).mono().lh(20.0);
        let mut cache = GridRenderCache::default();

        let first = render_grid(
            parser.screen(),
            &palette,
            font,
            Overlay::default(),
            &mut cache,
        );
        assert_eq!(first.rows.len(), 4);
        assert!(!first.blank);
        assert_eq!(first.rows[0].reading().0, "hello");
        assert_eq!(first.rows[1].cell_count(), 1);
        assert_eq!(first.rows[1].fill_count(), 1);
        assert_eq!(first.rows[1].reading().0, "你 end");

        // Re-rendering without changes hits every cached Rc<GridRow>.
        let second = render_grid(
            parser.screen(),
            &palette,
            font,
            Overlay::default(),
            &mut cache,
        );
        for (a, b) in first.rows.iter().zip(second.rows.iter()) {
            assert!(std::rc::Rc::ptr_eq(a, b), "unchanged row must reuse Rc");
        }

        // Scrolling by 1 line reuses rows 1..4 verbatim and only rebuilds the new bottom row.
        parser.process(b"\r\nrow5");
        let scrolled = render_grid(
            parser.screen(),
            &palette,
            font,
            Overlay::default(),
            &mut cache,
        );
        assert!(std::rc::Rc::ptr_eq(&second.rows[1], &scrolled.rows[0]));
        assert!(std::rc::Rc::ptr_eq(&second.rows[2], &scrolled.rows[1]));
        assert!(std::rc::Rc::ptr_eq(&second.rows[3], &scrolled.rows[2]));
        assert!(!std::rc::Rc::ptr_eq(&second.rows[3], &scrolled.rows[3]));
        assert_eq!(scrolled.rows[3].reading().0, "row5");

        // Selection and search overlays invalidate only affected rows cleanly.
        let sel = Overlay {
            selection: Some(((2, 0), (2, 3))),
            ..Overlay::default()
        };
        let with_sel = render_grid(parser.screen(), &palette, font, sel, &mut cache);
        assert!(std::rc::Rc::ptr_eq(&scrolled.rows[0], &with_sel.rows[0]));
        assert!(!std::rc::Rc::ptr_eq(&scrolled.rows[2], &with_sel.rows[2]));
        assert_eq!(with_sel.rows[2].fill_count(), 1);

        let search = Overlay {
            search: "row5",
            ..Overlay::default()
        };
        let with_search = render_grid(parser.screen(), &palette, font, search, &mut cache);
        assert_eq!(with_search.rows[3].fill_count(), 1);
    }

    #[test]
    #[ignore]
    fn perf_render_grid_incremental() {
        let mut parser = retty_vt::Parser::new(40.try_into().unwrap(), 120.try_into().unwrap(), 0);
        for row in 0..40 {
            let line = format!(
                "\x1b[38;5;{}m行{:02} hello world 你好世界 {:03} \x1b[0m",
                (row % 200) + 16,
                row,
                row
            );
            parser.process(line.as_bytes());
            if row < 39 {
                parser.process(b"\r\n");
            }
        }
        let palette = Palette::default();
        let font = TextStyle::new(13.0, 400.0).mono().lh(20.0);
        let mut cache = GridRenderCache::default();
        let _ = render_grid(
            parser.screen(),
            &palette,
            font,
            Overlay::default(),
            &mut cache,
        );

        let mut samples = Vec::with_capacity(500);
        for i in 0..500 {
            parser.process(format!("\x1b[40;1H\x1b[32m{:06}\x1b[0m", i).as_bytes());
            let started = std::time::Instant::now();
            let _ = render_grid(
                parser.screen(),
                &palette,
                font,
                Overlay::default(),
                &mut cache,
            );
            samples.push(started.elapsed());
        }
        samples.sort_unstable();
        eprintln!(
            "perf_render_grid_incremental (120x40, 1 row dirty): p50={:?} p95={:?} max={:?}",
            samples[250], samples[475], samples[499]
        );
    }
}
