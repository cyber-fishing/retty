//! Inline images have bounded, session-local storage. A stream sends a bitmap
//! once per visible run. Public snapshots and reconnects are self-contained.
use crate::queries::Replies;
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc};
use vt100::Screen;

mod iterm;
mod kitty;
mod sixel;

const MAX_PIXELS: usize = 1_048_576;
const MAX_IMAGES: usize = 32;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    #[serde(with = "wire")]
    pub rgba: Vec<u8>,
}
impl std::fmt::Debug for Bitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bitmap({}x{})", self.width, self.height)
    }
}

mod wire {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(data: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(data))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(d)?;
        if encoded.len() > (super::MAX_PIXELS * 4).div_ceil(3) * 4 {
            return Err(D::Error::custom("oversized bitmap"));
        }
        STANDARD.decode(encoded).map_err(D::Error::custom)
    }
}

impl Bitmap {
    fn valid(&self) -> bool {
        (1..=4096).contains(&self.width)
            && (1..=4096).contains(&self.height)
            && self.rgba.len() == (self.width * self.height) as usize * 4
            && self.rgba.len() <= MAX_PIXELS * 4
    }
}

fn decode_png(bytes: &[u8]) -> Option<Bitmap> {
    use image::{ImageFormat, ImageReader, Limits};
    let reader = || ImageReader::with_format(io::Cursor::new(bytes), ImageFormat::Png);
    let (width, height) = reader().into_dimensions().ok()?;
    if width == 0
        || height == 0
        || width > 4096
        || height > 4096
        || width * height > MAX_PIXELS as u32
    {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(16 << 20);
    let mut r = reader();
    r.limits(limits);
    let rgba = r.decode().ok()?.into_rgba8().into_raw();
    Some(Bitmap {
        width,
        height,
        rgba,
    })
}

#[derive(Debug, PartialEq)]
enum Command {
    Show {
        id: u32,
        bitmap: Bitmap,
        cols: u16,
        rows: u16,
        advance: bool,
    },
    Delete(Option<u32>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Picture {
    pub serial: u64,
    pub row: i32,
    pub col: u16,
    pub cols: u16,
    pub rows: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitmap: Option<Arc<Bitmap>>,
}

pub(crate) fn hydrate(items: &mut [Picture], previous: &[Picture]) -> io::Result<()> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid terminal image");
    if items.len() > MAX_IMAGES {
        return Err(bad());
    }
    let mut bytes = 0;
    for p in items.iter_mut() {
        if p.bitmap.is_none() {
            p.bitmap = previous
                .iter()
                .find(|v| v.serial == p.serial)
                .and_then(|v| v.bitmap.clone());
        }
        let b = p.bitmap.as_ref().ok_or_else(bad)?;
        if !b.valid()
            || p.row.unsigned_abs() > 4096
            || p.col >= 400
            || p.cols > 4096
            || p.rows > 4096
            || p.rows == 0
            || p.cols == 0
        {
            return Err(bad());
        }
        bytes += b.rgba.len();
        if bytes > MAX_PIXELS * 4 {
            return Err(bad());
        }
    }
    Ok(())
}

struct Stored {
    alt: bool,
    id: u32,
    picture: Picture,
}

#[derive(Default)]
pub struct Graphics {
    kitty: kitty::Kitty,
    images: Vec<Stored>,
    serial: u64,
}

impl Graphics {
    pub fn kitty(&mut self, screen: &mut Screen, data: &[u8], replies: &mut Replies) {
        let (cmd, reply) = self.kitty.feed(data);
        if let Some(bytes) = reply {
            replies.status(&bytes);
        }
        if let Some(cmd) = cmd {
            self.apply(screen, cmd);
        }
    }

    pub fn sixel(&mut self, screen: &mut Screen, params: &[u16], data: &[u8]) {
        if let Some(bitmap) = sixel::decode(params, data) {
            self.apply(
                screen,
                Command::Show {
                    id: 0,
                    bitmap,
                    cols: 0,
                    rows: 0,
                    advance: true,
                },
            );
        }
    }

    pub fn osc(&mut self, screen: &mut Screen, params: &[&[u8]]) {
        if matches!(params.first(), Some(&b"1337"))
            && let Some(cmd) = iterm::decode(params)
        {
            self.apply(screen, cmd);
        }
    }

    fn apply(&mut self, screen: &mut Screen, cmd: Command) {
        let alt = screen.alternate_screen();
        let Command::Show {
            id,
            bitmap,
            cols,
            rows,
            advance,
        } = cmd
        else {
            if let Command::Delete(id) = cmd {
                self.images
                    .retain(|s| s.alt != alt || id.is_some_and(|id| id != s.id));
            }
            return;
        };
        if !bitmap.valid() {
            return;
        }
        let (w, h) = (bitmap.width, bitmap.height);
        // Use an 8 by 16 reference cell for pixel-only protocols.
        let (cols, rows) = match (u32::from(cols), u32::from(rows)) {
            (0, 0) => (w.div_ceil(8), h.div_ceil(16)),
            (0, r) => ((2 * r * w).div_ceil(h), r),
            (c, 0) => (c, (c * h).div_ceil(2 * w)),
            other => other,
        };
        let cols = cols.clamp(1, 4096) as u16;
        let rows = rows.clamp(1, 4096) as u16;
        let (row, col) = screen.cursor_position();
        let col = col.min(screen.size().1.get() - 1);
        let line = screen.scrollback_len() as i32 + i32::from(row);
        self.images.retain(|s| {
            s.alt != alt
                || ((id == 0 || s.id != id) && (s.picture.row, s.picture.col) != (line, col))
        });
        let mut bytes = bitmap.rgba.len();
        for item in &self.images {
            bytes += item.picture.bitmap.as_ref().unwrap().rgba.len();
        }
        while bytes > 4 * MAX_PIXELS || self.images.len() >= MAX_IMAGES {
            bytes -= self.images.remove(0).picture.bitmap.unwrap().rgba.len();
        }
        self.serial = self.serial.wrapping_add(1);
        self.images.push(Stored {
            alt,
            id,
            picture: Picture {
                serial: self.serial,
                row: line,
                col,
                rows,
                cols,
                bitmap: Some(Arc::new(bitmap)),
            },
        });
        if advance {
            let advance = rows.min(screen.size().0.get().saturating_sub(1));
            screen.advance_image(advance);
            // Image cursor advances happen from inside a callback, without
            // invoking the parser's usual scroll notification recursively.
            let delta = line + i32::from(advance)
                - i32::from(screen.cursor_position().0)
                - screen.scrollback_len() as i32;
            self.scroll(alt, delta.max(0));
        }
    }

    pub fn scroll(&mut self, alt: bool, count: i32) {
        self.images.retain_mut(|s| {
            if s.alt == alt {
                s.picture.row -= count;
            }
            s.picture.row + i32::from(s.picture.rows) > 0
        });
    }

    pub fn clear(&mut self, alt: bool) {
        self.images.retain(|s| s.alt != alt);
    }

    pub fn visible(&self, screen: &Screen) -> Vec<Picture> {
        let top = screen.scrollback_len().saturating_sub(screen.scrollback()) as i32;
        self.images
            .iter()
            .filter(|s| s.alt == screen.alternate_screen())
            .filter_map(|s| {
                let mut p = s.picture.clone();
                p.row -= top;
                (p.row < i32::from(screen.size().0.get())
                    && p.row + i32::from(p.rows) > 0
                    && p.col < screen.size().1.get())
                .then_some(p)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(serial: u64) -> Picture {
        Picture {
            serial,
            row: 0,
            col: 0,
            cols: 1,
            rows: 1,
            bitmap: Some(Arc::new(Bitmap {
                width: 1,
                height: 1,
                rgba: vec![0; 4],
            })),
        }
    }
    #[test]
    fn reject_oversized_and_missing_image_references() {
        let mut missing = sample(1);
        missing.bitmap = None;
        assert!(hydrate(std::slice::from_mut(&mut missing), &[sample(2)]).is_err());
        let mut bad = sample(1);
        Arc::make_mut(bad.bitmap.as_mut().unwrap()).width = u32::MAX;
        assert!(hydrate(&mut [bad], &[]).is_err());
        assert!(hydrate(&mut vec![sample(1); MAX_IMAGES + 1], &[]).is_err());
    }

    #[test]
    fn sixel_scroll_and_alternate_screen_isolation() {
        use crate::events::Events;
        let mut p = vt100::Parser::new_with_callbacks(
            4.try_into().unwrap(),
            20.try_into().unwrap(),
            4,
            Events::default(),
        );
        let images = |p: &vt100::Parser<Events>| p.callbacks().graphics.visible(p.screen());
        p.process(b"\x1b[2;2H\x1bPq#1;2;100;0;0!8~\x1b\\");
        let visible = images(&p);
        assert_eq!((visible[0].row, visible[0].col), (1, 1));
        p.process(b"\x1b[?1049h");
        assert!(images(&p).is_empty());
        p.process(b"\x1b[?1049l\x1b[4;1H\n");
        assert_eq!(images(&p)[0].row, 0);
        p.process(b"\n");
        assert!(images(&p).is_empty());
        p.screen_mut().set_scrollback(2);
        assert_eq!(images(&p)[0].row, 1);
    }
}
