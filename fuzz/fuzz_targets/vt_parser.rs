#![no_main]

use std::num::NonZeroU16;

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use retty_vt::Parser;

#[derive(Arbitrary, Debug)]
enum Op {
    Bytes(Vec<u8>),
    Resize(u8, u8),
    Scroll(u16),
    ClearHistory,
    CheckFormat,
}

#[derive(Arbitrary, Debug)]
struct Program {
    init_rows: u8,
    init_cols: u8,
    ops: Vec<Op>,
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.clamp(1, 120)).unwrap()
}

fuzz_target!(|prog: Program| {
    let init_r = nz(u16::from(prog.init_rows % 24) + 1);
    let init_c = nz(u16::from(prog.init_cols % 80) + 1);
    let mut parser = Parser::new(init_r, init_c, 32);

    for op in prog.ops.into_iter().take(128) {
        match op {
            Op::Bytes(bytes) => {
                parser.process(&bytes);
            }
            Op::Resize(r, c) => {
                parser.set_size(nz(u16::from(r % 24) + 1), nz(u16::from(c % 80) + 1));
            }
            Op::Scroll(offset) => {
                parser.screen_mut().set_scrollback(usize::from(offset % 64));
            }
            Op::ClearHistory => {
                parser.screen_mut().clear_scrollback();
            }
            Op::CheckFormat => {
                let s = parser.screen();
                let vp = s.viewport();
                assert_eq!(vp.contents(), s.contents());
                let _ = s.state_formatted();
            }
        }

        let s = parser.screen();
        let (rows, cols) = s.size();
        let (cr, cc) = s.cursor_position();
        assert!(cr < rows.get());
        assert!(cc <= cols.get());
        assert!(s.scrollback() <= s.scrollback_len());
        assert!(s.scrollback_len() <= s.scrollback_capacity());
        for r in 0..rows.get() {
            for c in 0..cols.get() {
                let cell = s.cell(r, c).unwrap();
                if cell.is_wide() {
                    assert!(c + 1 < cols.get());
                    assert!(s.cell(r, c + 1).unwrap().is_wide_continuation());
                }
                if cell.is_wide_continuation() {
                    assert!(c > 0);
                    assert!(s.cell(r, c - 1).unwrap().is_wide());
                }
            }
        }
    }
});
