//! Full 5-Node Topology & Inter-Node Edge Contract Suite.
//!
//! Complements `src/core/contracts.rs` (zero-I/O Core matrices) and `src/tests/contracts.rs`
//! (Workspace modal/split boundaries) by machine-checking every node boundary, single-writer
//! persistence invariant, and cross-node edge from `docs/architecture.md`:
//!
//! 1. **Architecture Purity & Anti-Rot Guardrails**:
//!    - `src/core/` production code is strictly zero-I/O and zero wall-clock.
//!    - `src/ui/` production code never writes files or opens daemon sockets directly.
//!    - DeskDB single-writer discipline (`config.json`/`state.json` -> `storage.rs`,
//!      `scratchpads/` -> `scratchpad/archive.rs`).
//!    - `daemon/src/` production code contains zero vendor-specific subagent heuristics.
//! 2. **Node 2 (Core) <-> Node 3 (Shell) <-> DeskDB (Single-Writer Persistence)**:
//!    - Corrupted `config.json` isolates to fallback workspace without overwriting disk bytes.
//!    - Anonymous `PadKey::Pty` never writes any archive file to `scratchpads/`.
//!    - Corrupted `scratchpads/<sha256>.json` loads as `ArchiveState::Blocked`, preserves
//!      corrupt bytes verbatim across edits/tab switches/shutdown, while healthy sibling
//!      conversation archives persist atomically.
//! 3. **Node 1 (UI) <-> Node 2 (`NotifyCore`) <-> Node 3 (Shell)**:
//!    - Settings UI switches (`setting-notify-hud` / `setting-notify-sound`) drive `NotifyCore`
//!      policy cleanly and clear HUD when disabled.
//!    - Multi-page alert prioritization (`Blocked` > `Done`/`Error`), tab signal projection,
//!      HUD card activation (`FocusSession`) jumping across pages to exact `(page_id, session_id)`
//!      while leaving sibling alerts intact, dismiss without focus steal, and removal cleanup.
//! 4. **Node 3 (Shell) <-> Node 4 (Real Daemon)**:
//!    - Real PTY `OSC 9;4` + `BEL` deduplication + hostile `OSC 777`/`OSC 9` untrusted text
//!      quarantine (zero untrusted terminal strings in `NotifyCore` alerts or UI).
//!    - Real daemon restart on the same socket advances `HostLifecycleCore` generation and
//!      restores live subscriptions cleanly while sibling hosts remain untouched.
//! 5. **Full 5-Node Closed Loop (Node 5 Agent CLI `retty hook` -> Node 4 Daemon ->
//!    Node 3 Shell -> Node 2 Core -> Node 1 UI + DeskDB + DaemonDB)** with sibling isolation.

use super::*;
use std::path::{Path, PathBuf};

fn strip_cfg_test_tail(source: &str) -> &str {
    // Strip trailing `#[cfg(test)]` module section so production code invariants are checked
    // without flagging unit tests inside the same file.
    for (idx, _) in source.match_indices("\n#[cfg(test)]") {
        let tail = &source[idx + 1..];
        if tail.starts_with("#[cfg(test)]\nmod tests")
            || tail.starts_with("#[cfg(test)]\r\nmod tests")
            || tail.starts_with("#[cfg(test)]\npub")
        {
            return &source[..idx];
        }
    }
    source
}

fn non_comment_code_lines(source: &str) -> Vec<(usize, &str)> {
    source
        .lines()
        .enumerate()
        .filter_map(|(i, line)| {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                None
            } else {
                Some((i + 1, line))
            }
        })
        .collect()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

#[test]
fn architecture_purity_single_writer_and_zero_vendor_guardrails() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));

    // 1. Node 2 (Desktop Core `src/core/`): strictly zero I/O, zero threads, zero wall clock.
    let mut core_files = Vec::new();
    collect_rs_files(&root.join("src/core"), &mut core_files);
    assert!(!core_files.is_empty(), "expected src/core/*.rs files");
    let core_forbidden = [
        "std::fs",
        "std::net",
        "std::process",
        "std::thread",
        "Instant::now",
        "SystemTime::now",
        "retty_daemon::Client",
    ];
    for file in &core_files {
        if file.file_name().and_then(|n| n.to_str()) == Some("contracts.rs") {
            continue;
        }
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            for forbidden in core_forbidden {
                assert!(
                    !line.contains(forbidden),
                    "Desktop Core purity violated in {}:{} (found `{forbidden}`): {}",
                    file.display(),
                    line_no,
                    line.trim()
                );
            }
        }
    }

    // 2. Node 1 (Rune UI `src/ui/`): never performs direct disk/network/daemon I/O or spawns threads.
    let mut ui_files = Vec::new();
    collect_rs_files(&root.join("src/ui"), &mut ui_files);
    assert!(!ui_files.is_empty(), "expected src/ui/*.rs files");
    let ui_forbidden = [
        "std::fs::write",
        "std::fs::remove_file",
        "std::fs::OpenOptions",
        "std::net::",
        "std::process::Command",
        "std::thread::spawn",
        "retty_daemon::Client",
    ];
    for file in &ui_files {
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            for forbidden in ui_forbidden {
                assert!(
                    !line.contains(forbidden),
                    "Rune UI purity violated in {}:{} (found `{forbidden}`): {}",
                    file.display(),
                    line_no,
                    line.trim()
                );
            }
        }
    }

    // 3. DeskDB single-writer check across production `src/`:
    //    only `src/storage.rs` opens/writes `config.json`/`state.json` directly,
    //    and only `src/scratchpad/archive.rs` writes inside `scratchpads/`.
    let mut src_files = Vec::new();
    collect_rs_files(&root.join("src"), &mut src_files);
    for file in &src_files {
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel.starts_with("src/tests/") || rel == "src/tests.rs" {
            continue;
        }
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            if (line.contains("\"config.json\"") || line.contains("\"state.json\""))
                && rel != "src/storage.rs"
            {
                panic!(
                    "DeskDB single-writer violated: `{rel}:{line_no}` touches config/state path outside src/storage.rs: {}",
                    line.trim()
                );
            }
            if line.contains("write_json(")
                && rel != "src/config.rs"
                && rel != "src/scratchpad/archive.rs"
                && !rel.starts_with("src/inbox/")
            {
                panic!(
                    "unexpected write_json caller `{rel}:{line_no}`: {}",
                    line.trim()
                );
            }
        }
    }

    // 4. Node 4 (Retty Daemon `daemon/src/`): zero vendor-specific subagent heuristics.
    let mut daemon_files = Vec::new();
    collect_rs_files(&root.join("daemon/src"), &mut daemon_files);
    assert!(!daemon_files.is_empty(), "expected daemon/src/*.rs files");
    let daemon_forbidden = [
        "ANTIGRAVITY_",
        "CLAUDE_CODE_",
        "CODEX_SUBAGENT",
        "SYSTEM_MESSAGE",
        "inspect_transcript_role",
        "transcript_role_from_hook",
        "is_subagent_transcript_step0",
    ];
    for file in &daemon_files {
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            for forbidden in daemon_forbidden {
                assert!(
                    !line.contains(forbidden),
                    "Daemon zero-vendor-hardcoding violated in {}:{} (found `{forbidden}`): {}",
                    file.display(),
                    line_no,
                    line.trim()
                );
            }
        }
    }
}

#[test]
fn core_shell_deskdb_single_writer_corrupt_archive_and_config_isolation() {
    // Part A: Corrupted `config.json` isolates to fallback workspace without clobbering disk bytes.
    let broken_dir = tempfile::tempdir().unwrap();
    let corrupt_config_bytes = b"{ this is intentionally malformed config json";
    let config_path = broken_dir.path().join("config.json");
    std::fs::write(&config_path, corrupt_config_bytes).unwrap();

    {
        let mut state = AppState::open(broken_dir.path().to_path_buf(), || Ok(None));
        assert!(
            state.notice.as_ref().is_some_and(|n| n.warning),
            "malformed config.json must surface a fallback warning notice"
        );
        // Mutating in-memory config and closing must NEVER overwrite the user's malformed file.
        state.config.notify_hud = !state.config.notify_hud;
        state.sync_notify_policy();
        let mut rt = runtime(state);
        rt.frame(0.0);
        rt.frame(0.2);
    }
    assert_eq!(
        std::fs::read(&config_path).unwrap(),
        corrupt_config_bytes,
        "corrupted config.json on DeskDB must remain byte-for-byte untouched"
    );

    // Part B: Anonymous `PadKey::Pty` never writes any archive file to `scratchpads/`.
    let clean_dir = tempfile::tempdir().unwrap();
    let mut cfg = local_config();
    cfg.persist_sessions = false;
    cfg.save(&clean_dir.path().join("config.json")).unwrap();
    {
        let mut state = AppState::open(clean_dir.path().to_path_buf(), || Ok(None));
        let t1 = state.focused_id().unwrap();
        state.scratchpad.pad_mut(t1).composer.edit =
            rune::TextEdit::new("ephemeral anonymous terminal draft");
        let mut rt = runtime(state);
        rt.frame(0.0);
        rt.frame(0.5);
    }
    let anon_dir = clean_dir.path().join("scratchpads");
    if anon_dir.exists() {
        let count = std::fs::read_dir(&anon_dir).unwrap().count();
        assert_eq!(count, 0, "anonymous PTY pad must never persist to DeskDB");
    }

    // Part C (Unix): Corrupted `scratchpads/<sha256>.json` loads as Blocked and preserves
    // disk bytes verbatim across edits/tab switches/shutdown while healthy sibling persists.
    #[cfg(unix)]
    {
        use crate::core::agent_pad::ConversationId;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("daemon.sock");
        let srv_sock = sock.clone();
        let server = std::thread::spawn(move || {
            let _ = retty_daemon::run_blocking(&srv_sock);
        });
        let mut cfg = local_config();
        cfg.persist_sessions = true;
        let local_host = cfg
            .machines
            .iter()
            .find(|m| m.is_local())
            .unwrap()
            .id
            .clone();
        cfg.save(&dir.path().join("config.json")).unwrap();

        let key_for = |agent_id: &str, thread: &str| {
            retty_daemon::AgentProfile {
                id: agent_id.into(),
                name: agent_id.into(),
                version: None,
                session_id: None,
                agent_session_id: Some(thread.into()),
                binding_id: None,
                hook_mode: "turn-end-hook".into(),
                prefs_mode: "hook-inject".into(),
                skill_path: None,
                hook_path: None,
                capabilities: vec![],
                checks: vec![],
                run_state: None,
                updated_at: 0,
            }
            .conversation_key()
            .unwrap()
        };
        let bad_conv = ConversationId::new(&local_host, key_for("demo", "corrupt-thread"));
        let good_conv = ConversationId::new(&local_host, key_for("demo", "healthy-thread"));
        let pad_dir = dir.path().join("scratchpads");
        std::fs::create_dir_all(&pad_dir).unwrap();
        let bad_path = pad_dir.join(bad_conv.archive_filename());
        let good_path = pad_dir.join(good_conv.archive_filename());
        let corrupt_pad_bytes = b"{\"key\":\"corrupt-unparseable";
        std::fs::write(&bad_path, corrupt_pad_bytes).unwrap();

        let connect_sock = sock.clone();
        let state = AppState::open(dir.path().to_path_buf(), || {
            for _ in 0..200 {
                if let Ok(link) = remote::DaemonLink::connect(connect_sock.clone()) {
                    return Ok(Some(link));
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err("daemon did not start".to_owned())
        });

        {
            let mut rt = runtime(state);
            rt.frame(0.0);
            let t_bad = rt.state.focused_id().unwrap();
            rt.update(|s, _| s.add_terminal());
            let t_good = rt.state.focused_id().unwrap();
            rt.frame(0.1);

            let mut client = retty_daemon::Client::connect(&sock).unwrap();
            let reg_bad = client
                .register_agent(retty_daemon::AgentProfile {
                    id: "demo".into(),
                    name: "Demo".into(),
                    version: None,
                    session_id: rt.state.session(t_bad).unwrap().daemon_id(),
                    agent_session_id: Some("corrupt-thread".into()),
                    binding_id: None,
                    hook_mode: "turn-end-hook".into(),
                    prefs_mode: "hook-inject".into(),
                    skill_path: None,
                    hook_path: None,
                    capabilities: vec!["conversation-binding".into()],
                    checks: vec![],
                    run_state: Some(retty_daemon::AgentRunState::Idle),
                    updated_at: 0,
                })
                .unwrap();
            let reg_good = client
                .register_agent(retty_daemon::AgentProfile {
                    id: "demo".into(),
                    name: "Demo".into(),
                    version: None,
                    session_id: rt.state.session(t_good).unwrap().daemon_id(),
                    agent_session_id: Some("healthy-thread".into()),
                    binding_id: None,
                    hook_mode: "turn-end-hook".into(),
                    prefs_mode: "hook-inject".into(),
                    skill_path: None,
                    hook_path: None,
                    capabilities: vec!["conversation-binding".into()],
                    checks: vec![],
                    run_state: Some(retty_daemon::AgentRunState::Idle),
                    updated_at: 0,
                })
                .unwrap();

            assert!(wait(&mut rt, |s| {
                s.registered_scope(t_bad)
                    .is_some_and(|sc| sc.conversation_key == reg_bad.conversation_key())
                    && s.registered_scope(t_good)
                        .is_some_and(|sc| sc.conversation_key == reg_good.conversation_key())
            }));
            rt.frame(0.2);
            assert!(
                rt.state.scratchpad.core.is_blocked(&bad_conv),
                "corrupt archive must mark bad_conv as ArchiveState::Blocked on LoadPad"
            );
            assert!(
                !rt.state.scratchpad.core.is_blocked(&good_conv),
                "healthy sibling conversation must NOT be blocked"
            );

            // Edit both composers and post a bound note to the healthy sibling.
            rt.state.scratchpad.pad_mut(t_bad).composer.edit =
                rune::TextEdit::new("must NOT overwrite corrupt archive");
            rt.state.scratchpad.core.mark_dirty(bad_conv.clone());
            rt.state.scratchpad.pad_mut(t_good).composer.edit =
                rune::TextEdit::new("healthy sibling draft");
            rt.state.scratchpad.core.mark_dirty(good_conv.clone());
            retty_daemon::Client::post_bound_note(
                &sock,
                "Healthy Reply".into(),
                reg_good.session_id,
                reg_good.binding_id,
                Some("check healthy".into()),
                "healthy body",
                &mut [],
            )
            .unwrap();
            assert!(wait(&mut rt, |s| {
                s.scratchpad
                    .notes
                    .iter()
                    .any(|n| n.title == "Healthy Reply")
            }));
            rt.frame(1.5);
            // Switch tabs and close cleanly to flush all pending writers.
            rt.state.activate_terminal(t_bad);
            rt.frame(0.5);
            rt.state.activate_terminal(t_good);
            rt.frame(0.5);
        }

        // Corrupt archive MUST remain byte-for-byte untouched on disk.
        assert_eq!(
            std::fs::read(&bad_path).unwrap(),
            corrupt_pad_bytes,
            "ArchiveState::Blocked must prevent overwriting corrupt scratchpad archive"
        );
        // Healthy sibling archive MUST be persisted cleanly.
        assert!(
            good_path.is_file(),
            "healthy sibling conversation archive must persist atomically"
        );
        let good_json = std::fs::read_to_string(&good_path).unwrap();
        assert!(good_json.contains("healthy sibling draft"));
        assert!(good_json.contains("healthy body"));

        if let Ok(mut c) = retty_daemon::Client::connect(&sock) {
            let _ = c.shutdown(true);
        }
        let _ = server.join();
    }
}

#[test]
fn ui_core_shell_notify_settings_focus_jump_and_sibling_alert_isolation() {
    use crate::core::notify::{AlertKind, NotifyEvent, SessionActivity, SessionSignalSnapshot};

    let mut cfg = local_config();
    let local_machine = cfg.machines[0].clone();
    let p1_id = cfg.pages[0].id.clone();
    let p2 = config::WorkPage::new("Second Page", &local_machine);
    let p2_id = p2.id.clone();
    cfg.pages.push(p2);

    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    let t1 = state.focused_id().unwrap();
    state.add_terminal();
    let t2 = state.focused_id().unwrap();
    state.select_page(&p2_id);
    state.add_terminal();
    let t3 = state.focused_id().unwrap();
    // Return focus to Page 1, Tab T2 (leaving T1 on P1 and T3 on P2 unfocused).
    state.select_page(&p1_id);
    state.activate_terminal(t2);

    let mut rt = runtime(state);
    rt.frame(0.0);
    rt.frame(0.2);
    assert_eq!(rt.state.active_page_id(), p1_id);
    assert_eq!(rt.state.focused_id(), Some(t2));

    // 1. Seed background Working -> Blocked on T1 (P1) and Working -> Error on T3 (P2).
    //    Notice: we do not call `rt.frame()` between synthetic observations and inspection
    //    because `poll_notifications` would observe the underlying shell sessions as `Idle`
    //    and auto-clear lingering Blocked/Error cards (which is itself tested below).
    let observe = |rt: &mut Runtime<AppState>,
                   sid: usize,
                   pid: &str,
                   title: &str,
                   agent: Option<&str>,
                   activity: SessionActivity,
                   bell_count: u64,
                   clock: f64| {
        let fx = rt.state.notify_core.step(
            NotifyEvent::SessionObserved(SessionSignalSnapshot {
                session_id: sid,
                page_id: pid.to_owned(),
                machine_name: "Local".into(),
                tab_title: title.into(),
                agent_name: agent.map(str::to_owned),
                activity,
                bell_count,
            }),
            clock,
        );
        rt.state.apply_notify_effects_for_test(fx);
    };

    observe(
        &mut rt,
        t1,
        &p1_id,
        "tab-1",
        Some("Agent One"),
        SessionActivity::Working,
        0,
        1.0,
    );
    observe(
        &mut rt,
        t3,
        &p2_id,
        "tab-3",
        Some("Agent Three"),
        SessionActivity::Working,
        0,
        1.0,
    );
    observe(
        &mut rt,
        t3,
        &p2_id,
        "tab-3",
        Some("Agent Three"),
        SessionActivity::Error,
        0,
        2.0,
    );
    observe(
        &mut rt,
        t1,
        &p1_id,
        "tab-1",
        Some("Agent One"),
        SessionActivity::Blocked,
        0,
        3.0,
    );

    let alerts = rt.state.notify_core.active_alerts().to_vec();
    assert_eq!(alerts.len(), 2, "expected alerts for both T1 and T3");
    assert!(
        alerts
            .iter()
            .any(|a| a.session_id == t1 && a.kind == AlertKind::Blocked)
    );
    assert!(
        alerts
            .iter()
            .any(|a| a.session_id == t3 && a.kind == AlertKind::Error)
    );
    // Sibling focused tab T2 has no alert and no spurious tab signal badge.
    assert!(!alerts.iter().any(|a| a.session_id == t2));
    assert!(rt.find(&format!("tab-signal-{t2}")).is_none());

    // 2. Clicking HUD card for T3 (`activate_notification`) executes FocusSession across pages,
    //    auto-dismisses ONLY T3's alert, and preserves T1's Blocked alert verbatim.
    let alert_t3 = alerts.iter().find(|a| a.session_id == t3).unwrap().id;
    let alert_t1 = alerts.iter().find(|a| a.session_id == t1).unwrap().id;
    rt.state.activate_notification(alert_t3);
    assert_eq!(
        rt.state.active_page_id(),
        p2_id,
        "HUD activation must switch to target page P2"
    );
    assert_eq!(
        rt.state.focused_id(),
        Some(t3),
        "HUD activation must focus exact target tab T3"
    );
    let remaining = rt.state.notify_core.active_alerts();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, alert_t1);
    assert_eq!(remaining[0].kind, AlertKind::Blocked);

    // 3. UI -> Config -> NotifyCore policy toggle: seed a Bell alert on unfocused T1 (which
    //    persists across Idle frames), then disable `setting-notify-hud` in Settings UI and
    //    verify active alerts immediately clear without stealing focus from T3.
    rt.frame(0.1);
    observe(
        &mut rt,
        t1,
        &p1_id,
        "tab-1",
        Some("Agent One"),
        SessionActivity::Idle,
        1,
        10.0,
    );
    assert_eq!(rt.state.notify_core.active_alerts().len(), 1);
    assert_eq!(
        rt.state.notify_core.active_alerts()[0].kind,
        AlertKind::Bell
    );

    rt.state.open_settings();
    rt.frame(0.1);
    press_button(&mut rt, "general-tab");
    rt.frame(0.1);
    rt.update(|_, tx| tx.scroll_into_view("setting-notify-hud"));
    rt.frame(0.2);
    assert!(rt.find("setting-notify-hud").is_some());
    assert!(rt.find("setting-notify-sound").is_some());
    press_button(&mut rt, "setting-notify-hud");
    rt.update(|_, tx| tx.scroll_into_view("setting-notify-sound"));
    rt.frame(0.2);
    press_button(&mut rt, "setting-notify-sound");
    rt.frame(0.1);
    assert!(rt.state.save_settings());
    rt.frame(0.1);
    assert!(!rt.state.config.notify_hud);
    assert!(!rt.state.config.notify_sound);
    assert!(
        rt.state.notify_core.active_alerts().is_empty(),
        "disabling notify_hud via Settings must immediately clear active alerts"
    );
    assert_eq!(rt.state.focused_id(), Some(t3));

    // Re-enable HUD, trigger a Done alert on T1, and verify `dismiss_notification` clears it
    // without stealing focus from T3.
    rt.state.open_settings();
    rt.frame(0.1);
    press_button(&mut rt, "general-tab");
    rt.frame(0.1);
    rt.update(|_, tx| tx.scroll_into_view("setting-notify-hud"));
    rt.frame(0.2);
    press_button(&mut rt, "setting-notify-hud");
    rt.frame(0.1);
    assert!(rt.state.save_settings());
    rt.frame(0.1);
    assert!(rt.state.config.notify_hud);

    observe(
        &mut rt,
        t1,
        &p1_id,
        "tab-1",
        Some("Agent One"),
        SessionActivity::Working,
        1,
        20.0,
    );
    observe(
        &mut rt,
        t1,
        &p1_id,
        "tab-1",
        Some("Agent One"),
        SessionActivity::Done,
        1,
        21.0,
    );
    assert_eq!(rt.state.notify_core.active_alerts().len(), 1);
    let done_id = rt.state.notify_core.active_alerts()[0].id;
    rt.state.dismiss_notification(done_id);
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert_eq!(
        rt.state.focused_id(),
        Some(t3),
        "dismissing a notification must never steal focus"
    );
}

#[cfg(unix)]
#[test]
fn shell_daemon_edge_osc_confluence_hostile_text_quarantine_and_upgrade_generation() {
    use crate::core::host_lifecycle::{HostEvent, HostIdentity};
    use crate::core::notify::{AlertKind, SessionActivity};

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let mut server = Some(std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    }));

    let mut cfg = local_config();
    cfg.persist_sessions = true;
    cfg.save(&dir.path().join("config.json")).unwrap();

    let connect_sock = sock.clone();
    let state = AppState::open(dir.path().to_path_buf(), || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(connect_sock.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err("daemon did not start".to_owned())
    });
    let mut rt = runtime(state);
    rt.frame(0.0);
    let t1 = rt.state.focused_id().unwrap();
    rt.update(|s, _| s.add_terminal());
    let t2 = rt.state.focused_id().unwrap();
    // Focus T1 so T2 runs in the background.
    rt.state.activate_terminal(t1);
    rt.frame(0.3);
    assert_eq!(rt.state.focused_id(), Some(t1));

    let t2_daemon_id = rt.state.session(t2).unwrap().daemon_id().unwrap();
    let mut client = retty_daemon::Client::connect(&sock).unwrap();

    // 1. Background PTY emits OSC 9;4 Working -> Shell & UI show Working badge, zero alert yet.
    client
        .input(t2_daemon_id, b"printf '\\033]9;4;1;45\\007'\r")
        .unwrap();
    assert!(
        wait(&mut rt, |s| s.session_activity(t2)
            == SessionActivity::Working),
        "real PTY OSC 9;4;1 must propagate Daemon -> Shell -> session_activity(Working)"
    );
    assert!(rt.find(&format!("tab-signal-{t2}")).is_some());
    assert!(rt.state.notify_core.active_alerts().is_empty());

    // 2. Background PTY emits OSC 9;4 Blocked + simultaneous BEL + hostile OSC 777 & OSC 9 text.
    //    Verify: exactly ONE Blocked alert fires (BEL deduplicated), and ZERO hostile text
    //    enters NotifyCore alerts or tab chrome.
    client
        .input(
            t2_daemon_id,
            b"printf '\\033]9;4;4;45\\007\\007\\033]777;notify;EVIL_TITLE_999;EVIL_BODY_DROP\\007\\033]9;EVIL_OSC9_TEXT\\007'\r",
        )
        .unwrap();
    assert!(
        wait(&mut rt, |s| {
            s.notify_core
                .active_alerts()
                .iter()
                .any(|a| a.session_id == t2 && a.kind == AlertKind::Blocked)
        }),
        "real PTY OSC 9;4;4 must raise a Blocked alert in NotifyCore"
    );
    // Let a few extra frames pass to confirm simultaneous BEL/OSC9 did not spawn duplicate cards.
    for _ in 0..5 {
        rt.frame(0.05);
    }
    let t2_alerts: Vec<_> = rt
        .state
        .notify_core
        .active_alerts()
        .iter()
        .filter(|a| a.session_id == t2)
        .collect();
    assert_eq!(
        t2_alerts.len(),
        1,
        "simultaneous OSC 9;4;4 + BEL/OSC9/777 must deduplicate into one alert: {t2_alerts:?}"
    );
    assert_eq!(t2_alerts[0].kind, AlertKind::Blocked);
    for alert in rt.state.notify_core.active_alerts() {
        let serialized = format!(
            "{} {} {:?}",
            alert.machine_name, alert.tab_title, alert.agent_name
        );
        for forbidden in ["EVIL_TITLE_999", "EVIL_BODY_DROP", "EVIL_OSC9_TEXT"] {
            assert!(
                !serialized.contains(forbidden),
                "untrusted terminal OSC text leaked into NotifyCore alert: {serialized}"
            );
        }
    }
    // Sibling focused T1 has zero alerts.
    assert!(
        !rt.state
            .notify_core
            .active_alerts()
            .iter()
            .any(|a| a.session_id == t1)
    );

    // 3. Real Daemon restart on the SAME socket path -> HostLifecycleCore generation edge.
    let info_v1 = client.hello().unwrap();
    let local_host = rt
        .state
        .config
        .machines
        .iter()
        .find(|m| m.is_local())
        .unwrap()
        .id
        .clone();
    // Register sibling host h_sib to verify horizontal isolation across daemon upgrades.
    let sib_id = HostIdentity {
        socket: dir.path().join("sibling.sock"),
        daemon_pid: Some(999_999),
        daemon_protocol: Some(retty_daemon::PROTOCOL_VERSION),
        daemon_build: Some("sibling".into()),
    };
    rt.state.apply_host_lifecycle(HostEvent::Connected {
        host: "h_sib".into(),
        machine_name: "Sibling".into(),
        identity: sib_id,
    });
    let sib_gen_before = rt.state.host_lifecycle.generation("h_sib").cloned();
    let local_gen_v1 = rt
        .state
        .host_lifecycle
        .generation(&local_host)
        .unwrap()
        .generation;

    // Shut down daemon #1 and start daemon #2 on the EXACT same socket path.
    client.shutdown(true).unwrap();
    let _ = server.take().unwrap().join();
    let srv_sock_2 = sock.clone();
    let server2 = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock_2);
    });
    let mut client2 = loop {
        if let Ok(c) = retty_daemon::Client::connect(&sock) {
            break c;
        }
        thread::sleep(Duration::from_millis(15));
    };
    let info_v2 = client2.hello().unwrap();
    rt.state.apply_host_lifecycle(HostEvent::DaemonUpgraded {
        host: local_host.clone(),
        machine_name: "Local".into(),
        identity: HostIdentity {
            socket: sock.clone(),
            daemon_pid: Some(info_v2.pid),
            daemon_protocol: Some(info_v2.protocol),
            daemon_build: Some(format!("{}+upgraded", info_v1.build)),
        },
    });
    let local_gen_v2 = rt
        .state
        .host_lifecycle
        .generation(&local_host)
        .unwrap()
        .generation;
    assert!(
        local_gen_v2 > local_gen_v1,
        "DaemonUpgraded on same socket must strictly advance generation"
    );
    assert_eq!(
        rt.state.host_lifecycle.generation("h_sib").cloned(),
        sib_gen_before,
        "local daemon upgrade must not touch sibling host generation"
    );

    // Verify re-subscribed Notes stream on daemon #2 delivers new notes right back to AppState.
    retty_daemon::Client::post_note(
        &sock,
        "Post-Upgrade Note".into(),
        None,
        "delivered after same-socket restart",
        &mut [],
    )
    .unwrap();
    assert!(
        wait(&mut rt, |s| {
            s.scratchpad
                .notes
                .iter()
                .any(|n| n.title == "Post-Upgrade Note")
        }),
        "forced Watch after DaemonUpgraded must restore Notes subscription on same socket"
    );

    let _ = client2.shutdown(true);
    let _ = server2.join();
}

#[cfg(unix)]
#[test]
fn five_node_closed_loop_agent_hook_daemon_shell_core_ui_and_sibling_isolation() {
    use crate::core::agent_pad::ConversationId;
    use crate::core::notify::AlertKind;
    use std::ffi::OsString;

    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let server = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    });

    let mut cfg = local_config();
    cfg.persist_sessions = true;
    let local_host = cfg
        .machines
        .iter()
        .find(|m| m.is_local())
        .unwrap()
        .id
        .clone();
    cfg.save(&dir.path().join("config.json")).unwrap();

    let connect_sock = sock.clone();
    let state = AppState::open(dir.path().to_path_buf(), || {
        for _ in 0..200 {
            if let Ok(link) = remote::DaemonLink::connect(connect_sock.clone()) {
                return Ok(Some(link));
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err("daemon did not start".to_owned())
    });

    let mut rt = runtime(state);
    rt.frame(0.0);
    let t1 = rt.state.focused_id().unwrap();
    rt.update(|s, _| s.add_terminal());
    let t2 = rt.state.focused_id().unwrap();
    rt.state.activate_terminal(t1);
    rt.frame(0.2);

    let s1 = rt.state.session(t1).unwrap().daemon_id().unwrap();
    let s2 = rt.state.session(t2).unwrap().daemon_id().unwrap();

    let run_hook = |args: &[&str], sid: retty_daemon::SessionId, payload: &str| -> String {
        retty_daemon::hook::execute_cli_args(
            args.iter().map(OsString::from),
            Some(&sock),
            Some(sid),
            Some(payload),
        )
        .unwrap()
    };

    // Seed live PREFS.md on DaemonDB (Node 4).
    let mut client = retty_daemon::Client::connect(&sock).unwrap();
    client
        .set_prefs("1. Conclusion first\n2. No fluff")
        .unwrap();

    // STEP 1 (Node 5 -> 4 -> 3 -> 2 -> 1): `retty hook start` binds T1 to `conv-alpha-1` (Idle).
    let out_start = run_hook(
        &[
            "start",
            "--id",
            "alpha",
            "--name",
            "Alpha Agent",
            "--capabilities",
            "hook,capture,prefs,conversation-binding,notify-hook",
        ],
        s1,
        r#"{"conversation_id":"conv-alpha-1"}"#,
    );
    assert_eq!(out_start, "{}");
    let registered_alpha = client
        .agents()
        .unwrap()
        .into_iter()
        .find(|a| a.session_id == Some(s1))
        .expect("hook start must register Alpha Agent on Daemon");
    let expected_conv_key = registered_alpha
        .conversation_key()
        .expect("named conversation must have canonical conversation_key");
    let initial_binding_id = registered_alpha
        .binding_id
        .expect("daemon must mint authoritative binding_id");
    assert!(wait(&mut rt, |s| {
        s.registered_scope(t1)
            .is_some_and(|sc| sc.conversation_key.as_deref() == Some(expected_conv_key.as_str()))
    }));
    rt.frame(0.2);
    assert!(
        rt.find("tab-view-scratchpad").is_some(),
        "Node 1 UI must expose Scratchpad switch once Node 5->4->3->2 binds T1"
    );
    assert!(
        rt.state.registered_scope(t2).is_none(),
        "sibling T2 must stay Unbound"
    );

    // STEP 2 (Subagent Siege): all 4 phases with canonical subagent markers + unverified empty
    // start MUST have ZERO effect on T1's binding, run_state, notes, alerts, or sibling T2.
    assert_eq!(
        run_hook(
            &["start", "--id", "alpha", "--name", "Alpha Agent"],
            s1,
            r#"{"conversation_id":"conv-sub-unverified"}"#,
        ),
        "{}"
    );
    for phase in ["start", "turn", "stop", "end"] {
        assert_eq!(
            run_hook(
                &[
                    phase,
                    "--id",
                    "alpha",
                    "--name",
                    "Alpha Agent",
                    "--prefs-format",
                    "additional-context",
                ],
                s1,
                r#"{"conversation_id":"conv-sub-1","parent_conversation_id":"conv-alpha-1","is_subagent":true,"last_assistant_message":"SUBAGENT LEAK"}"#,
            ),
            "{}"
        );
    }
    rt.frame(0.2);
    let agents_after_siege = client.agents().unwrap();
    assert_eq!(agents_after_siege.len(), 1);
    assert_eq!(agents_after_siege[0].binding_id, Some(initial_binding_id));
    assert_eq!(
        agents_after_siege[0].run_state,
        Some(retty_daemon::AgentRunState::Idle)
    );
    assert!(client.notes().unwrap().is_empty());
    assert!(rt.state.notify_core.active_alerts().is_empty());
    assert!(rt.state.registered_scope(t2).is_none());

    // STEP 3 (`hook turn`): transitions Idle -> Working, preserves exact binding_id, and injects live PREFS.
    let out_turn = run_hook(
        &[
            "turn",
            "--id",
            "alpha",
            "--name",
            "Alpha Agent",
            "--prefs-format",
            "additional-context",
        ],
        s1,
        r#"{"conversation_id":"conv-alpha-1","last_user_input":"Audit all 5 nodes"}"#,
    );
    let turn_json: serde_json::Value = serde_json::from_str(&out_turn).unwrap();
    assert!(
        turn_json["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("Conclusion first")
    );
    assert!(wait(&mut rt, |s| {
        s.agent_run_state(t1) == Some(crate::scratchpad::AgentRunState::Working)
    }));

    // STEP 4 (User focuses T2; T1 signals Blocked via `hook turn --state blocked`):
    //    Node 5 -> Node 4 -> Node 3 -> Node 2 (`NotifyCore`) -> Node 1 UI tab badge!
    rt.state.activate_terminal(t2);
    rt.frame(0.2);
    assert_eq!(rt.state.focused_id(), Some(t2));
    assert_eq!(
        run_hook(
            &[
                "turn",
                "--id",
                "alpha",
                "--name",
                "Alpha Agent",
                "--prefs-format",
                "none",
                "--state",
                "blocked",
            ],
            s1,
            r#"{"conversation_id":"conv-alpha-1"}"#,
        ),
        "{}"
    );
    assert!(wait(&mut rt, |s| {
        s.notify_core.active_alerts().iter().any(|a| {
            a.session_id == t1
                && a.kind == AlertKind::Blocked
                && a.agent_name.as_deref() == Some("Alpha Agent")
        })
    }));
    rt.frame(0.1);
    assert!(rt.find(&format!("tab-signal-{t1}")).is_some());
    assert!(rt.find(&format!("tab-signal-{t2}")).is_none());

    // STEP 5 (`hook stop` multi-segment capture + local PNG bundling + Done -> HUD Focus Jump -> UI render):
    let work_dir = dir.path().join("workspace");
    std::fs::create_dir_all(&work_dir).unwrap();
    let plot_path = work_dir.join("plot.png");
    std::fs::write(&plot_path, include_bytes!("../../assets/tray-18.png")).unwrap();

    let stop_payload_1 = serde_json::json!({
        "conversation_id": "conv-alpha-1",
        "cwd": work_dir.display().to_string(),
        "last_user_input": "Audit all 5 nodes",
        "last_assistant_message": "## Part 1\n\nChecking chart ![plot](./plot.png)",
    })
    .to_string();
    assert_eq!(
        run_hook(
            &["stop", "--id", "alpha", "--name", "Alpha Agent"],
            s1,
            &stop_payload_1,
        ),
        "{}"
    );
    let stop_payload_2 = serde_json::json!({
        "conversation_id": "conv-alpha-1",
        "cwd": work_dir.display().to_string(),
        "last_user_input": "Audit all 5 nodes",
        "last_assistant_message": "## Part 2\n\nAll 5 nodes verified.",
    })
    .to_string();
    assert_eq!(
        run_hook(
            &["stop", "--id", "alpha", "--name", "Alpha Agent"],
            s1,
            &stop_payload_2,
        ),
        "{}"
    );
    assert!(wait(&mut rt, |s| {
        s.agent_run_state(t1) == Some(crate::scratchpad::AgentRunState::Done)
            && s.scratchpad.notes.iter().any(|n| n.body.contains("Part 2"))
    }));

    // Verify bundled image crossed Node 5 -> Node 4 intact.
    let part1_note = client
        .notes()
        .unwrap()
        .into_iter()
        .find(|n| n.body.contains("Part 1"))
        .expect("Part 1 note must be stored on DaemonDB");
    assert_eq!(part1_note.images.len(), 1);
    assert_eq!(
        part1_note.conversation_key.as_deref(),
        Some(expected_conv_key.as_str())
    );

    // Click HUD alert -> jumps back from T2 to T1, clears T1 alert, renders merged timeline in UI!
    let alert_id = rt.state.notify_core.active_alerts()[0].id;
    rt.state.activate_notification(alert_id);
    rt.frame(0.2);
    assert_eq!(rt.state.focused_id(), Some(t1));
    assert!(rt.state.notify_core.active_alerts().is_empty());

    press_button(&mut rt, "tab-view-scratchpad");
    rt.frame(0.2);
    assert!(rt.state.scratchpad.is_open(t1));
    let scope1 = rt.state.registered_scope(t1).unwrap();
    let timeline = rt.state.scratchpad.timeline_for(&scope1);
    assert_eq!(
        timeline.len(),
        1,
        "two consecutive AI segments in the same turn must merge into one TimelineStep"
    );
    assert_eq!(timeline[0].notes.len(), 2);

    // STEP 6 (`retty verify` probe immunity while live conversation is active):
    let probe_out = run_hook(
        &[
            "turn",
            "--id",
            "alpha",
            "--name",
            "Alpha Agent",
            "--prefs-format",
            "additional-context",
        ],
        s1,
        r#"{"hookEventName":"SessionStart","conversationId":"retty-verify"}"#,
    );
    assert!(probe_out.contains("Conclusion first"));
    let live_agent = client
        .agents()
        .unwrap()
        .into_iter()
        .find(|a| a.session_id == Some(s1))
        .unwrap();
    assert_eq!(live_agent.binding_id, Some(initial_binding_id));
    assert_eq!(
        live_agent.run_state,
        Some(retty_daemon::AgentRunState::Done)
    );

    // STEP 7 (`hook end` -> Binding released, DeskDB archive persisted, sibling T2 untouched):
    assert_eq!(
        run_hook(
            &["end", "--id", "alpha", "--name", "Alpha Agent"],
            s1,
            r#"{"conversation_id":"conv-alpha-1"}"#,
        ),
        "{}"
    );
    assert!(wait(&mut rt, |s| s.registered_scope(t1).is_none()));
    assert!(rt.state.registered_scope(t2).is_none());
    assert!(
        rt.state.session(t2).unwrap().daemon_id() == Some(s2)
            && rt.state.session(t2).unwrap().alive(),
        "sibling T2 must stay alive and completely untouched across the entire 5-node lifecycle"
    );
    drop(rt);

    // Verify DeskDB archive persisted cleanly for `alpha` / `conv-alpha-1`.
    let conv_id = ConversationId::new(&local_host, &expected_conv_key);
    let archive_path = dir
        .path()
        .join("scratchpads")
        .join(conv_id.archive_filename());
    assert!(
        archive_path.is_file(),
        "DeskDB archive must persist on hook end"
    );
    let saved = std::fs::read_to_string(&archive_path).unwrap();
    assert!(saved.contains("All 5 nodes verified."));

    let _ = client.shutdown(true);
    let _ = server.join();
}
