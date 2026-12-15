// Exercise the same decisions as WinitView on every CI platform. A synthetic
// rune::Ime::Commit alone bypasses both places where dictation used to be lost.
#[rustfmt::skip]
#[path = "../vendor/winit/src/platform_impl/macos_ime.rs"]
mod ime;

use ime::{ImeState, InsertTextAction, MacosIme, MouseDownAction};

#[test]
fn dictation_commits_with_or_without_marked_text() {
    for separator in ["", "\n", "\r", "\r\n"] {
        let mut ime = MacosIme::default();
        let text = format!("{}{separator}第二段", "中文语音".repeat(512));
        ime.set_marked_text(true);
        assert_eq!(ime.insert_text(true, &text), InsertTextAction::CommitMarked);
        assert_eq!(ime.state(), ImeState::Ground);
        assert!(!ime.begin_mouse_down(false));
        assert_eq!(
            ime.insert_text(false, &text),
            InsertTextAction::CommitDirect
        );
    }
    let mut ime = MacosIme::default();
    assert_eq!(
        ime.insert_text(false, "👍\n"),
        InsertTextAction::CommitDirect
    );
}

#[test]
fn mouse_down_recovers_multiline_text_once_even_if_appkit_unmarks_it() {
    let text = "第一段\n第二段";
    for still_marked in [true, false] {
        let mut ime = MacosIme::default();
        ime.set_marked_text(true);
        assert!(ime.begin_mouse_down(true));
        let expected = if still_marked {
            MouseDownAction::ClearAndCommit
        } else {
            ime.unmark_text();
            MouseDownAction::CommitUnmarked
        };
        assert_eq!(ime.finish_mouse_down(still_marked, text), expected);
        assert_eq!(ime.state(), ImeState::Ground);
        assert_eq!(ime.finish_mouse_down(false, text), MouseDownAction::None);
    }

    // A native insert during the flush takes precedence over the saved draft.
    let mut ime = MacosIme::default();
    ime.set_marked_text(true);
    assert!(ime.begin_mouse_down(true));
    assert_eq!(ime.insert_text(true, text), InsertTextAction::CommitMarked);
    assert_eq!(
        ime.finish_mouse_down(false, "旧\n稿"),
        MouseDownAction::None
    );
}

#[test]
fn return_and_control_sequences_are_never_dictation() {
    for text in [
        "\r",
        "\n",
        "\r\n",
        " \r\n ",
        "\t",
        "第一段\n\x1b[1m",
        "a\0b",
    ] {
        let mut ime = MacosIme::default();
        assert_eq!(ime.insert_text(false, text), InsertTextAction::None);
        ime.set_marked_text(true);
        assert_eq!(ime.insert_text(true, text), InsertTextAction::None);
        assert!(ime.begin_mouse_down(true));
        assert_eq!(
            ime.finish_mouse_down(true, text),
            MouseDownAction::ClearOnly
        );
    }
}
