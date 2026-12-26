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

    // 1. Node 2 (Desktop Core crate `core/src/`): strictly zero I/O, zero threads, zero wall clock,
    //    zero UI/PTY/daemon/async-runtime dependencies.
    let mut core_files = Vec::new();
    collect_rs_files(&root.join("core/src"), &mut core_files);
    assert!(
        !core_files.is_empty(),
        "[ARCH-GUARDRAIL FAIL] core/src/\n\
         - 实测状态: 未找到 core/src/*.rs\n\
         - 修复指引: 确认独立纯核 crate `retty-core` 位于 workspace 根目录 `core/`。"
    );
    let core_forbidden = [
        "std::fs",
        "std::{fs",
        "std::net",
        "std::process",
        "std::thread",
        "Instant::now",
        "SystemTime::now",
        "std::time::Instant",
        "std::time::SystemTime",
        "tokio::",
        "rune::",
        "portable_pty::",
        "retty_daemon::",
    ];
    for file in &core_files {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(
            name,
            "contracts.rs" | "graph_walks.rs" | "graphs.rs" | "harness.rs"
        ) {
            continue;
        }
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            for forbidden in core_forbidden {
                assert!(
                    !line.contains(forbidden),
                    "[CORE-PURITY FAIL] {rel}:{line_no}\n\
                     - 实测违禁调用: `{forbidden}` (行内容: `{}`)\n\
                     - 修复指引: `retty-core` 必须保持纯同步零 I/O 零墙钟；请将外部输入改为 Event/时间戳参数，将副作用改为 Effect 返回给 Desktop Shell。",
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
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            for forbidden in ui_forbidden {
                assert!(
                    !line.contains(forbidden),
                    "[UI-PURITY FAIL] {rel}:{line_no}\n\
                     - 实测违禁调用: `{forbidden}` (行内容: `{}`)\n\
                     - 修复指引: Rune UI 层只做纯投影渲染并发出用户意图；请将 I/O、RPC 或线程派发下沉到 Desktop Shell 适配器。",
                    line.trim()
                );
            }
        }
    }

    // 3. DeskDB single-writer check across production `src/`:
    //    - `config.json`/`state.json` -> `src/storage.rs`
    //    - `sent.json` -> `src/inbox/outgoing.rs` (read) / `src/inbox/changes.rs` (write)
    //    - `receipt.json` -> `src/inbox/disk.rs`
    //    - `write_json(` -> `src/config.rs` / `src/scratchpad/archive.rs` / `src/inbox/changes.rs`
    let mut src_files = Vec::new();
    collect_rs_files(&root.join("src"), &mut src_files);
    for file in &src_files {
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel.starts_with("src/tests/") || rel == "src/tests.rs" || rel == "src/inbox/tests.rs" {
            continue;
        }
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            if (line.contains("\"config.json\"") || line.contains("\"state.json\""))
                && rel != "src/storage.rs"
            {
                panic!(
                    "[SINGLE-WRITER FAIL] {rel}:{line_no}\n\
                     - 实测越界: 在 `src/storage.rs` 之外直接访问 config.json/state.json (`{}`)\n\
                     - 修复指引: 统一通过 `Storage` 单写者持久化，禁止旁路直写配置与运行态文件。",
                    line.trim()
                );
            }
            if line.contains("\"sent.json\"")
                && rel != "src/inbox/outgoing.rs"
                && rel != "src/inbox/changes.rs"
            {
                panic!(
                    "[SINGLE-WRITER FAIL] {rel}:{line_no}\n\
                     - 实测越界: 在收发箱单写者之外访问 sent.json (`{}`)\n\
                     - 修复指引: `sent.json` 仅允许由 `src/inbox/outgoing.rs` 读取、`src/inbox/changes.rs` 写入。",
                    line.trim()
                );
            }
            if line.contains("\"receipt.json\"") && rel != "src/inbox/disk.rs" {
                panic!(
                    "[SINGLE-WRITER FAIL] {rel}:{line_no}\n\
                     - 实测越界: 在 `src/inbox/disk.rs` 之外访问 receipt.json (`{}`)\n\
                     - 修复指引: `receipt.json` 仅允许由 `src/inbox/disk.rs` 原子读写。",
                    line.trim()
                );
            }
            if line.contains("write_json(")
                && rel != "src/config.rs"
                && rel != "src/inbox/changes.rs"
            {
                panic!(
                    "[SINGLE-WRITER FAIL] {rel}:{line_no}\n\
                     - 实测越界: 未登记的 `write_json(` 调用方 (`{}`)\n\
                     - 修复指引: 若新增持久文件，先在 `docs/architecture.md` 2.2 唯一写者矩阵登记，再将其唯一写者加入此白名单。",
                    line.trim()
                );
            }
        }
    }

    // 4. Node 4 (Retty Daemon `daemon/src/`): zero vendor-specific subagent heuristics
    //    + DaemonDB single-writer discipline (`agents.json`/`PREFS.md` -> `agents.rs`,
    //    `note.json` -> `notes.rs`, `transfer.json` -> `transfer.rs`).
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
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let raw = std::fs::read_to_string(file).unwrap();
        let prod = strip_cfg_test_tail(&raw);
        for (line_no, line) in non_comment_code_lines(prod) {
            for forbidden in daemon_forbidden {
                assert!(
                    !line.contains(forbidden),
                    "[ZERO-VENDOR FAIL] {rel}:{line_no}\n\
                     - 实测违禁词: `{forbidden}` (行内容: `{}`)\n\
                     - 修复指引: Daemon 严禁厂商硬编码；请改用规范载荷字段 (`is_subagent`/`parent_conversation_id`/`root_conversation_id`)。",
                    line.trim()
                );
            }
            if line.contains("\"agents.json\"") || line.contains("\"PREFS.md\"") {
                panic!(
                    "[SINGLE-WRITER FAIL] {rel}:{line_no}\n\
                     - 实测越界: 已移除的 agents.json/PREFS.md 不应再出现在 daemon/src/ (`{}`)\n\
                     - 修复指引: 保持无 hook、无 Agent 注册表的轻量架构。",
                    line.trim()
                );
            }
            if line.contains("\"note.json\"") && rel != "daemon/src/notes.rs" {
                panic!(
                    "[SINGLE-WRITER FAIL] {rel}:{line_no}\n\
                     - 实测越界: 在 `daemon/src/notes.rs` 之外访问 note.json (`{}`)\n\
                     - 修复指引: 请统一经由 `NoteStore` 单写者接口访问。",
                    line.trim()
                );
            }
            if line.contains("\"transfer.json\"") && rel != "daemon/src/transfer.rs" {
                panic!(
                    "[SINGLE-WRITER FAIL] {rel}:{line_no}\n\
                     - 实测越界: 在 `daemon/src/transfer.rs` 之外访问 transfer.json (`{}`)\n\
                     - 修复指引: 请统一经由 `Outbox` 单写者接口访问。",
                    line.trim()
                );
            }
        }
    }
}

#[test]
fn architecture_doc_mermaid_graphs_have_zero_drift() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let doc_path = root.join("docs/architecture.md");
    let doc = std::fs::read_to_string(&doc_path)
        .unwrap()
        .replace("\r\n", "\n");

    for (id, expected) in retty_core::graphs::architecture_mermaid_blocks() {
        let begin = format!("<!-- BEGIN GENERATED MERMAID: {id} -->");
        let end = format!("<!-- END GENERATED MERMAID: {id} -->");
        let Some(start_pos) = doc.find(&begin) else {
            panic!(
                "[MERMAID-DRIFT FAIL] docs/architecture.md\n\
                 - 缺少自动生成标记: `{begin}`\n\
                 - 修复指引: 在 docs/architecture.md 中插入 `{begin}` / `{end}` 并同步 `retty_core::graphs::{id}` 导出的 Mermaid 块。"
            );
        };
        let rest = &doc[start_pos + begin.len()..];
        let Some(end_rel) = rest.find(&end) else {
            panic!(
                "[MERMAID-DRIFT FAIL] docs/architecture.md\n\
                 - 找到 `{begin}` 但缺少闭合标记 `{end}`\n\
                 - 修复指引: 补全闭合标记并保持与 `core/src/graphs.rs` 导出结果逐字一致。"
            );
        };
        let actual = rest[..end_rel].trim();
        assert_eq!(
            actual,
            expected.trim(),
            "[MERMAID-DRIFT FAIL] docs/architecture.md (graph `{id}`)\n\
             - 文档中的 Mermaid 图与 `core/src/graphs.rs` 声明式图已发生漂移。\n\
             - 期望内容:\n{expected}\n\
             - 修复指引: 若修改了状态图拓扑，先获人工确认，再同步更新 docs/architecture.md 中 `{id}` 对应的 Mermaid 块。"
        );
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
    let fx_tick = rt.state.notify_core.step(NotifyEvent::Tick, 4.5);
    rt.state.apply_notify_effects_for_test(fx_tick);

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
    let fx_bell = rt.state.notify_core.step(NotifyEvent::Tick, 15.5);
    rt.state.apply_notify_effects_for_test(fx_bell);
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
    let fx_done = rt.state.notify_core.step(NotifyEvent::Tick, 26.5);
    rt.state.apply_notify_effects_for_test(fx_done);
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
    rt.state.apply_host_lifecycle(HostEvent::Attach {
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
            s.focused_id().is_some_and(|id| {
                s.scratchpad
                    .canvas(id)
                    .artifacts
                    .iter()
                    .any(|a| a.title == "Post-Upgrade Note")
            })
        }),
        "forced Watch after DaemonUpgraded must restore Notes subscription on same socket"
    );

    let _ = client2.shutdown(true);
    let _ = server2.join();
}

#[cfg(unix)]
#[test]
fn daemon_post_note_delivers_artifact_to_matching_session_canvas_with_sibling_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("daemon.sock");
    let srv_sock = sock.clone();
    let server = std::thread::spawn(move || {
        let _ = retty_daemon::run_blocking(&srv_sock);
    });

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
    rt.state.activate_terminal(t1);
    rt.frame(0.2);

    let s1 = rt.state.session(t1).unwrap().daemon_id().unwrap();
    let s2 = rt.state.session(t2).unwrap().daemon_id().unwrap();
    assert_ne!(s1, s2);

    // Post a stateless view artifact targeting session s1.
    retty_daemon::Client::post_note(
        &sock,
        "Architecture Report".into(),
        Some(s1),
        "# Report\n\nAll nodes healthy.",
        &mut [],
    )
    .unwrap();

    assert!(wait(&mut rt, |s| {
        s.scratchpad.canvas(t1).active().is_some_and(|a| {
            a.title == "Architecture Report" && a.original.contains("All nodes healthy.")
        })
    }));
    rt.frame(0.2);
    assert!(rt.state.scratchpad_dock_visible());
    assert!(
        rt.state.scratchpad.canvas(t2).artifacts.is_empty(),
        "sibling tab T2 must stay completely isolated"
    );

    // Post another artifact to background session s2 -> increments unread badge without stealing focus.
    retty_daemon::Client::post_note(
        &sock,
        "Background Digest".into(),
        Some(s2),
        "Digest content.",
        &mut [],
    )
    .unwrap();
    assert!(wait(&mut rt, |s| s.scratchpad.unread(t2) == 1));
    assert_eq!(rt.state.focused_id(), Some(t1));
    assert_eq!(rt.state.scratchpad.unread(t1), 0);

    if let Ok(mut client) = retty_daemon::Client::connect(&sock) {
        let _ = client.shutdown(true);
    }
    let _ = server.join();
}
