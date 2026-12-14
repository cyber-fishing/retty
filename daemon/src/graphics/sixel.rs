//! Decoder for the payload of a Sixel DCS string.
//!
//! Geometry is validated in a separate pass before allocating. Rendering also
//! has a write budget so repeated overdraw cannot turn a small DCS string into
//! an unbounded amount of CPU work.

const MAX_DIMENSION: u32 = 4096;
const MAX_COLORS: usize = 256;
// Ordinary multi-pass encoders write disjoint sets of pixels. This still
// permits substantial overdraw while bounding deliberately pathological input.
const MAX_PIXEL_WRITES: usize = super::MAX_PIXELS * 16;

#[derive(Clone, Copy)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const BLACK: Self = Self { r: 0, g: 0, b: 0 };
}

#[derive(Clone, Copy)]
enum Command {
    Raster { values: [u32; 4], len: usize },
    Color { values: [u32; 5], len: usize },
    Columns { bits: u8, count: u32 },
    CarriageReturn,
    NextBand,
}

/// Decodes Sixel header parameters and the bytes between `q` and ST.
///
/// P1 and P3 only describe device geometry and do not affect the RGBA bitmap.
/// P2 = 1 leaves unset pixels transparent; the other standardized modes use
/// opaque black for the otherwise unspecified terminal background. Without
/// raster attributes, the height includes all six rows of every used band.
pub(super) fn decode(params: &[u16], data: &[u8]) -> Option<super::Bitmap> {
    let mut raster_width = None;
    let mut raster_height = None;
    let mut max_width = 0u32;
    let mut max_height = 0u32;
    let mut x = 0u32;
    let mut y = 0u32;

    for_each_command(data, |command| {
        match command {
            Command::Raster { values, len } => {
                if len >= 3 && values[2] != 0 {
                    if values[2] > MAX_DIMENSION {
                        return None;
                    }
                    raster_width = Some(values[2]);
                }
                if len >= 4 && values[3] != 0 {
                    if values[3] > MAX_DIMENSION {
                        return None;
                    }
                    raster_height = Some(values[3]);
                }
            }
            Command::Columns { bits: _, count } => {
                if count != 0 {
                    x = x.checked_add(count)?;
                    if x > MAX_DIMENSION {
                        return None;
                    }
                    max_width = max_width.max(x);
                    max_height = max_height.max(y.checked_add(6)?);
                }
            }
            Command::CarriageReturn => x = 0,
            Command::NextBand => {
                x = 0;
                y = y.checked_add(6)?;
                if y > MAX_DIMENSION {
                    return None;
                }
            }
            Command::Color { .. } => {}
        }
        Some(())
    })?;

    let width = raster_width.unwrap_or(max_width);
    let height = raster_height.unwrap_or(max_height);
    let rgba_len = rgba_len(width, height)?;
    let width_usize = usize::try_from(width).ok()?;

    // P2 = 1 requests transparency. Other values permit an opaque background;
    // black is used because terminal cell colors are not part of this API.
    let transparent = params.get(1).copied() == Some(1);
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len).ok()?;
    rgba.resize(rgba_len, 0);
    if !transparent {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
    }

    let mut palette = default_palette();
    let mut selected_color = 0usize;
    x = 0;
    y = 0;
    let mut writes = 0usize;

    for_each_command(data, |command| {
        match command {
            Command::Raster { .. } => {}
            Command::Color { values, len } => {
                let index = usize::try_from(values[0]).ok()?;
                if index >= MAX_COLORS {
                    return None;
                }
                selected_color = index;
                if len >= 5 {
                    let color = match values[1] {
                        1 => hls(values[2], values[3], values[4]),
                        2 => rgb(values[2], values[3], values[4]),
                        // An unknown coordinate system does not redefine the
                        // register, but its color-selection part still applies.
                        _ => return Some(()),
                    };
                    palette[selected_color] = color;
                }
            }
            Command::Columns { bits, count } => {
                let end_x = x.checked_add(count)?;
                let visible_end = end_x.min(width);
                let visible_count = visible_end.saturating_sub(x);
                let run_len = usize::try_from(visible_count).ok()?;

                if run_len != 0 && bits != 0 {
                    let mut visible_bits = 0usize;
                    for bit in 0..6u32 {
                        if bits & (1 << bit) != 0 && y.checked_add(bit)? < height {
                            visible_bits += 1;
                        }
                    }
                    let run_writes = run_len.checked_mul(visible_bits)?;
                    writes = writes.checked_add(run_writes)?;
                    if writes > MAX_PIXEL_WRITES {
                        return None;
                    }

                    let color = palette[selected_color];
                    for bit in 0..6u32 {
                        if bits & (1 << bit) == 0 {
                            continue;
                        }
                        let row = y.checked_add(bit)?;
                        if row >= height {
                            continue;
                        }
                        let row = usize::try_from(row).ok()?;
                        let column = usize::try_from(x).ok()?;
                        let start = row
                            .checked_mul(width_usize)?
                            .checked_add(column)?
                            .checked_mul(4)?;
                        let end = start.checked_add(run_len.checked_mul(4)?)?;
                        let pixels = rgba.get_mut(start..end)?;
                        for pixel in pixels.as_chunks_mut::<4>().0 {
                            pixel[0] = color.r;
                            pixel[1] = color.g;
                            pixel[2] = color.b;
                            pixel[3] = 255;
                        }
                    }
                }
                x = end_x;
            }
            Command::CarriageReturn => x = 0,
            Command::NextBand => {
                x = 0;
                y = y.checked_add(6)?;
            }
        }
        Some(())
    })?;

    Some(super::Bitmap {
        width,
        height,
        rgba,
    })
}

fn rgba_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return None;
    }
    let pixels = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    if pixels > super::MAX_PIXELS {
        return None;
    }
    pixels.checked_mul(4)
}

/// Parses commands without expanding repeat runs. Decimal overflow saturates;
/// geometry and palette bounds then reject values that cannot be supported.
fn for_each_command(data: &[u8], mut visit: impl FnMut(Command) -> Option<()>) -> Option<()> {
    let mut cursor = 0usize;
    while cursor < data.len() {
        match data[cursor] {
            byte @ b'?'..=b'~' => {
                cursor += 1;
                visit(Command::Columns {
                    bits: byte - b'?',
                    count: 1,
                })?;
            }
            b'!' => {
                cursor += 1;
                let number_start = cursor;
                let count = decimal(data, &mut cursor);
                if cursor == number_start {
                    return None;
                }
                let Some(byte @ b'?'..=b'~') = data.get(cursor).copied() else {
                    return None;
                };
                cursor += 1;
                visit(Command::Columns {
                    bits: byte - b'?',
                    count,
                })?;
            }
            b'#' => {
                cursor += 1;
                let mut values = [0u32; 5];
                let len = parameters(data, &mut cursor, &mut values)?;
                visit(Command::Color { values, len })?;
            }
            b'"' => {
                cursor += 1;
                let mut values = [0u32; 4];
                let len = parameters(data, &mut cursor, &mut values)?;
                visit(Command::Raster { values, len })?;
            }
            b'$' => {
                cursor += 1;
                visit(Command::CarriageReturn)?;
            }
            b'-' => {
                cursor += 1;
                visit(Command::NextBand)?;
            }
            // Formatting whitespace, C0 controls, and unrecognized commands do
            // not contribute pixels. ST is excluded by the caller's contract.
            _ => cursor += 1,
        }
    }
    Some(())
}

fn parameters(data: &[u8], cursor: &mut usize, values: &mut [u32]) -> Option<usize> {
    let mut len = 0usize;
    loop {
        if len == values.len() {
            return None;
        }
        values[len] = decimal(data, cursor);
        len += 1;
        if data.get(*cursor) != Some(&b';') {
            return Some(len);
        }
        *cursor += 1;
    }
}

fn decimal(data: &[u8], cursor: &mut usize) -> u32 {
    let mut value = 0u32;
    while let Some(byte @ b'0'..=b'9') = data.get(*cursor).copied() {
        value = value
            .saturating_mul(10)
            .saturating_add(u32::from(byte - b'0'));
        *cursor += 1;
    }
    value
}

fn rgb(r: u32, g: u32, b: u32) -> Rgb {
    Rgb {
        r: percent(r),
        g: percent(g),
        b: percent(b),
    }
}

fn percent(value: u32) -> u8 {
    ((value.min(100) * 255 + 50) / 100) as u8
}

/// Sixel HLS uses blue at 0 degrees, red at 120, and green at 240.
fn hls(hue: u32, lightness: u32, saturation: u32) -> Rgb {
    let hue = (hue.min(360) % 360) as f64;
    let hue = ((hue + 240.0) % 360.0) / 360.0;
    let lightness = f64::from(lightness.min(100)) / 100.0;
    let saturation = f64::from(saturation.min(100)) / 100.0;

    if saturation == 0.0 {
        let value = color_byte(lightness);
        return Rgb {
            r: value,
            g: value,
            b: value,
        };
    }

    let m2 = if lightness <= 0.5 {
        lightness * (1.0 + saturation)
    } else {
        lightness + saturation - lightness * saturation
    };
    let m1 = 2.0 * lightness - m2;
    Rgb {
        r: color_byte(hls_channel(m1, m2, hue + 1.0 / 3.0)),
        g: color_byte(hls_channel(m1, m2, hue)),
        b: color_byte(hls_channel(m1, m2, hue - 1.0 / 3.0)),
    }
}

fn hls_channel(m1: f64, m2: f64, mut hue: f64) -> f64 {
    if hue < 0.0 {
        hue += 1.0;
    } else if hue > 1.0 {
        hue -= 1.0;
    }
    if hue * 6.0 < 1.0 {
        m1 + (m2 - m1) * hue * 6.0
    } else if hue * 2.0 < 1.0 {
        m2
    } else if hue * 3.0 < 2.0 {
        m1 + (m2 - m1) * (2.0 / 3.0 - hue) * 6.0
    } else {
        m1
    }
}

fn color_byte(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

const fn default_palette() -> [Rgb; MAX_COLORS] {
    // DEC's power-on color map. Undefined higher registers start at black.
    const DEFAULTS: [Rgb; 16] = [
        Rgb { r: 0, g: 0, b: 0 },
        Rgb {
            r: 51,
            g: 51,
            b: 204,
        },
        Rgb {
            r: 204,
            g: 51,
            b: 51,
        },
        Rgb {
            r: 51,
            g: 204,
            b: 51,
        },
        Rgb {
            r: 204,
            g: 51,
            b: 204,
        },
        Rgb {
            r: 51,
            g: 204,
            b: 204,
        },
        Rgb {
            r: 204,
            g: 204,
            b: 51,
        },
        Rgb {
            r: 204,
            g: 204,
            b: 204,
        },
        Rgb {
            r: 51,
            g: 51,
            b: 51,
        },
        Rgb {
            r: 102,
            g: 102,
            b: 255,
        },
        Rgb {
            r: 255,
            g: 102,
            b: 102,
        },
        Rgb {
            r: 102,
            g: 255,
            b: 102,
        },
        Rgb {
            r: 255,
            g: 102,
            b: 255,
        },
        Rgb {
            r: 102,
            g: 255,
            b: 255,
        },
        Rgb {
            r: 255,
            g: 255,
            b: 102,
        },
        Rgb {
            r: 255,
            g: 255,
            b: 255,
        },
    ];
    let mut palette = [Rgb::BLACK; MAX_COLORS];
    let mut index = 0;
    while index < DEFAULTS.len() {
        palette[index] = DEFAULTS[index];
        index += 1;
    }
    palette
}

#[cfg(test)]
mod tests {
    use super::{MAX_PIXEL_WRITES, decode};

    fn pixel(bitmap: &super::super::Bitmap, x: u32, y: u32) -> [u8; 4] {
        let offset = ((y * bitmap.width + x) * 4) as usize;
        bitmap.rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn decodes_rgb_repeats_and_transparency() {
        let bitmap = decode(&[0, 1, 0], br#""1;1;3;2#1;2;100;0;0!3@"#).expect("valid RGB Sixel");
        assert_eq!((bitmap.width, bitmap.height), (3, 2));
        for x in 0..3 {
            assert_eq!(pixel(&bitmap, x, 0), [255, 0, 0, 255]);
            assert_eq!(pixel(&bitmap, x, 1), [0, 0, 0, 0]);
        }
    }

    #[test]
    fn background_mode_controls_unwritten_alpha() {
        let data = br#""1;1;1;2@"#;
        let transparent = decode(&[0, 1], data).unwrap();
        assert_eq!(pixel(&transparent, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(&transparent, 0, 1), [0, 0, 0, 0]);

        let opaque = decode(&[0, 0], data).unwrap();
        assert_eq!(pixel(&opaque, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(&opaque, 0, 1), [0, 0, 0, 255]);
    }

    #[test]
    fn decodes_hls_primary_colors_and_gray() {
        let bitmap = decode(
            &[0, 1],
            br#""1;1;4;1#0;1;0;50;100@#1;1;120;50;100@#2;1;240;50;100@#3;1;0;50;0@"#,
        )
        .unwrap();
        assert_eq!(pixel(&bitmap, 0, 0), [0, 0, 255, 255]);
        assert_eq!(pixel(&bitmap, 1, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&bitmap, 2, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&bitmap, 3, 0), [128, 128, 128, 255]);
    }

    #[test]
    fn repeat_zero_and_empty_columns_still_obey_cursor_rules() {
        let bitmap = decode(&[0, 1], br#""1;1;5;1#1;2;100;0;0!0@!3@?@"#).unwrap();
        for x in 0..3 {
            assert_eq!(pixel(&bitmap, x, 0), [255, 0, 0, 255]);
        }
        assert_eq!(pixel(&bitmap, 3, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(&bitmap, 4, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn carriage_return_overdraws_and_newline_starts_next_band() {
        let bitmap = decode(
            &[0, 1],
            br#""1;1;1;7#1;2;100;0;0@#2;2;0;100;0$@-#3;2;0;0;100@"#,
        )
        .unwrap();
        assert_eq!(pixel(&bitmap, 0, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&bitmap, 0, 5), [0, 0, 0, 0]);
        assert_eq!(pixel(&bitmap, 0, 6), [0, 0, 255, 255]);
    }

    #[test]
    fn derives_dimensions_from_all_used_bands() {
        let bitmap = decode(&[0, 1], b"!2~-@").unwrap();
        assert_eq!((bitmap.width, bitmap.height), (2, 12));
        assert_eq!(pixel(&bitmap, 1, 5), [0, 0, 0, 255]);
        assert_eq!(pixel(&bitmap, 0, 6), [0, 0, 0, 255]);
        assert_eq!(pixel(&bitmap, 1, 6), [0, 0, 0, 0]);
    }

    #[test]
    fn raster_clips_drawing_and_pads_the_bitmap() {
        let bitmap = decode(&[0, 1], br#""1;1;2;8#1;2;100;0;0!4~-"#).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (2, 8));
        assert_eq!(bitmap.rgba.len(), 2 * 8 * 4);
        assert_eq!(pixel(&bitmap, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&bitmap, 1, 5), [255, 0, 0, 255]);
        assert_eq!(pixel(&bitmap, 0, 6), [0, 0, 0, 0]);
        assert_eq!(pixel(&bitmap, 0, 7), [0, 0, 0, 0]);
    }

    #[test]
    fn accepts_largest_horizontal_run_but_rejects_the_next_pixel() {
        let bitmap = decode(&[0, 1], b"!4096~").unwrap();
        assert_eq!((bitmap.width, bitmap.height), (4096, 6));
        assert_eq!(bitmap.rgba.len(), 4096 * 6 * 4);
        assert!(decode(&[], b"!4097~").is_none());
        assert!(decode(&[], b"!65535?!65535?").is_none());
        assert!(decode(&[], b"!999999999999999999999999~").is_none());
    }

    #[test]
    fn rejects_excess_dimensions_and_pixel_allocations() {
        assert!(decode(&[], br#""1;1;4097;1@"#).is_none());
        assert!(decode(&[], br#""1;1;1;4097@"#).is_none());
        assert!(decode(&[], br#""1;1;1025;1024@"#).is_none());
        assert!(decode(&[], br#""1;1;4096;4096@"#).is_none());

        let bitmap = decode(&[0, 1], br#""1;1;1024;1024"#).unwrap();
        assert_eq!(bitmap.rgba.len(), super::super::MAX_PIXELS * 4);
    }

    #[test]
    fn rejects_excess_vertical_cursor_movement() {
        let data = vec![b'-'; 683];
        assert!(decode(&[], &data).is_none());
    }

    #[test]
    fn rejects_malformed_repeats_and_palette_indices() {
        assert!(decode(&[], b"!").is_none());
        assert!(decode(&[], b"!12").is_none());
        assert!(decode(&[], b"!@").is_none());
        assert!(decode(&[], b"#256@").is_none());
        assert!(decode(&[], b"#1;2;0;0;0;0@").is_none());
    }

    #[test]
    fn clamps_color_coordinates_and_ignores_unknown_color_systems() {
        let bitmap = decode(&[0, 1], br#""1;1;2;1#1;2;1000;0;999@#1;99;1;2;3@"#).unwrap();
        assert_eq!(pixel(&bitmap, 0, 0), [255, 0, 255, 255]);
        // The malformed redefinition leaves register 1's previous RGB intact.
        assert_eq!(pixel(&bitmap, 1, 0), [255, 0, 255, 255]);
    }

    #[test]
    fn bounds_repeated_full_width_overdraw() {
        let mut data = b"\"1;1;4096;6".to_vec();
        // Each command would write 4096 * 6 pixels into the same band.
        for _ in 0..=(MAX_PIXEL_WRITES / (4096 * 6)) {
            data.extend_from_slice(b"!4096~$");
        }
        assert!(decode(&[0, 1], &data).is_none());
    }
}
