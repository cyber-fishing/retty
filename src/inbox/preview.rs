//! A bounded, read-only look at a local receipt. Text is never handed to a
//! shell, browser or markup renderer. Raster images decode only on demand.
use super::{Change, Inbox, Phase, Record, TransferId, disk};
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

const TEXT_BYTES: usize = 16 * 1024;
const LINES: usize = 240;
const IMAGE_BYTES: u64 = 16 * 1024 * 1024;

pub enum Content {
    Loading,
    Text {
        text: String,
        truncated: bool,
    },
    Picture {
        pixels: rune::Pixels,
        size: [u32; 2],
    },
    Unsupported(&'static str),
    Error(String),
}

pub struct Preview {
    pub id: TransferId,
    pub content: Content,
    // A second click on the very same file must not consume a stale response.
    pub(super) ticket: Arc<()>,
}

impl Inbox {
    pub fn preview(&mut self, id: TransferId) {
        if self.removing(id) {
            return;
        }
        let Some(entry) = self.find(id).filter(|e| e.phase == Phase::Received) else {
            return;
        };
        let record = entry.record.clone();
        let ticket = Arc::new(());
        self.enqueue(Change::Preview(record, Arc::downgrade(&ticket)));
        self.confirm_remove = None;
        self.preview = Some(Preview {
            id,
            content: Content::Loading,
            ticket,
        });
    }
}

fn picture(mut bytes: Vec<u8>, file: impl Read) -> io::Result<Content> {
    file.take(IMAGE_BYTES + 1 - bytes.len() as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > IMAGE_BYTES {
        return Ok(Content::Unsupported(tr!("preview.tooLarge")));
    }
    let limits = rune::ImageLimits::new()
        .with_first_frame_only(true)
        // Source and output are separate budgets. A 4K screenshot can
        // produce a 1920px preview without allocating a full-size texture.
        .with_max_source_side(8192)
        .with_max_source_pixels(16_000_000)
        .with_max_source_alloc(64 * 1024 * 1024)
        .with_max_side(1920)
        .with_max_pixels(1920 * 1920)
        .with_max_alloc(32 * 1024 * 1024);
    let Ok(info) = rune::probe_raster(&bytes, limits) else {
        return Ok(Content::Unsupported(tr!("preview.dimensions")));
    };
    let cache = rune::ImageCache::new(Arc::new(|| {}));
    let image = cache.load_scaled_with_limits(bytes, 1920.0, 1.0, limits);
    match image.wait() {
        Ok(_) => Ok(Content::Picture {
            pixels: image.pixels().clone(),
            size: info.upright_size.unwrap_or(info.encoded_size),
        }),
        Err(_) => Ok(Content::Unsupported(tr!("preview.decode"))),
    }
}

fn plain_text(bytes: &[u8]) -> Content {
    let mut truncated = bytes.len() > TEXT_BYTES;
    let prefix = &bytes[..bytes.len().min(TEXT_BYTES)];
    let unsupported = Content::Unsupported(tr!("preview.unsupported"));
    let text = match std::str::from_utf8(prefix) {
        Ok(s) => s,
        // A byte cap may split a multibyte character, including a CJK glyph.
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&prefix[..e.valid_up_to()]).unwrap()
        }
        Err(_) => return unsupported,
    };
    if text.contains('\0') || text.starts_with("%PDF-") {
        return unsupported;
    }
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let text = if let Some((end, _)) = text.match_indices('\n').nth(LINES - 1) {
        truncated |= end + 1 < text.len();
        &text[..end]
    } else {
        &text
    };
    let text = text
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '�',
            _ if c.is_control() => '�',
            _ => c,
        })
        .collect();
    Content::Text { text, truncated }
}

pub(super) fn load(root: &Path, record: &Record) -> io::Result<Content> {
    let mut file = disk::open_receipt(root, record)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xff, 0xd8, 0xff])
        || bytes.starts_with(b"GIF89a")
        || bytes.starts_with(b"GIF87a")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
    {
        if file.metadata()?.len() > IMAGE_BYTES {
            return Ok(Content::Unsupported(tr!("preview.tooLarge")));
        }
        return picture(bytes, file);
    }
    Ok(plain_text(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_is_plain_text_and_cuts_only_on_character_boundaries() {
        let source = format!("{}中文", "a".repeat(TEXT_BYTES - 1));
        let Content::Text { text, truncated } = plain_text(source.as_bytes()) else {
            panic!("truncated character was treated as binary");
        };
        assert!(truncated);
        assert_eq!(text.len(), TEXT_BYTES - 1);
        let long = "\u{feff}你好\r\n<div>\u{1b}[31m\u{202e} 42\r".repeat(LINES);
        let Content::Text { text, truncated } = plain_text(long.as_bytes()) else {
            panic!()
        };
        assert!(text.starts_with("你好\n<div>�[31m� 42\n"));
        assert_eq!(text.lines().count(), LINES);
        assert!(truncated);
        for binary in [b"%PDF-1.4".as_slice(), b"x\0y", &[0xff]] {
            assert!(matches!(plain_text(binary), Content::Unsupported(_)));
        }
    }

    #[test]
    fn large_screenshots_fit_without_cropping_or_unbounded_decode() {
        fn png(width: u32) -> Vec<u8> {
            rune::FramePixels {
                width,
                height: 64,
                scale: 2.0,
                rgba: vec![127; width as usize * 64 * 4].into(),
            }
            .to_png()
            .unwrap()
        }
        let Content::Picture { pixels, size } = picture(png(2560), io::empty()).unwrap() else {
            panic!("missing high-DPI preview")
        };
        assert_eq!(size, [2560, 64]);
        assert_eq!(pixels.size(), (1920, 48));
        assert!(matches!(
            picture(png(8193), io::empty()).unwrap(),
            Content::Unsupported(_)
        ));
    }

    #[test]
    fn broken_images_do_not_reach_the_renderer() {
        assert!(matches!(
            picture(b"\x89PNG\r\n\x1a\ntruncated".to_vec(), io::empty()).unwrap(),
            Content::Unsupported(_)
        ));
    }
}
