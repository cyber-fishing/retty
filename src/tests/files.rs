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
    press_button(&mut rt, "inbox-servers");
    rt.frame(1.0);
    rt.frame(1.2);
    for key in [
        "copy-agent",
        "copy-send",
        "inbox-settings",
        "send-back",
        "close-panel",
    ] {
        let (x, y) = rt.find(key).unwrap();
        assert!(
            x > 0.0 && x < 520.0 && y > 0.0 && y < 360.0,
            "{key}: {x},{y}"
        );
    }
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.5);
    assert!(rt.state.inbox.filter == inbox::Filter::Pending);
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(1.9);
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
    assert!(rt.find(&format!("more-file-{oldest}")).is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.5);
    assert!(rt.state.inbox.query.text.is_empty());
    assert!(rt.find("inbox-panel").is_some());
    rt.paste("构建");
    rt.frame(0.5);
    assert_eq!(rt.state.inbox.matching().count(), 1);
    press_button(&mut rt, &format!("more-file-{oldest}"));
    rt.frame(1.1);
    rt.frame(1.5);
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

#[cfg(unix)]
#[test]
fn completed_receipt_opens_or_reveals_the_exact_file_only_on_explicit_command() {
    use crate::inbox::{Entry, Phase, Record};
    use retty_daemon::{Transfer, TransferId};
    let mut state = state_with_terminal();
    let dir = tempfile::tempdir().unwrap();
    state.inbox.root = dir.path().to_owned();
    let id = TransferId::new_v4();
    let mut pending = Entry {
        record: Record {
            file: Transfer {
                id,
                bytes: 3,
                name: "测试报告 · release 2.txt".into(),
                sha256: "a".repeat(64),
                created_at: 0,
            },
            host: "test".into(),
            machine: "Build".into(),
            received_at: Some(1),
        },
        phase: Phase::Received,
        unread: true,
    };
    let file = pending.record.path(dir.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "abc").unwrap();
    state.inbox.entries.push(Entry {
        record: pending.record.clone(),
        phase: Phase::Received,
        unread: true,
    });
    let other = TransferId::new_v4();
    pending.record.file.id = other;
    pending.record.received_at = None;
    pending.phase = Phase::Receiving(2);
    pending.unread = false;
    state.inbox.entries.push(pending);
    state.open_inbox();
    let mut rt = runtime(state);
    rt.frame(0.);
    rt.frame(0.6);
    assert!(rt.find(&format!("show-file-{other}")).is_none());
    assert!(rt.find(&format!("more-file-{other}")).is_none());
    assert!(rt.take_path_requests().is_empty());
    press_button(&mut rt, "inbox-unread");
    rt.frame(1.);
    assert_eq!(rt.state.inbox.matching().count(), 1);
    press_button(&mut rt, &format!("more-file-{id}"));
    rt.frame(1.2);
    rt.frame(1.7);
    press_button(&mut rt, &format!("open-with-{id}"));
    rt.frame(2.);
    let (_, opts) = rt
        .file_dialog()
        .expect("the application chooser should open");
    assert!(opts.directory.as_ref().unwrap().is_absolute());
    assert_eq!(
        opts.filters[0].1[0],
        if cfg!(target_os = "macos") {
            "app"
        } else {
            "desktop"
        }
    );
    rt.resolve_file_dialog(None).unwrap();
    rt.frame(2.3);
    assert_eq!(rt.state.inbox.unread(), 1, "cancelling must not mark read");
    assert!(rt.take_path_requests().is_empty());
    let next_request = |rt: &mut Runtime<AppState>| {
        for _ in 0..200 {
            thread::sleep(Duration::from_millis(10));
            rt.frame(0.01);
            let requests = rt.take_path_requests();
            if !requests.is_empty() {
                return requests;
            }
        }
        panic!("receipt check failed: {:?}", rt.state.notice)
    };
    press_button(&mut rt, &format!("show-file-{id}"));
    let shown = next_request(&mut rt);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].action, rune::PathAction::Reveal);
    assert_eq!(shown[0].path, file);
    assert_eq!(rt.state.inbox.matching().count(), 0);
    press_button(&mut rt, "inbox-all");
    rt.frame(3.1);
    rt.frame(3.4);
    press_button(&mut rt, &format!("preview-file-{id}"));
    rt.frame(3.7);
    rt.frame(4.2);
    assert!(rt.take_path_requests().is_empty());
    press_button(&mut rt, &format!("open-file-{id}"));
    let opened = next_request(&mut rt);
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].action, rune::PathAction::Open);
    assert_eq!(opened[0].path, file);
    assert!(rt.state.inbox.preview.is_some());
    assert!(rt.find(&format!("show-file-{id}")).is_some());
    assert!(rt.find(&format!("open-with-{id}")).is_some());

    // The user may move the file in Finder between opening the preview and pressing Open.
    let moved = dir.path().join("elsewhere");
    std::fs::rename(&file, &moved).unwrap();
    rt.state.notice = None;
    press_button(&mut rt, &format!("open-file-{id}"));
    assert!(wait(&mut rt, |s| s.notice.is_some()));
    assert_eq!(rt.state.notice.as_deref(), Some(tr!("inbox.moved")));
    assert!(rt.take_path_requests().is_empty());
    rt.state.notice = None;
    std::os::unix::fs::symlink(&moved, &file).unwrap();
    press_button(&mut rt, &format!("show-file-{id}"));
    assert!(wait(&mut rt, |s| s.notice.is_some()));
    assert!(rt.take_path_requests().is_empty());
}
