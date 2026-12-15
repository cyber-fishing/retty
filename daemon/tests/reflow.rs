use retty_vt::Parser;

fn parser(rows: u16, cols: u16, history: usize) -> Parser {
    Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), history)
}

fn resize(parser: &mut Parser, rows: u16, cols: u16) {
    parser.set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
}

#[test]
fn reflow_restores_saved_cursor_on_a_blank_row_below_active_cursor() {
    let mut p = parser(4, 8, 10);
    p.process(b"top\x1b[4;3H\x1b7\x1b[1;4H");
    resize(&mut p, 4, 5);
    p.process(b"\x1b8");
    assert_eq!(p.screen().cursor_position(), (3, 2));
    p.process(b"X");
    assert_eq!(p.screen().cell(3, 2).unwrap().contents(), "X");
    assert_eq!(p.screen().cell(0, 0).unwrap().contents(), "t");
}

#[test]
fn reflow_preserves_blank_wrapped_cells_and_removes_only_wide_padding() {
    let mut p = parser(2, 5, 20);
    p.process("\x1b[1;5H中".as_bytes());
    for width in [10, 5, 10] {
        resize(&mut p, 2, width);
        if width == 10 {
            assert!(p.screen().cell(0, 4).unwrap().is_wide());
            assert!(p.screen().cell(0, 5).unwrap().is_wide_continuation());
            assert_eq!(p.screen().cursor_position(), (0, 6));
        } else {
            assert!(p.screen().row_wrapped(0));
            assert!(p.screen().cell(1, 0).unwrap().is_wide());
            assert_eq!(p.screen().cursor_position(), (1, 2));
        }
    }
}

#[test]
fn reflow_keeps_an_empty_continuation_after_an_exact_width_boundary() {
    let mut p = parser(3, 4, 10);
    p.process(b"abcdX\x1b[2;1H\x1b[1X");
    resize(&mut p, 3, 2);
    assert_eq!(p.screen().history_text(None, false), ["ab", "cd", ""]);
    assert!(p.screen().row_wrapped(1));
    assert_eq!(p.screen().cursor_position(), (2, 0));
}

#[test]
fn reflow_pulls_retained_history_and_adds_blank_rows_at_bottom_when_growing() {
    let mut p = parser(2, 4, 1);
    p.process(b"a\r\nb\r\nc\r\nd");
    resize(&mut p, 2, 3);
    assert_eq!(p.screen().scrollback_len(), 1);
    resize(&mut p, 4, 2);
    // Alacritty pulls retained history ("b") to the top and appends blank rows at the bottom.
    assert_eq!(p.screen().history_text(None, false), ["b", "c", "d", ""]);
    assert_eq!(p.screen().scrollback_len(), 0);
}
