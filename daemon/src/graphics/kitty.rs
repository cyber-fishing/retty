//! A bounded decoder for the core Kitty graphics protocol.
//!
//! `feed` receives the contents of an APC sequence after `G` and before ST.
//! Only direct, base64-encoded transfers are accepted; file and shared-memory
//! transports are deliberately rejected rather than resolved by the terminal.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::read::ZlibDecoder;
use std::collections::BTreeMap;
use std::io::Read;

const MAX_AXIS: u32 = 4096;
const MAX_ENCODED_DATA: usize = 2 * 1024 * 1024;
const MAX_CACHE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHED_IMAGES: usize = 1024;
const MAX_CONTROL_BYTES: usize = 4096;
const MAX_REPLY_BYTES: usize = 256;
// RGBA scanlines can have one filter byte per row, in addition to PNG chunks.
const MAX_INFLATED_BYTES: usize = MAX_CACHE_BYTES + 64 * 1024;

#[derive(Default)]
pub(super) struct Kitty {
    pending: Option<Pending>,
    images: BTreeMap<u32, CachedImage>,
    cache_bytes: usize,
    clock: u64,
}

struct Pending {
    options: Options,
    data: Vec<u8>,
}

struct CachedImage {
    bitmap: super::Bitmap,
    last_used: u64,
}

#[derive(Clone, Copy)]
struct Error {
    code: &'static str,
    message: &'static str,
}

impl Error {
    fn invalid(message: &'static str) -> Self {
        Self {
            code: "EINVAL",
            message,
        }
    }

    fn unsupported(message: &'static str) -> Self {
        Self {
            code: "ENOTSUP",
            message,
        }
    }

    fn too_large(message: &'static str) -> Self {
        Self {
            code: "ENOSPC",
            message,
        }
    }

    fn not_found(message: &'static str) -> Self {
        Self {
            code: "ENOENT",
            message,
        }
    }
}

#[derive(Clone, Default)]
struct Options {
    action: Option<u8>,
    id: u32,
    number: u32,
    format: Option<u32>,
    compression: Option<bool>,
    width: Option<u32>,
    height: Option<u32>,
    medium: Option<u8>,
    more: Option<bool>,
    quiet: Option<u8>,
    cols: Option<u16>,
    rows: Option<u16>,
    placement: Option<u32>,
    advance: Option<bool>,
    delete: Option<u8>,
}

impl Options {
    fn quiet(&self) -> u8 {
        self.quiet.unwrap_or(0)
    }

    fn continuation_only(&self) -> bool {
        self.action.is_none()
            && self.format.is_none()
            && self.compression.is_none()
            && self.width.is_none()
            && self.height.is_none()
            && self.medium.is_none()
            && self.cols.is_none()
            && self.rows.is_none()
            && self.placement.is_none()
            && self.advance.is_none()
            && self.delete.is_none()
    }

    fn parse(data: &[u8]) -> Result<Self, (Self, Error)> {
        let mut options = Self::default();
        if data.is_empty() {
            return Ok(options);
        }

        let mut seen = [false; 256];
        for entry in data.split(|byte| *byte == b',') {
            if let Err(error) = options.parse_entry(entry, &mut seen) {
                return Err((options, error));
            }
        }
        Ok(options)
    }

    fn parse_entry(&mut self, entry: &[u8], seen: &mut [bool; 256]) -> Result<(), Error> {
        let equals = entry
            .iter()
            .position(|byte| *byte == b'=')
            .ok_or_else(|| Error::invalid("malformed control key"))?;
        if equals != 1 {
            return Err(Error::invalid("control keys must be one byte"));
        }
        let key = entry[0];
        if seen[key as usize] {
            return Err(Error::invalid("duplicate control key"));
        }
        seen[key as usize] = true;
        let value = &entry[2..];

        match key {
            b'a' => self.action = Some(single(value)?),
            b'i' => self.id = number(value)?,
            b'I' => self.number = number(value)?,
            b'f' => self.format = Some(number(value)?),
            b'o' => {
                self.compression = Some(match value {
                    b"" => false,
                    b"z" => true,
                    _ => return Err(Error::unsupported("unsupported compression")),
                });
            }
            b's' => self.width = Some(number(value)?),
            b'v' => self.height = Some(number(value)?),
            b't' => self.medium = Some(single(value)?),
            b'm' => {
                self.more = Some(match number(value)? {
                    0 => false,
                    1 => true,
                    _ => return Err(Error::invalid("m must be zero or one")),
                });
            }
            b'q' => {
                let quiet = number(value)?;
                if quiet > 2 {
                    return Err(Error::invalid("q must be between zero and two"));
                }
                self.quiet = Some(quiet as u8);
            }
            b'c' => self.cols = Some(small_number(value)?),
            b'r' => self.rows = Some(small_number(value)?),
            b'p' => self.placement = Some(number(value)?),
            b'C' => {
                self.advance = Some(match number(value)? {
                    0 => true,
                    1 => false,
                    _ => return Err(Error::invalid("C must be zero or one")),
                });
            }
            b'd' => self.delete = Some(single(value)?),
            // Unknown keys are ignored for forward compatibility. Every key is
            // still structurally validated and the complete header is bounded.
            _ => {}
        }
        Ok(())
    }
}

fn single(value: &[u8]) -> Result<u8, Error> {
    if value.len() == 1 {
        Ok(value[0])
    } else {
        Err(Error::invalid("expected a single-byte value"))
    }
}

fn number(value: &[u8]) -> Result<u32, Error> {
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return Err(Error::invalid("expected an unsigned decimal integer"));
    }
    value.iter().try_fold(0u32, |value, byte| {
        value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u32::from(byte - b'0')))
            .ok_or_else(|| Error::invalid("integer is out of range"))
    })
}

fn small_number(value: &[u8]) -> Result<u16, Error> {
    number(value)?
        .try_into()
        .map_err(|_| Error::invalid("placement dimension is out of range"))
}

impl Kitty {
    pub(super) fn feed(&mut self, data: &[u8]) -> (Option<super::Command>, Option<Vec<u8>>) {
        let separator = data.iter().position(|byte| *byte == b';');
        let header_len = separator.unwrap_or(data.len());
        let header = &data[..header_len];
        let payload = separator.map_or(&[][..], |index| &data[index + 1..]);

        if header.len() > MAX_CONTROL_BYTES {
            self.pending = None;
            return Self::failure(
                &Options::default(),
                Error::too_large("graphics control header is too large"),
            );
        }

        let options = match Options::parse(header) {
            Ok(options) => options,
            Err((options, error)) => {
                self.pending = None;
                return Self::failure(&options, error);
            }
        };

        if payload.len() > MAX_ENCODED_DATA {
            self.pending = None;
            return Self::failure(
                &options,
                Error::too_large("encoded graphics data exceeds 2 MiB"),
            );
        }

        let continuation = options.continuation_only() && options.more.is_some();
        if continuation && self.pending.is_some() {
            return self.continue_pending(options, payload);
        }
        if continuation && options.more == Some(false) {
            return Self::failure(
                &options,
                Error::invalid("continuation without an active transmission"),
            );
        }

        // A new, non-continuation command cancels an incomplete transfer.
        self.pending = None;
        if options.more == Some(true) {
            if !matches!(options.action.unwrap_or(b't'), b't' | b'T' | b'q') {
                return Self::failure(
                    &options,
                    Error::invalid("only transmissions can be chunked"),
                );
            }
            self.pending = Some(Pending {
                options,
                data: payload.to_vec(),
            });
            return (None, None);
        }

        self.finish(&options, payload)
    }

    fn continue_pending(
        &mut self,
        options: Options,
        payload: &[u8],
    ) -> (Option<super::Command>, Option<Vec<u8>>) {
        let Some(mut pending) = self.pending.take() else {
            return Self::failure(
                &options,
                Error::invalid("continuation without an active transmission"),
            );
        };
        if (options.id != 0 && options.id != pending.options.id)
            || (options.number != 0 && options.number != pending.options.number)
        {
            return Self::failure(
                &pending.options,
                Error::invalid("continuation image identifier does not match"),
            );
        }
        if options.quiet.is_some() {
            pending.options.quiet = options.quiet;
        }
        if pending.data.len() + payload.len() > MAX_ENCODED_DATA {
            return Self::failure(
                &pending.options,
                Error::too_large("encoded graphics data exceeds 2 MiB"),
            );
        }
        pending.data.extend_from_slice(payload);

        if options.more == Some(true) {
            self.pending = Some(pending);
            return (None, None);
        }
        let Pending { options, data } = pending;
        self.finish(&options, &data)
    }

    fn finish(
        &mut self,
        options: &Options,
        payload: &[u8],
    ) -> (Option<super::Command>, Option<Vec<u8>>) {
        match self.execute(options, payload) {
            Ok(command) => {
                let reply = Self::success_reply(options);
                (command, reply)
            }
            Err(error) => Self::failure(options, error),
        }
    }

    fn execute(
        &mut self,
        options: &Options,
        payload: &[u8],
    ) -> Result<Option<super::Command>, Error> {
        if options.cols.is_some_and(|v| v > 4096) || options.rows.is_some_and(|v| v > 4096) {
            return Err(Error::too_large("placement axis exceeds 4096 cells"));
        }
        match options.action.unwrap_or(b't') {
            b'q' => {
                if payload.is_empty() {
                    self.validate_capability(options)?;
                } else {
                    self.decode(options, payload)?;
                }
                Ok(None)
            }
            b't' | b'T' => {
                let action = options.action.unwrap_or(b't');
                let bitmap = self.decode(options, payload)?;
                if options.id != 0 {
                    self.cache_insert(options.id, bitmap.clone());
                }
                if action == b'T' {
                    Ok(Some(super::Command::Show {
                        id: options.id,
                        bitmap,
                        cols: options.cols.unwrap_or(0),
                        rows: options.rows.unwrap_or(0),
                        advance: options.advance.unwrap_or(true),
                        layout: super::PictureLayout {
                            auto_width: options.cols.is_none(),
                            auto_height: options.rows.is_none(),
                            ..super::PictureLayout::default()
                        },
                    }))
                } else {
                    Ok(None)
                }
            }
            b'p' => {
                if !payload.is_empty() {
                    return Err(Error::invalid("placement commands cannot carry image data"));
                }
                if options.id == 0 {
                    return Err(Error::invalid("placement requires an image id"));
                }
                let bitmap = self.cache_get(options.id).ok_or_else(|| {
                    Error::not_found("no transmitted image with the requested id")
                })?;
                Ok(Some(super::Command::Show {
                    id: options.id,
                    bitmap,
                    cols: options.cols.unwrap_or(0),
                    rows: options.rows.unwrap_or(0),
                    advance: options.advance.unwrap_or(true),
                    layout: super::PictureLayout {
                        auto_width: options.cols.is_none(),
                        auto_height: options.rows.is_none(),
                        ..super::PictureLayout::default()
                    },
                }))
            }
            b'd' => {
                if !payload.is_empty() {
                    return Err(Error::invalid("delete commands cannot carry image data"));
                }
                match options.delete.unwrap_or(b'a') {
                    b'a' => Ok(Some(super::Command::Delete(None))),
                    b'A' => {
                        self.cache_clear();
                        Ok(Some(super::Command::Delete(None)))
                    }
                    b'i' => {
                        if options.id == 0 {
                            return Err(Error::invalid("delete by id requires an image id"));
                        }
                        Ok(Some(super::Command::Delete(Some(options.id))))
                    }
                    b'I' => {
                        if options.id == 0 {
                            return Err(Error::invalid("delete by id requires an image id"));
                        }
                        self.cache_remove(options.id);
                        Ok(Some(super::Command::Delete(Some(options.id))))
                    }
                    _ => Err(Error::unsupported("unsupported delete selector")),
                }
            }
            _ => Err(Error::unsupported("unsupported graphics action")),
        }
    }

    fn validate_capability(&self, options: &Options) -> Result<(), Error> {
        self.validate_medium(options)?;
        match options.format.unwrap_or(32) {
            24 | 32 | 100 => {}
            _ => return Err(Error::unsupported("unsupported pixel format")),
        }
        validate_declared_dimensions(options)
    }

    fn validate_medium(&self, options: &Options) -> Result<(), Error> {
        if options.medium.unwrap_or(b'd') == b'd' {
            Ok(())
        } else {
            Err(Error::unsupported(
                "only direct transfers are supported; file and shared memory are disabled",
            ))
        }
    }

    fn decode(&self, options: &Options, payload: &[u8]) -> Result<super::Bitmap, Error> {
        self.validate_medium(options)?;
        validate_declared_dimensions(options)?;
        let compressed = options.compression.unwrap_or(false);
        match options.format.unwrap_or(32) {
            24 => self.decode_raw(options, payload, compressed, 3),
            32 => self.decode_raw(options, payload, compressed, 4),
            100 => {
                let decoded = decode_base64(payload)?;
                let png = if compressed {
                    inflate(&decoded, MAX_INFLATED_BYTES)?
                } else {
                    decoded
                };
                decode_png_bitmap(&png)
            }
            _ => Err(Error::unsupported("unsupported pixel format")),
        }
    }

    fn decode_raw(
        &self,
        options: &Options,
        payload: &[u8],
        compressed: bool,
        channels: usize,
    ) -> Result<super::Bitmap, Error> {
        let width = options
            .width
            .ok_or_else(|| Error::invalid("raw images require a width"))?;
        let height = options
            .height
            .ok_or_else(|| Error::invalid("raw images require a height"))?;
        let (_, source_len) = dimensions(width, height, channels)?;
        let decoded = decode_base64(payload)?;
        let decoded = if compressed {
            inflate(&decoded, source_len)?
        } else {
            decoded
        };
        if decoded.len() != source_len {
            return Err(Error::invalid("decoded pixel data has the wrong length"));
        }

        let (_, rgba_len) = dimensions(width, height, 4)?;
        if channels == 4 {
            return Ok(super::Bitmap {
                width,
                height,
                rgba: decoded,
            });
        }

        let mut rgba = Vec::with_capacity(rgba_len);
        for pixel in decoded.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
        }
        Ok(super::Bitmap {
            width,
            height,
            rgba,
        })
    }

    fn success_reply(options: &Options) -> Option<Vec<u8>> {
        if options.quiet() == 2 {
            return None;
        }
        if options.action != Some(b'q') && options.id == 0 && options.number == 0 {
            return None;
        }
        Some(reply(options.id, options.number, "OK"))
    }

    fn failure(options: &Options, error: Error) -> (Option<super::Command>, Option<Vec<u8>>) {
        let reply = if options.quiet() == 0 {
            let mut status = String::with_capacity(error.code.len() + error.message.len() + 1);
            status.push_str(error.code);
            status.push(':');
            status.push_str(error.message);
            Some(reply(options.id, options.number, &status))
        } else {
            None
        };
        (None, reply)
    }

    fn cache_insert(&mut self, id: u32, bitmap: super::Bitmap) {
        if id == 0 {
            return;
        }
        self.cache_remove(id);
        let incoming = bitmap.rgba.len();
        while !self.images.is_empty()
            && (self.images.len() >= MAX_CACHED_IMAGES
                || self.cache_bytes + incoming > MAX_CACHE_BYTES)
        {
            let oldest = self
                .images
                .iter()
                .min_by_key(|(id, image)| (image.last_used, **id))
                .map(|(id, _)| *id);
            if let Some(id) = oldest {
                self.cache_remove(id);
            }
        }

        self.clock = self.clock.wrapping_add(1);
        self.cache_bytes += incoming;
        self.images.insert(
            id,
            CachedImage {
                bitmap,
                last_used: self.clock,
            },
        );
    }

    fn cache_get(&mut self, id: u32) -> Option<super::Bitmap> {
        self.clock = self.clock.wrapping_add(1);
        let clock = self.clock;
        self.images.get_mut(&id).map(|image| {
            image.last_used = clock;
            image.bitmap.clone()
        })
    }

    fn cache_remove(&mut self, id: u32) {
        if let Some(image) = self.images.remove(&id) {
            self.cache_bytes -= image.bitmap.rgba.len();
        }
    }

    fn cache_clear(&mut self) {
        self.images.clear();
        self.cache_bytes = 0;
    }
}

fn reply(id: u32, number: u32, status: &str) -> Vec<u8> {
    let mut body = String::with_capacity(64 + status.len());
    if number != 0 {
        body.push_str("I=");
        body.push_str(&number.to_string());
    }
    if id != 0 {
        if !body.is_empty() {
            body.push(',');
        }
        body.push_str("i=");
        body.push_str(&id.to_string());
    }
    body.push(';');
    body.push_str(status);

    let mut bytes = Vec::with_capacity(body.len() + 5);
    bytes.extend_from_slice(b"\x1b_G");
    bytes.extend_from_slice(body.as_bytes());
    bytes.extend_from_slice(b"\x1b\\");
    if bytes.len() > MAX_REPLY_BYTES {
        // All current statuses are static and much shorter. Keep the bound
        // explicit so a future error message cannot create an unbounded reply.
        return b"\x1b_G;EINVAL:graphics response too long\x1b\\".to_vec();
    }
    bytes
}

fn decode_base64(payload: &[u8]) -> Result<Vec<u8>, Error> {
    STANDARD
        .decode(payload)
        .map_err(|_| Error::invalid("invalid base64 image data"))
}

fn inflate(data: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let decoder = ZlibDecoder::new(data);
    let mut output = Vec::with_capacity(limit.min(64 * 1024));
    decoder
        .take(limit as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|_| Error::invalid("invalid zlib image data"))?;
    if output.len() > limit {
        return Err(Error::too_large("decompressed image data is too large"));
    }
    Ok(output)
}

fn validate_declared_dimensions(options: &Options) -> Result<(), Error> {
    for dimension in [options.width, options.height].into_iter().flatten() {
        if dimension > MAX_AXIS {
            return Err(Error::too_large("image axis exceeds 4096 pixels"));
        }
    }
    if let (Some(width), Some(height)) = (options.width, options.height)
        && width != 0
        && height != 0
    {
        dimensions(width, height, 4)?;
    }
    Ok(())
}

fn dimensions(width: u32, height: u32, channels: usize) -> Result<(usize, usize), Error> {
    if width == 0 || height == 0 {
        return Err(Error::invalid("image dimensions must be non-zero"));
    }
    if width > MAX_AXIS || height > MAX_AXIS {
        return Err(Error::too_large("image axis exceeds 4096 pixels"));
    }
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| Error::too_large("image dimensions overflow"))?;
    if pixels > super::MAX_PIXELS {
        return Err(Error::too_large("image exceeds the pixel limit"));
    }
    let bytes = pixels
        .checked_mul(channels)
        .ok_or_else(|| Error::too_large("image byte length overflow"))?;
    Ok((pixels, bytes))
}

fn decode_png_bitmap(data: &[u8]) -> Result<super::Bitmap, Error> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if data.len() < 24 || &data[..8] != SIGNATURE || &data[12..16] != b"IHDR" {
        return Err(Error::invalid("invalid PNG image"));
    }
    let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    let (_, expected_len) = dimensions(width, height, 4)?;

    let bitmap = super::decode_png(data).ok_or_else(|| Error::invalid("invalid PNG image"))?;
    if bitmap.width != width || bitmap.height != height || bitmap.rgba.len() != expected_len {
        return Err(Error::invalid(
            "PNG decoder returned inconsistent dimensions",
        ));
    }
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    fn packet(control: &str, data: &[u8]) -> Vec<u8> {
        let mut packet = control.as_bytes().to_vec();
        packet.push(b';');
        packet.extend_from_slice(data);
        packet
    }

    fn encoded(data: &[u8]) -> Vec<u8> {
        STANDARD.encode(data).into_bytes()
    }

    fn status(reply: Option<Vec<u8>>) -> String {
        String::from_utf8(reply.expect("expected a graphics reply")).unwrap()
    }

    fn pixel(rgba: [u8; 4]) -> super::super::Bitmap {
        super::super::Bitmap {
            width: 1,
            height: 1,
            rgba: rgba.to_vec(),
        }
    }

    fn assert_no_output(output: (Option<super::super::Command>, Option<Vec<u8>>)) {
        let (command, reply) = output;
        assert!(command.is_none());
        assert!(reply.is_none());
    }

    #[test]
    fn query_replies_without_displaying_or_caching() {
        let mut kitty = Kitty::default();
        let request = packet("i=31,a=q,s=1,v=1,f=24", &encoded(&[1, 2, 3]));
        let (command, reply) = kitty.feed(&request);
        assert!(command.is_none());
        assert_eq!(reply, Some(b"\x1b_Gi=31;OK\x1b\\".to_vec()));
        assert!(kitty.images.is_empty());

        let (command, reply) = kitty.feed(b"a=q,i=32");
        assert!(command.is_none());
        assert_eq!(reply, Some(b"\x1b_Gi=32;OK\x1b\\".to_vec()));
    }

    #[test]
    fn direct_rgba_displays_and_can_be_placed_later() {
        let mut kitty = Kitty::default();
        let request = packet("a=T,i=7,f=32,s=1,v=1,c=12,r=3,C=1", &encoded(&[1, 2, 3, 4]));
        let (command, reply) = kitty.feed(&request);
        assert_eq!(reply, Some(b"\x1b_Gi=7;OK\x1b\\".to_vec()));
        match command {
            Some(super::super::Command::Show {
                id,
                bitmap,
                cols,
                rows,
                advance,
                ..
            }) => {
                assert_eq!(id, 7);
                assert_eq!(bitmap.width, 1);
                assert_eq!(bitmap.height, 1);
                assert_eq!(bitmap.rgba, [1, 2, 3, 4]);
                assert_eq!(cols, 12);
                assert_eq!(rows, 3);
                assert!(!advance);
            }
            _ => panic!("expected show command"),
        }

        let (command, reply) = kitty.feed(b"a=p,i=7");
        assert!(reply.is_some());
        match command {
            Some(super::super::Command::Show {
                bitmap,
                advance,
                cols,
                rows,
                ..
            }) => {
                assert_eq!(bitmap.rgba, [1, 2, 3, 4]);
                assert!(advance);
                assert_eq!(cols, 0);
                assert_eq!(rows, 0);
            }
            _ => panic!("expected placement command"),
        }
    }

    #[test]
    fn rgb_and_zlib_rgba_are_decoded() {
        let mut kitty = Kitty::default();
        let (command, _) = kitty.feed(&packet("a=T,f=24,s=1,v=1", &encoded(&[10, 20, 30])));
        match command {
            Some(super::super::Command::Show { bitmap, .. }) => {
                assert_eq!(bitmap.rgba, [10, 20, 30, 255]);
            }
            _ => panic!("expected RGB show command"),
        }

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&[4, 5, 6, 7]).unwrap();
        let compressed = encoder.finish().unwrap();
        let (command, reply) =
            kitty.feed(&packet("a=T,i=8,f=32,o=z,s=1,v=1", &encoded(&compressed)));
        assert!(status(reply).ends_with(";OK\x1b\\"));
        match command {
            Some(super::super::Command::Show { bitmap, .. }) => {
                assert_eq!(bitmap.rgba, [4, 5, 6, 7]);
            }
            _ => panic!("expected compressed RGBA show command"),
        }
    }

    #[test]
    fn png_is_decoded_and_dimension_checked() {
        // A valid 1x1 RGBA PNG, independently stored as base64 for readability.
        let png = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgZGJmAQAAGQAL51pGpAAAAABJRU5ErkJggg==")
            .unwrap();
        let mut kitty = Kitty::default();
        let (command, reply) = kitty.feed(&packet("a=T,f=100", &encoded(&png)));
        assert!(reply.is_none(), "anonymous success must not reply");
        match command {
            Some(super::super::Command::Show { bitmap, .. }) => {
                assert_eq!((bitmap.width, bitmap.height), (1, 1));
                assert_eq!(bitmap.rgba, [1, 2, 3, 4]);
            }
            _ => panic!("expected PNG show command"),
        }

        let mut oversized = png;
        oversized[16..20].copy_from_slice(&4097u32.to_be_bytes());
        let (command, reply) = kitty.feed(&packet("a=T,i=9,f=100", &encoded(&oversized)));
        assert!(command.is_none());
        assert!(status(reply).contains("ENOSPC:"));
    }

    #[test]
    fn chunks_are_assembled_before_decoding() {
        let rgba = [1, 2, 3, 4, 5, 6, 7, 8];
        let encoded = encoded(&rgba);
        let mut kitty = Kitty::default();

        let first = packet("a=T,i=9,f=32,s=2,v=1,m=1", &encoded[..5]);
        assert_no_output(kitty.feed(&first));
        let middle = packet("i=9,m=1", &encoded[5..9]);
        assert_no_output(kitty.feed(&middle));
        let last = packet("i=9,m=0", &encoded[9..]);
        let (command, reply) = kitty.feed(&last);
        assert_eq!(reply, Some(b"\x1b_Gi=9;OK\x1b\\".to_vec()));
        match command {
            Some(super::super::Command::Show { id, bitmap, .. }) => {
                assert_eq!(id, 9);
                assert_eq!(bitmap.rgba, rgba);
            }
            _ => panic!("expected completed chunked image"),
        }
    }

    #[test]
    fn bad_continuations_abort_the_pending_transfer() {
        let mut kitty = Kitty::default();
        let first = packet("a=T,i=4,f=32,s=1,v=1,m=1", b"AAAA");
        assert_no_output(kitty.feed(&first));

        let (command, reply) = kitty.feed(&packet("i=5,m=0", b"AAAA"));
        assert!(command.is_none());
        assert!(status(reply).contains("EINVAL:"));
        assert!(kitty.pending.is_none());

        let (command, reply) = kitty.feed(&packet("i=4,m=0", b"AAAA"));
        assert!(command.is_none());
        assert!(status(reply).contains("continuation without an active"));
    }

    #[test]
    fn quiet_modes_and_anonymous_success_do_not_create_replies() {
        let mut kitty = Kitty::default();
        let bad = packet("a=T,i=3,f=32,s=1,v=1,q=1", b"not base64");
        assert_no_output(kitty.feed(&bad));
        let bad = packet("a=T,i=3,f=32,s=1,v=1,q=2", b"not base64");
        assert_no_output(kitty.feed(&bad));

        let good = packet("a=T,f=32,s=1,v=1", &encoded(&[1, 2, 3, 4]));
        let (command, reply) = kitty.feed(&good);
        assert!(command.is_some());
        assert!(reply.is_none());

        let (command, reply) = kitty.feed(b"a=q,i=3,q=2");
        assert!(command.is_none());
        assert!(reply.is_none());
    }

    #[test]
    fn external_transports_are_rejected_without_opening_payloads() {
        for &medium in b"fts" {
            let mut kitty = Kitty::default();
            let control = format!("a=T,i=1,t={},f=100", char::from(medium));
            let (command, reply) = kitty.feed(&packet(&control, &encoded(b"/etc/passwd")));
            assert!(command.is_none());
            let reply = status(reply);
            assert!(reply.contains("ENOTSUP:"), "{reply:?}");
            assert!(!reply.contains("/etc/passwd"));
            assert!(kitty.images.is_empty());
        }
    }

    #[test]
    fn delete_commands_update_the_cache() {
        let mut kitty = Kitty::default();
        for id in [5, 6] {
            let control = format!("a=t,i={id},f=32,s=1,v=1,q=2");
            let (command, reply) = kitty.feed(&packet(&control, &encoded(&[0, 0, 0, 255])));
            assert!(command.is_none());
            assert!(reply.is_none());
        }
        assert_eq!(kitty.images.len(), 2);

        let (command, _) = kitty.feed(b"a=d,d=i,i=5");
        assert!(matches!(
            command,
            Some(super::super::Command::Delete(Some(5)))
        ));
        assert!(kitty.images.contains_key(&5));
        let (command, _) = kitty.feed(b"a=p,i=5,q=2");
        assert!(matches!(command, Some(super::super::Command::Show { .. })));

        let (command, _) = kitty.feed(b"a=d,d=I,i=5");
        assert!(matches!(
            command,
            Some(super::super::Command::Delete(Some(5)))
        ));
        assert!(!kitty.images.contains_key(&5));
        let (command, reply) = kitty.feed(b"a=p,i=5");
        assert!(command.is_none());
        assert!(status(reply).contains("ENOENT:"));

        let (command, _) = kitty.feed(b"a=d,d=a");
        assert!(matches!(command, Some(super::super::Command::Delete(None))));
        assert_eq!(kitty.images.len(), 1);
        let (command, _) = kitty.feed(b"a=d,d=A");
        assert!(matches!(command, Some(super::super::Command::Delete(None))));
        assert!(kitty.images.is_empty());
        assert_eq!(kitty.cache_bytes, 0);
    }

    #[test]
    fn malformed_data_does_not_replace_a_cached_image() {
        let mut kitty = Kitty::default();
        let good = packet("a=t,i=7,f=32,s=1,v=1", &encoded(&[1, 2, 3, 4]));
        kitty.feed(&good);
        let bad = packet("a=T,i=7,f=32,s=1,v=1", &encoded(&[1, 2, 3]));
        let (command, reply) = kitty.feed(&bad);
        assert!(command.is_none());
        assert!(status(reply).contains("EINVAL:"));

        let cached = kitty.cache_get(7).unwrap();
        assert_eq!(cached.rgba, [1, 2, 3, 4]);
    }

    #[test]
    fn encoded_control_and_image_limits_are_enforced() {
        let mut kitty = Kitty::default();
        let (command, reply) =
            kitty.feed(&packet("a=T,i=1,f=32,s=4097,v=1", &encoded(&[0, 0, 0, 0])));
        assert!(command.is_none());
        assert!(status(reply).contains("ENOSPC:"));

        let (command, reply) = kitty.feed(&packet(
            "a=T,i=1,f=32,s=4096,v=4096",
            &encoded(&[0, 0, 0, 0]),
        ));
        assert!(command.is_none());
        assert!(status(reply).contains("ENOSPC:"));

        let (command, reply) = kitty.feed(&packet(
            "a=T,i=1,f=32,s=1,v=1,c=4097",
            &encoded(&[0, 0, 0, 0]),
        ));
        assert!(command.is_none());
        assert!(status(reply).contains("ENOSPC:"));

        let mut request = b"a=T,i=1,f=100;".to_vec();
        request.resize(request.len() + MAX_ENCODED_DATA + 1, b'A');
        let (command, reply) = kitty.feed(&request);
        assert!(command.is_none());
        let reply = status(reply);
        assert!(reply.contains("ENOSPC:"));
        assert!(reply.len() <= MAX_REPLY_BYTES);

        let oversized_header = vec![b'x'; MAX_CONTROL_BYTES + 1];
        let (_, reply) = kitty.feed(&oversized_header);
        assert!(status(reply).contains("ENOSPC:"));
    }

    #[test]
    fn cache_is_bounded_by_entry_count_and_rgba_bytes() {
        let mut by_count = Kitty::default();
        for id in 1..=(MAX_CACHED_IMAGES as u32 + 1) {
            by_count.cache_insert(id, pixel([1, 2, 3, 4]));
        }
        assert_eq!(by_count.images.len(), MAX_CACHED_IMAGES);
        assert!(!by_count.images.contains_key(&1));
        assert!(
            by_count
                .images
                .contains_key(&(MAX_CACHED_IMAGES as u32 + 1))
        );
        assert!(by_count.cache_bytes <= MAX_CACHE_BYTES);

        let mut by_size = Kitty::default();
        let large = super::super::Bitmap {
            width: 1024,
            height: 1024,
            rgba: vec![0; 4 * 1024 * 1024],
        };
        by_size.cache_insert(1, large);
        by_size.cache_insert(2, pixel([1, 2, 3, 4]));
        assert!(!by_size.images.contains_key(&1));
        assert_eq!(by_size.cache_bytes, 4);
    }
}
