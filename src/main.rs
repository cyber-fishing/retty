mod app;
mod config;
mod interact;
mod manage;
#[cfg(unix)]
mod remote;
mod render;
mod terminal;
mod ui;

use rune::{App, AppSpec, KeyEvent, Tx};

use app::AppState;

fn setup(state: &mut AppState, wake: rune::Waker) {
    if let Ok(mut slot) = state.wake.lock() {
        *slot = Some(wake);
    }
}

fn poll(state: &mut AppState, clock: f64, tx: &mut Tx) -> bool {
    state.poll(clock, tx)
}

fn on_key(state: &mut AppState, event: &KeyEvent, tx: &mut Tx) -> bool {
    state.shortcut(event, tx)
}

fn on_ime(state: &mut AppState, event: &rune::Ime, _: &mut Tx) -> bool {
    state.ime(event)
}

fn app(spec: AppSpec<AppState>) -> App<AppState> {
    App::new(spec).on_ime(on_ime)
}

fn spec() -> AppSpec<AppState> {
    AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        min_size: Some((520.0, 360.0)),
        scenes: SCENES,
        ..AppSpec::new("Retty", (1280.0, 800.0), AppState::init, ui::view)
    }
}

/// Named starting states for `retty --snap out.png --scene NAME` previews.
type Scene = (&'static str, fn(&mut AppState));

const SCENES: &[Scene] = &[
    ("split", |state| state.open_right()),
    ("pages", |state| {
        let machine = state.config.active_page().machine_id.clone();
        state.new_page(&machine);
        state.new_page(&machine);
    }),
    ("tools", |state| {
        let mut machine = config::Machine::ssh("GPU", "gpu.example.com");
        machine.share_network = true;
        state.config.upsert_machine(machine);
        state.tools_open = true;
    }),
    ("machine", |state| state.open_machine_form(None)),
];

/// `retty --daemon [--socket PATH]` runs the session daemon instead of the window.
#[cfg(unix)]
fn run_daemon(mut args: impl Iterator<Item = std::ffi::OsString>) -> std::io::Result<()> {
    let path = match (args.next(), args.next()) {
        (None, None) => retty_daemon::socket_path()?,
        (Some(flag), Some(path)) if flag == "--socket" => path.into(),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "usage: retty --daemon [--socket PATH]",
            ));
        }
    };
    retty_daemon::run_blocking(&path)
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    if let Some(first) = args.next() {
        if first == "--daemon" {
            #[cfg(unix)]
            if let Err(error) = run_daemon(args) {
                eprintln!("retty daemon: {error}");
                std::process::exit(1);
            }
            #[cfg(not(unix))]
            eprintln!("The Retty daemon requires a Unix platform.");
            return;
        }
        if first == "--help" || first == "-h" {
            println!("Usage: retty            open the terminal window");
            println!("       retty --daemon [--socket PATH]   run the session daemon");
            println!("Environment: RETTY_CONFIG_DIR, RETTY_NO_DAEMON=1");
            return;
        }
    }
    app(spec()).run();
}

#[cfg(test)]
mod tests {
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
        config.machines[0].shell = Some("/bin/sh".into());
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
        for frame in 1..=500 {
            thread::sleep(Duration::from_millis(10));
            runtime.frame(f64::from(frame) / 60.0);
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

    #[cfg(unix)]
    #[test]
    fn clicking_terminal_then_typing_runs_a_shell_command() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        let (x, y) = runtime
            .find(app::PRIMARY_PANE)
            .expect("terminal pane is laid out");
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        type_text(&mut runtime, "echo RETTY_$((40+2))");
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut runtime, |state| has_result_line(
                &screen(state),
                "RETTY_42"
            )),
            "keyboard input did not run in the shell:\n{}",
            screen(&runtime.state)
        );
    }

    #[cfg(unix)]
    #[test]
    fn backspace_ctrl_c_and_ime_commit_reach_the_shell() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        // A typo fixed with backspace.
        type_text(&mut runtime, "echo AB_$((1+1))x");
        runtime.key(KeyEvent::from(Key::Backspace));
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut runtime, |state| has_result_line(
                &screen(state),
                "AB_2"
            )),
            "backspace failed:\n{}",
            screen(&runtime.state)
        );
        // Ctrl+C abandons the current line.
        type_text(&mut runtime, "echo NOPE_$((1+1))");
        runtime.key(KeyEvent {
            key: Key::Text("c".into()),
            mods: rune::Mods::CTRL,
        });
        type_text(&mut runtime, "echo AFTER_$((2+2))");
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut runtime, |state| has_result_line(
                &screen(state),
                "AFTER_4"
            )),
            "Ctrl+C failed:\n{}",
            screen(&runtime.state)
        );
        assert!(!has_result_line(&screen(&runtime.state), "NOPE_2"));
        // Text composed by an input method arrives through on_ime.
        type_text(&mut runtime, "printf '%s\\n' ");
        runtime.ime(rune::Ime::Preedit("zhong".into(), None, Vec::new()));
        runtime.frame(10.0);
        assert_eq!(runtime.state.preedit, "zhong");
        runtime.ime(rune::Ime::Commit("中文".into()));
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut runtime, |state| has_result_line(
                &screen(state),
                "中文"
            )),
            "IME commit failed:\n{}",
            screen(&runtime.state)
        );
        assert!(runtime.state.preedit.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn split_keeps_the_right_terminal_while_switching_tabs() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        let first = runtime.state.focused_id().unwrap();
        runtime.state.open_right();
        let right = runtime.state.focused_id().unwrap();
        assert_ne!(first, right);
        runtime.frame(0.1);
        assert!(runtime.find(app::SECONDARY_PANE).is_some());
        // Typing goes to the right pane once it has focus.
        type_text(&mut runtime, "echo RIGHT_$((3*3))");
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(wait(&mut runtime, |state| {
            state
                .session(right)
                .is_some_and(|s| has_result_line(&s.contents(), "RIGHT_9"))
        }));
        // A new main terminal leaves the right one in place.
        runtime.state.add_terminal();
        let third = runtime.state.focused_id().unwrap();
        runtime.frame(0.2);
        assert_eq!(runtime.state.visible(), (Some(third), Some(right)));
        runtime.state.activate_terminal(first);
        assert_eq!(runtime.state.visible(), (Some(first), Some(right)));
        // Closing the right terminal collapses the split.
        runtime.state.close_terminal(right);
        assert_eq!(runtime.state.visible(), (Some(first), None));
        assert_eq!(runtime.state.active_view().tabs, vec![first, third]);
    }

    #[cfg(unix)]
    #[test]
    fn exited_shell_shows_its_status_and_enter_closes_it() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        type_text(&mut runtime, "exit 3");
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(wait(&mut runtime, |state| state
            .focused_session()
            .is_some_and(
                |s| *s.status() == terminal::SessionStatus::Exited(Some(3))
            )));
        assert!(runtime.find("exit-banner-0").is_some());
        runtime.key(KeyEvent::from(Key::Enter));
        runtime.frame(20.0);
        assert!(runtime.state.active_view().tabs.is_empty());
        assert!(runtime.find("empty-new-terminal").is_some());
    }

    #[test]
    fn work_pages_keep_their_own_terminals() {
        let mut state = state_with_terminal();
        let first_page = state.active_page_id();
        let first_terminal = state.focused_id();
        state.new_page("local");
        let second_page = state.active_page_id();
        assert_ne!(first_page, second_page);
        assert_eq!(state.terminal_count(&second_page), 1);
        assert_ne!(state.focused_id(), first_terminal);
        state.select_page(&first_page);
        assert_eq!(state.focused_id(), first_terminal);
        state.remove_page(&second_page);
        assert!(state.config.page(&second_page).is_none());
        assert_eq!(state.sessions.len(), 1);
    }

    #[test]
    fn first_frame_contains_the_core_workspace_shell() {
        let state = AppState::with_config(local_config());
        let mut runtime = runtime(state);
        runtime.frame(0.0);
        assert!(runtime.find("sidebar").is_some());
        assert!(runtime.find("machine-local").is_some());
        assert!(runtime.find("page-page-1").is_some());
        assert!(runtime.find("new-page-local").is_some());
        assert!(runtime.find("terminal-tabs").is_some());
        assert!(runtime.find("empty-new-terminal").is_some());
    }

    #[test]
    fn cell_width_is_measured_from_the_monospace_font() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        runtime.frame(0.1);
        let width = runtime.state.cell_width;
        eprintln!("measured cell width: {width}");
        assert!((5.0..12.0).contains(&width), "cell width {width}");
        let (rows, cols) = runtime.state.grid[0];
        assert!(rows > 20 && cols > 80, "grid {rows}x{cols}");
        // The grid follows the measured advance: the columns fill the pane without overflowing.
        let available = 1280.0 - 228.0 - 2.0 * app::PANE_PAD_X;
        let used = f32::from(cols) * width;
        assert!(
            used <= available && used + width > available,
            "{cols} cols of {width} in {available}"
        );
        assert_eq!(
            runtime.state.focused_session().unwrap().size(),
            (rows, cols)
        );
    }

    #[cfg(unix)]
    #[test]
    fn closing_the_window_keeps_daemon_terminals_and_reopening_reattaches_them() {
        let dir = std::env::temp_dir().join(config::unique_id("retty-gui"));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("daemon.sock");
        {
            let socket = socket.clone();
            thread::spawn(move || retty_daemon::run_blocking(&socket));
        }
        let mut config = local_config();
        config.persist_sessions = true;
        config.save(&dir.join("config.json")).unwrap();
        let connect = || {
            for _ in 0..200 {
                if let Ok(link) = remote::DaemonLink::connect(socket.clone()) {
                    return Ok(Some(link));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err("daemon did not start".to_owned())
        };

        // First window: a shell with some state, plus a terminal on the right.
        let state = AppState::open(dir.clone(), connect);
        assert!(state.uses_daemon(), "{:?}", state.notice);
        let mut window = runtime(state);
        window.frame(0.0);
        type_text(&mut window, "X=$((6*7)); echo FIRST_$X");
        window.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut window, |state| has_result_line(
                &screen(state),
                "FIRST_42"
            )),
            "daemon terminal did not run input:\n{}",
            screen(&window.state)
        );
        let main_daemon_id = window.state.focused_session().unwrap().daemon_id().unwrap();
        window.state.open_right();
        window.frame(1.0);
        let right_daemon_id = window.state.focused_session().unwrap().daemon_id().unwrap();
        assert_ne!(main_daemon_id, right_daemon_id);
        drop(window); // The window closes; the shells stay in the daemon.

        // Second window: the same shells come back in the same places.
        let state = AppState::open(dir.clone(), connect);
        assert_eq!(state.sessions.len(), 2, "{:?}", state.notice);
        let (primary, secondary) = state.visible();
        let daemon_id =
            |id: Option<usize>| state.session(id.unwrap()).unwrap().daemon_id().unwrap();
        assert_eq!(daemon_id(primary), main_daemon_id);
        assert_eq!(daemon_id(secondary), right_daemon_id);
        let mut window = runtime(state);
        window.frame(0.0);
        assert!(
            wait(&mut window, |state| has_result_line(
                &screen(state),
                "FIRST_42"
            )),
            "reattached screen lost earlier output:\n{}",
            screen(&window.state)
        );
        type_text(&mut window, "echo AGAIN_$((X+1))");
        window.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut window, |state| has_result_line(
                &screen(state),
                "AGAIN_43"
            )),
            "the reattached shell lost its variable:\n{}",
            screen(&window.state)
        );

        // Closing tabs ends the daemon sessions.
        for id in window.state.active_view().tabs {
            window.state.close_terminal(id);
        }
        let mut client = retty_daemon::Client::connect(&socket).unwrap();
        for _ in 0..200 {
            if client.list().unwrap().is_empty() {
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("closed terminals are still in the daemon");
    }
    /// Window point at the centre of a cell of the primary pane.
    fn cell_point(runtime: &Runtime<AppState>, row: u16, col: u16) -> (f32, f32) {
        let (rect, _) = runtime.presented(app::PRIMARY_PANE).expect("pane is drawn");
        let state = &runtime.state;
        (
            rect[0] + app::PANE_PAD_X + (f32::from(col) + 0.5) * state.cell_width,
            rect[1] + app::PANE_PAD_Y + (f32::from(row) + 0.5) * state.line_height(),
        )
    }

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

    #[cfg(unix)]
    #[test]
    fn mouse_selection_copies_and_wheel_scrolls_history() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        print_lines(&mut runtime, 120);
        // Drag across one output line selects it.
        let row = row_of(&runtime.state, "L118").expect("line on screen");
        let (x0, y0) = cell_point(&runtime, row, 0);
        let (x1, y1) = cell_point(&runtime, row, 3);
        runtime.pointer_down(x0, y0);
        runtime.pointer_move(x1, y1);
        runtime.pointer_up(x1, y1);
        runtime.frame(10.0);
        assert_eq!(runtime.state.selected_text().as_deref(), Some("L118"));
        // Double-click selects the word.
        let (x, y) = cell_point(&runtime, row, 1);
        for _ in 0..2 {
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
        }
        runtime.frame(10.1);
        assert_eq!(runtime.state.selected_text().as_deref(), Some("L118"));
        // Typing clears the selection.
        type_text(&mut runtime, "x");
        runtime.frame(10.15);
        assert!(runtime.state.selection.is_none());
        runtime.key(KeyEvent::from(Key::Backspace));

        // The wheel scrolls back through history and forward again.
        let (cx, cy) = runtime.find(app::PRIMARY_PANE).unwrap();
        runtime.wheel_event(rune::WheelEvent::new(0.0, 200.0).at(cx, cy));
        runtime.frame(10.2);
        let offset = runtime.state.focused_session().unwrap().scroll_offset();
        assert!(offset >= 5, "wheel did not scroll: {offset}");
        assert!(runtime.find("scroll-banner-0").is_some());
        // A selection made in history copies history text.
        runtime.state.select_all();
        let text = runtime.state.selected_text().unwrap();
        assert!(
            text.lines().count() > 10 && !text.contains("L119"),
            "{text}"
        );
        runtime.wheel_event(rune::WheelEvent::new(0.0, -10_000.0).at(cx, cy));
        runtime.frame(10.3);
        assert_eq!(runtime.state.focused_session().unwrap().scroll_offset(), 0);
        // ⌥⌘C copies recent output including history.
        let recent = runtime.state.recent_output(130).unwrap();
        assert!(recent.lines().any(|line| line == "L0") && recent.contains("L119"));
    }

    #[cfg(unix)]
    #[test]
    fn find_bar_searches_history_and_scrolls_to_matches() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        print_lines(&mut runtime, 150);
        runtime.key(KeyEvent::from(Key::Command('f')));
        runtime.frame(1.0);
        assert!(runtime.find(interact::SEARCH_FIELD).is_some());
        type_text(&mut runtime, "L7");
        runtime.key(KeyEvent::from(Key::Enter));
        runtime.frame(1.1);
        let search = runtime.state.search.as_ref().unwrap();
        // L7 and L70..L79.
        assert_eq!(search.matches.len(), 11, "{:?}", search.matches);
        assert_eq!(search.current, Some(10));
        let session = runtime.state.focused_session().unwrap();
        assert!(
            session.scroll_offset() > 0,
            "the newest match (L79) is in history"
        );
        assert!(session.contents().contains("L79"));
        // Older matches go further back; the field keeps focus for more Enters.
        for _ in 0..10 {
            runtime.key(KeyEvent::from(Key::Enter));
        }
        runtime.frame(1.2);
        assert_eq!(runtime.state.search.as_ref().unwrap().current, Some(0));
        let session = runtime.state.focused_session().unwrap();
        assert!(has_result_line(&session.contents(), "L7"));
        runtime.key(KeyEvent::from(Key::Escape));
        runtime.frame(1.3);
        assert!(runtime.state.search.is_none());
        assert_eq!(runtime.state.focused_session().unwrap().scroll_offset(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn page_env_and_init_apply_to_new_terminals_and_restart_reuses_the_tab() {
        let mut config = local_config();
        config.pages[0]
            .env
            .insert("RETTY_PAGE_VAR".into(), "from-page".into());
        config.pages[0].init = vec!["PAGE_INIT=$((20+1))".into()];
        let mut state = AppState::with_config(config);
        state.add_terminal();
        let mut runtime = runtime(state);
        runtime.frame(0.0);
        type_text(&mut runtime, "echo \"V=$RETTY_PAGE_VAR I=$PAGE_INIT\"");
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut runtime, |state| has_result_line(
                &screen(state),
                "V=from-page I=21"
            )),
            "{}",
            screen(&runtime.state)
        );
        // `exit` then R starts a new shell in the same tab.
        let first = runtime.state.focused_id().unwrap();
        type_text(&mut runtime, "exit 255");
        runtime.key(KeyEvent::from(Key::Enter));
        assert!(wait(&mut runtime, |state| state
            .focused_session()
            .is_some_and(|s| !s.alive())));
        runtime.key(KeyEvent::from(Key::Text("r".into())));
        runtime.frame(10.0);
        let second = runtime.state.focused_id().unwrap();
        assert_ne!(first, second);
        assert_eq!(runtime.state.active_view().tabs, vec![second]);
        assert!(runtime.state.focused_session().unwrap().alive());
    }

    #[test]
    fn zoom_changes_font_and_grid() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        runtime.frame(0.1);
        let (rows, cols) = runtime.state.grid[0];
        runtime.key(KeyEvent::from(Key::Command('=')));
        runtime.key(KeyEvent::from(Key::Command('=')));
        runtime.frame(0.2);
        runtime.frame(0.3);
        assert_eq!(runtime.state.font_size(), 15.0);
        let (zoomed_rows, zoomed_cols) = runtime.state.grid[0];
        assert!(
            zoomed_rows < rows && zoomed_cols < cols,
            "{rows}x{cols} -> {zoomed_rows}x{zoomed_cols}"
        );
        assert_eq!(
            runtime.state.focused_session().unwrap().size(),
            (zoomed_rows, zoomed_cols)
        );
        runtime.key(KeyEvent::from(Key::Command('0')));
        runtime.frame(0.4);
        assert_eq!(runtime.state.font_size(), config::DEFAULT_FONT_SIZE);
    }

    #[test]
    fn pages_rename_inline_and_tabs_drop_onto_the_right_pane() {
        let mut runtime = runtime(state_with_terminal());
        runtime.frame(0.0);
        let page = runtime.state.active_page_id();
        let key = format!("page-{page}");
        let (x, y) = runtime.find(&key).unwrap();
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.1);
        assert!(
            runtime.state.renaming.is_some(),
            "double click starts renaming"
        );
        runtime.frame(0.2);
        type_text(&mut runtime, "Build");
        runtime.key(KeyEvent::from(Key::Enter));
        runtime.frame(0.3);
        assert!(runtime.state.renaming.is_none());
        assert_eq!(runtime.state.config.page(&page).unwrap().name, "Build");

        // Drag the second tab down onto the right half.
        runtime.state.add_terminal();
        let (first, second) = {
            let tabs = runtime.state.active_view().tabs;
            (tabs[0], tabs[1])
        };
        runtime.frame(0.4);
        let (tx, ty) = runtime.find(&format!("terminal-tab-{second}")).unwrap();
        runtime.pointer_down(tx, ty);
        runtime.pointer_move(tx + 300.0, ty + 100.0);
        runtime.pointer_move(1200.0, 400.0);
        runtime.frame(0.5);
        assert!(
            runtime.find("notice").is_some(),
            "drop hint shows while dragging"
        );
        runtime.pointer_up(1200.0, 400.0);
        runtime.frame(0.6);
        assert_eq!(runtime.state.visible(), (Some(first), Some(second)));
    }

    #[test]
    fn local_links_open_as_they_are() {
        let mut state = state_with_terminal();
        let id = state.focused_id().unwrap();
        let url = "http://localhost:8888/lab?token=abc#x";
        assert_eq!(state.resolve_link(id, url).unwrap(), url);
        assert!(state.forwards.list().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn daemon_restart_rebuilds_lost_sessions_from_page_config() {
        let dir = std::env::temp_dir().join(config::unique_id("retty-rebuild"));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("daemon.sock");
        {
            let socket = socket.clone();
            thread::spawn(move || retty_daemon::run_blocking(&socket));
        }
        let mut cfg = local_config();
        cfg.persist_sessions = true;
        let page_id = cfg.pages[0].id.clone();
        cfg.pages[0]
            .env
            .insert("RETTY_REBUILT".into(), "yes".into());
        cfg.pages[0].init = vec!["REBUILT_INIT=$((10+5))".into()];
        cfg.save(&dir.join("config.json")).unwrap();

        let lost_id = "00000000-0000-0000-0000-000000000001".to_owned();
        let mut runtime_state = config::RuntimeState::default();
        runtime_state.pages.insert(
            page_id.clone(),
            config::PageRuntime {
                sessions: vec![lost_id.clone()],
                active: Some(lost_id),
                secondary: None,
            },
        );
        runtime_state.save(&dir.join("state.json")).unwrap();

        let connect = || {
            for _ in 0..200 {
                if let Ok(link) = remote::DaemonLink::connect(socket.clone()) {
                    return Ok(Some(link));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err("daemon did not start".to_owned())
        };

        let state = AppState::open(dir.clone(), connect);
        assert!(state.uses_daemon());
        assert_eq!(state.sessions.len(), 1);
        assert!(
            state
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("daemon") && n.contains("重新创建")),
            "{:?}",
            state.notice
        );
        let mut window = runtime(state);
        window.frame(0.0);
        type_text(&mut window, "echo \"$RETTY_REBUILT:$REBUILT_INIT\"");
        window.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut window, |s| has_result_line(&screen(s), "yes:15")),
            "rebuilt terminal lost page config:\n{}",
            screen(&window.state)
        );
        for id in window.state.active_view().tabs {
            window.state.close_terminal(id);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_links_create_forwards_and_render_in_tools_panel() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let service_port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4];
                if stream.read_exact(&mut buf).is_ok() {
                    let _ = stream.write_all(&buf);
                }
            }
        });

        let mut cfg = local_config();
        let remote_machine = config::Machine {
            port: Some(1),
            share_network: true,
            ..config::Machine::ssh("GPU", "127.0.0.1")
        };
        let machine_id = remote_machine.id.clone();
        cfg.upsert_machine(remote_machine);
        let mut state = AppState::with_config(cfg);
        state.new_page(&machine_id);
        let remote_id = state.focused_id().unwrap();
        assert!(state.session(remote_id).unwrap().is_remote());

        // Remote loopback URL gets a forward mapping and rewrites the URL, reusing it on repeat.
        let url = "http://localhost:18888/lab?token=abc#sec";
        let first = state.resolve_link(remote_id, url).unwrap();
        let second = state.resolve_link(remote_id, url).unwrap();
        assert_eq!(first, second);
        assert!(first.ends_with("/lab?token=abc#sec"), "{first}");
        assert!(first.starts_with("http://127.0.0.1:"), "{first}");
        assert_eq!(state.forwards.list().len(), 1);
        assert!(
            state
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("已转发"))
        );

        // Verify actual data forwarding + tools panel rendering with TcpConnector.
        let mapping = state
            .forwards
            .ensure(
                &machine_id,
                std::sync::Arc::new(retty_net::forward::TcpConnector),
                "127.0.0.1",
                service_port,
            )
            .unwrap();
        let mut client = TcpStream::connect(("127.0.0.1", mapping.local_port)).unwrap();
        client.write_all(b"ping").unwrap();
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ping");
        drop(client);
        let _ = server.join();

        state.tools_open = true;
        let mut window = runtime(state);
        window.frame(0.0);
        assert!(window.find("tools").is_some());
        assert!(window.find(&format!("forward-{}", mapping.id)).is_some());
        assert!(
            window
                .find(&format!("forward-pin-{}", mapping.id))
                .is_some()
        );
        assert!(
            window
                .find(&format!("forward-close-{}", mapping.id))
                .is_some()
        );
        assert!(window.find("toggle-share").is_some());

        window.state.close_terminal(remote_id);
        window.state.forwards.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn high_output_flood_does_not_starve_frames_or_ctrl_c() {
        let mut window = runtime(state_with_terminal());
        window.frame(0.0);
        type_text(&mut window, "yes 'RETTY_FLOOD_LINE_0123456789'");
        window.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut window, |s| screen(s).contains("RETTY_FLOOD_LINE")),
            "flood output did not appear"
        );
        // A few frames under continuous flood finish quickly and remain responsive to Ctrl+C.
        let start = std::time::Instant::now();
        for _ in 0..5 {
            window.frame(1.0 / 60.0);
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "frames stalled under flood: {:?}",
            start.elapsed()
        );
        window.key(KeyEvent {
            key: Key::Text("c".into()),
            mods: rune::Mods::CTRL,
        });
        // Drain a bit so Ctrl+C reaches the shell and stops `yes`.
        for _ in 0..30 {
            thread::sleep(Duration::from_millis(10));
            window.frame(1.0 / 60.0);
        }
        type_text(&mut window, "echo FLOOD_STOPPED_$((5+5))");
        window.key(KeyEvent::from(Key::Enter));
        assert!(
            wait(&mut window, |s| has_result_line(
                &screen(s),
                "FLOOD_STOPPED_10"
            )),
            "Ctrl+C did not interrupt flood:\n{}",
            screen(&window.state)
        );
    }
}
