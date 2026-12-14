use std::io::Cursor;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader};

const MAX_AXIS: u32 = 4096;
const MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Dimension {
    Auto,
    Cells(u16),
    Pixels(u32),
}

/// Decode an iTerm2 `OSC 1337 ; File=... ; inline=1 : <base64>` command.
///
/// Only inline images are accepted. In particular, the optional `name` argument
/// is metadata only and is never interpreted as a filesystem path.
pub(super) fn decode(params: &[&[u8]]) -> Option<super::Command> {
    if params.len() < 2 || params[0] != b"1337" {
        return None;
    }

    let first = params[1].strip_prefix(b"File=")?;
    let mut width = Dimension::Auto;
    let mut height = Dimension::Auto;
    let mut preserve_aspect = true;
    let mut declared_size = None;
    let mut inline = false;
    let mut seen_width = false;
    let mut seen_height = false;
    let mut seen_size = false;
    let mut seen_inline = false;
    let mut seen_aspect_ratio = false;
    let mut payload = None;

    for (index, original) in params[1..].iter().enumerate() {
        // A semicolon after the payload cannot be part of standard Base64 and
        // would make the command ambiguous, so reject it rather than joining it.
        if payload.is_some() {
            return None;
        }

        let param = if index == 0 { first } else { *original };
        let colon = param.iter().position(|byte| *byte == b':');
        let option = colon.map_or(param, |colon| &param[..colon]);
        let equals = option.iter().position(|byte| *byte == b'=')?;
        let key = &option[..equals];
        let value = &option[equals + 1..];

        match key {
            b"width" => {
                if seen_width {
                    return None;
                }
                seen_width = true;
                width = parse_dimension(value)?;
            }
            b"height" => {
                if seen_height {
                    return None;
                }
                seen_height = true;
                height = parse_dimension(value)?;
            }
            b"size" => {
                if seen_size {
                    return None;
                }
                seen_size = true;
                let size = parse_decimal(value)?;
                if size > MAX_INPUT_BYTES as u64 {
                    return None;
                }
                declared_size = Some(size as usize);
            }
            b"inline" => {
                if seen_inline {
                    return None;
                }
                seen_inline = true;
                inline = match value {
                    b"0" => false,
                    b"1" => true,
                    _ => return None,
                };
            }
            b"preserveAspectRatio" => {
                if seen_aspect_ratio || !matches!(value, b"0" | b"1") {
                    return None;
                }
                seen_aspect_ratio = true;
                preserve_aspect = value == b"1";
            }
            // `name` is a Base64-encoded display name in the iTerm2 protocol.
            // Unknown arguments are ignored for forwards compatibility.
            _ => {}
        }

        if let Some(colon) = colon {
            payload = Some(&param[colon + 1..]);
        }
    }

    if !inline {
        return None;
    }

    let payload = payload?;
    if payload.len() > MAX_INPUT_BYTES {
        return None;
    }
    let bytes = STANDARD.decode(payload).ok()?;
    if bytes.len() > MAX_INPUT_BYTES || declared_size.is_some_and(|size| size != bytes.len()) {
        return None;
    }

    let bitmap = decode_image(&bytes)?;
    let (cols, pixel_width) = match width {
        Dimension::Auto => (0, None),
        Dimension::Cells(cols) => (cols, None),
        Dimension::Pixels(pixels) => (0, Some(pixels)),
    };
    let (rows, pixel_height) = match height {
        Dimension::Auto => (0, None),
        Dimension::Cells(rows) => (rows, None),
        Dimension::Pixels(pixels) => (0, Some(pixels)),
    };
    Some(super::Command::Show {
        id: 0,
        bitmap,
        cols,
        rows,
        advance: true,
        layout: super::PictureLayout {
            auto_width: matches!(width, Dimension::Auto),
            auto_height: matches!(height, Dimension::Auto),
            pixel_width,
            pixel_height,
            preserve_aspect,
        },
    })
}

fn parse_decimal(value: &[u8]) -> Option<u64> {
    if value.is_empty() {
        return None;
    }
    value.iter().try_fold(0_u64, |number, byte| {
        let digit = byte.checked_sub(b'0')?;
        if digit > 9 {
            return None;
        }
        number.checked_mul(10)?.checked_add(u64::from(digit))
    })
}

fn parse_dimension(value: &[u8]) -> Option<Dimension> {
    if value == b"auto" {
        return Some(Dimension::Auto);
    }

    if let Some(pixels) = value.strip_suffix(b"px") {
        let pixels = u32::try_from(parse_decimal(pixels)?).ok()?;
        check_axis(pixels)?;
        return Some(if pixels == 0 {
            Dimension::Auto
        } else {
            Dimension::Pixels(pixels)
        });
    }

    // Percentages require the current grid size, which this decoder does not
    // have. Refuse them rather than silently displaying at an incorrect size.
    let cells = u32::try_from(parse_decimal(value)?).ok()?;
    check_axis(cells)?;
    let cells = u16::try_from(cells).ok()?;
    Some(if cells == 0 {
        Dimension::Auto
    } else {
        Dimension::Cells(cells)
    })
}

fn check_axis(axis: u32) -> Option<()> {
    (axis <= MAX_AXIS).then_some(())
}

fn check_image_dimensions(width: u32, height: u32) -> Option<()> {
    if width == 0 || height == 0 {
        return None;
    }
    check_axis(width)?;
    check_axis(height)?;
    let pixels = (width as usize).checked_mul(height as usize)?;
    (pixels <= super::MAX_PIXELS).then_some(())
}

fn decode_image(bytes: &[u8]) -> Option<super::Bitmap> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format()?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return None;
    }

    // Reading dimensions only parses the image header. Do this before giving
    // the compressed data to a decoder so oversized images are rejected early.
    let (width, height) = reader.into_dimensions().ok()?;
    check_image_dimensions(width, height)?;

    let bitmap = match format {
        ImageFormat::Png => super::decode_png(bytes)?,
        ImageFormat::Jpeg => {
            let image = ImageReader::new(Cursor::new(bytes))
                .with_guessed_format()
                .ok()?
                .decode()
                .ok()?
                .into_rgba8();
            let (width, height) = image.dimensions();
            super::Bitmap {
                width,
                height,
                rgba: image.into_raw(),
            }
        }
        _ => return None,
    };

    // Treat the decoded dimensions and buffer length as authoritative too; a
    // malformed image must not be able to disagree with its parsed header.
    if bitmap.width != width || bitmap.height != height {
        return None;
    }
    check_image_dimensions(bitmap.width, bitmap.height)?;
    let rgba_len = (bitmap.width as usize)
        .checked_mul(bitmap.height as usize)?
        .checked_mul(4)?;
    if bitmap.rgba.len() != rgba_len {
        return None;
    }
    Some(bitmap)
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::STANDARD;
    use image::{DynamicImage, ImageFormat};

    use super::*;

    fn image(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let image = DynamicImage::new_rgb8(width, height);
        let mut encoded = Cursor::new(Vec::new());
        image.write_to(&mut encoded, format).unwrap();
        encoded.into_inner()
    }

    fn decode_options(options: &[&str], bytes: &[u8]) -> Option<super::super::Command> {
        let payload = STANDARD.encode(bytes);
        let mut owned = vec![b"1337".to_vec()];
        if options.is_empty() {
            let mut param = b"File=:".to_vec();
            param.extend_from_slice(payload.as_bytes());
            owned.push(param);
        } else {
            for (index, option) in options.iter().enumerate() {
                let mut param = if index == 0 {
                    b"File=".to_vec()
                } else {
                    Vec::new()
                };
                param.extend_from_slice(option.as_bytes());
                if index + 1 == options.len() {
                    param.push(b':');
                    param.extend_from_slice(payload.as_bytes());
                }
                owned.push(param);
            }
        }
        let params: Vec<&[u8]> = owned.iter().map(Vec::as_slice).collect();
        decode(&params)
    }

    #[test]
    fn decodes_inline_png_and_pixel_hints() {
        let bytes = image(16, 32, ImageFormat::Png);
        let command = decode_options(
            &[
                "name=aW1hZ2UucG5n",
                "width=16px",
                "height=32px",
                "preserveAspectRatio=1",
                "inline=1",
            ],
            &bytes,
        )
        .unwrap();
        match command {
            super::super::Command::Show {
                id,
                bitmap,
                cols,
                rows,
                advance,
                layout,
            } => {
                assert_eq!(id, 0);
                assert_eq!((bitmap.width, bitmap.height), (16, 32));
                assert_eq!(bitmap.rgba.len(), 16 * 32 * 4);
                // Pixel requests stay exact instead of being rounded to cells.
                assert_eq!((cols, rows), (0, 0));
                assert_eq!(layout.pixel_width, Some(16));
                assert_eq!(layout.pixel_height, Some(32));
                assert!(layout.preserve_aspect);
                assert!(advance);
            }
            _ => panic!("expected a show command"),
        }
    }

    #[test]
    fn decodes_jpeg_without_rounding_pixel_hints_to_cells() {
        let bytes = image(9, 17, ImageFormat::Jpeg);
        let command = decode_options(&["width=9px", "height=17px", "inline=1"], &bytes).unwrap();
        match command {
            super::super::Command::Show { bitmap, layout, .. } => {
                assert_eq!((bitmap.width, bitmap.height), (9, 17));
                assert_eq!(layout.pixel_width, Some(9));
                assert_eq!(layout.pixel_height, Some(17));
            }
            _ => panic!("expected a show command"),
        }
    }

    #[test]
    fn supports_auto_and_cell_dimensions() {
        let bytes = image(2, 2, ImageFormat::Png);
        for options in [
            &["width=auto", "height=auto", "inline=1"][..],
            &["width=0", "height=0px", "inline=1"][..],
        ] {
            let command = decode_options(options, &bytes).unwrap();
            match command {
                super::super::Command::Show { cols, rows, .. } => {
                    assert_eq!((cols, rows), (0, 0));
                }
                _ => panic!("expected a show command"),
            }
        }

        let command = decode_options(&["width=3", "height=4", "inline=1"], &bytes).unwrap();
        match command {
            super::super::Command::Show { cols, rows, .. } => {
                assert_eq!((cols, rows), (3, 4));
            }
            _ => panic!("expected a show command"),
        }
    }

    #[test]
    fn requires_the_iterm_file_inline_form() {
        let bytes = image(1, 1, ImageFormat::Png);
        assert!(decode_options(&[], &bytes).is_none());
        assert!(decode_options(&["inline=0"], &bytes).is_none());
        assert!(decode_options(&["inline=true"], &bytes).is_none());

        let payload = STANDARD.encode(&bytes);
        let file = format!("File=inline=1:{payload}");
        let wrong_introducer = [b"1338".as_slice(), file.as_bytes()];
        assert!(decode(&wrong_introducer).is_none());
        let missing_file_value = format!("inline=1:{payload}");
        let missing_file = [b"1337".as_slice(), missing_file_value.as_bytes()];
        assert!(decode(&missing_file).is_none());
    }

    #[test]
    fn rejects_invalid_or_ambiguous_options() {
        let bytes = image(1, 1, ImageFormat::Png);
        for options in [
            &["width=4097", "inline=1"][..],
            &["height=4097px", "inline=1"][..],
            &["width=-1", "inline=1"][..],
            &["width=50%", "inline=1"][..],
            &["width=1PX", "inline=1"][..],
            &["width=1", "width=2", "inline=1"][..],
            &["inline=1", "inline=1"][..],
            &["preserveAspectRatio=2", "inline=1"][..],
            &["size=18446744073709551616", "inline=1"][..],
        ] {
            assert!(decode_options(options, &bytes).is_none(), "{options:?}");
        }
    }

    #[test]
    fn checks_declared_and_actual_input_sizes() {
        let bytes = image(1, 1, ImageFormat::Png);
        let correct = format!("size={}", bytes.len());
        assert!(decode_options(&[&correct, "inline=1"], &bytes).is_some());
        let incorrect = format!("size={}", bytes.len() + 1);
        assert!(decode_options(&[&incorrect, "inline=1"], &bytes).is_none());
        let oversized = format!("size={}", MAX_INPUT_BYTES + 1);
        assert!(decode_options(&[&oversized, "inline=1"], &bytes).is_none());

        let mut param = b"File=inline=1:".to_vec();
        param.resize(param.len() + MAX_INPUT_BYTES + 1, b'A');
        let params = [b"1337".as_slice(), param.as_slice()];
        assert!(decode(&params).is_none());
    }

    #[test]
    fn rejects_invalid_base64_and_trailing_parameters() {
        let invalid = [b"1337".as_slice(), b"File=inline=1:*".as_slice()];
        assert!(decode(&invalid).is_none());

        let bytes = image(1, 1, ImageFormat::Png);
        let param = format!("File=inline=1:{}", STANDARD.encode(bytes));
        let trailing = [
            b"1337".as_slice(),
            param.as_bytes(),
            b"ignored=1".as_slice(),
        ];
        assert!(decode(&trailing).is_none());
    }

    #[test]
    fn rejects_oversized_image_dimensions() {
        for (width, height) in [(4097, 1), (1, 4097), (1025, 1024)] {
            let bytes = image(width, height, ImageFormat::Png);
            assert!(decode_options(&["inline=1"], &bytes).is_none());
        }
    }

    #[test]
    fn rejects_non_image_payloads() {
        assert!(decode_options(&["inline=1"], b"not an image").is_none());
        assert!(decode_options(&["inline=1"], b"").is_none());
    }

    #[test]
    fn rejects_image_formats_other_than_png_and_jpeg() {
        let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff\
                    \x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00\x3b";
        assert!(decode_options(&["inline=1"], gif).is_none());
    }
}
