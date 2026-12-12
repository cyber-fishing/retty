mod terminal;

use std::sync::{Arc, Mutex};

use rune::tok::{self, type_};
use rune::{AppSpec, Cx, El, KeyEvent, Tx, col, el, row, text};
use terminal::{TerminalSession, encode_key};

fn color(value: u32) -> rune::Color {
    rune::Color::srgb(value)
}
fn bg() -> rune::Color {
    color(0x121716)
}
fn sidebar_color() -> rune::Color {
    color(0x1b2322)
}
fn panel() -> rune::Color {
    color(0x252e2c)
}
fn panel_hover() -> rune::Color {
    color(0x2b3733)
}
fn border() -> rune::Color {
    color(0x3b4742)
}
fn foreground() -> rune::Color {
    color(0xe8e6dc)
}
fn muted() -> rune::Color {
    color(0xa2ada3)
}
fn accent() -> rune::Color {
    color(0xcaa45f)
}
fn terminal_bg() -> rune::Color {
    color(0x090c0c)
}
fn online() -> rune::Color {
    color(0x83aa86)
}

struct AppState {
    sessions: Vec<TerminalSession>,
    active: usize,
    wake: Arc<Mutex<Option<rune::Waker>>>,
    startup_error: Option<String>,
    terminal_rows: u16,
    terminal_cols: u16,
}

impl AppState {
    fn init() -> Self {
        let wake = Arc::new(Mutex::new(None));
        match TerminalSession::spawn(1, Arc::clone(&wake)) {
            Ok(session) => Self {
                sessions: vec![session],
                active: 0,
                wake,
                startup_error: None,
                terminal_rows: 30,
                terminal_cols: 100,
            },
            Err(error) => Self {
                sessions: Vec::new(),
                active: 0,
                wake,
                startup_error: Some(error),
                terminal_rows: 30,
                terminal_cols: 100,
            },
        }
    }

    fn add_terminal(&mut self) {
        let id = self
            .sessions
            .iter()
            .map(|session| session.id)
            .max()
            .unwrap_or(0)
            + 1;
        match TerminalSession::spawn(id, Arc::clone(&self.wake)) {
            Ok(session) => {
                self.sessions.push(session);
                self.active = self.sessions.len() - 1;
                self.sessions[self.active].resize(self.terminal_rows, self.terminal_cols);
                self.startup_error = None;
            }
            Err(error) => self.startup_error = Some(error),
        }
    }

    fn activate_terminal(&mut self, id: usize) {
        if let Some(index) = self.sessions.iter().position(|session| session.id == id) {
            self.active = index;
            self.sessions[index].resize(self.terminal_rows, self.terminal_cols);
        }
    }
}

fn button(
    key: &'static str,
    label: &'static str,
    primary: bool,
    action: impl Fn(&mut AppState, &mut Tx) + 'static,
) -> El {
    let fill = if primary { accent() } else { panel() };
    let color = if primary { bg() } else { foreground() };
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(32.0)
        .px(11.0)
        .center()
        .radius(7.0)
        .fill(fill)
        .border(1.0, if primary { accent() } else { border() })
        .on_press(action)
        .child(text(label).font(type_::LABEL).color(color))
}

fn nav_item(key: &'static str, label: &'static str, selected: bool) -> El {
    row()
        .key(key)
        .h(36.0)
        .px(10.0)
        .center_y()
        .gap(10.0)
        .radius(4.0)
        .fill(if selected {
            panel_hover()
        } else {
            sidebar_color()
        })
        .border_sides([0.0, 0.0, 0.0, if selected { 2.0 } else { 0.0 }], accent())
        .child(
            el().size(7.0, 7.0)
                .radius(4.0)
                .fill(if selected { accent() } else { muted() }),
        )
        .child(
            text(label)
                .font(type_::LABEL)
                .color(if selected { foreground() } else { muted() }),
        )
}

fn sidebar(state: &AppState) -> El {
    col()
        .key("sidebar")
        .w(220.0)
        .h_full()
        .px(12.0)
        .py(18.0)
        .gap(26.0)
        .fill(sidebar_color())
        .border_sides([0.0, 1.0, 0.0, 0.0], border())
        .child(
            row()
                .key("brand")
                .h(34.0)
                .center_y()
                .gap(11.0)
                .child(
                    el().size(28.0, 28.0)
                        .center()
                        .radius(4.0)
                        .fill(accent())
                        .child(text("R").font(type_::TITLE).color(bg())),
                )
                .child(text("Retty").font(type_::TITLE).color(foreground())),
        )
        .child(
            col()
                .key("machines")
                .gap(8.0)
                .child(text("Machines").font(type_::LABEL).color(muted()))
                .child(nav_item("machine-local", "Local machine", true)),
        )
        .child(
            col()
                .key("work-pages")
                .gap(8.0)
                .child(text("Work pages").font(type_::LABEL).color(muted()))
                .child(nav_item("page-general", "General", true)),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("connection-status")
                .h(32.0)
                .px(8.0)
                .center_y()
                .gap(9.0)
                .child(
                    el().size(7.0, 7.0)
                        .radius(4.0)
                        .fill(if state.sessions.is_empty() {
                            muted()
                        } else {
                            online()
                        }),
                )
                .child(
                    text(if state.sessions.is_empty() {
                        "No active shell"
                    } else {
                        "Local session"
                    })
                    .font(type_::LABEL)
                    .color(muted()),
                ),
        )
}

fn terminal_tabs(state: &AppState) -> El {
    let mut tabs = row()
        .key("terminal-tabs")
        .h(44.0)
        .px(26.0)
        .center_y()
        .gap(18.0)
        .fill(bg())
        .border_sides([0.0, 0.0, 1.0, 0.0], border());
    for (index, session) in state.sessions.iter().enumerate() {
        let active = index == state.active;
        let id = session.id;
        let tab = col()
            .key(format!("terminal-tab-{id}"))
            .h(44.0)
            .center_y()
            .gap(0.0)
            .border_sides([0.0, 0.0, if active { 2.0 } else { 0.0 }, 0.0], accent())
            .on_press(move |s: &mut AppState, _: &mut Tx| s.activate_terminal(id))
            .child(
                row()
                    .h(42.0)
                    .center_y()
                    .gap(8.0)
                    .child(el().size(6.0, 6.0).radius(3.0).fill(if active {
                        accent()
                    } else {
                        muted()
                    }))
                    .child(
                        text(session.title.clone())
                            .font(type_::LABEL)
                            .color(if active { foreground() } else { muted() }),
                    ),
            );
        tabs = tabs.child(tab);
    }
    tabs.child(
        row()
            .key("add-terminal")
            .role("button")
            .label("New terminal")
            .size(28.0, 28.0)
            .center()
            .radius(4.0)
            .fill(bg())
            .on_press(|s: &mut AppState, _: &mut Tx| s.add_terminal())
            .child(text("+").font(type_::TITLE).color(muted())),
    )
}

fn view(state: &AppState, cx: &mut Cx<AppState>) -> El {
    let theme = tok::theme(cx.system_dark());
    let active = state.sessions.get(state.active);
    let title = active
        .map(|session| session.title.as_str())
        .unwrap_or("Terminal");
    let shell = active
        .map(|session| session.shell_name.as_str())
        .unwrap_or("shell");
    let screen = active.map(|session| session.screen.as_str()).unwrap_or("");
    let display = if let Some(error) = state.startup_error.as_deref() {
        format!("{error}\n\nTry creating a new terminal.")
    } else {
        screen.to_owned()
    };

    col().key("app").w_full().h_full().fill(bg()).child(
        row().key("layout").grow(1.0).child(sidebar(state)).child(
            col()
                .key("main")
                .grow(1.0)
                .h_full()
                .child(
                    row()
                        .key("toolbar")
                        .h(72.0)
                        .px(26.0)
                        .center_y()
                        .gap(12.0)
                        .fill(bg())
                        .border_sides([0.0, 0.0, 1.0, 0.0], border())
                        .child(
                            col()
                                .gap(2.0)
                                .child(text("General").font(type_::TITLE).color(foreground()))
                                .child(text("Local machine").font(type_::LABEL).color(muted())),
                        )
                        .child(el().grow(1.0))
                        .child(text("⌘  ⇧  T").font(type_::MONO_CAPTION).color(muted()))
                        .child(button(
                            "toolbar-new-terminal",
                            "New terminal",
                            true,
                            |s, _| s.add_terminal(),
                        )),
                )
                .child(terminal_tabs(state))
                .child(
                    row()
                        .key("terminal-info")
                        .h(38.0)
                        .px(26.0)
                        .center_y()
                        .gap(10.0)
                        .fill(bg())
                        .child(text(title).font(type_::LABEL).color(foreground()))
                        .child(text("/").font(type_::LABEL).color(muted()))
                        .child(text(shell).font(type_::MONO_CAPTION).color(muted()))
                        .child(el().grow(1.0))
                        .child(
                            text(format!("{} terminals", state.sessions.len()))
                                .font(type_::LABEL)
                                .color(muted()),
                        ),
                )
                .child(
                    col()
                        .key("terminal-frame")
                        .grow(1.0)
                        .mx(14.0)
                        .mb(12.0)
                        .px(22.0)
                        .py(18.0)
                        .radius(4.0)
                        .fill(terminal_bg())
                        .border(1.0, border())
                        .focusable(true)
                        .focus_ring(1.0, 1.0, accent())
                        .on_press(|_: &mut AppState, tx: &mut Tx| tx.focus("terminal-frame", false))
                        .on_key(|s: &mut AppState, event: &KeyEvent, _| {
                            if let Some(bytes) = encode_key(event)
                                && let Some(session) = s.sessions.get(s.active)
                            {
                                session.send(bytes);
                                return true;
                            }
                            false
                        })
                        .on_paste(|s: &mut AppState, pasted: &str, _| {
                            if let Some(session) = s.sessions.get(s.active) {
                                session.send(pasted.as_bytes().to_vec());
                            }
                        })
                        .on_layout(|s: &mut AppState, rect| {
                            let cols = ((rect[2] - 44.0) / 8.0).floor().max(10.0) as u16;
                            let rows = ((rect[3] - 38.0) / 19.0).floor().max(2.0) as u16;
                            s.terminal_rows = rows;
                            s.terminal_cols = cols;
                            if let Some(session) = s.sessions.get_mut(s.active) {
                                session.resize(rows, cols);
                            }
                        })
                        .child(
                            text(display)
                                .key("terminal-output")
                                .font(rune::TextStyle::new(14.0, 400.0).mono().lh(19.0))
                                .color(theme.text),
                        ),
                )
                .child(
                    row()
                        .key("statusbar")
                        .h(24.0)
                        .px(26.0)
                        .center_y()
                        .gap(7.0)
                        .child(el().size(6.0, 6.0).radius(3.0).fill(accent()))
                        .child(
                            text(if state.sessions.is_empty() {
                                "Shell unavailable"
                            } else {
                                "Connected"
                            })
                            .font(type_::LABEL)
                            .color(muted()),
                        ),
                ),
        ),
    )
}

fn setup(state: &mut AppState, wake: rune::Waker) {
    if let Ok(mut slot) = state.wake.lock() {
        *slot = Some(wake);
    }
}

fn poll(state: &mut AppState, _: f64, _: &mut Tx) -> bool {
    let mut changed = false;
    let mut exited = false;
    for session in &mut state.sessions {
        changed |= session.drain_output();
        exited |= !session.alive();
    }
    if exited && state.startup_error.is_none() {
        state.startup_error = Some("Shell process exited.".into());
        return true;
    }
    changed
}

fn on_key(state: &mut AppState, event: &KeyEvent, _: &mut Tx) -> bool {
    if event.is_command('t') && event.mods.shift {
        state.add_terminal();
        return true;
    }
    false
}

fn main() {
    rune::run(AppSpec::<AppState> {
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        ..AppSpec::new("Retty", (1280.0, 800.0), AppState::init, view)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[cfg(unix)]
    #[test]
    fn clicking_terminal_then_typing_runs_a_shell_command() {
        use std::thread;
        use std::time::Duration;

        use rune::{Key, KeyEvent};

        let wake = Arc::new(Mutex::new(None));
        let session = TerminalSession::spawn(1, Arc::clone(&wake)).expect("local PTY starts");
        let state = AppState {
            sessions: vec![session],
            active: 0,
            wake,
            startup_error: None,
            terminal_rows: 30,
            terminal_cols: 100,
        };
        let mut runtime = Runtime::new(
            state,
            view,
            (1280.0, 800.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        runtime.frame(0.0);

        let (x, y) = runtime
            .find("terminal-frame")
            .expect("terminal panel is laid out");
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        for ch in "printf 'RETTY_KEY_ROUTE_OK\n'".chars() {
            runtime.key(KeyEvent::from(Key::Text(ch.to_string())));
        }
        runtime.key(KeyEvent::from(Key::Enter));

        for frame in 1..=100 {
            thread::sleep(Duration::from_millis(10));
            runtime.frame(frame as f64 / 60.0);
            runtime.state.sessions[0].drain_output();
            if runtime.state.sessions[0]
                .screen
                .contains("RETTY_KEY_ROUTE_OK")
            {
                return;
            }
        }
        panic!("keyboard input did not reach the shell PTY");
    }

    #[test]
    fn first_frame_contains_the_core_workspace_shell() {
        let state = AppState {
            sessions: Vec::new(),
            active: 0,
            wake: Arc::new(Mutex::new(None)),
            startup_error: None,
            terminal_rows: 30,
            terminal_cols: 100,
        };
        let mut runtime = Runtime::new(
            state,
            view,
            (1280.0, 800.0),
            Env {
                system_dark: true,
                scale: 1.0,
            },
        );
        runtime.frame(0.0);
        assert!(runtime.find("sidebar").is_some());
        assert!(runtime.find("machine-local").is_some());
        assert!(runtime.find("page-general").is_some());
        assert!(runtime.find("terminal-frame").is_some());
        assert!(runtime.find("toolbar-new-terminal").is_some());
    }
}
