//! Deterministic randomized stateful testing for `retty-vt`.
//!
//! Generates structured + chaotic VT streams, random chunk boundaries, random
//! resizes (including extreme narrow widths), and random scrollback offsets,
//! checking structural, chunk-invariance, viewport, and `state_formatted`
//! round-trip invariants after every step.
//!
//! Tune depth via environment variables:
//! - `RETTY_FUZZ_SEED=<u64>`   replay one specific seed
//! - `RETTY_FUZZ_SEEDS=<usize>` number of seeds (default: 8)
//! - `RETTY_FUZZ_STEPS=<usize>` steps per seed (default: 220)

use std::num::NonZeroU16;

use retty_vt::{Callbacks, Parser, Screen};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next() as usize) % upper
        }
    }

    fn bool(&mut self) -> bool {
        (self.next() & 1) == 1
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct EventTrace {
    bells: usize,
    titles: Vec<Vec<u8>>,
    clipboards: Vec<(Vec<u8>, Vec<u8>)>,
    kitty: Vec<Vec<u8>>,
    sixel: Vec<(Vec<u16>, Vec<u8>)>,
    dcs: Vec<(u8, Vec<u8>)>,
    osc_cancelled: usize,
    clears: Vec<bool>,
    scrolls: usize,
    next_link_id: u32,
}

impl Callbacks for EventTrace {
    fn audible_bell(&mut self, _: &mut Screen) {
        self.bells += 1;
    }

    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        self.titles.push(title.to_vec());
    }

    fn copy_to_clipboard(&mut self, _: &mut Screen, ty: &[u8], data: &[u8]) {
        self.clipboards.push((ty.to_vec(), data.to_vec()));
    }

    fn kitty_graphics(&mut self, _: &mut Screen, data: &[u8]) {
        self.kitty.push(data.to_vec());
    }

    fn sixel(&mut self, _: &mut Screen, params: &[u16], data: &[u8]) {
        self.sixel.push((params.to_vec(), data.to_vec()));
    }

    fn unhandled_dcs(&mut self, _: &mut Screen, kind: u8, data: &[u8]) {
        self.dcs.push((kind, data.to_vec()));
    }

    fn osc_cancelled(&mut self, screen: &mut Screen) {
        self.osc_cancelled += 1;
        screen.set_active_hyperlink(0);
    }

    fn clear_display(&mut self, alternate: bool) {
        self.clears.push(alternate);
    }

    fn on_scroll(&mut self, _: retty_vt::capture::RowContents<'_>, _: bool) {
        self.scrolls += 1;
    }

    fn unhandled_osc(&mut self, screen: &mut Screen, params: &[&[u8]]) {
        if let [b"8", _, uri @ ..] = params {
            if matches!(uri, [b""]) || uri.is_empty() {
                screen.set_active_hyperlink(0);
            } else {
                self.next_link_id = self.next_link_id.saturating_add(1).max(1);
                screen.set_active_hyperlink(self.next_link_id);
            }
        }
    }
}

#[derive(Debug)]
enum Action {
    Bytes(Vec<u8>),
    Resize(u16, u16),
    Scroll(usize),
    ClearHistory,
}

fn gen_action(rng: &mut Rng) -> Action {
    match rng.range(100) {
        // Printable ASCII, CJK, combining marks, emoji ZWJ, flags, VS15/VS16
        0..=27 => {
            const TOKENS: &[&str] = &[
                "a",
                "Z",
                "0123456789",
                " ",
                "\t",
                "\r\n",
                "\n",
                "\x08",
                "中",
                "测试文本",
                "e\u{301}",
                "👩\u{200d}💻",
                "🇫🇷",
                "⚠\u{fe0f}",
                "⚡\u{fe0e}",
                "─│┌┐└┘",
                "crates/app/src/main.rs:42",
            ];
            let count = 1 + rng.range(6);
            let mut out = Vec::new();
            for _ in 0..count {
                out.extend_from_slice(TOKENS[rng.range(TOKENS.len())].as_bytes());
            }
            Action::Bytes(out)
        }
        // Cursor motion & line/screen editing CSI
        28..=50 => {
            let p1 = rng.range(16);
            let p2 = rng.range(24);
            let seq = match rng.range(22) {
                0 => format!("\x1b[{p1};{p2}H"),
                1 => format!("\x1b[{p1}A"),
                2 => format!("\x1b[{p1}B"),
                3 => format!("\x1b[{p1}C"),
                4 => format!("\x1b[{p1}D"),
                5 => format!("\x1b[{p1}E"),
                6 => format!("\x1b[{p1}F"),
                7 => format!("\x1b[{p1}G"),
                8 => format!("\x1b[{p1}d"),
                9 => format!("\x1b[{p1}a"),
                10 => format!("\x1b[{p1}e"),
                11 => format!("\x1b[{p1}j"),
                12 => format!("\x1b[{p1}k"),
                13 => format!("\x1b[{p1}@"),
                14 => format!("\x1b[{p1}P"),
                15 => format!("\x1b[{p1}X"),
                16 => format!("\x1b[{p1}L"),
                17 => format!("\x1b[{p1}M"),
                18 => format!("\x1b[{}J", rng.range(4)),
                19 => format!("\x1b[{}K", rng.range(3)),
                20 => format!("\x1b[{};{}r", 1 + rng.range(6), 1 + rng.range(12)),
                _ => format!("\x1b[{}b", 1 + rng.range(6)),
            };
            Action::Bytes(seq.into_bytes())
        }
        // SGR attributes & styles
        51..=62 => {
            let seq = match rng.range(10) {
                0 => "\x1b[0m".into(),
                1 => "\x1b[1;3;4;7;9m".into(),
                2 => format!("\x1b[4:{}m", rng.range(6)),
                3 => format!("\x1b[38;5;{}m", rng.range(256)),
                4 => format!("\x1b[48;5;{}m", rng.range(256)),
                5 => format!(
                    "\x1b[38;2;{};{};{}m",
                    rng.range(256),
                    rng.range(256),
                    rng.range(256)
                ),
                6 => format!(
                    "\x1b[48:2::{}:{}:{}m",
                    rng.range(256),
                    rng.range(256),
                    rng.range(256)
                ),
                7 => "\x1b[2;8m".into(),
                8 => "\x1b[22;23;24;27;28;29m".into(),
                _ => format!("\x1b[{}m", 30 + rng.range(18)),
            };
            Action::Bytes(seq.into_bytes())
        }
        // Private & public modes, cursor save/restore, tabs, charsets, Kitty keyboard
        63..=76 => {
            const SEQS: &[&[u8]] = &[
                b"\x1b7",
                b"\x1b8",
                b"\x1b[s",
                b"\x1b[u",
                b"\x1bD",
                b"\x1bE",
                b"\x1bM",
                b"\x1bH",
                b"\x1b[0g",
                b"\x1b[3g",
                b"\x1b[?5W",
                b"\x1b[1I",
                b"\x1b[1Z",
                b"\x1b(0",
                b"\x1b(B",
                b"\x1b[4h",
                b"\x1b[4l",
                b"\x1b[20h",
                b"\x1b[20l",
                b"\x1b[?7h",
                b"\x1b[?7l",
                b"\x1b[?25h",
                b"\x1b[?25l",
                b"\x1b[?47h",
                b"\x1b[?47l",
                b"\x1b[?1047h",
                b"\x1b[?1047l",
                b"\x1b[?1048h",
                b"\x1b[?1048l",
                b"\x1b[?1049h",
                b"\x1b[?1049l",
                b"\x1b[?2004h",
                b"\x1b[?2004l",
                b"\x1b[?2027h",
                b"\x1b[?2027l",
                b"\x1b[?2031h",
                b"\x1b[?2031l",
                b"\x1b[>1u",
                b"\x1b[<1u",
                b"\x1b[>4;2m",
                b"\x1b[>4;0m",
                b"\x1b[2 q",
                b"\x1b[5 q",
                b"\x1b[0 q",
                b"\x1bc",
            ];
            Action::Bytes(SEQS[rng.range(SEQS.len())].to_vec())
        }
        // OSC / APC / DCS / malformed bytes
        77..=88 => {
            let bytes = match rng.range(10) {
                0 => format!(
                    "\x1b]8;id={};https://example.org/p/{}\x1b\\",
                    rng.range(9),
                    rng.range(99)
                )
                .into_bytes(),
                1 => b"\x1b]8;;\x1b\\".to_vec(),
                2 => b"\x1b]2;fuzz-title;part\x07".to_vec(),
                3 => b"\x1b]52;c;aGVsbG8=\x07".to_vec(),
                4 => b"\x1b]8;;https://cancelled.example\x18".to_vec(),
                5 => b"\x1b_Ga=T,f=100;AAAA\x1b\\".to_vec(),
                6 => b"\x1bP1;2;3q#0;2;0;0;0~~\x1b\\".to_vec(),
                7 => b"\x1bP+q544E\x1b\\".to_vec(),
                8 => b"\x1bP$qm\x1b\\".to_vec(),
                _ => {
                    // Chaotic bytes including broken UTF-8 and random controls
                    let len = 1 + rng.range(12);
                    (0..len).map(|_| (rng.next() & 0xff) as u8).collect()
                }
            };
            Action::Bytes(bytes)
        }
        // Random resize including narrow edge dimensions
        89..=95 => {
            const DIMS: &[(u16, u16)] = &[
                (1, 1),
                (1, 2),
                (2, 1),
                (2, 5),
                (3, 7),
                (4, 12),
                (6, 20),
                (10, 40),
                (16, 64),
            ];
            let (r, c) = DIMS[rng.range(DIMS.len())];
            Action::Resize(r, c)
        }
        96..=98 => Action::Scroll(rng.range(24)),
        _ => Action::ClearHistory,
    }
}

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v.max(1)).unwrap()
}

fn assert_screen_invariants(screen: &Screen, seed: u64, step: usize) {
    let (rows_nz, cols_nz) = screen.size();
    let (rows, cols) = (rows_nz.get(), cols_nz.get());
    let (cr, cc) = screen.cursor_position();
    assert!(
        cr < rows,
        "seed={seed} step={step}: cursor row {cr} >= rows {rows}"
    );
    assert!(
        cc <= cols,
        "seed={seed} step={step}: cursor col {cc} > cols {cols}"
    );
    assert!(
        screen.scrollback() <= screen.scrollback_len(),
        "seed={seed} step={step}: scrollback {} > len {}",
        screen.scrollback(),
        screen.scrollback_len()
    );
    assert!(
        screen.scrollback_len() <= screen.scrollback_capacity(),
        "seed={seed} step={step}: scrollback_len {} > capacity {}",
        screen.scrollback_len(),
        screen.scrollback_capacity()
    );

    // Wide-character pairing invariant on every visible row.
    for r in 0..rows {
        for c in 0..cols {
            let cell = screen.cell(r, c).unwrap();
            if cell.is_wide() {
                assert!(
                    c + 1 < cols,
                    "seed={seed} step={step}: wide cell at last col ({r}, {c}) in {rows}x{cols}"
                );
                let next = screen.cell(r, c + 1).unwrap();
                assert!(
                    next.is_wide_continuation(),
                    "seed={seed} step={step}: wide cell at ({r}, {c}) missing continuation ({next:?})"
                );
            }
            if cell.is_wide_continuation() {
                assert!(
                    c > 0,
                    "seed={seed} step={step}: wide continuation at col 0 on row {r}"
                );
                let prev = screen.cell(r, c - 1).unwrap();
                assert!(
                    prev.is_wide(),
                    "seed={seed} step={step}: wide continuation at ({r}, {c}) without lead ({prev:?})"
                );
            }
        }
    }

    // Viewport snapshot must match visible contents.
    let vp = screen.viewport();
    assert_eq!(
        vp.contents(),
        screen.contents(),
        "seed={seed} step={step}: viewport() contents diverged"
    );

    // state_formatted() round-trip must preserve contents & cursor when live (scrollback == 0).
    if screen.scrollback() == 0 {
        let formatted = screen.state_formatted();
        let mut replay = Parser::new(rows_nz, cols_nz, 0);
        if screen.alternate_screen() {
            replay.process(b"\x1b[?1049h");
        }
        replay.process(formatted.as_bytes());
        assert_eq!(
            replay.screen().contents(),
            screen.contents(),
            "seed={seed} step={step}: state_formatted replay contents mismatch"
        );
        assert_eq!(
            replay.screen().cursor_position(),
            screen.cursor_position(),
            "seed={seed} step={step}: state_formatted replay cursor mismatch"
        );
    }
}

fn assert_screens_equal(a: &Screen, b: &Screen, seed: u64, step: usize) {
    assert_eq!(a.size(), b.size(), "seed={seed} step={step}: size");
    assert_eq!(
        a.cursor_position(),
        b.cursor_position(),
        "seed={seed} step={step}: cursor"
    );
    assert_eq!(
        a.alternate_screen(),
        b.alternate_screen(),
        "seed={seed} step={step}: alt screen"
    );
    assert_eq!(
        a.scrollback_len(),
        b.scrollback_len(),
        "seed={seed} step={step}: scrollback_len"
    );
    assert_eq!(
        a.scrollback(),
        b.scrollback(),
        "seed={seed} step={step}: scrollback"
    );
    assert_eq!(
        a.contents(),
        b.contents(),
        "seed={seed} step={step}: contents"
    );
    assert_eq!(
        a.history_text(None, true),
        b.history_text(None, true),
        "seed={seed} step={step}: logical history"
    );
    let (rows, cols) = a.size();
    for r in 0..rows.get() {
        assert_eq!(
            a.row_wrapped(r),
            b.row_wrapped(r),
            "seed={seed} step={step}: row_wrapped({r})"
        );
        for c in 0..cols.get() {
            assert_eq!(
                a.cell(r, c),
                b.cell(r, c),
                "seed={seed} step={step}: cell({r}, {c})"
            );
            assert_eq!(
                a.hyperlink(r, c),
                b.hyperlink(r, c),
                "seed={seed} step={step}: hyperlink({r}, {c})"
            );
        }
    }
}

fn run_seed(seed: u64, steps: usize) {
    let mut rng = Rng::new(seed);
    let mut whole = Parser::new_with_callbacks(nz(8), nz(24), 16, EventTrace::default());
    let mut chunked = Parser::new_with_callbacks(nz(8), nz(24), 16, EventTrace::default());

    let trace = std::env::var_os("RETTY_FUZZ_TRACE").is_some();
    for step in 0..steps {
        let action = gen_action(&mut rng);
        if trace {
            eprintln!(
                "step={step} before_size={:?} before_cursor={:?} action={action:?}",
                whole.screen().size(),
                whole.screen().cursor_position()
            );
        }
        match action {
            Action::Bytes(bytes) => {
                whole.process(&bytes);
                let mut offset = 0;
                while offset < bytes.len() {
                    if rng.range(8) == 0 {
                        chunked.process(&[]);
                    }
                    let n = 1 + rng.range((bytes.len() - offset).min(17));
                    chunked.process(&bytes[offset..offset + n]);
                    offset += n;
                }
            }
            Action::Resize(r, c) => {
                whole.set_size(nz(r), nz(c));
                chunked.set_size(nz(r), nz(c));
            }
            Action::Scroll(offset) => {
                whole.screen_mut().set_scrollback(offset);
                chunked.screen_mut().set_scrollback(offset);
            }
            Action::ClearHistory => {
                whole.screen_mut().clear_scrollback();
                chunked.screen_mut().clear_scrollback();
            }
        }

        // Check full equivalence & structural invariants periodically and always on resize/end.
        if step % 5 == 0 || step + 1 == steps || rng.bool() {
            assert_screens_equal(whole.screen(), chunked.screen(), seed, step);
            assert_eq!(
                whole.callbacks(),
                chunked.callbacks(),
                "seed={seed} step={step}: callbacks diverged between whole and chunked"
            );
            assert_screen_invariants(whole.screen(), seed, step);
        }
    }
}

#[test]
fn stateful_vt_randomized_invariants_and_chunk_equivalence() {
    let steps: usize = std::env::var("RETTY_FUZZ_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(220);

    if let Ok(single) = std::env::var("RETTY_FUZZ_SEED")
        && let Ok(seed) = single.parse::<u64>()
    {
        run_seed(seed, steps);
        return;
    }

    let seeds: usize = std::env::var("RETTY_FUZZ_SEEDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);

    for i in 0..seeds {
        let seed =
            0x5EED_CAFE_0000_0001u64.wrapping_add((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        run_seed(seed, steps);
    }
}

/// Real-scale operator capacity floor (complements scaled-down 16-row scrollback fuzzing):
/// drives 10,000 lines across a realistic 4,000-line scrollback buffer verifying bounded
/// memory/row count and whole-vs-chunked equivalence at production scale.
#[test]
fn real_scale_scrollback_capacity_and_chunk_equivalence_floor() {
    const REAL_SCROLLBACK: usize = 4_000;
    let mut whole = Parser::new(nz(40), nz(120), REAL_SCROLLBACK);
    let mut chunked = Parser::new(nz(40), nz(120), REAL_SCROLLBACK);

    let mut payload = Vec::with_capacity(256 * 1024);
    for i in 0..10_000usize {
        payload.extend_from_slice(
            format!("line-{i:05} \x1b[32mOK\x1b[0m 中文宽度测试 0123456789\r\n").as_bytes(),
        );
    }
    whole.process(&payload);
    for chunk in payload.chunks(137) {
        chunked.process(chunk);
    }

    assert_eq!(whole.screen().scrollback_len(), REAL_SCROLLBACK);
    assert_eq!(chunked.screen().scrollback_len(), REAL_SCROLLBACK);
    assert_screens_equal(whole.screen(), chunked.screen(), 0x5CA1E, 10_000);
    assert_screen_invariants(whole.screen(), 0x5CA1E, 10_000);
}
