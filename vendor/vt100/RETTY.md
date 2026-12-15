# Retty changes to vt100

The source, original Cargo manifest, README and MIT license come from the
published vt100 0.18.1 crate (https://github.com/doy/vt100-rust).
The workspace patches crates.io so both PTY backends and the frame reader
use the same parser.

Local changes cover normal-screen reflow, soft-wrap-aware text extraction,
cell-linked OSC 8 metadata, bounded OSC/DCS/APC framing, optional grapheme
clustering, DEC graphics and autowrap, keyboard negotiation, text styles,
focus, theme and alternate-scroll modes, SCOSC/SCORC (`CSI s`/`u`), `ESC D`/`E`,
ECMA-48 relative cursor/tab CSI (`HPR`/`VPR`/`HPB`/`VPB`/`CHT`/`CBT`),
DEC private modes 1047/1048, pending-wrap cancellation on cursor/erase ops
(including `CUB`/`BS`), wide-char `ICH`/wrap cleanup, `REP`/`RI` bounds, and a
viewport copy for synchronized updates. Query replies live in
daemon/src/queries.rs. The daemon build fingerprint includes this crate's
manifest and Rust sources. See docs/terminal-compatibility.md for tests.
