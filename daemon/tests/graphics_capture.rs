use std::num::NonZeroU16;

use retty_vt::{Callbacks, Parser, Screen};

const GRAPHICS_LIMIT: usize = 2 * 1024 * 1024;
const ST: &[u8] = b"\x1b\\";

#[derive(Default)]
struct Events {
    kitty: Vec<Vec<u8>>,
    sixel: Vec<(Vec<u16>, Vec<u8>)>,
    queries: Vec<(u8, Vec<u8>)>,
    controls: Vec<u8>,
    title: Vec<u8>,
}

impl Callbacks for Events {
    fn kitty_graphics(&mut self, _: &mut Screen, data: &[u8]) {
        self.kitty.push(data.to_vec());
    }

    fn sixel(&mut self, _: &mut Screen, params: &[u16], data: &[u8]) {
        self.sixel.push((params.to_vec(), data.to_vec()));
    }

    fn unhandled_dcs(&mut self, _: &mut Screen, kind: u8, data: &[u8]) {
        self.queries.push((kind, data.to_vec()));
    }

    fn unhandled_control(&mut self, _: &mut Screen, byte: u8) {
        self.controls.push(byte);
    }

    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        self.title = title.to_vec();
    }
}

fn new_parser(rows: u16, scrollback: usize) -> Parser<Events> {
    Parser::new_with_callbacks(
        NonZeroU16::new(rows).unwrap(),
        NonZeroU16::new(80).unwrap(),
        scrollback,
        Events::default(),
    )
}

fn assert_only_complete_graphics(parser: &Parser<Events>) {
    assert_eq!(parser.callbacks().kitty, [b"a=T,f=100;AAAA".to_vec()]);
    assert_eq!(
        parser.callbacks().sixel,
        [(vec![1, 2, 3], b"#0;2;0;0;0~~".to_vec())]
    );
    assert_eq!(parser.screen().contents(), "beforemiddleafter");
}

#[test]
fn graphics_dispatch_once_without_printing_payloads() {
    let mut parser = new_parser(24, 0);
    parser.process(b"before\x1b_Ga=T,f=100;AAAA\x1b\\middle\x1bP1;2;3q#0;2;0;0;0~~\x1b\\after");
    assert_only_complete_graphics(&parser);
}

#[test]
fn every_two_chunk_split_preserves_graphics() {
    let stream = b"before\x1b_Ga=T,f=100;AAAA\x1b\\middle\x1bP1;2;3q#0;2;0;0;0~~\x1b\\after";
    for split in 0..=stream.len() {
        let mut parser = new_parser(24, 0);
        parser.process(&stream[..split]);
        parser.process(&stream[split..]);
        assert_only_complete_graphics(&parser);
    }

    let mut parser = new_parser(24, 0);
    for &byte in stream {
        parser.process(&[byte]);
    }
    assert_only_complete_graphics(&parser);
}

#[test]
fn st_is_not_dispatched_until_its_second_byte() {
    for (prefix, is_kitty) in [
        (b"\x1b_Gpayload".as_slice(), true),
        (b"\x1bP7;8;9qpayload".as_slice(), false),
    ] {
        let mut parser = new_parser(24, 0);
        parser.process(prefix);
        parser.process(b"\x1b");
        assert!(parser.callbacks().kitty.is_empty());
        assert!(parser.callbacks().sixel.is_empty());
        parser.process(b"\\");
        if is_kitty {
            assert_eq!(parser.callbacks().kitty, [b"payload".to_vec()]);
        } else {
            assert_eq!(
                parser.callbacks().sixel,
                [(vec![7, 8, 9], b"payload".to_vec())]
            );
        }
    }
}

#[test]
fn cancelled_and_malformed_graphics_never_dispatch_partial_data() {
    for prefix in [b"\x1b_Gpartial".as_slice(), b"\x1bP1;2qpartial".as_slice()] {
        for cancel in [0x18, 0x1a] {
            let mut parser = new_parser(24, 0);
            parser.process(prefix);
            parser.process(&[cancel]);
            parser.process(b"OK");
            assert!(parser.callbacks().kitty.is_empty());
            assert!(parser.callbacks().sixel.is_empty());
            assert_eq!(parser.screen().contents(), "OK");
        }

        // ESC not followed by '\\' abandons the image and begins a new CSI.
        let mut parser = new_parser(24, 0);
        parser.process(prefix);
        parser.process(b"\x1b[2JOK");
        assert!(parser.callbacks().kitty.is_empty());
        assert!(parser.callbacks().sixel.is_empty());
        assert_eq!(parser.screen().contents(), "OK");

        // An incomplete ST remains pending without exposing the partial data.
        // A following complete image must still parse normally.
        let mut parser = new_parser(24, 0);
        parser.process(prefix);
        parser.process(b"\x1b");
        assert!(parser.callbacks().kitty.is_empty());
        assert!(parser.callbacks().sixel.is_empty());
        parser.process(b"\x1b_Gcomplete\x1b\\");
        assert_eq!(parser.callbacks().kitty, [b"complete".to_vec()]);
        assert!(parser.callbacks().sixel.is_empty());
    }
}

fn process_in_chunks(parser: &mut Parser<Events>, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let len = bytes.len().min(7919);
        parser.process(&bytes[..len]);
        bytes = &bytes[len..];
    }
}

#[test]
fn kitty_payload_is_bounded_at_two_mib() {
    let mut parser = new_parser(24, 0);
    let mut exact = Vec::with_capacity(GRAPHICS_LIMIT + 5);
    exact.extend_from_slice(b"\x1b_G");
    exact.resize(GRAPHICS_LIMIT + 3, b'x');
    exact.extend_from_slice(ST);
    process_in_chunks(&mut parser, &exact);
    assert_eq!(parser.callbacks().kitty.len(), 1);
    assert_eq!(parser.callbacks().kitty[0].len(), GRAPHICS_LIMIT);
    assert!(parser.callbacks().kitty[0].iter().all(|&b| b == b'x'));

    let mut parser = new_parser(24, 0);
    let mut oversized = exact.clone();
    oversized.insert(oversized.len() - ST.len(), b'y');
    process_in_chunks(&mut parser, &oversized);
    assert!(parser.callbacks().kitty.is_empty());
    parser.process(b"after\x1b_Gsmall\x1b\\");
    assert_eq!(parser.callbacks().kitty, [b"small".to_vec()]);
    assert_eq!(parser.screen().contents(), "after");
}

#[test]
fn sixel_payload_is_bounded_at_two_mib() {
    let mut parser = new_parser(24, 0);
    let mut exact = Vec::with_capacity(GRAPHICS_LIMIT + 10);
    exact.extend_from_slice(b"\x1bP1;2;3q");
    exact.resize(GRAPHICS_LIMIT + 8, b'~');
    exact.extend_from_slice(ST);
    process_in_chunks(&mut parser, &exact);
    assert_eq!(parser.callbacks().sixel.len(), 1);
    assert_eq!(parser.callbacks().sixel[0].0, [1, 2, 3]);
    assert_eq!(parser.callbacks().sixel[0].1.len(), GRAPHICS_LIMIT);

    let mut parser = new_parser(24, 0);
    let mut oversized = exact.clone();
    oversized.insert(oversized.len() - ST.len(), b'!');
    process_in_chunks(&mut parser, &oversized);
    assert!(parser.callbacks().sixel.is_empty());
    parser.process(b"after\x1bPqsmall\x1b\\");
    assert_eq!(
        parser.callbacks().sixel,
        [(vec![0, 0, 0], b"small".to_vec())]
    );
    assert_eq!(parser.screen().contents(), "after");
}

#[test]
fn malformed_sixel_parameters_do_not_dispatch() {
    for introducer in [
        b"\x1bP1;2;3;4q".as_slice(),
        b"\x1bP65536q".as_slice(),
        b"\x1bP1:2q".as_slice(),
    ] {
        let mut parser = new_parser(24, 0);
        parser.process(introducer);
        parser.process(b"partial\x1b\\OK");
        assert!(parser.callbacks().sixel.is_empty());
        assert!(parser.callbacks().kitty.is_empty());
        assert_eq!(parser.screen().contents(), "OK");
    }
}

#[test]
fn dcs_queries_are_distinct_from_graphics_and_other_apc() {
    let input = b"\x1bP$qm\x18\x1bP+q544e\x1b\\\x1bPq~\x1b\\\x1bP$qm\x1b\\OK";
    for split in 0..=input.len() {
        let mut parser = new_parser(24, 0);
        parser.process(&input[..split]);
        parser.process(&input[split..]);
        assert_eq!(
            parser.callbacks().queries,
            [(b'+', b"544e".to_vec()), (b'$', b"m".to_vec())]
        );
        assert_eq!(parser.callbacks().sixel, [(vec![0; 3], b"~".to_vec())]);
        assert!(parser.callbacks().kitty.is_empty());
        assert_eq!(parser.screen().contents(), "OK");
    }

    let mut parser = new_parser(24, 0);
    parser.process(b"\x1b]2;title\x07\x1b_Xnot-kitty\x18OK");
    assert_eq!(parser.callbacks().title, b"title");
    assert_eq!(parser.callbacks().controls, [0x18]);
    assert_eq!(parser.screen().contents(), "OK");
}

#[test]
fn advance_image_moves_down_and_scrolls_into_history() {
    let mut parser = new_parser(4, 8);
    parser.process(b"zero\r\none\r\ntwo\r\nthree");
    assert_eq!(parser.screen().cursor_position(), (3, 5));

    parser.screen_mut().advance_image(2);
    assert_eq!(parser.screen().cursor_position(), (3, 0));
    assert_eq!(parser.screen().scrollback_len(), 2);
    assert_eq!(
        parser.screen().history_text(None, false),
        ["zero", "one", "two", "three", "", ""]
    );

    parser.screen_mut().advance_image(0);
    assert_eq!(parser.screen().cursor_position(), (3, 0));
    assert_eq!(parser.screen().scrollback_len(), 2);
}

#[test]
fn advance_image_without_scrolling_preserves_contents() {
    let mut parser = new_parser(4, 0);
    parser.process(b"one\r\ntwo\r\nthree");
    assert_eq!(parser.screen().cursor_position(), (2, 5));
    parser.screen_mut().advance_image(1);
    assert_eq!(parser.screen().cursor_position(), (3, 0));
    assert_eq!(parser.screen().contents(), "one\ntwo\nthree");
    assert_eq!(parser.screen().scrollback_len(), 0);
}
