//! Regressions for inline TUI redraw primitives, pending wrap, DEC 2027 edge
//! cases, and scrollback snapshot replay (#23).

use retty_vt::{Callbacks, Parser, Screen};

fn parser(rows: u16, cols: u16, history: usize) -> Parser {
    Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), history)
}

#[derive(Default)]
struct CsiLog {
    unhandled: Vec<(Option<u8>, Vec<Vec<u16>>, char)>,
    cleared_alt: usize,
}

impl Callbacks for CsiLog {
    fn clear_display(&mut self, alternate: bool) {
        if alternate {
            self.cleared_alt += 1;
        }
    }

    fn unhandled_csi(
        &mut self,
        _: &mut Screen,
        i1: Option<u8>,
        _: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        self.unhandled
            .push((i1, params.iter().map(|p| p.to_vec()).collect(), c));
    }
}

#[test]
fn scosc_scorc_and_dec_1048_save_and_restore_cursor_without_stacking() {
    let mut p = Parser::new_with_callbacks(
        5.try_into().unwrap(),
        12.try_into().unwrap(),
        20,
        CsiLog::default(),
    );
    // Repeated inline redraw anchored by CSI s / CSI u must overwrite in place.
    p.process(b"\x1b[2;3H\x1b[31m\x1b[s");
    for step in 0..5 {
        p.process(format!("\x1b[u\x1b[0Jframe {step}\r\nbottom {step}").as_bytes());
    }
    assert_eq!(p.screen().scrollback_len(), 0);
    assert_eq!(p.screen().contents(), "\n  frame 4\nbottom 4");
    assert_eq!(
        p.screen().cell(1, 2).unwrap().fgcolor(),
        retty_vt::Color::Idx(1)
    );
    assert!(p.callbacks().unhandled.is_empty());

    // Parameterized CSI s/u must stay unhandled and Kitty keyboard sequences must stay intact.
    p.process(b"\x1b[1;5s\x1b[1u\x1b[>1u");
    assert_eq!(p.screen().keyboard_flags(), 1);
    assert_eq!(
        p.callbacks().unhandled,
        vec![
            (None, vec![vec![1], vec![5]], 's'),
            (None, vec![vec![1]], 'u'),
        ]
    );

    // DEC private mode 1048 saves and restores cursor state.
    let mut p2 = parser(4, 10, 0);
    p2.process(b"\x1b[2;4H\x1b[?1048h\x1b[4;1Hxxx\x1b[?1048lQ");
    assert_eq!(p2.screen().cell(1, 3).unwrap().contents(), "Q");
    assert_eq!(p2.screen().cursor_position(), (1, 4));
}

#[test]
fn dec_1047_switches_and_clears_alternate_screen_on_exit() {
    let mut p = Parser::new_with_callbacks(
        3.try_into().unwrap(),
        8.try_into().unwrap(),
        10,
        CsiLog::default(),
    );
    p.process(b"main\x1b[?1048;1047halt text");
    assert!(p.screen().alternate_screen());
    assert_eq!(p.screen().contents(), "alt text");

    p.process(b"\x1b[?1047;1048l");
    assert!(!p.screen().alternate_screen());
    assert_eq!(p.screen().contents(), "main");
    assert_eq!(p.screen().cursor_position(), (0, 4));
    assert_eq!(p.callbacks().cleared_alt, 1);

    // Re-entering with 1047h starts with the alternate screen cleared by 1047l.
    p.process(b"\x1b[?1047h");
    assert!(p.screen().alternate_screen());
    assert_eq!(p.screen().contents(), "");
}

#[test]
fn ind_and_nel_advance_and_scroll_lines() {
    let mut p = parser(2, 5, 10);
    p.process(b"ab\x1bDcd\x1bEef");
    assert_eq!(p.screen().scrollback_len(), 1);
    assert_eq!(p.screen().history_text(None, false), ["ab", "  cd", "ef"]);
}

#[test]
fn pending_wrap_is_cleared_by_vertical_cursor_movement_and_lf() {
    // CUU: moving up from a full-width row clears pending wrap instead of wrapping back down.
    let mut p = parser(3, 5, 10);
    p.process(b"11111\r\n22222\x1b[1AX");
    assert_eq!(p.screen().contents(), "1111X\n22222");
    assert!(!p.screen().row_wrapped(0));
    assert_eq!(p.screen().cursor_position(), (0, 5));

    // CUD: moving down from a full-width row clears pending wrap.
    let mut p = parser(3, 5, 10);
    p.process(b"11111\x1b[1BX");
    assert_eq!(p.screen().contents(), "11111\n    X");
    assert!(!p.screen().row_wrapped(0));
    assert!(!p.screen().row_wrapped(1));

    // VPA: setting row from pending wrap clears pending wrap.
    let mut p = parser(3, 5, 10);
    p.process(b"11111\r\n22222\x1b[1dX");
    assert_eq!(p.screen().contents(), "1111X\n22222");

    // LF / IND: newline from pending wrap lands at last column of next row, not row + 2.
    let mut p = parser(3, 5, 10);
    p.process(b"abcde\nX");
    assert_eq!(p.screen().contents(), "abcde\n    X");
    assert!(!p.screen().row_wrapped(0));
    assert!(!p.screen().row_wrapped(1));

    // RI: reverse index from pending wrap lands at last column of previous row.
    let mut p = parser(3, 5, 10);
    p.process(b"11111\r\n22222\x1bMX");
    assert_eq!(p.screen().contents(), "1111X\n22222");
}

#[test]
fn pending_wrap_is_cleared_by_erase_and_cell_edit_operations() {
    // EL 0 erases the rightmost cell when pending wrap is active.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x1b[0K");
    assert_eq!(p.screen().contents(), "abcd");
    assert_eq!(p.screen().cursor_position(), (0, 4));
    p.process(b"X");
    assert_eq!(p.screen().contents(), "abcdX");

    // ED 0 erases the rightmost cell of the current row and rows below.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\r\n12345\x1b[1;5H!\x1b[0J");
    assert_eq!(p.screen().contents(), "abcd");
    assert_eq!(p.screen().cursor_position(), (0, 4));

    // ECH erases the rightmost cell.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x1b[1X");
    assert_eq!(p.screen().contents(), "abcd");
    assert_eq!(p.screen().cursor_position(), (0, 4));

    // ICH inserts at the rightmost cell, pushing the last character off.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x1b[1@");
    assert_eq!(p.screen().contents(), "abcd");
    assert_eq!(p.screen().cursor_position(), (0, 4));

    // DCH deletes the rightmost cell.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x1b[1P");
    assert_eq!(p.screen().contents(), "abcd");
    assert_eq!(p.screen().cursor_position(), (0, 4));
}

#[test]
fn inline_tui_full_width_redraw_loop_does_not_stack_lines() {
    let mut p = parser(6, 10, 50);
    let rule = "─".repeat(10);
    for tick in 0..20 {
        if tick > 0 {
            p.process(b"\x1b[2A\r\x1b[0J");
        }
        p.process(format!("{rule}\r\nstatus {tick:02}\r\n{rule}").as_bytes());
    }
    assert_eq!(p.screen().scrollback_len(), 0);
    assert_eq!(p.screen().contents(), format!("{rule}\nstatus 19\n{rule}"));
    let mut replay = parser(6, 10, 0);
    replay.process(p.screen().state_formatted().as_bytes());
    assert_eq!(replay.screen().contents(), p.screen().contents());
    assert_eq!(
        replay.screen().cursor_position(),
        p.screen().cursor_position()
    );
}

#[test]
fn dec_2027_widening_on_bottom_row_last_column_scrolls_cleanly() {
    // 2x5 terminal: fill row 0, then put a narrow char + VS16 (with hyperlink) at bottom-right cell.
    let mut p = parser(2, 5, 10);
    p.process(b"\x1b[?2027h");
    p.process("top00\r\nabcd".as_bytes());
    p.screen_mut().set_active_hyperlink(42);
    p.process("\u{26a0}\u{fe0f}".as_bytes());
    p.screen_mut().set_active_hyperlink(0);
    p.process(b"Z");

    assert_eq!(p.screen().scrollback_len(), 1);
    assert_eq!(p.screen().history_text(None, false)[0], "top00");
    assert_eq!(p.screen().cell(0, 0).unwrap().contents(), "a");
    assert!(!p.screen().cell(0, 4).unwrap().has_contents());
    assert!(!p.screen().cell(0, 4).unwrap().is_wide());
    assert_eq!(p.screen().hyperlink(0, 4), 0);
    assert!(p.screen().row_wrapped(0));
    assert_eq!(
        p.screen().cell(1, 0).unwrap().contents(),
        "\u{26a0}\u{fe0f}"
    );
    assert!(p.screen().cell(1, 0).unwrap().is_wide());
    assert!(p.screen().cell(1, 1).unwrap().is_wide_continuation());
    assert_eq!(p.screen().hyperlink(1, 0), 42);
    assert_eq!(p.screen().hyperlink(1, 1), 42);
    assert_eq!(p.screen().cell(1, 2).unwrap().contents(), "Z");
    assert_eq!(p.screen().hyperlink(1, 2), 0);
    assert_eq!(p.screen().cursor_position(), (1, 3));

    // 1x5 terminal: scrolling row 0 into scrollback must not leave an orphaned wide cell in history.
    let mut one_row = parser(1, 5, 10);
    one_row.process(b"\x1b[?2027h");
    one_row.process("abcd\u{26a0}\u{fe0f}Z".as_bytes());
    assert_eq!(one_row.screen().scrollback_len(), 1);
    assert_eq!(one_row.screen().history_text(None, false)[0], "abcd");
    assert_eq!(
        one_row.screen().cell(0, 0).unwrap().contents(),
        "\u{26a0}\u{fe0f}"
    );
    assert!(one_row.screen().cell(0, 0).unwrap().is_wide());
    assert!(one_row.screen().cell(0, 1).unwrap().is_wide_continuation());
    assert_eq!(one_row.screen().cell(0, 2).unwrap().contents(), "Z");

    // 2x1 terminal: widening must never panic when cols < 2.
    let mut narrow = parser(2, 1, 0);
    narrow.process(b"\x1b[?2027h");
    narrow.process("\u{26a0}\u{fe0f}".as_bytes());
    assert!(!narrow.screen().cell(0, 0).unwrap().is_wide());
}

#[test]
fn dec_2027_shrinking_wide_grapheme_pulls_cursor_back() {
    // Under unicode-width 0.2.x, U+26A1 (⚡) is width 2 and ⚡ + U+FE0E shrinks to width 1.
    let mut p = parser(2, 6, 0);
    p.process(b"\x1b[?2027h");
    p.process("\u{26a1}\u{fe0e}X".as_bytes());
    let first = p.screen().cell(0, 0).unwrap();
    assert_eq!(first.contents(), "\u{26a1}\u{fe0e}");
    assert!(!first.is_wide());
    assert!(!p.screen().cell(0, 1).unwrap().is_wide_continuation());
    assert_eq!(p.screen().cell(0, 1).unwrap().contents(), "X");
    assert_eq!(p.screen().cursor_position(), (0, 2));
}

#[test]
fn scrollback_snapshot_is_not_corrupted_by_live_pending_wrap_cell() {
    let mut p = parser(2, 5, 10);
    p.process(b"old11\r\nold22\r\nliveA\r\nliveB");
    assert_eq!(p.screen().scrollback_len(), 2);
    assert_eq!(p.screen().cursor_position(), (1, 5));

    for (offset, expected) in [(1, "old22\nliveA"), (2, "old11\nold22")] {
        p.screen_mut().set_scrollback(offset);
        let snapshot = p.screen().state_formatted();
        let mut replay = parser(2, 5, 0);
        replay.process(snapshot.as_bytes());
        assert_eq!(
            replay.screen().contents(),
            expected,
            "scrollback offset {offset} must not inherit live pending-wrap cell"
        );
    }
}

#[test]
fn pending_wrap_is_cleared_by_cub_and_bs_and_replays_cleanly() {
    // CUB 1 from pending wrap cancels pending wrap at cols - 1 and steps left to cols - 2.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x1b[1DX");
    assert_eq!(p.screen().contents(), "abcXe");
    assert_eq!(p.screen().cursor_position(), (0, 4));

    // CUB (cols - 1) from pending wrap reaches col 0 instead of landing on col 1.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x1b[4DX");
    assert_eq!(p.screen().contents(), "Xbcde");
    assert_eq!(p.screen().cursor_position(), (0, 1));

    // BS from pending wrap matches CUB 1.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x08X");
    assert_eq!(p.screen().contents(), "abcXe");
    assert_eq!(p.screen().cursor_position(), (0, 4));

    // Replaying a screen whose cursor was restored to pending wrap over an empty
    // last cell must not clobber cols - 2 or leave a space at cols - 1.
    let mut p = parser(2, 5, 0);
    p.process(b"abcde\x1b7\x1b[1;5H\x1b[1X\x1b8");
    assert_eq!(p.screen().contents(), "abcd");
    assert_eq!(p.screen().cursor_position(), (0, 5));
    let mut replay = parser(2, 5, 0);
    replay.process(p.screen().state_formatted().as_bytes());
    assert_eq!(replay.screen().contents(), "abcd");
    assert_eq!(replay.screen().cursor_position(), (0, 5));
}

#[test]
fn ecma48_relative_cursor_and_tab_csi_sequences_work() {
    let mut p = Parser::new_with_callbacks(
        5.try_into().unwrap(),
        20.try_into().unwrap(),
        0,
        CsiLog::default(),
    );
    // HPR (CSI a), VPR (CSI e), HPB (CSI j), VPB (CSI k).
    p.process(b"\x1b[3a\x1b[2eA\x1b[2j\x1b[1kB");
    assert_eq!(p.screen().cell(2, 3).unwrap().contents(), "A");
    assert_eq!(p.screen().cell(1, 2).unwrap().contents(), "B");

    // HPB from pending wrap clears pending wrap like CUB.
    let mut p2 = parser(2, 5, 0);
    p2.process(b"abcde\x1b[4jX");
    assert_eq!(p2.screen().contents(), "Xbcde");

    // CHT (CSI I) and CBT (CSI Z) across 8-column stops.
    p.process(b"\x1b[1;1H\x1b[2IX");
    assert_eq!(p.screen().cell(0, 16).unwrap().contents(), "X");
    assert_eq!(p.screen().cursor_position(), (0, 17));
    // From col 17: 1st backward stop is 16, 2nd is 8.
    p.process(b"\x1b[2ZY");
    assert_eq!(p.screen().cell(0, 8).unwrap().contents(), "Y");
    // From col 8 (exact stop): 1 backward stop moves to 0.
    p.process(b"\x1b[1;9H\x1b[ZZ");
    assert_eq!(p.screen().cell(0, 0).unwrap().contents(), "Z");
    assert!(p.callbacks().unhandled.is_empty());

    // CBT from pending wrap on a 17-col screen clamps to col 16 (a stop), then steps back to 8.
    let mut p3 = parser(2, 17, 0);
    p3.process(b"0123456789abcdefg\x1b[Z!");
    assert_eq!(p3.screen().cell(0, 8).unwrap().contents(), "!");
    assert_eq!(p3.screen().cursor_position(), (0, 9));
}

#[test]
fn ich_splits_wide_character_and_clears_hyperlink_cleanly() {
    let mut p = parser(1, 8, 0);
    p.screen_mut().set_active_hyperlink(7);
    p.process("中".as_bytes());
    p.screen_mut().set_active_hyperlink(0);
    p.process(b"ab");

    // Inserting at col 1 (the continuation half of '中') clears '中' and its hyperlink.
    p.process(b"\x1b[1;2H\x1b[1@");
    let screen = p.screen();
    assert!(!screen.cell(0, 0).unwrap().has_contents());
    assert!(!screen.cell(0, 0).unwrap().is_wide());
    assert_eq!(screen.hyperlink(0, 0), 0);
    assert!(!screen.cell(0, 1).unwrap().is_wide_continuation());
    assert_eq!(screen.hyperlink(0, 1), 0);
    assert!(!screen.cell(0, 2).unwrap().is_wide_continuation());
    assert_eq!(screen.hyperlink(0, 2), 0);
    assert_eq!(screen.cell(0, 3).unwrap().contents(), "a");
    assert_eq!(screen.cell(0, 4).unwrap().contents(), "b");

    // Inserting at col 0 shifts a leading wide char and its hyperlink intact.
    let mut p2 = parser(1, 6, 0);
    p2.screen_mut().set_active_hyperlink(9);
    p2.process("中".as_bytes());
    p2.screen_mut().set_active_hyperlink(0);
    p2.process(b"a\x1b[1;1H\x1b[1@");
    assert!(!p2.screen().cell(0, 0).unwrap().has_contents());
    assert_eq!(p2.screen().hyperlink(0, 0), 0);
    assert_eq!(p2.screen().cell(0, 1).unwrap().contents(), "中");
    assert!(p2.screen().cell(0, 1).unwrap().is_wide());
    assert!(p2.screen().cell(0, 2).unwrap().is_wide_continuation());
    assert_eq!(p2.screen().hyperlink(0, 1), 9);
    assert_eq!(p2.screen().hyperlink(0, 2), 9);
    assert_eq!(p2.screen().cell(0, 3).unwrap().contents(), "a");
}

#[test]
fn wide_char_wrap_at_last_column_clears_stale_cell_and_reflows() {
    // Overwriting col 4 with a wide char clears stale ASCII + hyperlink before wrapping.
    let mut p = parser(2, 5, 10);
    p.process(b"abcd");
    p.screen_mut().set_active_hyperlink(9);
    p.process(b"e");
    p.screen_mut().set_active_hyperlink(12);
    p.process("\x1b[1;5H中".as_bytes());
    p.screen_mut().set_active_hyperlink(0);

    assert!(p.screen().row_wrapped(0));
    assert!(!p.screen().cell(0, 4).unwrap().has_contents());
    assert_eq!(p.screen().hyperlink(0, 4), 0);
    assert_eq!(p.screen().cell(1, 0).unwrap().contents(), "中");
    assert_eq!(p.screen().hyperlink(1, 0), 12);
    assert_eq!(p.screen().hyperlink(1, 1), 12);

    // Widening removes the cleared padding cell and joins without ghost text.
    p.set_size(2.try_into().unwrap(), 10.try_into().unwrap());
    assert_eq!(p.screen().contents(), "abcd中");
    assert_eq!(p.screen().hyperlink(0, 4), 12);
    assert_eq!(p.screen().hyperlink(0, 5), 12);

    // Overwriting the continuation half of a wide char at cols - 1 clears its leading half too.
    let mut p2 = parser(2, 5, 0);
    p2.process("abc".as_bytes());
    p2.screen_mut().set_active_hyperlink(5);
    p2.process("旧".as_bytes());
    p2.screen_mut().set_active_hyperlink(0);
    p2.process("\x1b[1;5H新".as_bytes());
    assert!(!p2.screen().cell(0, 3).unwrap().has_contents());
    assert!(!p2.screen().cell(0, 3).unwrap().is_wide());
    assert_eq!(p2.screen().hyperlink(0, 3), 0);
    assert!(!p2.screen().cell(0, 4).unwrap().is_wide_continuation());
    assert_eq!(p2.screen().hyperlink(0, 4), 0);
    assert_eq!(p2.screen().cell(1, 0).unwrap().contents(), "新");

    // 1-row grid: stale last cell must be cleared before scrolling row 0 into scrollback.
    let mut one_row = parser(1, 5, 10);
    one_row.process("abcde\r\x1b[4C中".as_bytes());
    assert_eq!(one_row.screen().history_text(None, false), ["abcd", "中"]);
}

#[test]
fn rep_resets_after_non_text_ops_and_ri_outside_scroll_region_does_not_scroll() {
    // REP repeats across SGR but resets after cursor movement, CR/LF, or erase.
    let mut p = parser(3, 12, 0);
    p.process(b"a\x1b[31m\x1b[2b");
    assert_eq!(p.screen().contents(), "aaa");
    assert_eq!(
        p.screen().cell(0, 1).unwrap().fgcolor(),
        retty_vt::Color::Idx(1)
    );
    p.process(b"\x1b[1;5H\x1b[3b");
    assert_eq!(p.screen().contents(), "aaa");
    p.process(b"z\r\n\x1b[3b");
    assert_eq!(p.screen().contents(), "aaa z");
    p.process(b"q\x1b[1K\x1b[3b");
    assert_eq!(p.screen().contents(), "aaa z");

    // RI (ESC M) above the scroll region stops at row 0 without scrolling the region.
    let mut p2 = parser(4, 6, 0);
    p2.process(b"r0\r\nr1\r\nr2\r\nr3");
    p2.process(b"\x1b[2;3r\x1b[1;1H\x1bM");
    assert_eq!(p2.screen().cursor_position(), (0, 0));
    assert_eq!(p2.screen().contents(), "r0\nr1\nr2\nr3");

    // RI at the top of the scroll region scrolls only the region down.
    p2.process(b"\x1b[2;1H\x1bM");
    assert_eq!(p2.screen().cursor_position(), (1, 0));
    assert_eq!(p2.screen().contents(), "r0\n\nr1\nr3");
}
