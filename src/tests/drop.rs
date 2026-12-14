use super::*;

#[cfg(unix)]
#[test]
fn native_drop_targets_an_unfocused_split_and_clears_hover() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let first = rt.state.focused_id().unwrap();
    rt.state.open_right();
    let right = rt.state.focused_id().unwrap();
    rt.state.activate_terminal(first);
    rt.state.activate_terminal(right);
    rt.frame(0.1);
    rt.frame(0.5);
    let right_version = rt.state.session(right).unwrap().input_version();

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("drop me.png");
    std::fs::write(&file, b"not executed").unwrap();
    let (rect, _) = rt.presented(app::PRIMARY_PANE).unwrap();
    let point = (rect[0] + rect[2] / 2., rect[1] + rect[3] / 2.);
    assert!(rect[2] > 0. && rect[3] > 0., "primary pane rect: {rect:?}");
    assert!(
        rt.state
            .accepts_file_drop(first, std::slice::from_ref(&file))
    );

    rt.drag_files(vec![file.clone()], Some(point));
    rt.frame(0.2);
    assert_eq!(rt.state.file_drop_hover, Some(first));
    assert!(rt.find(&format!("file-drop-{first}")).is_some());
    rt.drag_files_leave();
    rt.frame(0.3);
    assert_eq!(rt.state.file_drop_hover, None);
    assert!(rt.find(&format!("file-drop-{first}")).is_none());

    rt.drag_files(vec![file.clone()], Some(point));
    rt.frame(1.0 / 60.0);
    rt.drop_files(vec![file.clone()], Some(point));
    rt.frame(0.4);
    rt.frame(0.01);
    assert_eq!(rt.state.focused_id(), Some(first));
    assert!(wait(&mut rt, |state| {
        !state.uploading.contains(&first)
            && state
                .session(first)
                .is_some_and(|session| session.contents().contains("drop me.png"))
    }));
    assert_eq!(rt.state.file_drop_hover, None);
    assert_eq!(
        rt.state.session(right).unwrap().input_version(),
        right_version
    );
    assert!(
        !rt.state
            .session(right)
            .unwrap()
            .contents()
            .contains("drop me.png")
    );
    // A drop inserts a quoted argument only. In particular it sends no Enter.
    assert!(
        !rt.state
            .session(first)
            .unwrap()
            .contents()
            .contains("not found")
    );
}

#[cfg(unix)]
#[test]
fn cancelled_and_replaced_session_completions_never_insert_or_defer() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);
    let session = rt.state.focused_session().unwrap();
    let id = session.id;
    let instance = session.instance();
    let input_version = session.input_version();

    let active = crate::file_drop::Active::new(instance);
    let cancelled_job = active.id;
    rt.state.upload_jobs.insert(id, active);
    rt.state.uploading.insert(id);
    rt.state.cancel_upload(id);
    rt.state
        .paste_tx
        .send(crate::file_drop::Completion {
            terminal: id,
            input_version,
            session: instance,
            job: cancelled_job,
            result: Ok("cancelled_path".into()),
        })
        .unwrap();
    rt.frame(0.1);
    rt.frame(0.5);
    assert!(!rt.state.uploading.contains(&id));
    assert!(!rt.state.deferred.contains_key(&id));
    assert!(!screen(&rt.state).contains("cancelled_path"));

    let active = crate::file_drop::Active::new(instance.wrapping_add(1));
    let replaced_job = active.id;
    rt.state.upload_jobs.insert(id, active);
    rt.state.uploading.insert(id);
    rt.state
        .paste_tx
        .send(crate::file_drop::Completion {
            terminal: id,
            input_version,
            session: instance.wrapping_add(1),
            job: replaced_job,
            result: Ok("old_connection_path".into()),
        })
        .unwrap();
    rt.frame(0.2);
    assert!(!rt.state.uploading.contains(&id));
    assert!(!rt.state.deferred.contains_key(&id));
    assert!(!screen(&rt.state).contains("old_connection_path"));
}
