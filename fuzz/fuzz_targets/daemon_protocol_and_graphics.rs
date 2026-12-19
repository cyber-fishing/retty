#![no_main]

use libfuzzer_sys::fuzz_target;
use retty_daemon::{fuzz_wire_frame, graphics::Graphics, notes::extract_local_images, queries::Replies};
use retty_vt::Parser;
use std::num::NonZeroU16;

fuzz_target!(|data: &[u8]| {
    // 1. Protocol 16 binary framing + Request/Response JSON validation.
    fuzz_wire_frame(data);

    // 2. Inline graphics decoders (Kitty, Sixel, iTerm2 OSC 1337).
    let mut parser = Parser::new(NonZeroU16::new(24).unwrap(), NonZeroU16::new(80).unwrap(), 16);
    let mut gfx = Graphics::default();
    let mut replies = Replies::default();
    gfx.kitty(parser.screen_mut(), data, &mut replies);
    gfx.sixel(parser.screen_mut(), &[0, 0, 0], data);
    gfx.osc(parser.screen_mut(), &[b"1337", data]);

    // 3. Markdown local image path extractor (must never panic on adversarial syntax).
    let text = String::from_utf8_lossy(data);
    let imgs = extract_local_images(&text);
    for img in &imgs {
        assert!(!img.is_empty());
        assert!(!img.chars().any(char::is_control));
    }
});
