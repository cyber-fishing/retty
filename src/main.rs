mod terminal;

use std::sync::{Arc, Mutex};

use rune::tok::{self, type_};
use rune::{AppSpec, Cx, El, KeyEvent, Tx, col, el, row, text};
use terminal::{TerminalSession, encode_key};

fn color(value: u32) -> rune::Color {
    rune::Color::srgb(value)
}
fn bg() -> rune::Color {
    color(0x0b0e12)
}
fn sidebar_color() -> rune::Color {
    color(0x0e1217)
}
fn panel() -> rune::Color {
    color(0x12171d)
}
fn panel_hover() -> rune::Color {
    color(0x191f27)
}
fn border() -> rune::Color {
    color(0x252d36)
}
fn foreground() -> rune::Color {
    color(0xe2e9ee)
}
fn muted() -> rune::Color {
    color(0x7b8b9a)
}
fn accent() -> rune::Color {
    color(0x66c8ad)
}
fn terminal_bg() -> rune::Color {
    color(0x07090c)
}
fn online() -> rune::Color {
    color(0x59bf89)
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
        .h(34.0)
        .px(10.0)
        .center_y()
        .gap(9.0)
        .radius(7.0)
        .fill(if selected {
            panel_hover()
        } else {
            sidebar_color()
        })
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
        .w(228.0)
        .h_full()
        .px(14.0)
        .py(16.0)
        .gap(18.0)
        .fill(sidebar_color())
        .border_sides([0.0, 0.0, 0.0, 1.0], border())
        .child(
            row()
                .key("brand")
                .h(32.0)
                .center_y()
                .gap(10.0)
                .child(
                    el().size(27.0, 27.0)
                        .center()
                        .radius(8.0)
                        .fill(accent())
                        .child(text("R").font(type_::TITLE).color(bg())),
                )
                .child(text("RETTY").font(type_::TITLE).color(foreground()))
                .child(el().grow(1.0))
                .child(text("0.1").font(type_::MONO_CAPTION).color(muted())),
        )
        .child(
            col()
                .key("machines")
                .gap(7.0)
                .child(text("MACHINES").font(type_::SECTION).color(muted()))
                .child(nav_item("machine-local", "Local machine", true))
                .child(
                    row()
                        .h(30.0)
                        .px(10.0)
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
                                "Unavailable"
                            } else {
                                "Ready"
                            })
                            .font(type_::LABEL)
                            .color(muted()),
                        ),
                ),
        )
        .child(
            col()
                .key("work-pages")
                .gap(7.0)
                .child(
                    row()
                        .h(24.0)
                        .center_y()
                        .child(text("WORK PAGES").font(type_::SECTION).color(muted())),
                )
                .child(nav_item("page-general", "General", true)),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("connection-status")
                .h(36.0)
                .px(10.0)
                .center_y()
                .gap(8.0)
                .radius(7.0)
                .fill(panel())
                .child(el().size(6.0, 6.0).radius(4.0).fill(accent()))
                .child(
                    text("Local session active")
                        .font(type_::LABEL)
                        .color(muted()),
                ),
        )
}

fn terminal_tabs(state: &AppState) -> El {
    let mut tabs = row()
        .key("terminal-tabs")
        .h(46.0)
        .px(20.0)
        .center_y()
        .gap(5.0)
        .fill(bg())
        .border_sides([0.0, 0.0, 1.0, 0.0], border());
    for (index, session) in state.sessions.iter().enumerate() {
        let active = index == state.active;
        let id = session.id;
        let tab = row()
            .key(format!("terminal-tab-{id}"))
            .h(32.0)
            .px(11.0)
            .center_y()
            .gap(8.0)
            .radius(7.0)
            .fill(if active { panel() } else { bg() })
            .border(1.0, if active { border() } else { bg() })
            .on_press(move |s: &mut AppState, _: &mut Tx| {
                s.activate_terminal(id);
            })
            .child(
                el().size(6.0, 6.0)
                    .radius(4.0)
                    .fill(if active { accent() } else { muted() }),
            )
            .child(
                text(session.title.clone())
                    .font(type_::LABEL)
                    .color(if active { foreground() } else { muted() }),
            );
        tabs = tabs.child(tab);
    }
    tabs.child(
        row()
            .key("add-terminal")
            .role("button")
            .label("New terminal")
            .size(30.0, 30.0)
            .center()
            .radius(7.0)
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
    let cwd = active
        .and_then(|session| session.cwd.file_name())
        .and_then(|name| name.to_str())
        .unwrap_or("home");
    let screen = active.map(|session| session.screen.as_str()).unwrap_or("");
    let status = state.startup_error.as_deref();
    let display = if let Some(error) = status {
        format!("{error}\n\nShell creation failed. Use the plus button to retry.")
    } else if screen.trim().is_empty() {
        "\n  Retty is ready. Type a command to begin.\n".to_owned()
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
                        .h(56.0)
                        .px(22.0)
                        .center_y()
                        .gap(10.0)
                        .fill(bg())
                        .border_sides([0.0, 0.0, 1.0, 0.0], border())
                        .child(text("Local machine").font(type_::TITLE).color(foreground()))
                        .child(text("/").font(type_::LABEL).color(muted()))
                        .child(text("General").font(type_::LABEL).color(muted()))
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
                        .h(36.0)
                        .px(22.0)
                        .center_y()
                        .gap(8.0)
                        .fill(bg())
                        .child(text("⌁").font(type_::LABEL).color(accent()))
                        .child(text(title).font(type_::LABEL).color(foreground()))
                        .child(text("in").font(type_::LABEL).color(muted()))
                        .child(
                            text(format!("~/{cwd}"))
                                .font(type_::MONO_CAPTION)
                                .color(muted()),
                        )
                        .child(el().grow(1.0))
                        .child(
                            text(
                                active
                                    .map(|session| session.shell_name.as_str())
                                    .unwrap_or("shell"),
                            )
                            .font(type_::MONO_CAPTION)
                            .color(muted()),
                        ),
                )
                .child(
                    col()
                        .key("terminal-frame")
                        .grow(1.0)
                        .mx(16.0)
                        .mb(14.0)
                        .px(20.0)
                        .py(16.0)
                        .radius(10.0)
                        .fill(terminal_bg())
                        .border(1.0, border())
                        .focusable(true)
                        .on_press(|_: &mut AppState, tx: &mut Tx| tx.focus("terminal-frame", false))
                        .on_input_key(|s: &mut AppState, event: &KeyEvent, _| {
                            if let Some(bytes) = encode_key(event)
                                && let Some(session) = s.sessions.get(s.active)
                            {
                                session.send(bytes);
                                return true;
                            }
                            false
                        })
                        .on_layout(|s: &mut AppState, rect| {
                            let cols = ((rect[2] - 42.0) / 8.0).floor().max(10.0) as u16;
                            let rows = ((rect[3] - 34.0) / 17.0).floor().max(2.0) as u16;
                            s.terminal_rows = rows;
                            s.terminal_cols = cols;
                            if let Some(session) = s.sessions.get_mut(s.active) {
                                session.resize(rows, cols);
                            }
                        })
                        .child(
                            text(display)
                                .key("terminal-output")
                                .font(type_::MONO_CAPTION.mono())
                                .color(theme.text),
                        ),
                )
                .child(
                    row()
                        .key("statusbar")
                        .h(26.0)
                        .px(22.0)
                        .center_y()
                        .gap(7.0)
                        .child(el().size(6.0, 6.0).radius(3.0).fill(accent()))
                        .child(
                            text(if state.sessions.is_empty() {
                                "Shell unavailable"
                            } else {
                                "Local PTY connected"
                            })
                            .font(type_::LABEL)
                            .color(muted()),
                        )
                        .child(el().grow(1.0))
                        .child(
                            text("Rust  ·  Rune")
                                .font(type_::MONO_CAPTION)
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
