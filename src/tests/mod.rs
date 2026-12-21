//! Window integration tests and their shared headless Rune harness.

mod appearance;
mod chrome;
mod contracts;
#[cfg(unix)]
mod drop;
#[cfg(unix)]
mod files;
mod groups;
mod input;
mod layout_audit;
mod monkey;
mod network_ui;
mod scratchpad;
mod sessions;
#[cfg(unix)]
mod ssh;
#[cfg(unix)]
mod tabs;
mod topology_contracts;
#[cfg(windows)]
mod windows;
mod workspace;

use super::*;
use std::thread;
use std::time::Duration;

use rune::{Env, Key, KeyEvent, Runtime};

use crate::config::AppConfig;

fn env() -> Env {
    Env {
        system_dark: true,
        scale: 1.0,
    }
}

fn runtime(state: AppState) -> Runtime<AppState> {
    app(AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::without_init("Retty", (1280.0, 800.0), ui::view)
    })
    .with_state(state)
    .headless_runtime((1280.0, 800.0), env())
}

fn local_config() -> AppConfig {
    let mut config = AppConfig {
        persist_sessions: false,
        ..AppConfig::default()
    };
    #[cfg(unix)]
    {
        config.machines[0].shell = Some("/bin/sh".into());
    }
    #[cfg(windows)]
    {
        config.machines[0].shell =
            Some(std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into()));
    }
    config.pages[0].cwd = std::env::temp_dir();
    config
}

fn state_with_terminal() -> AppState {
    let mut state = AppState::with_config(local_config());
    state.add_terminal();
    assert!(state.notice.is_none(), "{:?}", state.notice);
    state
}

/// Runs frames until `done` holds or ~5 s pass.
fn wait(runtime: &mut Runtime<AppState>, mut done: impl FnMut(&AppState) -> bool) -> bool {
    for _ in 1..=500 {
        thread::sleep(Duration::from_millis(10));
        // Rune expects elapsed seconds since the previous frame.
        runtime.frame(1.0 / 60.0);
        if done(&runtime.state) {
            return true;
        }
    }
    false
}

fn type_text(runtime: &mut Runtime<AppState>, text: &str) {
    for ch in text.chars() {
        runtime.key(KeyEvent::from(Key::Text(ch.to_string())));
    }
}

fn screen(state: &AppState) -> String {
    state
        .focused_session()
        .map(|session| session.contents())
        .unwrap_or_default()
}

/// The output line is computed by the shell, so the echoed command can't satisfy it.
fn has_result_line(screen: &str, expected: &str) -> bool {
    screen.lines().any(|line| line.trim() == expected)
}

/// Window point at the centre of a cell of the primary pane.
#[cfg(unix)]
fn cell_point(runtime: &Runtime<AppState>, row: u16, col: u16) -> (f32, f32) {
    let (rect, _) = runtime.presented(app::PRIMARY_PANE).expect("pane is drawn");
    let state = &runtime.state;
    (
        rect[0] + (f32::from(col) + 0.5) * state.cell_width,
        rect[1] + (f32::from(row) + 0.5) * state.line_height(),
    )
}

#[cfg(unix)]
fn row_of(state: &AppState, needle: &str) -> Option<u16> {
    let session = state.focused_session()?;
    let rows = session.size().0;
    (0..rows).find(|row| {
        terminal::row_cells(session.screen(), *row)
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<String>()
            .trim()
            == needle
    })
}

#[cfg(unix)]
fn print_lines(runtime: &mut Runtime<AppState>, count: u32) {
    type_text(
        runtime,
        &format!("i=0; while [ $i -lt {count} ]; do echo L$i; i=$((i+1)); done"),
    );
    runtime.key(KeyEvent::from(Key::Enter));
    let last = format!("L{}", count - 1);
    assert!(
        wait(runtime, |state| has_result_line(&screen(state), &last)),
        "output did not arrive:\n{}",
        screen(&runtime.state)
    );
}

fn focused_key(runtime: &Runtime<AppState>) -> Option<String> {
    runtime
        .elements()
        .into_iter()
        .find(|element| element.focused)
        .and_then(|element| element.key)
}

fn press_button(rt: &mut Runtime<AppState>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("missing button {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
}

fn drag_divider(rt: &mut Runtime<AppState>, dx: f32) {
    let (x, y) = rt.find("divider").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x + dx, y);
    rt.pointer_up(x + dx, y);
    rt.frame(1.0 / 60.0);
}
