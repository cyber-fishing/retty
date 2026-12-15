//! Inline images have bounded, session-local storage. A stream sends a bitmap
//! once per visible run. Public snapshots and reconnects are self-contained.
use crate::queries::Replies;
use retty_vt::Screen;
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc};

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
        layout: PictureLayout,
    },
    Delete(Option<u32>),
}

/// Display requests that cannot be represented by the legacy cell-only fields.
///
/// `cols` and `rows` remain populated with an 8x16-cell fallback for older
/// peers. New renderers resolve automatic and pixel dimensions against their
/// real cell metrics, so font zoom does not change the image's aspect ratio.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PictureLayout {
    pub auto_width: bool,
    pub auto_height: bool,
    pub pixel_width: Option<u32>,
    pub pixel_height: Option<u32>,
    pub preserve_aspect: bool,
}

impl PictureLayout {
    fn is_legacy(&self) -> bool {
        *self == Self::default()
    }

    fn valid(&self) -> bool {
        self.pixel_width.is_none_or(|v| (1..=4096).contains(&v))
            && self.pixel_height.is_none_or(|v| (1..=4096).contains(&v))
            && !(self.auto_width && self.pixel_width.is_some())
            && !(self.auto_height && self.pixel_height.is_some())
    }

    fn dynamic_height(&self) -> bool {
        self.auto_height || self.pixel_height.is_some()
    }

    fn resolve(
        &self,
        bitmap: &Bitmap,
        cols: u16,
        rows: u16,
        cell_width: f64,
        cell_height: f64,
    ) -> Option<(f64, f64)> {
        if !bitmap.valid()
            || !self.valid()
            || !cell_width.is_finite()
            || !cell_height.is_finite()
            || cell_width <= 0.0
            || cell_height <= 0.0
        {
            return None;
        }
        let mut width = self
            .pixel_width
            .map(f64::from)
            .or_else(|| (!self.auto_width).then_some(f64::from(cols) * cell_width));
        let mut height = self
            .pixel_height
            .map(f64::from)
            .or_else(|| (!self.auto_height).then_some(f64::from(rows) * cell_height));
        let aspect = f64::from(bitmap.width) / f64::from(bitmap.height);
        match (&mut width, &mut height) {
            (None, None) => {
                width = Some(f64::from(bitmap.width));
                height = Some(f64::from(bitmap.height));
            }
            (None, Some(height)) => width = Some(*height * aspect),
            (Some(width), None) => height = Some(*width / aspect),
            (Some(width), Some(height)) if self.preserve_aspect => {
                let scale =
                    (*width / f64::from(bitmap.width)).min(*height / f64::from(bitmap.height));
                *width = f64::from(bitmap.width) * scale;
                *height = f64::from(bitmap.height) * scale;
            }
            (Some(_), Some(_)) => {}
        }
        let (width, height) = (width?, height?);
        (width.is_finite()
            && height.is_finite()
            && width > 0.0
            && height > 0.0
            && width <= f64::from(u32::MAX)
            && height <= f64::from(u32::MAX))
        .then_some((width, height))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Picture {
    pub serial: u64,
    pub row: i32,
    pub col: u16,
    pub cols: u16,
    pub rows: u16,
    #[serde(default, skip_serializing_if = "PictureLayout::is_legacy")]
    pub layout: PictureLayout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitmap: Option<Arc<Bitmap>>,
}

impl Picture {
    /// Full, unclipped display size in physical UI pixels.
    pub fn display_size(&self, cell_width: f32, cell_height: f32) -> Option<(f32, f32)> {
        let bitmap = self.bitmap.as_ref()?;
        let (width, height) = self.layout.resolve(
            bitmap,
            self.cols,
            self.rows,
            f64::from(cell_width),
            f64::from(cell_height),
        )?;
        Some((width as f32, height as f32))
    }

    fn vertical_span(&self) -> i32 {
        // Pixel-based heights depend on the renderer's zoom. Keep a bounded,
        // conservative placement in snapshots; the UI performs exact clipping.
        if self.layout.dynamic_height() {
            4096
        } else {
            i32::from(self.rows)
        }
    }
}

fn fallback_dimensions(
    bitmap: &Bitmap,
    cols: u16,
    rows: u16,
    layout: PictureLayout,
) -> Option<(u16, u16)> {
    let (width, height) = layout.resolve(bitmap, cols, rows, 8.0, 16.0)?;
    let width_cells = (width / 8.0).ceil();
    let height_cells = (height / 16.0).ceil();
    if width_cells > 4096.0 || height_cells > 4096.0 {
        return None;
    }
    let cols = u16::try_from(width_cells as u32).ok()?;
    let rows = u16::try_from(height_cells as u32).ok()?;
    Some((cols.max(1), rows.max(1)))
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
            || !p.layout.valid()
            || p.display_size(8.0, 16.0).is_none()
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
                    layout: PictureLayout {
                        auto_width: true,
                        auto_height: true,
                        ..PictureLayout::default()
                    },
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
            layout,
        } = cmd
        else {
            if let Command::Delete(id) = cmd {
                self.images
                    .retain(|s| s.alt != alt || id.is_some_and(|id| id != s.id));
            }
            return;
        };
        if !bitmap.valid() || !layout.valid() {
            return;
        }
        let Some((cols, rows)) = fallback_dimensions(&bitmap, cols, rows, layout) else {
            return;
        };
        let (row, col) = screen.cursor_position();
        let col = col.min(screen.size().1.get() - 1);
        let line = screen.scrollback_len() as i32 + i32::from(row);
        self.images
            .retain(|s| s.alt != alt || (s.picture.row, s.picture.col) != (line, col));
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
                layout,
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
            s.picture.row + s.picture.vertical_span() > 0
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
                    && p.row + p.vertical_span() > 0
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
            layout: PictureLayout::default(),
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
        let mut p = retty_vt::Parser::new_with_callbacks(
            4.try_into().unwrap(),
            20.try_into().unwrap(),
            4,
            Events::default(),
        );
        let images = |p: &retty_vt::Parser<Events>| p.callbacks().graphics.visible(p.screen());
        p.process(b"\x1b[2;2H\x1bPq#1;2;100;0;0!8~\x1b\\");
        let visible = images(&p);
        assert_eq!((visible[0].row, visible[0].col), (1, 1));
        p.process(b"\x1b[?1049h");
        assert!(images(&p).is_empty());
        p.process(b"\x1b[?1049l\x1b[4;1H\n");
        assert_eq!(images(&p)[0].row, 0);
        p.process(b"\n");
        // Automatic pixel heights are zoom-dependent, so the snapshot may carry
        // this conservative off-screen placement. The UI clips its negative row.
        assert!(images(&p).iter().all(|picture| picture.row < 0));
        p.screen_mut().set_scrollback(2);
        assert_eq!(images(&p)[0].row, 1);
    }

    #[test]
    fn fixed_protocol_samples_keep_position_scale_and_clear() {
        use crate::events::Events;
        use base64::{Engine as _, engine::general_purpose::STANDARD};

        let png = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgZGJmAQAAGQAL51pGpAAAAABJRU5ErkJggg==")
            .unwrap();
        let kitty = format!(
            "\x1b_Ga=T,i=1,f=32,s=2,v=1,c=4,r=2,C=1,q=2;{}\x1b\\",
            STANDARD.encode([0, 255, 0, 255, 0, 255, 0, 255])
        );
        let sixel = "\x1bP0;1;0q\"1;1;2;6#1;2;0;100;0!2~\x1b\\".to_string();
        let iterm = format!(
            "\x1b]1337;File=inline=1;width=16px;height=16px;preserveAspectRatio=1:{}\x07",
            STANDARD.encode(png)
        );
        for (sequence, source, one, two) in [
            (kitty, (2, 1), (40.0, 40.0), (80.0, 80.0)),
            (sixel, (2, 6), (2.0, 6.0), (2.0, 6.0)),
            (iterm, (1, 1), (16.0, 16.0), (16.0, 16.0)),
        ] {
            let mut parser = retty_vt::Parser::new_with_callbacks(
                6.try_into().unwrap(),
                20.try_into().unwrap(),
                8,
                Events::default(),
            );
            // Split every protocol at every byte boundary, not just Kitty m=1 chunks.
            for byte in b"\x1b[2;3H".iter().chain(sequence.as_bytes()) {
                parser.process(std::slice::from_ref(byte));
            }
            let visible = parser.callbacks().graphics.visible(parser.screen());
            assert_eq!(visible.len(), 1);
            let picture = &visible[0];
            assert_eq!((picture.row, picture.col), (1, 2));
            let bitmap = picture.bitmap.as_ref().unwrap();
            assert_eq!((bitmap.width, bitmap.height), source);
            assert_eq!(picture.display_size(10.0, 20.0), Some(one));
            assert_eq!(picture.display_size(20.0, 40.0), Some(two));

            parser.set_size(5.try_into().unwrap(), 18.try_into().unwrap());
            let resized = parser.callbacks().graphics.visible(parser.screen());
            assert_eq!((resized[0].row, resized[0].col), (1, 2));
            assert_eq!(resized[0].display_size(20.0, 40.0), Some(two));
            parser.set_size(6.try_into().unwrap(), 20.try_into().unwrap());
            let restored = parser.callbacks().graphics.visible(parser.screen());
            assert_eq!((restored[0].row, restored[0].col), (1, 2));

            parser.process(b"\x1b[2Jafter");
            assert!(
                parser
                    .callbacks()
                    .graphics
                    .visible(parser.screen())
                    .is_empty()
            );
            assert!(parser.screen().contents().contains("after"));
        }
    }

    #[test]
    fn kitty_placements_are_independent_and_delete_without_residue() {
        use crate::events::Events;
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let mut parser = retty_vt::Parser::new_with_callbacks(
            5.try_into().unwrap(),
            20.try_into().unwrap(),
            0,
            Events::default(),
        );
        parser.process(
            format!(
                "\x1b_Ga=t,i=7,f=32,s=1,v=1,q=2;{}\x1b\\",
                STANDARD.encode([1, 2, 3, 4])
            )
            .as_bytes(),
        );
        for row in [1, 3] {
            parser.process(format!("\x1b[{row};1H\x1b_Ga=p,i=7,c=1,r=1,C=1,q=2\x1b\\").as_bytes());
        }
        let graphics = &parser.callbacks().graphics;
        assert_eq!(graphics.images.len(), 2);
        assert_eq!(
            graphics.images[0].picture.bitmap,
            graphics.images[1].picture.bitmap
        );

        parser.process(b"\x1b_Ga=d,d=i,i=7,q=2\x1b\\");
        assert!(parser.callbacks().graphics.images.is_empty());
        parser.process(b"\x1b_Ga=p,i=7,c=1,r=1,C=1,q=2\x1b\\");
        assert_eq!(parser.callbacks().graphics.images.len(), 1);
        parser.process(b"\x1b_Ga=d,d=a,q=2\x1b\\");
        assert!(parser.callbacks().graphics.images.is_empty());
        parser.process(b"\x1b[1;1Hafter");
        assert!(parser.screen().contents().starts_with("after"));
    }

    #[test]
    fn snapshots_round_trip_layout_and_incremental_pixel_references() {
        let mut picture = sample(42);
        picture.row = -2;
        picture.col = 3;
        picture.layout = PictureLayout {
            auto_width: true,
            auto_height: true,
            preserve_aspect: true,
            ..PictureLayout::default()
        };
        let encoded = serde_json::to_string(&[picture]).unwrap();
        let mut restored: Vec<Picture> = serde_json::from_str(&encoded).unwrap();
        hydrate(&mut restored, &[]).unwrap();
        assert_eq!(restored[0].serial, 42);
        assert_eq!(restored[0].display_size(10.0, 20.0), Some((1.0, 1.0)));

        let previous = restored.clone();
        restored[0].bitmap = None;
        hydrate(&mut restored, &previous).unwrap();
        assert!(Arc::ptr_eq(
            restored[0].bitmap.as_ref().unwrap(),
            previous[0].bitmap.as_ref().unwrap()
        ));

        // Old snapshots have no layout member and retain their explicit cells.
        let legacy = r#"[{"serial":1,"row":0,"col":0,"cols":2,"rows":3,"bitmap":{"width":1,"height":1,"rgba":"AAAAAA=="}}]"#;
        let mut legacy: Vec<Picture> = serde_json::from_str(legacy).unwrap();
        hydrate(&mut legacy, &[]).unwrap();
        assert_eq!(legacy[0].layout, PictureLayout::default());
        assert_eq!(legacy[0].display_size(10.0, 20.0), Some((20.0, 60.0)));
    }

    #[test]
    fn invalid_graphics_never_swallow_following_text() {
        use crate::events::Events;
        for sequence in [
            &b"\x1b_Ga=T,f=32,s=1,v=1;!!!!\x1b\\after"[..],
            &b"\x1bPq!@\x1b\\after"[..],
            &b"\x1b]1337;File=inline=1:*\x07after"[..],
            // CAN aborts a truncated graphics string; the next bytes are text.
            &b"\x1b_Ga=T,f=100;truncated\x18after"[..],
        ] {
            let mut parser = retty_vt::Parser::new_with_callbacks(
                4.try_into().unwrap(),
                20.try_into().unwrap(),
                0,
                Events::default(),
            );
            parser.process(sequence);
            assert!(parser.callbacks().graphics.images.is_empty());
            assert!(parser.screen().contents().contains("after"));
        }
    }

    #[test]
    fn consecutive_images_obey_the_shared_position_limit() {
        use crate::events::Events;
        let mut parser = retty_vt::Parser::new_with_callbacks(
            8.try_into().unwrap(),
            40.try_into().unwrap(),
            0,
            Events::default(),
        );
        for index in 0..MAX_IMAGES + 4 {
            {
                let (screen, events) = parser.screen_and_callbacks_mut();
                events.graphics.apply(
                    screen,
                    Command::Show {
                        id: 0,
                        bitmap: Bitmap {
                            width: 1,
                            height: 1,
                            rgba: vec![0, 0, 0, 255],
                        },
                        cols: 1,
                        rows: 1,
                        advance: false,
                        layout: PictureLayout::default(),
                    },
                );
            }
            parser.process(format!("\x1b[{};{}H", index % 8 + 1, index / 8 + 1).as_bytes());
        }
        let images = &parser.callbacks().graphics.images;
        assert_eq!(images.len(), MAX_IMAGES);
        assert_eq!(images.first().unwrap().picture.serial, 5);
        assert_eq!(
            images.last().unwrap().picture.serial,
            (MAX_IMAGES + 4) as u64
        );
    }

    #[test]
    fn hydration_rejects_invalid_layouts_and_aggregate_pixel_bytes() {
        let mut invalid = sample(1);
        invalid.layout.pixel_width = Some(0);
        assert!(hydrate(&mut [invalid], &[]).is_err());
        let mut conflict = sample(1);
        conflict.layout.auto_width = true;
        conflict.layout.pixel_width = Some(1);
        assert!(hydrate(&mut [conflict], &[]).is_err());

        let large = || {
            let mut picture = sample(1);
            picture.bitmap = Some(Arc::new(Bitmap {
                width: 1024,
                height: 1024,
                rgba: vec![0; MAX_PIXELS * 4],
            }));
            picture
        };
        assert!(hydrate(&mut [large(), large()], &[]).is_err());
    }
}
