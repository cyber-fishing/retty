//! OSC 133 shell integration: command boundaries without retaining command text.
//!
//! Lines are absolute for the lifetime of the terminal. `State::first_line` maps them to the
//! currently retained history, whose row zero is at that line. This keeps snapshots stable while
//! output scrolls and lets a client discard boundaries that are no longer in scrollback.
use retty_vt::Screen;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const COMMAND_LIMIT: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub line: u64,
    pub column: u16,
}

/// One prompt/command lifecycle. Missing markers leave the corresponding boundary unset.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Command {
    /// OSC 133;A, before the prompt is drawn.
    pub prompt: Position,
    /// OSC 133;B, after the prompt and before command input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Position>,
    /// OSC 133;C, immediately before command output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Position>,
    /// OSC 133;D, after command output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<Position>,
    /// The decimal status from OSC 133;D. An absent or malformed status remains `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
}

/// Serializable command history and the absolute line of retained history row zero.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub first_line: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<Command>,
}

/// Bounded live OSC 133 state shared by the direct terminal and the daemon.
#[derive(Default)]
pub struct Commands {
    first_line: u64,
    commands: VecDeque<Command>,
}

impl Commands {
    pub fn osc(&mut self, screen: &Screen, params: &[&[u8]]) {
        // The alternate screen has a different row space and is not a shell prompt.
        if screen.alternate_screen() {
            return;
        }
        match params {
            [b"133", b"A", ..] => {
                let position = self.position(screen);
                // A new prompt also terminates an incomplete previous lifecycle.
                if self.commands.len() == COMMAND_LIMIT {
                    self.commands.pop_front();
                }
                self.commands.push_back(Command {
                    prompt: position,
                    input: None,
                    output: None,
                    end: None,
                    exit_code: None,
                });
            }
            [b"133", b"B", ..] => {
                let position = self.position(screen);
                if let Some(command) = self.active() {
                    command.input.get_or_insert(position);
                }
            }
            [b"133", b"C", ..] => {
                let position = self.position(screen);
                if let Some(command) = self.active() {
                    command.output.get_or_insert(position);
                }
            }
            [b"133", b"D", code, ..] => {
                let position = self.position(screen);
                self.finish(position, Some(code));
            }
            [b"133", b"D"] => {
                let position = self.position(screen);
                self.finish(position, None);
            }
            _ => {}
        }
    }

    fn position(&self, screen: &Screen) -> Position {
        let (row, column) = screen.cursor_position();
        let history = u64::try_from(screen.scrollback_len()).unwrap_or(u64::MAX);
        Position {
            line: self
                .first_line
                .saturating_add(history)
                .saturating_add(u64::from(row)),
            column,
        }
    }

    fn active(&mut self) -> Option<&mut Command> {
        self.commands
            .back_mut()
            .filter(|command| command.end.is_none())
    }

    fn finish(&mut self, position: Position, code: Option<&&[u8]>) {
        if let Some(command) = self.active() {
            command.end = Some(position);
            command.exit_code = code.and_then(|code| std::str::from_utf8(code).ok()?.parse().ok());
        }
    }

    /// Accounts for a primary-screen row leaving the retained history.
    pub fn scroll(&mut self, alternate_screen: bool) {
        if !alternate_screen {
            self.first_line = self.first_line.saturating_add(1);
        }
    }

    /// Rebases retained history before its rows are cleared; visible boundaries stay valid.
    pub fn clear_history(&mut self, screen: &Screen) {
        let history = u64::try_from(screen.scrollback_len()).unwrap_or(u64::MAX);
        self.first_line = self.first_line.saturating_add(history);
    }

    pub fn state(&self) -> Option<State> {
        (!self.commands.is_empty()).then(|| State {
            first_line: self.first_line,
            commands: self.commands.iter().copied().collect(),
        })
    }

    /// Restores a daemon snapshot, enforcing the same bound even for an untrusted peer.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn restore(state: Option<State>) -> Self {
        let State {
            first_line,
            mut commands,
        } = state.unwrap_or_default();
        if commands.len() > COMMAND_LIMIT {
            commands.drain(..commands.len() - COMMAND_LIMIT);
        }
        Self {
            first_line,
            commands: commands.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retty_vt::Parser;

    #[test]
    fn records_all_boundaries_and_exit_status() {
        let mut parser = Parser::new(4.try_into().unwrap(), 20.try_into().unwrap(), 10);
        let mut commands = Commands::default();
        commands.osc(parser.screen(), &[b"133", b"A"]);
        parser.process(b"prompt$ ");
        commands.osc(parser.screen(), &[b"133", b"B"]);
        parser.process(b"command\r\n");
        commands.osc(parser.screen(), &[b"133", b"C"]);
        parser.process(b"ok\r\n");
        commands.osc(parser.screen(), &[b"133", b"D", b"7"]);

        let state = commands.state().unwrap();
        assert_eq!(state.first_line, 0);
        assert_eq!(state.commands.len(), 1);
        let command = state.commands[0];
        assert_eq!(command.prompt, Position { line: 0, column: 0 });
        assert_eq!(command.input, Some(Position { line: 0, column: 8 }));
        assert_eq!(command.output, Some(Position { line: 1, column: 0 }));
        assert_eq!(command.end, Some(Position { line: 2, column: 0 }));
        assert_eq!(command.exit_code, Some(7));
    }

    #[test]
    fn handles_incomplete_malformed_and_alternate_screen_markers() {
        let mut parser = Parser::new(4.try_into().unwrap(), 20.try_into().unwrap(), 10);
        let mut commands = Commands::default();
        commands.osc(parser.screen(), &[b"133", b"D", b"9"]);
        assert!(commands.state().is_none(), "an orphan D is not a command");
        commands.osc(parser.screen(), &[b"133", b"A"]);
        commands.osc(parser.screen(), &[b"133", b"B"]);
        commands.osc(parser.screen(), &[b"133", b"B"]);
        commands.osc(parser.screen(), &[b"133", b"C"]);
        commands.osc(parser.screen(), &[b"133", b"D", b"not-a-number"]);
        let command = commands.state().unwrap().commands[0];
        assert!(command.end.is_some());
        assert_eq!(command.exit_code, None);
        commands.osc(parser.screen(), &[b"133", b"D", b"3"]);
        assert_eq!(commands.state().unwrap().commands[0].exit_code, None);

        commands.osc(parser.screen(), &[b"133", b"A"]);
        parser.process(b"\x1b[?1049h");
        commands.osc(parser.screen(), &[b"133", b"A"]);
        assert_eq!(commands.state().unwrap().commands.len(), 2);
    }

    #[test]
    fn clearing_history_preserves_visible_boundary_positions() {
        let mut parser = Parser::new(2.try_into().unwrap(), 20.try_into().unwrap(), 3);
        parser.process(b"zero\r\none\r\ntwo\r\nthree");
        assert!(parser.screen().scrollback_len() > 0);
        let mut commands = Commands::default();
        commands.osc(parser.screen(), &[b"133", b"A"]);
        let prompt = commands.state().unwrap().commands[0].prompt;

        commands.clear_history(parser.screen());
        parser.screen_mut().clear_scrollback();
        commands.osc(parser.screen(), &[b"133", b"B"]);

        let command = commands.state().unwrap().commands[0];
        assert_eq!(command.input, Some(prompt));
    }

    #[test]
    fn history_origin_and_storage_stay_bounded() {
        let parser = Parser::new(4.try_into().unwrap(), 20.try_into().unwrap(), 10);
        let mut commands = Commands::default();
        for code in 0..=COMMAND_LIMIT as u32 {
            commands.osc(parser.screen(), &[b"133", b"A"]);
            commands.osc(
                parser.screen(),
                &[b"133", b"D", code.to_string().as_bytes()],
            );
        }
        let state = commands.state().unwrap();
        assert_eq!(state.commands.len(), COMMAND_LIMIT);
        assert_eq!(state.commands[0].exit_code, Some(1));
        assert_eq!(
            state.commands[COMMAND_LIMIT - 1].exit_code,
            Some(COMMAND_LIMIT as u32)
        );

        let restored = Commands::restore(Some(State {
            first_line: 50,
            commands: vec![state.commands[0]; COMMAND_LIMIT + 20],
        }));
        let restored = restored.state().unwrap();
        assert_eq!(restored.first_line, 50);
        assert_eq!(restored.commands.len(), COMMAND_LIMIT);

        commands.scroll(true);
        assert_eq!(commands.state().unwrap().first_line, 0);
        commands.scroll(false);
        assert_eq!(commands.state().unwrap().first_line, 1);
    }
}
