//! Compatibility tests for Alacritty-backed `retty-vt`: Bubble Tea v2 / ultraviolet
//! inline diff redraws, wrapped OSC 8 + CJK, IRM/LNM/tabstops, DECRC hyperlink isolation,
//! `state_formatted` round-trips, and extreme narrow dimensions.

use std::num::NonZeroU16;

use retty_vt::{Color, Parser};

fn parser(rows: u16, cols: u16, history: usize) -> Parser {
    Parser::new(
        NonZeroU16::new(rows).unwrap(),
        NonZeroU16::new(cols).unwrap(),
        history,
    )
}

#[test]
fn bubble_tea_inline_streaming_with_cjk_wrapped_links_and_spinner_stays_aligned() {
    // Reproduces the exact Bubble Tea v2 / ultraviolet inline pattern:
    // - Streaming CJK prose interspersed with wrapped OSC 8 hyperlinks
    // - Below the prose: a dynamic status/spinner footer redrawn via CUU + CR + EL/ED
    //   and horizontal jumps using HT / CHT / CHA / ECH / REP.
    let mut p = parser(12, 48, 200);
    p.process(b"\x1b[?2027h");

    // Step 1: print wrapped markdown bullet with a wrapped link and CJK text.
    p.process("• ".as_bytes());
    p.screen_mut().set_active_hyperlink(10);
    p.process("\x1b[4;38;2;133;185;250mcrates/pica-ui/src/workbench_chrome/dock_view/pane.rs:69-98\x1b[0m".as_bytes());
    p.screen_mut().set_active_hyperlink(0);
    p.process("：标签拖拽状态没有清理\r\n\r\n".as_bytes());

    // Step 2: 20 frames of inline status + input box redraw using relative moves, tabs, REP, EL.
    let rule = "─".repeat(48);
    let mut first_footer = true;
    for step in 0..20usize {
        if !first_footer {
            // Move up 4 lines from bottom of footer, clear to end of screen, redraw cleanly.
            p.process(b"\x1b[4A\r\x1b[0J");
        }
        first_footer = false;
        let streamed = match step {
            0..=4 => "你想把哪",
            5..=9 => "你想把哪些提成 Issue，",
            10..=14 => "你想把哪些提成 Issue，还是部分直接",
            _ => "你想把哪些提成 Issue，还是部分直接一起修？",
        };
        let spinner = ['⠋', '⠙', '⠹', '⠸'][step % 4];
        p.process(
            format!(
                "{streamed}\r\n{spinner} Working...\x1b[1G\x1b[20Cstep {step:02}\x1b[K\r\n{rule}\r\n> 输入测试\x1b[2K\r> 输入测试 {step:02}\r\n{rule}"
            )
            .as_bytes(),
        );
    }

    let rendered = p.screen().contents();
    // No duplicated path stamps or vertical stair-stepping!
    assert_eq!(
        rendered.matches("pane.rs:69-98").count(),
        1,
        "wrapped hyperlink must appear exactly once:\n{rendered}"
    );
    assert_eq!(
        rendered.matches("Working...").count(),
        1,
        "spinner line must never duplicate:\n{rendered}"
    );
    assert!(rendered.contains("你想把哪些提成 Issue，还是部分直接一起修？"));
    assert!(rendered.contains("> 输入测试 19"));
    assert_eq!(p.screen().scrollback_len(), 0);

    // Hyperlink covers the wrapped path and stops immediately at the Chinese punctuation.
    assert_eq!(p.screen().hyperlink(0, 2), 10);
    assert_eq!(p.screen().hyperlink(1, 0), 10);
    assert_eq!(p.screen().hyperlink(0, 0), 0);

    // Replay through state_formatted must reproduce every visible line and cursor identically.
    let snapshot = p.screen().state_formatted();
    let mut replay = parser(12, 48, 0);
    replay.process(snapshot.as_bytes());
    assert_eq!(replay.screen().contents(), rendered);
    assert_eq!(
        replay.screen().cursor_position(),
        p.screen().cursor_position()
    );
}

#[test]
fn decrc_does_not_resurrect_closed_osc8_hyperlink() {
    let mut p = parser(3, 16, 0);
    p.screen_mut().set_active_hyperlink(77);
    p.process(b"link\x1b7");
    p.screen_mut().set_active_hyperlink(0);
    p.process(b" plain\x1b8X");
    assert_eq!(p.screen().hyperlink(0, 0), 77);
    assert_eq!(p.screen().hyperlink(0, 3), 77);
    assert_eq!(p.screen().hyperlink(0, 4), 0);
    assert_eq!(p.screen().cell(0, 4).unwrap().contents(), "X");
}

#[test]
fn irm_insert_mode_lnm_and_custom_tabstops_work() {
    // IRM (CSI 4 h / l) inserts characters in place instead of overwriting.
    let mut p = parser(4, 16, 0);
    p.process(b"ac\x1b[1;2H\x1b[4hb\x1b[4ld");
    assert_eq!(p.screen().contents(), "abd");

    // LNM (CSI 20 h / l) turns LF into CR+LF.
    let mut p2 = parser(4, 16, 0);
    p2.process(b"\x1b[20hab\ncd\x1b[20l\nef");
    assert_eq!(p2.screen().contents(), "ab\ncd\n  ef");

    // Custom tabstops via TBC (CSI 3 g) + HTS (ESC H).
    let mut p3 = parser(2, 20, 0);
    p3.process(b"\x1b[3g\x1b[1;5H\x1bH\x1b[1;12H\x1bH\x1b[1;1H\tA\tB");
    assert_eq!(p3.screen().cell(0, 4).unwrap().contents(), "A");
    assert_eq!(p3.screen().cell(0, 11).unwrap().contents(), "B");

    // DECST8C (CSI ? 5 W) restores 8-column tabstops without moving the cursor.
    p3.process(b"\x1b[2;3H\x1b[?5W");
    assert_eq!(p3.screen().cursor_position(), (1, 2));
    p3.process(b"\tX\tY");
    assert_eq!(p3.screen().cell(1, 8).unwrap().contents(), "X");
    assert_eq!(p3.screen().cell(1, 16).unwrap().contents(), "Y");

    // DCH (CSI n P) near the right margin must clamp to remaining columns and never erase
    // cells or wide continuations to the left of the cursor.
    let mut p4 = parser(2, 12, 0);
    p4.process("abcdefgh中XY\x1b[1;12H\x1b[5P".as_bytes());
    assert_eq!(p4.screen().cell(0, 8).unwrap().contents(), "中");
    assert!(p4.screen().cell(0, 8).unwrap().is_wide());
    assert!(p4.screen().cell(0, 9).unwrap().is_wide_continuation());
    assert_eq!(p4.screen().cell(0, 10).unwrap().contents(), "X");
    assert!(!p4.screen().cell(0, 11).unwrap().has_contents());

    // Resizing wider or deleting chars must strip any LEADING_WIDE_CHAR_SPACER that moves
    // off the wrapped right margin so state_formatted round-trips identically.
    let mut p5 = parser(3, 5, 0);
    p5.process("abcd中".as_bytes());
    p5.set_size(NonZeroU16::new(3).unwrap(), NonZeroU16::new(10).unwrap());
    p5.process(b"\x1b[1;8H!");
    let snap = p5.screen().state_formatted();
    let mut replay5 = parser(3, 10, 0);
    replay5.process(snap.as_bytes());
    assert_eq!(replay5.screen().contents(), p5.screen().contents());
}

#[test]
fn state_formatted_round_trips_styles_undercurl_truecolor_and_wide_wraps() {
    let mut p = parser(4, 10, 10);
    p.process(b"\x1b[?2027h");
    p.process(
        "\x1b[1;3;4:3;38;2;12;34;56;48;5;236m123456789中\x1b[0m\r\n👩\u{200d}💻🇫🇷".as_bytes(),
    );

    let snapshot = p.screen().state_formatted();
    let mut replay = parser(4, 10, 0);
    replay.process(snapshot.as_bytes());

    assert_eq!(replay.screen().contents(), p.screen().contents());
    assert_eq!(
        replay.screen().cursor_position(),
        p.screen().cursor_position()
    );
    assert!(replay.screen().row_wrapped(0));
    let lead = replay.screen().cell(0, 0).unwrap();
    assert!(lead.bold() && lead.italic());
    assert_eq!(lead.underline_style(), 3);
    assert_eq!(lead.fgcolor(), Color::Rgb(12, 34, 56));
    assert_eq!(lead.bgcolor(), Color::Idx(236));
    assert_eq!(replay.screen().cell(1, 0).unwrap().contents(), "中");
    assert!(replay.screen().cell(1, 0).unwrap().is_wide());
    assert_eq!(
        replay.screen().cell(2, 0).unwrap().contents(),
        "👩\u{200d}💻"
    );
    assert_eq!(replay.screen().cell(2, 2).unwrap().contents(), "🇫🇷");
}

#[test]
fn extreme_narrow_dimensions_never_panic_with_wide_chars_and_reflow() {
    for (rows, cols) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        let mut p = parser(rows, cols, 4);
        p.process(b"\x1b[?2027h");
        p.process("a中👩\u{200d}💻\u{26a0}\u{fe0f}\u{26a1}\u{fe0e}b\r\nc".as_bytes());
        let _ = p.screen().contents();
        let _ = p.screen().state_formatted();
        let _ = p.screen().history_text(None, true);
        p.set_size(NonZeroU16::new(3).unwrap(), NonZeroU16::new(4).unwrap());
        p.set_size(
            NonZeroU16::new(rows).unwrap(),
            NonZeroU16::new(cols).unwrap(),
        );
    }
}

#[test]
fn csi_1j_clears_row_zero_when_cursor_is_on_row_one() {
    // Regression for alacritty_terminal #9096 (`cursor.line > 1` skipped row 0).
    let mut p = parser(4, 10, 0);
    p.process(b"row0\r\nrow1\r\nrow2\r\nrow3");
    p.process(b"\x1b[2;3H\x1b[1J");
    assert_eq!(p.screen().contents(), "\n   1\nrow2\nrow3");
}

#[test]
fn ht_at_pending_wrap_stays_at_right_margin_without_scrolling() {
    let mut p = parser(3, 10, 10);
    p.process(b"0123456789\r\nabcdefghij\r\nABCDEFGHIJ");
    assert_eq!(p.screen().cursor_position(), (2, 10));
    assert_eq!(p.screen().scrollback_len(), 0);
    // HT at pending wrap must not wrap or scroll the viewport.
    p.process(b"\t");
    assert_eq!(p.screen().cursor_position(), (2, 9));
    assert_eq!(p.screen().scrollback_len(), 0);
    assert_eq!(p.screen().contents(), "0123456789\nabcdefghij\nABCDEFGHIJ");
}

#[test]
fn cuu_cud_cnl_cpl_cha_and_il_dl_respect_decstbm_and_origin_mode() {
    let mut p = parser(6, 12, 0);
    p.process(b"r0\r\nr1\r\nr2\r\nr3\r\nr4\r\nr5");
    // Set scroll region to rows 2..5 (1-based) => 1..=4 (0-based).
    p.process(b"\x1b[2;5r");
    // CUU/CUD inside scroll region clamp to top/bottom margins.
    p.process(b"\x1b[3;5H\x1b[10A");
    assert_eq!(p.screen().cursor_position(), (1, 4));
    p.process(b"\x1b[10B");
    assert_eq!(p.screen().cursor_position(), (4, 4));
    p.process(b"\x1b[10F");
    assert_eq!(p.screen().cursor_position(), (1, 0));
    p.process(b"\x1b[10E");
    assert_eq!(p.screen().cursor_position(), (4, 0));

    // Outside the margins, CUU/CUD can still move within the outer rows.
    p.process(b"\x1b[1;4H\x1b[1A");
    assert_eq!(p.screen().cursor_position(), (0, 3));
    p.process(b"\x1b[6;4H\x1b[1B");
    assert_eq!(p.screen().cursor_position(), (5, 3));

    // Under DECOM (origin mode), CUU/CUD/CHA must not double-add scroll_region.start.
    p.process(b"\x1b[?6h");
    assert_eq!(p.screen().cursor_position(), (1, 0));
    p.process(b"\x1b[5G");
    assert_eq!(p.screen().cursor_position(), (1, 4));
    p.process(b"\x1b[1B");
    assert_eq!(p.screen().cursor_position(), (2, 4));
    p.process(b"\x1b[1A");
    assert_eq!(p.screen().cursor_position(), (1, 4));
    p.process(b"\x1b[?6l");

    // IL and DL inside scroll region reset cursor column to left margin (column 0).
    p.process(b"\x1b[3;6H\x1b[1L");
    assert_eq!(p.screen().cursor_position(), (2, 0));
    p.process(b"\x1b[3;6H\x1b[1M");
    assert_eq!(p.screen().cursor_position(), (2, 0));
}

#[test]
fn osc52_ignores_empty_payload_and_allows_ascii_whitespace() {
    #[derive(Default)]
    struct ClipLog(Vec<Vec<u8>>);

    impl retty_vt::Callbacks for ClipLog {
        fn copy_to_clipboard(&mut self, _: &mut retty_vt::Screen, _ty: &[u8], data: &[u8]) {
            self.0.push(data.to_vec());
        }
    }

    let mut p = Parser::new_with_callbacks(
        NonZeroU16::new(4).unwrap(),
        NonZeroU16::new(20).unwrap(),
        0,
        ClipLog::default(),
    );
    p.process(b"\x1b]52;c;\x07");
    assert!(
        p.callbacks().0.is_empty(),
        "empty OSC 52 payload must never invoke copy_to_clipboard"
    );
    // VTE executes C0 CR/LF inside OSC strings while forwarding ASCII space as Base64 whitespace.
    p.process(b"\x1b]52;c;aGVs\r\n bG8=\x07");
    assert_eq!(p.callbacks().0, vec![b"aGVs bG8=".to_vec()]);
}

#[test]
fn decstr_soft_reset_clears_mouse_and_input_modes_without_erasing_screen() {
    use retty_vt::{MouseProtocolEncoding, MouseProtocolMode};

    let mut p = parser(6, 24, 10);
    p.process(
        b"prompt$ \x1b[?1003h\x1b[?1006h\x1b[?2004h\x1b[?1004h\x1b[?25l\x1b[?1h\x1b[>1u\x1b[31m",
    );
    assert_eq!(
        p.screen().mouse_protocol_mode(),
        MouseProtocolMode::AnyMotion
    );
    assert_eq!(
        p.screen().mouse_protocol_encoding(),
        MouseProtocolEncoding::Sgr
    );
    assert!(p.screen().bracketed_paste());
    assert!(p.screen().report_focus());
    assert!(p.screen().hide_cursor());
    assert!(p.screen().application_cursor());
    assert_ne!(p.screen().keyboard_flags(), 0);
    assert_ne!(p.screen().fgcolor(), Color::Default);

    // DECSTR soft reset clears leaked mouse/input modes while preserving visible output.
    p.process(b"\x1b[!p");
    assert!(p.screen().contents().contains("prompt$"));
    assert_eq!(p.screen().mouse_protocol_mode(), MouseProtocolMode::None);
    assert_eq!(
        p.screen().mouse_protocol_encoding(),
        MouseProtocolEncoding::Default
    );
    assert!(!p.screen().bracketed_paste());
    assert!(!p.screen().report_focus());
    assert!(!p.screen().hide_cursor());
    assert!(!p.screen().application_cursor());
    assert_eq!(p.screen().keyboard_flags(), 0);
    assert_eq!(p.screen().fgcolor(), Color::Default);
}

fn assert_screens_equal(a: &retty_vt::Screen, b: &retty_vt::Screen, step: usize) {
    assert_eq!(a.size(), b.size(), "step {step}: size mismatch");
    assert_eq!(
        a.alternate_screen(),
        b.alternate_screen(),
        "step {step}: alt mismatch"
    );
    assert_eq!(
        a.cursor_position(),
        b.cursor_position(),
        "step {step}: cursor mismatch"
    );
    assert_eq!(
        a.hide_cursor(),
        b.hide_cursor(),
        "step {step}: hide_cursor mismatch"
    );
    assert_eq!(
        a.cursor_style(),
        b.cursor_style(),
        "step {step}: cursor_style mismatch"
    );
    assert_eq!(
        a.mouse_protocol_mode(),
        b.mouse_protocol_mode(),
        "step {step}: mouse mode mismatch"
    );
    assert_eq!(
        a.mouse_protocol_encoding(),
        b.mouse_protocol_encoding(),
        "step {step}: mouse encoding mismatch"
    );
    assert_eq!(
        a.bracketed_paste(),
        b.bracketed_paste(),
        "step {step}: bracketed_paste mismatch"
    );
    assert_eq!(
        a.application_cursor(),
        b.application_cursor(),
        "step {step}: application_cursor mismatch"
    );
    assert_eq!(
        a.application_keypad(),
        b.application_keypad(),
        "step {step}: application_keypad mismatch"
    );
    assert_eq!(
        a.report_focus(),
        b.report_focus(),
        "step {step}: report_focus mismatch"
    );
    assert_eq!(
        a.report_color_scheme(),
        b.report_color_scheme(),
        "step {step}: report_color_scheme mismatch"
    );
    assert_eq!(
        a.keyboard_flags(),
        b.keyboard_flags(),
        "step {step}: keyboard_flags mismatch"
    );
    assert_eq!(
        a.modify_other_keys(),
        b.modify_other_keys(),
        "step {step}: modify_other_keys mismatch"
    );
    assert_eq!(a.autowrap(), b.autowrap(), "step {step}: autowrap mismatch");
    assert_eq!(
        a.alternate_scroll(),
        b.alternate_scroll(),
        "step {step}: alternate_scroll mismatch"
    );
    assert_eq!(
        a.grapheme_cluster_mode(),
        b.grapheme_cluster_mode(),
        "step {step}: grapheme_cluster_mode mismatch"
    );
    assert_eq!(
        a.fgcolor(),
        b.fgcolor(),
        "step {step}: template fgcolor mismatch"
    );
    assert_eq!(
        a.bgcolor(),
        b.bgcolor(),
        "step {step}: template bgcolor mismatch"
    );
    let (rows, cols) = a.size();
    for r in 0..rows.get() {
        assert_eq!(
            a.row_wrapped(r),
            b.row_wrapped(r),
            "step {step} row {r}: wrap mismatch"
        );
        for c in 0..cols.get() {
            assert_eq!(
                a.cell(r, c),
                b.cell(r, c),
                "step {step} ({r},{c}): cell mismatch"
            );
        }
    }
}

#[test]
fn incremental_diff_matches_full_state_formatted_across_random_mutations() {
    let rows = 10u16;
    let cols = 24u16;
    let mut src = parser(rows, cols, 20);
    let mut inc_mirror = parser(rows, cols, 0);
    let mut inc_state = retty_vt::IncrementalState::default();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let payloads: &[&[u8]] = &[
        b"hello world",
        b"\x1b[31mred\x1b[0m",
        b"\x1b[38;2;12;34;56;48;2;200;100;50;4:3mundercurl\x1b[m",
        b"\xe4\xb8\xad\xe6\x96\x87ok",
        b"e\xcc\x81\xf0\x9f\x91\xa8\xe2\x80\x8d\xf0\x9f\x92\xbb",
        b"\x1b[1;24H*",
        b"\x1b[?25l",
        b"\x1b[?25h",
        b"\x1b[3 q",
        b"\x1b[2 q",
        b"\x1b[?1003h\x1b[?1006h",
        b"\x1b[?1003l\x1b[?1006l",
        b"\x1b[?2004h",
        b"\x1b[?1004h",
        b"\x1b[?2031h",
        b"\x1b[?1h",
        b"\x1b[?1l",
        b"\x1b=",
        b"\x1b>",
        b"\x1b[?7l",
        b"\x1b[?7h",
        b"\x1b[>1u",
        b"\x1b[>0u",
        b"\x1b[!p",
        b"\x1b[?1049h\x1b[2Jalt\x1b[H",
        b"\x1b[?1049l",
        b"\r\nscroll line 12345678901234567890extra\r\n",
        b"\x1b[2K\x1b[32mgreen status\x1b[m",
        b"\x1b[10;1Hbottom",
        b"\x1b[2;24H\xe2\x9a\xa1\xef\xb8\x8e",
        b"\x1b[?2027h",
        b"\x1b[?2027l",
        b"\x1b[4;1H   \x1b[44m   \x1b[m",
    ];

    let mut incremental_count = 0usize;
    let mut full_count = 0usize;
    for step in 0..260 {
        let r = (next_u64() % u64::from(rows)) + 1;
        let c = (next_u64() % u64::from(cols)) + 1;
        let seq = payloads[(next_u64() as usize) % payloads.len()];
        if next_u64() % 3 != 0 {
            src.process(format!("\x1b[{r};{c}H").as_bytes());
        }
        src.process(seq);

        let full = src.screen().state_formatted();
        let mut full_mirror = parser(rows, cols, 0);
        if src.screen().alternate_screen() {
            full_mirror.process(b"\x1b[?1049h");
        }
        full_mirror.process(full.as_bytes());

        let (vt, incremental) = src.screen().state_formatted_incremental(&mut inc_state);
        if incremental {
            incremental_count += 1;
            inc_mirror.process(vt.as_bytes());
        } else {
            full_count += 1;
            inc_mirror.reset_for_frame(
                NonZeroU16::new(rows).unwrap(),
                NonZeroU16::new(cols).unwrap(),
            );
            if src.screen().alternate_screen() {
                inc_mirror.process(b"\x1b[?1049h");
            }
            inc_mirror.process(vt.as_bytes());
        }
        assert_screens_equal(inc_mirror.screen(), full_mirror.screen(), step);
    }
    assert!(
        incremental_count > 100 && full_count > 0,
        "expected mix of incremental ({incremental_count}) and full ({full_count}) frames"
    );
}

#[test]
fn parser_reset_for_frame_matches_fresh_parser() {
    let rows = NonZeroU16::new(6).unwrap();
    let cols = NonZeroU16::new(20).unwrap();
    let mut reused = Parser::new(rows, cols, 0);
    reused.process(b"\x1b[?1049h\x1b[31;44mdirty\x1b[?1003h\x1b[?2004h\x1b[?25l\x1b[>1u");
    reused.reset_for_frame(rows, cols);
    reused.process(b"fresh\r\nline2");

    let mut fresh = Parser::new(rows, cols, 0);
    fresh.process(b"fresh\r\nline2");
    assert_screens_equal(reused.screen(), fresh.screen(), 0);
}
