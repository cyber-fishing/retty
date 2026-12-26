//! Streaming regressions for the public retty-vt parser API.
//!
//! These tests deliberately avoid daemon internals and external fuzzing crates.

use retty_vt::{Callbacks, Parser, Screen};
use std::num::NonZeroU16;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug, Eq, PartialEq)]
enum Event {
    Bell,
    Clipboard(Vec<u8>, Vec<u8>),
    Control(u8),
    Csi {
        first: Option<u8>,
        second: Option<u8>,
        params: Vec<Vec<u16>>,
        op: char,
    },
    Osc(Vec<Vec<u8>>),
    OscCancelled,
    Resize(u16, u16),
    Scroll(String, bool),
    Title(Vec<u8>),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Events {
    log: Vec<Event>,
}

impl Callbacks for Events {
    fn audible_bell(&mut self, _: &mut Screen) {
        self.log.push(Event::Bell);
    }

    fn copy_to_clipboard(&mut self, _: &mut Screen, ty: &[u8], data: &[u8]) {
        self.log.push(Event::Clipboard(ty.to_vec(), data.to_vec()));
    }

    fn resize(&mut self, _: &mut Screen, request: (u16, u16)) {
        self.log.push(Event::Resize(request.0, request.1));
    }

    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        self.log.push(Event::Title(title.to_vec()));
    }

    fn unhandled_control(&mut self, _: &mut Screen, byte: u8) {
        self.log.push(Event::Control(byte));
    }

    fn unhandled_csi(
        &mut self,
        _: &mut Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        op: char,
    ) {
        self.log.push(Event::Csi {
            first,
            second,
            params: params.iter().map(|param| param.to_vec()).collect(),
            op,
        });
    }

    fn unhandled_osc(&mut self, _: &mut Screen, params: &[&[u8]]) {
        self.log.push(Event::Osc(
            params.iter().map(|param| param.to_vec()).collect(),
        ));
    }

    fn osc_cancelled(&mut self, _: &mut Screen) {
        self.log.push(Event::OscCancelled);
    }

    const CAPTURE_SCROLL_ROWS: bool = true;

    fn on_scroll(&mut self, contents: retty_vt::capture::RowContents<'_>, alternate_screen: bool) {
        let mut row = String::new();
        let mut state = retty_vt::capture::BasicFormattedCaptureState::default();
        contents
            .write_formatted_basic(&mut row, &mut state)
            .unwrap();
        self.log.push(Event::Scroll(row, alternate_screen));
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Snapshot {
    size: (u16, u16),
    contents: String,
    state: String,
    history: Vec<String>,
    logical_history: Vec<String>,
    wrapped: Vec<bool>,
    cells: Vec<Vec<retty_vt::Cell>>,
    scrollback: (usize, usize),
}

fn snapshot(screen: &Screen) -> Snapshot {
    let (rows, cols) = screen.size();
    Snapshot {
        size: (rows.get(), cols.get()),
        contents: screen.contents(),
        state: screen.state_formatted(),
        history: screen.history_text(None, false),
        logical_history: screen.history_text(None, true),
        wrapped: (0..rows.get()).map(|row| screen.row_wrapped(row)).collect(),
        cells: (0..rows.get())
            .map(|row| {
                (0..cols.get())
                    .map(|col| screen.cell(row, col).unwrap())
                    .collect()
            })
            .collect(),
        scrollback: (screen.scrollback_len(), screen.scrollback()),
    }
}

fn dimension(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).unwrap()
}

fn traced_parser(rows: u16, cols: u16) -> Parser<Events> {
    Parser::new_with_callbacks(dimension(rows), dimension(cols), 8, Events::default())
}

enum Step {
    Output(Vec<u8>),
    Resize(u16, u16),
}

fn stream() -> Vec<Step> {
    vec![
        Step::Output(
            concat!(
                "\x1b[?2027h\x1b[?2004h\x1b[?1h\x1b=\x1b[>1u\x1b[>4;2m",
                "\x1b[1;3;4;38;5;203;48;2;10;20;30m",
                "e\u{301}|é|🙂|中文|👩\u{200d}💻|",
                "wrap-0123456789-ABCDEFGHIJ"
            )
            .as_bytes()
            .to_vec(),
        ),
        Step::Resize(7, 11),
        Step::Output(
            concat!(
                "\x1b[0m\r\n",
                "\x1b]8;id=login;https://example.org/auth?a=1;b=2\x1b\\",
                "link-登录",
                "\x1b]8;;\x1b\\",
                "\x1b]52;cp;aGVsbG8gd29ybGQ=\x07",
                "\x1b]52;c;5L2g5aW9\x1b\\",
                "\x1b]2;chunked title\x1b\\",
                "\x1b]1337;Unknown=value\x07",
                "\x1b]8;;https://cancelled.example\x18",
                "\x1b[5n\x1b[?9999h\x01",
                "\x1b[8;6;13t:done"
            )
            .as_bytes()
            .to_vec(),
        ),
        Step::Resize(10, 31),
        Step::Output(
            concat!(
                "\x1b[>1u\x1b[=1;3u\x1b[<1u",
                "\r\nsecond-line-abcdefghijklmnopqrstuvwxyz-0123456789",
                "\r\nthird\r\nfourth\r\nfifth\r\nsixth\r\nseventh",
                "\r\neighth\r\nninth\r\ntenth\r\neleventh"
            )
            .as_bytes()
            .to_vec(),
        ),
        Step::Resize(6, 13),
        Step::Output("\x1b[0m\r\nfinal-é-e\u{301}-🙂".as_bytes().to_vec()),
        Step::Resize(5, 19),
    ]
}

/// Fixed xorshift64* generator: reproducible without a random-number dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn chunk_len(&mut self, remaining: usize) -> usize {
        let bound = remaining.min(23);
        1 + (self.next() % bound as u64) as usize
    }
}

fn process_random_chunks(parser: &mut Parser<Events>, bytes: &[u8], rng: &mut Rng) {
    let mut offset = 0;
    while offset < bytes.len() {
        // Empty reads are valid no-ops and make the chunk schedule less regular.
        if rng.next() & 7 == 0 {
            parser.process(&[]);
        }
        let len = rng.chunk_len(bytes.len() - offset);
        parser.process(&bytes[offset..offset + len]);
        offset += len;
    }
}

fn assert_rich_stream(parser: &Parser<Events>) {
    let screen = parser.screen();
    let combined = screen.cell(0, 0).unwrap();
    assert_eq!(combined.contents(), "e\u{301}");
    assert!(combined.bold() && combined.italic() && combined.underline());
    assert_eq!(combined.fgcolor(), retty_vt::Color::Idx(203));
    assert_eq!(combined.bgcolor(), retty_vt::Color::Rgb(10, 20, 30));
    assert_eq!(screen.cell(0, 2).unwrap().contents(), "é");
    assert_eq!(screen.cell(0, 4).unwrap().contents(), "🙂");
    assert!(screen.row_wrapped(0));
    assert!(screen.bracketed_paste());
    assert!(screen.application_cursor());
    assert!(screen.application_keypad());
    assert_eq!(screen.keyboard_flags(), 1);
    assert_eq!(screen.modify_other_keys(), 2);
}

fn assert_callback_coverage(events: &Events) {
    let osc8 = events
        .log
        .iter()
        .filter(|event| {
            matches!(event, Event::Osc(parts)
                if parts.first().is_some_and(|part| part.as_slice() == b"8"))
        })
        .count();
    assert_eq!(osc8, 2, "OSC 8 open and close must both be delivered");
    assert!(events.log.contains(&Event::Clipboard(
        b"cp".to_vec(),
        b"aGVsbG8gd29ybGQ=".to_vec(),
    )));
    assert!(events.log.contains(&Event::Clipboard(
        b"c".to_vec(),
        "5L2g5aW9".as_bytes().to_vec(),
    )));
    assert!(events.log.contains(&Event::OscCancelled));
    assert!(events.log.contains(&Event::Resize(6, 13)));
    assert!(events.log.contains(&Event::Control(1)));
    assert!(
        events
            .log
            .iter()
            .any(|event| matches!(event, Event::Csi { op: 'n', .. }))
    );
    assert!(
        events
            .log
            .iter()
            .any(|event| matches!(event, Event::Scroll(_, false)))
    );
    assert_eq!(
        events
            .log
            .iter()
            .filter(|event| matches!(event, Event::Bell))
            .count(),
        0
    );
}

#[test]
fn bounded_chunking_matches_whole_input_including_resizes_and_callbacks() {
    let steps = stream();
    let mut whole = traced_parser(8, 17);
    let mut expected = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        match step {
            Step::Output(bytes) => whole.process(bytes),
            Step::Resize(rows, cols) => {
                whole.set_size(dimension(*rows), dimension(*cols));
            }
        }
        if index == 0 {
            assert_rich_stream(&whole);
        }
        expected.push(snapshot(whole.screen()));
    }
    assert_callback_coverage(whole.callbacks());
    assert_eq!(whole.screen().keyboard_flags(), 1);
    assert!(whole.screen().contents().contains("final-é-e\u{301}-🙂"));

    // Trial zero crosses every byte boundary, including every UTF-8 codepoint,
    // OSC terminator and escape parameter. The remaining fixed seeds vary runs.
    for trial in 0..64u64 {
        let mut chunked = traced_parser(8, 17);
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ trial.wrapping_add(1));
        for (index, step) in steps.iter().enumerate() {
            match step {
                Step::Output(bytes) if trial == 0 => {
                    for byte in bytes {
                        chunked.process(&[*byte]);
                    }
                }
                Step::Output(bytes) => {
                    process_random_chunks(&mut chunked, bytes, &mut rng);
                }
                Step::Resize(rows, cols) => {
                    chunked.set_size(dimension(*rows), dimension(*cols));
                }
            }
            assert_eq!(
                snapshot(chunked.screen()),
                expected[index],
                "screen diverged in trial {trial}, step {index}"
            );
        }
        assert_eq!(
            chunked.callbacks(),
            whole.callbacks(),
            "callback trace diverged in trial {trial}"
        );
    }
}

#[test]
fn hostile_incomplete_input_can_be_reset_without_panic_or_deadlock() {
    const RECOVERY: &[u8] =
        concat!("\x1bc", "\x1b[?2004h\x1b[>1u\x1b[1;32mready-e\u{301}-🙂").as_bytes();
    let prefixes: &[&[u8]] = &[
        b"\x1b",
        b"\x1b[",
        b"\x1b[38;2;1;2",
        b"\x1b]8;;https://example.invalid/unterminated",
        b"\x1b]52;c;aGVsbG8",
        b"\x1b]2;unterminated-title\x1b",
        b"\x1b]8;;https://cancelled.example\x18\x1b[31",
        b"\x1b]52;c;AAAA\x1a\xf0\x9f",
        b"\xf0\x9f\x91",
        b"\xe2\x80",
    ];

    let mut clean = Parser::new(dimension(5), dimension(40), 8);
    for byte in RECOVERY {
        clean.process(&[*byte]);
    }
    assert!(clean.screen().contents().starts_with("ready-e\u{301}-🙂"));
    assert_eq!(clean.screen().keyboard_flags(), 1);
    assert!(clean.screen().cell(0, 0).unwrap().bold());
    let expected = snapshot(clean.screen());

    for prefix in prefixes {
        let description = format!("{prefix:?}");
        let prefix = prefix.to_vec();
        let (sender, receiver) = mpsc::sync_channel(1);
        let handle = thread::spawn(move || {
            let mut parser = Parser::new(dimension(5), dimension(40), 8);
            for byte in prefix {
                parser.process(&[byte]);
            }
            for byte in RECOVERY {
                parser.process(&[*byte]);
            }
            sender.send(snapshot(parser.screen())).unwrap();
        });
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(actual) => {
                handle.join().expect("parser recovery thread panicked");
                assert_eq!(actual, expected, "RIS did not reset {description}");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!("parser deadlocked while resetting {description}");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => match handle.join() {
                Err(payload) => std::panic::resume_unwind(payload),
                Ok(()) => panic!("parser recovery returned no result for {description}"),
            },
        }
    }
}
