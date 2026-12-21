//! Native Windows ConPTY + Rune headless integration tests.
//!
//! Runs natively on `windows-latest` / `windows-2025` CI runners to exercise
//! real Win32 ConPTY sessions (`cmd.exe` and PowerShell), UTF-8/CJK round-trips,
//! viewport resize, burst scrollback, Ctrl+C signaling, and exit handling.

use super::*;

fn send_line(rt: &mut Runtime<AppState>, line: &str) {
    type_text(rt, line);
    rt.key(KeyEvent::from(Key::Enter));
}

fn wait_secs(
    runtime: &mut Runtime<AppState>,
    seconds: u64,
    mut done: impl FnMut(&AppState) -> bool,
) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
    while std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
        runtime.frame(1.0 / 60.0);
        if done(&runtime.state) {
            return true;
        }
    }
    false
}

fn is_ps_prompt(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("PS ") && trimmed.ends_with('>')
}

#[test]
fn windows_conpty_cmd_runs_commands_resizes_and_exits_cleanly() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);

    // Execute computed arithmetic through cmd.exe so echoed input cannot match.
    // Redirect `set /a` stdout to `nul` because cmd.exe prints the numeric result without a newline.
    send_line(&mut rt, "set /a R=19+23 >nul && call echo WIN_SUM_%R%");
    assert!(
        wait_secs(&mut rt, 10, |s| has_result_line(&screen(s), "WIN_SUM_42")),
        "cmd.exe ConPTY output missing:\n{}",
        screen(&rt.state)
    );

    // Resize repeatedly across narrow and wide viewports while keeping ConPTY responsive.
    for (w, h) in [(540.0, 380.0), (960.0, 620.0), (1280.0, 800.0)] {
        rt.set_viewport((w, h), 1.0);
        rt.frame(0.05);
    }
    send_line(&mut rt, "echo WIN_AFTER_RESIZE");
    assert!(
        wait_secs(&mut rt, 10, |s| {
            has_result_line(&screen(s), "WIN_AFTER_RESIZE")
        }),
        "ConPTY stopped responding after resize:\n{}",
        screen(&rt.state)
    );

    // Clean shell exit must transition session alive state to false.
    send_line(&mut rt, "exit 0");
    assert!(
        wait_secs(&mut rt, 10, |s| {
            s.focused_session().is_some_and(|t| !t.alive())
        }),
        "ConPTY shell exit was not detected:\n{}",
        screen(&rt.state)
    );
}

#[test]
fn windows_conpty_utf8_cjk_and_scrollback_burst_work() {
    let mut rt = runtime(state_with_terminal());
    rt.frame(0.0);

    // Switch cmd.exe codepage to UTF-8 (65001) and verify CJK + burst lines in ConPTY.
    send_line(&mut rt, "chcp 65001 >nul && echo 中文测试_OK");
    assert!(
        wait_secs(&mut rt, 10, |s| {
            has_result_line(&screen(s), "中文测试_OK")
        }),
        "UTF-8 CJK output did not round-trip through ConPTY:\n{}",
        screen(&rt.state)
    );

    send_line(&mut rt, "for /L %i in (1,1,90) do @echo WIN_LINE_%i");
    assert!(
        wait_secs(&mut rt, 10, |s| {
            has_result_line(&screen(s), "WIN_LINE_90")
        }),
        "ConPTY burst output did not finish:\n{}",
        screen(&rt.state)
    );
    let history = rt.state.focused_session().unwrap().history_len();
    assert!(history > 20, "expected scrollback history, got {history}");
}

#[test]
fn windows_conpty_powershell_utf8_and_ctrl_c_work() {
    let mut cfg = local_config();
    cfg.machines[0].shell = Some("powershell.exe".into());
    let mut state = AppState::with_config(cfg);
    state.add_terminal();
    assert!(state.notice.is_none(), "{:?}", state.notice);
    let mut rt = runtime(state);
    rt.frame(0.0);

    // Windows PowerShell 5.1 (.NET CLR) startup can exceed 5s on cold CI runners;
    // wait for the initial prompt so PSReadLine is ready before sending input.
    assert!(
        wait_secs(&mut rt, 25, |s| screen(s).lines().any(is_ps_prompt)),
        "PowerShell prompt never appeared:\n{}",
        screen(&rt.state)
    );

    send_line(
        &mut rt,
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; 'PS_' + (6*7)",
    );
    assert!(
        wait_secs(&mut rt, 10, |s| has_result_line(&screen(s), "PS_42")),
        "PowerShell ConPTY output missing:\n{}",
        screen(&rt.state)
    );

    // Verify Ctrl+C interrupts a long sleep and returns control to PowerShell.
    send_line(&mut rt, "Start-Sleep -Seconds 30");
    assert!(
        wait_secs(&mut rt, 10, |s| screen(s)
            .contains("Start-Sleep -Seconds 30")),
        "Start-Sleep command was not echoed:\n{}",
        screen(&rt.state)
    );
    // Allow PowerShell to finish parsing and enter Start-Sleep before sending Ctrl+C;
    // on slow CI runners an early Ctrl+C can race with PSReadLine command dispatch, so
    // retry Ctrl+C if the prompt has not yet returned.
    let mut interrupted = false;
    for attempt in 0..3 {
        std::thread::sleep(Duration::from_millis(if attempt == 0 { 500 } else { 200 }));
        rt.frame(0.1);
        rt.key(KeyEvent {
            key: Key::Text("c".into()),
            mods: rune::Mods::CTRL,
        });
        rt.frame(0.1);
        if wait_secs(&mut rt, 5, |s| {
            screen(s)
                .lines()
                .skip_while(|line| !line.contains("Start-Sleep"))
                .skip(1)
                .any(is_ps_prompt)
        }) {
            interrupted = true;
            break;
        }
    }
    assert!(
        interrupted,
        "PowerShell prompt did not return after Ctrl+C:\n{}",
        screen(&rt.state)
    );
    send_line(&mut rt, "'PS_RECOVERED_' + (1+1)");
    assert!(
        wait_secs(&mut rt, 10, |s| {
            has_result_line(&screen(s), "PS_RECOVERED_2")
        }),
        "PowerShell did not recover after Ctrl+C:\n{}",
        screen(&rt.state)
    );
}
