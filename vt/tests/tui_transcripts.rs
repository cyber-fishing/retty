//! Realistic multi-frame TUI transcript regressions (Bubble Tea v2 / ultraviolet,
//! Vim split panes, tmux scroll regions + line drawing, htop rapid diff updates).

use std::num::NonZeroU16;

use retty_vt::{Color, Parser};

fn nz(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v).unwrap()
}

fn assert_replay_exact(p: &Parser) {
    let (rows, cols) = p.screen().size();
    let vt = p.screen().state_formatted();
    let mut replay = Parser::new(rows, cols, 0);
    if p.screen().alternate_screen() {
        replay.process(b"\x1b[?1049h");
    }
    replay.process(vt.as_bytes());
    assert_eq!(replay.screen().contents(), p.screen().contents());
    assert_eq!(
        replay.screen().cursor_position(),
        p.screen().cursor_position()
    );
}

#[test]
fn agy_inline_shimmer_returns_to_the_prompt_across_input_and_snapshot_replay() {
    // #25, agy 1.5.31. Consecutive PTY reads at 15.962, 16.012, 16.062
    // and 16.162 s. Typing the final 'e' changes CUB to CUF, then CBT.
    let reads = [
        (
            "\x1b[?2026h\r\x1b[3A⣯  \x1b[90mRunning comma\x1b[94mnd...\x1b[m\n\n\n\x1b[14D\x1b[?2026l",
            7,
        ),
        (
            "\x1b[?2026h\x1b[3A\t\t\x1b[90mn\x1b[94md... \x1b[m\n\n\n\x1b[20D\x1b[94m/usage\x1b[m\x1b[?2026l",
            8,
        ),
        ("\x1b[?2026h\r\x1b[3A⣟ \n\n\n\x1b[6C\x1b[?2026l", 8),
        (
            "\x1b[?2026h\r\x1b[3A⡿  \x1b[90mRunning command\x1b[94m... 1\x1b[m\n\n\n\x1b[2Z\x1b[?2026l",
            8,
        ),
    ];
    for chunk in [1, 7, 104] {
        let mut p = Parser::new(nz(8), nz(48), 20);
        p.process(b"\x1b[?5W\x1b[?2027h\x1b[6;1H> /usag");
        for (read, col) in reads {
            for bytes in read.as_bytes().chunks(chunk) {
                p.process(bytes);
            }
            assert!(!p.screen().hide_cursor());
            assert_eq!(p.screen().cursor_position(), (5, col));
            assert_replay_exact(&p);
        }
        assert!(p.screen().contents().ends_with("> /usage"));
    }
}

#[test]
fn vim_fullscreen_split_scroll_region_resize_and_restore() {
    let mut p = Parser::new(nz(12), nz(40), 100);
    p.process(b"user@host:~$ vim main.rs\r\n");
    // Enter alt screen (1049h), clear, draw top buffer + statusline + cmdline.
    p.process(b"\x1b[?1049h\x1b[H\x1b[2J");
    p.process(b"\x1b[1;10r"); // Scroll region for editor buffer rows 1..10
    for i in 1..=12 {
        p.process(format!("\x1b[10;1Hline {i:02}: fn main() {{}}\r\n").as_bytes());
    }
    // Reverse video status bar on row 11, command line on row 12.
    p.process(b"\x1b[11;1H\x1b[7m main.rs [+]                12,1   Bot \x1b[0m");
    p.process(b"\x1b[12;1H-- INSERT --\x1b[K");
    p.process(b"\x1b[10;15H");

    assert!(p.screen().alternate_screen());
    assert!(p.screen().contents().contains("line 12: fn main()"));
    assert!(p.screen().contents().contains("-- INSERT --"));
    assert!(p.screen().cell(10, 1).unwrap().inverse());
    assert_replay_exact(&p);

    // Resize mid-session, redraw statusline, then exit Vim cleanly.
    p.set_size(nz(16), nz(60));
    p.process(b"\x1b[16;1H:wq\x1b[K");
    p.process(b"\x1b[?1049l");

    assert!(!p.screen().alternate_screen());
    assert_eq!(p.screen().contents(), "user@host:~$ vim main.rs");
    assert_eq!(p.screen().cursor_position(), (1, 0));
}

#[test]
fn tmux_box_drawing_scroll_region_and_status_line_updates() {
    let mut p = Parser::new(nz(8), nz(32), 50);
    p.process(b"\x1b[?1049h\x1b[H\x1b[2J");
    // Top 6 rows scroll region, row 7 horizontal line via DEC line drawing, row 8 status bar.
    p.process(b"\x1b[1;6r");
    p.process(b"\x1b[7;1H\x1b(0qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq\x1b(B");
    p.process(b"\x1b[8;1H\x1b[30;42m[0] 0:zsh*         17:15\x1b[K\x1b[0m");

    for step in 1..=15 {
        p.process(format!("\x1b[6;1H\r\nbuild step {step:02}").as_bytes());
    }
    // Update status bar clock in place without disturbing the top pane.
    p.process(b"\x1b[8;20H\x1b[30;42m17:16\x1b[0m");

    let text = p.screen().contents();
    assert!(text.contains("build step 15"));
    assert!(!text.contains("build step 01"));
    assert!(text.contains("────────────────────────────────"));
    assert!(text.contains("17:16"));
    assert_eq!(p.screen().cell(7, 0).unwrap().bgcolor(), Color::Idx(2));
    assert_replay_exact(&p);
}

#[test]
fn htop_rapid_partial_diff_redraws_with_rep_and_ech() {
    let mut p = Parser::new(nz(10), nz(50), 0);
    p.process(b"\x1b[?1049h\x1b[?25l\x1b[H\x1b[2J");

    for tick in 0..30usize {
        let pct = (tick * 3) % 100;
        let bars = (pct * 20) / 100;
        p.process(b"\x1b[1;1HCPU[");
        if bars > 0 {
            p.process(format!("\x1b[32m|\x1b[{}b\x1b[0m", bars.saturating_sub(1)).as_bytes());
        }
        p.process(
            format!(
                "\x1b[1;{}H\x1b[{}X\x1b[1;25H] {pct:3}%",
                5 + bars,
                20 - bars
            )
            .as_bytes(),
        );
        p.process(
            format!(
                "\x1b[3;1H\x1b[38;2;200;180;255mPID\x1b[10GUSER\x1b[20GCMD\x1b[0m\x1b[K\r\n\
                 {pid:<8} hw        agy --tick {tick:02}\x1b[K",
                pid = 1000 + tick
            )
            .as_bytes(),
        );
    }

    let text = p.screen().contents();
    assert!(text.contains("agy --tick 29"));
    assert!(text.contains("87%"));
    assert!(p.screen().hide_cursor());
    assert_replay_exact(&p);
}
