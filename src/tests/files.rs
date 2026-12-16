use super::*;

#[cfg(unix)]
#[test]
fn inbox_settings_keep_the_selected_filter_and_focus() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let terminal = rt.state.focused_id();
    assert!(
        rt.find("inbox").is_none(),
        "inbox must live in the right drawer"
    );
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.4);
    press_button(&mut rt, "drawer-tab-inbox");
    rt.frame(0.4);
    rt.frame(0.4);
    press_button(&mut rt, "inbox-pending");
    rt.frame(0.4);
    rt.key(KeyEvent::from(Key::Command(',')));
    rt.frame(0.4);
    rt.frame(0.4);
    press_button(&mut rt, "setting-receive");
    rt.frame(0.4);
    press_button(&mut rt, "form-save");
    rt.frame(0.4);
    assert!(!rt.state.config.auto_receive);
    assert!(rt.state.inbox_open());
    assert!(rt.state.inbox.filter == inbox::Filter::Pending);
    rt.set_viewport((520.0, 360.0), 1.0);
    rt.frame(0.5);
    rt.frame(0.5);
    press_button(&mut rt, "inbox-servers");
    rt.frame(1.0);
    rt.frame(1.2);
    assert!(rt.find("inbox-settings").is_none());
    for key in ["copy-agent", "copy-send", "send-back", "close-panel"] {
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
    assert!(!rt.state.tools_open);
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
    assert!(rt.find("quick-inbox").is_none());
    assert!(rt.find("unread-count").is_some());
    press_button(&mut rt, "toggle-tools");
    rt.frame(0.4);
    press_button(&mut rt, "drawer-tab-inbox");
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
fn search_opens_only_the_selected_result_and_preserves_filter_and_drag() {
    use crate::inbox::{Entry, Phase, Record};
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
    assert!(rt.take_path_requests().is_empty());
    rt.key(KeyEvent::from(Key::Command('f')));
    rt.frame(0.4);
    rt.frame(0.5);
    rt.key(KeyEvent::from(Key::Enter));
    assert!(wait(&mut rt, |s| s.inbox.unread() == 0));
    let requests = rt.take_path_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].action, rune::PathAction::Open);
    assert_eq!(requests[0].path, file);
    assert_eq!(rt.state.inbox.query.text, "result");
    assert!(rt.find("inbox-panel").is_some());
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
    assert!(rt.find(&format!("open-with-{id}")).is_none());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(2.3);
    assert_eq!(rt.state.inbox.unread(), 1);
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
    press_button(&mut rt, &format!("receipt-file-{id}"));
    let opened = next_request(&mut rt);
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].action, rune::PathAction::Open);
    assert_eq!(opened[0].path, file);
    assert!(rt.find(&format!("show-file-{id}")).is_some());
    // A click after the file moved must not launch a missing file.
    let moved = dir.path().join("elsewhere");
    std::fs::rename(&file, &moved).unwrap();
    rt.state.notice = None;
    press_button(&mut rt, &format!("receipt-file-{id}"));
    assert!(wait(&mut rt, |s| s.notice.is_some()));
    assert_eq!(rt.state.notice.as_deref(), Some(tr!("inbox.moved")));
    assert!(rt.take_path_requests().is_empty());
    rt.state.notice = None;
    std::os::unix::fs::symlink(&moved, &file).unwrap();
    press_button(&mut rt, &format!("show-file-{id}"));
    assert!(wait(&mut rt, |s| s.notice.is_some()));
    assert!(rt.take_path_requests().is_empty());
}

#[cfg(unix)]
#[test]
fn failed_batch_has_one_brief_warning_and_never_claims_success() {
    let tmp = tempfile::tempdir().unwrap();
    let mut rt = runtime(state_with_terminal());
    let initial = rt.state.focused_id();
    rt.state.inbox.root = tmp.path().join("receipts");
    rt.state
        .inbox
        .send_files(
            "local",
            None,
            vec![tmp.path().join("absent"), tmp.path().join("missing")],
        )
        .unwrap();
    assert!(wait(&mut rt, |s| s.notice.is_some()));
    assert_eq!(rt.state.inbox.pending(), 0);
    assert_eq!(rt.state.inbox.sent.len(), 2);
    assert!(
        rt.state
            .inbox
            .sent
            .iter()
            .all(|e| matches!(e.status, inbox::Delivery::Failed(_)))
    );
    assert_eq!(
        rt.state.notice.as_deref(),
        Some(plural!("upload.failed", 2).as_str())
    );
    assert_eq!(rt.state.focused_id(), initial);
    rt.frame(5.);
    rt.frame(0.4);
    assert!(rt.state.notice.is_none());
}

#[cfg(unix)]
#[test]
fn file_removal_is_safe_by_default_and_only_removes_the_bound_receipt() {
    use crate::inbox::{Entry, Phase, Record};
    use retty_daemon::{Transfer, TransferId};

    let dir = tempfile::tempdir().unwrap();
    let id = TransferId::new_v4();
    let record = Record {
        file: Transfer {
            id,
            bytes: 3,
            name: "confirmation.txt".into(),
            sha256: "a".repeat(64),
            created_at: 0,
        },
        host: "remote".into(),
        machine: "Build".into(),
        received_at: Some(1),
    };
    let file = record.path(dir.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "abc").unwrap();
    let mut state = state_with_terminal();
    state.inbox.root = dir.path().to_owned();
    state.inbox.entries.push(Entry {
        record,
        phase: Phase::Received,
        unread: false,
    });
    state.open_inbox();
    let mut rt = runtime(state);
    rt.set_viewport((520., 360.), 1.);
    rt.frame(0.);
    rt.frame(0.3);
    let more = format!("more-file-{id}");
    press_button(&mut rt, &more);
    rt.frame(0.5);
    rt.frame(0.8);
    press_button(&mut rt, &format!("remove-file-{id}"));
    rt.frame(0.01);
    assert_eq!(
        rt.state.inbox.confirm_remove,
        Some(id),
        "actions={:?}, inbox_open={}",
        rt.state.inbox.actions,
        rt.state.inbox_open()
    );
    rt.frame(1.1);
    assert!(file.exists());
    assert!(rt.state.inbox.confirm_remove == Some(id));
    assert_eq!(focused_key(&rt).as_deref(), Some("confirm-cancel"));
    let (rect, _) = rt.presented("remove-prompt").unwrap();
    assert!(rect[0] >= 0. && rect[1] >= 0.);
    assert!(rect[0] + rect[2] <= 520. && rect[1] + rect[3] <= 360.);

    rt.key(Key::Enter.into());
    assert!(file.exists() && rt.state.inbox.confirm_remove == Some(id));
    rt.key(Key::Escape.into());
    rt.frame(1.1);
    assert!(rt.state.inbox.confirm_remove.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some(more.as_str()));

    press_button(&mut rt, &more);
    rt.frame(1.4);
    press_button(&mut rt, &format!("remove-file-{id}"));
    rt.frame(0.01);
    rt.frame(1.7);
    press_button(&mut rt, "confirm-remove");
    rt.frame(0.05);
    assert!(rt.state.inbox.removing(id) || !file.exists());
    rt.state.confirm_removal();
    assert!(wait(&mut rt, |_| !file.exists()));
}

#[cfg(unix)]
#[test]
fn inbox_bulk_clear_works_for_received_and_sent_views() {
    use crate::inbox::{Delivery, Dispatch, Entry, Filter, Phase, Record};
    use retty_daemon::{Transfer, TransferId};

    let dir = tempfile::tempdir().unwrap();
    let make_record = |name: &str| {
        let id = TransferId::new_v4();
        let record = Record {
            host: "local".into(),
            machine: "Local".into(),
            file: Transfer {
                id,
                name: name.into(),
                bytes: 3,
                sha256: "0".repeat(64),
                created_at: 1,
            },
            received_at: Some(1),
        };
        let file = record.path(dir.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "abc").unwrap();
        (record, file)
    };
    let (r1, f1) = make_record("one.txt");
    let (r2, f2) = make_record("two.txt");
    let sent_id = TransferId::new_v4();
    let sending_id = TransferId::new_v4();

    let mut state = state_with_terminal();
    state.inbox.root = dir.path().to_owned();
    state.inbox.entries.push(Entry {
        record: r1,
        phase: Phase::Received,
        unread: false,
    });
    state.inbox.entries.push(Entry {
        record: r2,
        phase: Phase::Received,
        unread: true,
    });
    state.inbox.sent.push(Dispatch {
        id: sent_id,
        name: "sent.txt".into(),
        machine: "srv".into(),
        status: Delivery::Sent("/tmp/sent.txt".into()),
        time: 2,
    });
    state.inbox.sent.push(Dispatch {
        id: sending_id,
        name: "sending.txt".into(),
        machine: "srv".into(),
        status: Delivery::Sending,
        time: 3,
    });
    state.open_inbox();
    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.3);

    // Clear received files via footer button + confirmation.
    press_button(&mut rt, "inbox-clear");
    rt.frame(0.05);
    assert!(rt.state.inbox.confirm_clear.is_some());
    assert_eq!(focused_key(&rt).as_deref(), Some("confirm-cancel"));
    rt.key(Key::Escape.into());
    rt.frame(0.05);
    assert!(rt.state.inbox.confirm_clear.is_none());
    assert_eq!(focused_key(&rt).as_deref(), Some("inbox-clear"));

    press_button(&mut rt, "inbox-clear");
    rt.frame(0.05);
    press_button(&mut rt, "confirm-remove");
    assert!(wait(&mut rt, |s| s.inbox.entries.is_empty()
        && !f1.exists()
        && !f2.exists()));

    // Switch to Sent view and clear completed history while keeping in-flight sends.
    rt.update(|s, _| s.inbox.select(Filter::Sent));
    rt.frame(0.05);
    press_button(&mut rt, "inbox-clear");
    rt.frame(0.05);
    assert!(rt.state.inbox.confirm_clear.is_some());
    press_button(&mut rt, "confirm-remove");
    rt.frame(0.05);
    assert_eq!(rt.state.inbox.sent.len(), 1);
    assert_eq!(rt.state.inbox.sent[0].id, sending_id);
}
