use super::*;

#[cfg(unix)]
#[test]
fn inbox_settings_keep_the_selected_filter_and_focus() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let terminal = rt.state.focused_id();
    press_button(&mut rt, "inbox");
    rt.frame(0.4);
    rt.frame(0.4);
    press_button(&mut rt, "inbox-pending");
    rt.frame(0.4);
    press_button(&mut rt, "inbox-settings");
    rt.frame(0.4);
    rt.frame(0.4);
    press_button(&mut rt, "setting-receive");
    rt.frame(0.4);
    press_button(&mut rt, "form-save");
    rt.frame(0.4);
    assert!(!rt.state.config.auto_receive);
    assert!(matches!(rt.state.panel, app::Panel::Inbox));
    assert!(rt.state.inbox.filter == inbox::Filter::Pending);
    rt.set_viewport((520.0, 360.0), 1.0);
    rt.frame(0.5);
    rt.frame(0.5);
    for key in [
        "copy-agent",
        "copy-send",
        "inbox-settings",
        "inbox-servers",
        "close-panel",
    ] {
        let (x, y) = rt.find(key).unwrap();
        assert!(
            x > 0.0 && x < 520.0 && y > 0.0 && y < 360.0,
            "{key}: {x},{y}"
        );
    }
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.5);
    assert_eq!(terminal, rt.state.focused_id());
    assert!(matches!(rt.state.panel, app::Panel::None));
}

#[cfg(unix)]
#[test]
fn inbox_find_reaches_older_files_and_matches_the_sending_machine() {
    use crate::inbox::{Entry, PAGE_SIZE, Phase, Record};
    use retty_daemon::{Transfer, TransferId};
    let mut state = state_with_terminal();
    let dir = tempfile::tempdir().unwrap();
    state.inbox.root = dir.path().to_path_buf();
    let oldest = TransferId::new_v4();
    for n in 0..=PAGE_SIZE {
        let special = n == PAGE_SIZE;
        state.inbox.entries.push(Entry {
            phase: Phase::Received,
            unread: true,
            record: Record {
                host: format!("server-{n}"),
                machine: if special {
                    "构建服务器"
                } else {
                    "训练机"
                }
                .into(),
                file: Transfer {
                    id: if special {
                        oldest
                    } else {
                        TransferId::new_v4()
                    },
                    name: if special {
                        "report.TXT".into()
                    } else {
                        format!("模型 {n}.bin")
                    },
                    bytes: 1024,
                    sha256: "1".repeat(64),
                    created_at: 1,
                },
                received_at: Some(1),
            },
        });
    }
    state.sidebar_open = false;
    let mut rt = runtime(state);
    rt.frame(0.0);
    press_button(&mut rt, "quick-inbox");
    rt.frame(0.5);
    rt.frame(0.5);
    assert!(rt.find("inbox-more").is_some());
    assert!(rt.find(&format!("copy-file-{oldest}")).is_none());
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: rune::Mods::CMD,
    });
    rt.frame(0.5);
    rt.frame(0.5);
    type_text(&mut rt, "RePoRt");
    rt.frame(0.5);
    assert_eq!(rt.state.inbox.matching().count(), 1);
    assert!(rt.find("inbox-more").is_none());
    assert!(rt.find(&format!("copy-file-{oldest}")).is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.5);
    assert!(rt.state.inbox.query.text.is_empty());
    assert!(rt.find("inbox-panel").is_some());
    rt.paste("构建");
    rt.frame(0.5);
    assert_eq!(rt.state.inbox.matching().count(), 1);
    press_button(&mut rt, &format!("copy-file-{oldest}"));
    rt.frame(0.5);
    assert_eq!(rt.state.inbox.unread(), PAGE_SIZE);
    for query in [
        oldest.to_string(),
        oldest.to_string()[..8].to_ascii_uppercase(),
    ] {
        rt.state.inbox.query = rune::TextEdit::new(&query);
        assert_eq!(
            rt.state
                .inbox
                .matching()
                .map(|e| e.record.file.id)
                .collect::<Vec<_>>(),
            vec![oldest]
        );
    }
    assert!(screen(&rt.state).lines().all(|l| !l.contains("RePoRt")));
}

#[cfg(unix)]
#[test]
fn preview_returns_to_filtered_results_and_never_launches_an_app() {
    use crate::inbox::{Entry, Phase, Record, preview::Content};
    use retty_daemon::{Transfer, TransferId};
    let mut state = state_with_terminal();
    let dir = tempfile::tempdir().unwrap();
    state.inbox.root = dir.path().to_owned();
    let id = TransferId::new_v4();
    let report = "name,score\n实验 A,42\n";
    let record = Record {
        file: Transfer {
            id,
            bytes: report.len() as u64,
            name: "result 01.csv".into(),
            sha256: "c".repeat(64),
            created_at: 1,
        },
        host: "remote".into(),
        machine: "服务器".into(),
        received_at: Some(1),
    };
    let file = record.path(dir.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, report).unwrap();
    state.inbox.entries.push(Entry {
        record,
        phase: Phase::Received,
        unread: true,
    });
    state.open_inbox();
    state.inbox.query = rune::TextEdit::new("result");
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.25);
    press_button(&mut rt, &format!("preview-file-{id}"));
    assert!(wait(
        &mut rt,
        |s| matches!(s.inbox.preview.as_ref().map(|p| &p.content),
        Some(Content::Text { text, .. }) if text == report)
    ));
    rt.frame(0.4);
    assert!(rt.find("preview-copy").is_some());
    assert_eq!(rt.state.inbox.unread(), 0);
    assert!(rt.take_path_requests().is_empty());
    rt.set_viewport((520.0, 360.0), 1.0);
    rt.frame(0.6);
    rt.frame(0.6);
    for key in [
        "preview-copy",
        "preview-back",
        "preview-digest",
        "preview-id",
        "preview-text",
    ] {
        let (r, _) = rt.presented(key).unwrap();
        assert!(
            r[0] >= -1.0 && r[1] >= -1.0 && r[0] + r[2] <= 521.0 && r[1] + r[3] <= 361.0,
            "{key} {r:?}"
        );
    }
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.5);
    rt.frame(0.5);
    assert_eq!(rt.state.inbox.query.text, "result");
    assert!(rt.find("inbox-panel").is_some());
    rt.key(KeyEvent {
        key: Key::Command('f'),
        mods: rune::Mods::CMD,
    });
    rt.frame(0.3);
    rt.frame(0.3);
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.4);
    rt.frame(0.4);
    assert!(rt.find("inbox-preview").is_some());
    press_button(&mut rt, "preview-back");
    rt.frame(0.4);
    rt.frame(0.4);
    assert!(rt.state.inbox.preview.is_none());
    let key = format!("drag-file-{id}");
    let (x, y) = rt.find(&key).unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + 22.0, y);
    assert!(
        rt.events
            .iter()
            .any(|s| s.starts_with("drag-out ") && s.ends_with(&key))
    );
    rt.pointer_up(x + 22.0, y);
    rt.frame(0.1);
    assert_eq!(std::fs::read_to_string(file).unwrap(), report);
    assert!(rt.take_path_requests().is_empty());
}
