//! OSC 133 command-block navigation and copying.
//!
//! The daemon retains markers, not command text. This module resolves those markers against the
//! currently retained screen and never infers a boundary from a prompt. Positions stay absolute
//! until extraction so scrolling and reattachment cannot silently select a different command.
use rune::{KeyEvent, Tx};

use crate::app::{AppState, Panel};
use crate::shell::{Command, Position, State};

pub type TextRange = ((usize, u16), (usize, u16));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Previous,
    Next,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyKind {
    Command,
    Output,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Navigate(Direction),
    Copy(CopyKind),
}

/// Application chords are claimed before terminal key encoding, including Ctrl+Alt on Linux.
#[cfg(test)]
pub fn shortcut(event: &KeyEvent) -> Option<Action> {
    shortcut_with(event, &std::collections::BTreeMap::new())
}

pub fn shortcut_with(
    event: &KeyEvent,
    overrides: &std::collections::BTreeMap<
        crate::shortcuts::ShortcutAction,
        crate::shortcuts::KeyBinding,
    >,
) -> Option<Action> {
    use crate::shortcuts::ShortcutAction;
    match crate::shortcuts::match_action(
        overrides,
        event,
        &[
            ShortcutAction::CommandPrev,
            ShortcutAction::CommandNext,
            ShortcutAction::CopyCommand,
            ShortcutAction::CopyOutput,
        ],
    )? {
        ShortcutAction::CommandPrev => Some(Action::Navigate(Direction::Previous)),
        ShortcutAction::CommandNext => Some(Action::Navigate(Direction::Next)),
        ShortcutAction::CopyCommand => Some(Action::Copy(CopyKind::Command)),
        ShortcutAction::CopyOutput => Some(Action::Copy(CopyKind::Output)),
        _ => None,
    }
}

/// Stable identity while OSC 133;D adds an exit status to a running command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockId {
    generation: u64,
    prompt: Position,
    input: Option<Position>,
    output: Option<Position>,
}

impl BlockId {
    fn of(command: &Command, generation: u64) -> Self {
        Self {
            generation,
            prompt: command.prompt,
            input: command.input,
            output: command.output,
        }
    }

    fn matches(self, command: &Command, generation: u64) -> bool {
        self == Self::of(command, generation)
    }
}

/// A command snapshot and the dimensions needed to validate its absolute positions.
#[derive(Clone, Debug)]
pub struct View {
    state: State,
    retained_rows: usize,
    cols: u16,
    generation: u64,
}

impl View {
    #[cfg(test)]
    pub fn new(state: State, retained_rows: usize, cols: u16) -> Self {
        Self::at_generation(state, retained_rows, cols, 0)
    }

    pub fn at_generation(state: State, retained_rows: usize, cols: u16, generation: u64) -> Self {
        Self {
            state,
            retained_rows,
            cols,
            generation,
        }
    }

    fn local_line(&self, line: u64) -> Option<usize> {
        let relative = line.checked_sub(self.state.first_line)?;
        let relative = usize::try_from(relative).ok()?;
        (relative < self.retained_rows).then_some(relative)
    }

    fn marker(&self, position: Position) -> bool {
        position.column < self.cols && self.local_line(position.line).is_some()
    }

    fn navigable(command: &Command) -> bool {
        // B alone is text still being edited, not an executed command block.
        command.output.is_some() || command.end.is_some()
    }

    fn find(&self, id: BlockId) -> Option<Command> {
        self.state
            .commands
            .iter()
            .rev()
            .find(|command| {
                id.matches(command, self.generation)
                    && Self::navigable(command)
                    && self.marker(command.prompt)
            })
            .copied()
    }

    /// The explicitly selected block, or the newest command that has started executing.
    /// An evicted selection never falls back to a different command.
    pub fn target(&self, selected: Option<BlockId>) -> Option<Command> {
        if let Some(selected) = selected {
            return self.find(selected);
        }
        self.state
            .commands
            .iter()
            .rev()
            .find(|command| Self::navigable(command) && self.marker(command.prompt))
            .copied()
    }

    pub fn id(&self, command: &Command) -> BlockId {
        BlockId::of(command, self.generation)
    }

    fn candidate(&self, index: usize) -> Option<Command> {
        self.state
            .commands
            .get(index)
            .filter(|command| Self::navigable(command) && self.marker(command.prompt))
            .copied()
    }

    /// Previous initially means the newest executed block, not a fresh prompt. Next requires an
    /// explicit selection and never wraps around or guesses from text.
    pub fn navigate(&self, selected: Option<BlockId>, direction: Direction) -> Option<Command> {
        let current = selected.and_then(|id| {
            self.state.commands.iter().rposition(|command| {
                id.matches(command, self.generation) && self.candidate_from_ref(command)
            })
        });
        let index = match (current, direction) {
            (Some(index), Direction::Previous) => {
                return (0..index).rev().find_map(|index| self.candidate(index));
            }
            (Some(index), Direction::Next) => {
                return (index + 1..self.state.commands.len()).find_map(|i| self.candidate(i));
            }
            (None, Direction::Next) => return None,
            (None, Direction::Previous) => self
                .state
                .commands
                .iter()
                .rposition(|command| self.candidate_from_ref(command))?,
        };
        self.candidate(index)
    }

    fn candidate_from_ref(&self, command: &Command) -> bool {
        Self::navigable(command) && self.marker(command.prompt)
    }

    fn ordered(&self, start: Position, end: Position) -> bool {
        self.marker(start)
            && self.marker(end)
            && (start.line, start.column) <= (end.line, end.column)
    }

    /// Convert an inclusive start and exclusive end to inclusive terminal coordinates.
    /// `None` inside the outer `Some` is a reliable, empty range (not a missing marker).
    fn exclusive(start: Position, end: Position) -> Option<Position> {
        if start == end {
            return None;
        }
        if start.line == end.line {
            return Some(Position {
                line: end.line,
                column: end.column.checked_sub(1)?,
            });
        }
        if end.column == 0 {
            Some(Position {
                line: end.line.checked_sub(1)?,
                column: u16::MAX,
            })
        } else {
            Some(Position {
                line: end.line,
                column: end.column - 1,
            })
        }
    }

    /// Full command text is B..C; full output is C..D. Running output and missing markers are
    /// deliberately unavailable rather than clipped at the cursor or the next prompt.
    pub fn copy_range(&self, command: &Command, kind: CopyKind) -> Option<Option<TextRange>> {
        if !self.marker(command.prompt) || !Self::navigable(command) {
            return None;
        }
        let (start, end) = match kind {
            CopyKind::Command => (command.input?, command.output?),
            CopyKind::Output => (command.output?, command.end?),
        };
        if !self.ordered(command.prompt, start) || !self.ordered(start, end) {
            return None;
        }
        Some(Self::exclusive(start, end).map(|end| {
            (
                (self.local_line(start.line).unwrap(), start.column),
                (self.local_line(end.line).unwrap(), end.column),
            )
        }))
    }

    /// Highlight only through the last emitted marker. An empty block still marks its prompt.
    pub fn region(&self, command: &Command) -> Option<(Position, Position)> {
        if !self.marker(command.prompt) || !Self::navigable(command) {
            return None;
        }
        let end = command.end.or(command.output).or(command.input)?;
        if !self.ordered(command.prompt, end) {
            return None;
        }
        Some((
            command.prompt,
            Self::exclusive(command.prompt, end).unwrap_or(command.prompt),
        ))
    }

    pub fn local_region(&self, region: (Position, Position)) -> Option<TextRange> {
        Some((
            (self.local_line(region.0.line)?, region.0.column),
            (self.local_line(region.1.line)?, region.1.column),
        ))
    }

    pub fn read(&self, screen: &retty_vt::Screen, range: Option<TextRange>) -> String {
        range.map_or_else(String::new, |range| {
            screen.history_text(Some(range), true).join("\n")
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Flash {
    pub(crate) id: usize,
    region: (Position, Position),
    pub(crate) until: f64,
}

impl AppState {
    fn selected_command(&self, id: usize) -> Option<BlockId> {
        self.command_selection.get(&id).copied()
    }

    pub fn command_target(&self, id: usize) -> Option<(View, Command)> {
        let view = self.session(id)?.command_view()?;
        let command = view.target(self.selected_command(id))?;
        Some((view, command))
    }

    pub fn command_available(&self, id: usize, action: Action) -> bool {
        let Some(session) = self.session(id) else {
            return false;
        };
        let Some(view) = session.command_view() else {
            return false;
        };
        match action {
            Action::Navigate(direction) => view
                .navigate(self.selected_command(id), direction)
                .is_some(),
            Action::Copy(kind) => view
                .target(self.selected_command(id))
                .and_then(|command| view.copy_range(&command, kind))
                .is_some(),
        }
    }

    pub fn has_any_command_block(&self, id: usize) -> bool {
        self.command_available(id, Action::Navigate(Direction::Previous))
            || self.command_available(id, Action::Navigate(Direction::Next))
            || self.command_available(id, Action::Copy(CopyKind::Command))
            || self.command_available(id, Action::Copy(CopyKind::Output))
    }

    pub fn open_command_menu(&mut self, id: usize, x: f32, y: f32) {
        if self.session(id).is_none() {
            return;
        }
        self.begin_panel();
        self.panel = Panel::CommandMenu { id, x, y };
        self.focus_form = false;
    }

    pub fn command_action(&mut self, id: usize, action: Action, tx: &mut Tx) {
        match action {
            Action::Navigate(direction) => self.navigate_command(id, direction, tx),
            Action::Copy(kind) => self.copy_command(id, kind, tx),
        }
    }

    fn navigate_command(&mut self, id: usize, direction: Direction, tx: &mut Tx) {
        let Some(session) = self.session(id) else {
            return;
        };
        let Some(view) = session.command_view() else {
            return;
        };
        let Some(command) = view.navigate(self.selected_command(id), direction) else {
            return;
        };
        let Some(region) = view.region(&command) else {
            return;
        };
        let Some(line) = view.local_line(command.prompt.line) else {
            return;
        };
        if let Some(session) = self.session_mut(id) {
            // Scrolling changes only the viewport, never the shell input or cursor.
            session.reveal_line(line);
        }
        self.command_selection.insert(id, view.id(&command));
        self.command_flash = Some(Flash {
            id,
            region,
            until: tx.clock() + 0.7,
        });
    }

    fn copy_command(&mut self, id: usize, kind: CopyKind, tx: &mut Tx) {
        let Some((view, command)) = self.command_target(id) else {
            return;
        };
        let Some(range) = view.copy_range(&command, kind) else {
            return;
        };
        // Empty input/output is reliable and must not turn into an unrestricted history request.
        let Some(range) = range else {
            tx.copy(String::new());
            self.acknowledge(match kind {
                CopyKind::Command => tr!("commands.copiedCommand"),
                CopyKind::Output => tr!("commands.copiedOutput"),
            });
            return;
        };
        #[cfg(unix)]
        if self
            .session(id)
            .is_some_and(|session| session.daemon().is_some())
        {
            self.request_text(
                id,
                crate::history::Action::Block {
                    command,
                    kind,
                    range,
                },
            );
            return;
        }
        let Some(text) = self
            .session(id)
            .and_then(|session| session.command_text(Some(range)))
        else {
            return;
        };
        tx.copy(text);
        self.acknowledge(match kind {
            CopyKind::Command => tr!("commands.copiedCommand"),
            CopyKind::Output => tr!("commands.copiedOutput"),
        });
    }

    pub fn command_flash_in_view(&self, id: usize) -> Option<((i32, u16), (i32, u16))> {
        let flash = self.command_flash.filter(|flash| flash.id == id)?;
        let session = self.session(id)?;
        let view = session.command_view()?;
        let ((start_line, start_col), (end_line, end_col)) = view.local_region(flash.region)?;
        let top = session.top_line();
        let row =
            |line: usize| (line as i64 - top as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        Some(((row(start_line), start_col), (row(end_line), end_col)))
    }

    pub(super) fn expire_command_flash(&mut self, clock: f64) -> Option<f64> {
        let flash = self.command_flash?;
        if clock >= flash.until {
            self.command_flash = None;
            None
        } else {
            Some(flash.until)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retty_vt::Parser;
    use rune::Mods;

    fn position(line: u64, column: u16) -> Position {
        Position { line, column }
    }

    fn command(prompt: u64, input: u16, output: u64, end: Option<u64>) -> Command {
        Command {
            prompt: position(prompt, 0),
            input: Some(position(prompt, input)),
            output: Some(position(output, 0)),
            end: end.map(|line| position(line, 0)),
            exit_code: None,
        }
    }

    fn view(commands: Vec<Command>, first_line: u64, rows: usize) -> View {
        View::new(
            State {
                first_line,
                commands,
            },
            rows,
            80,
        )
    }

    #[test]
    fn navigation_skips_fresh_prompts_and_evicted_commands() {
        let first = command(1, 2, 2, Some(3));
        let second = command(4, 2, 5, Some(6));
        let fresh = Command {
            prompt: position(7, 0),
            input: None,
            output: None,
            end: None,
            exit_code: None,
        };
        let view = view(vec![first, second, fresh], 2, 8);
        assert_eq!(view.target(None), Some(second));
        assert_eq!(view.navigate(None, Direction::Previous), Some(second));
        assert_eq!(view.navigate(None, Direction::Next), None);

        let selected = view.id(&second);
        assert_eq!(
            view.navigate(Some(selected), Direction::Previous),
            None,
            "the first block was evicted, so there is no older valid target"
        );
        let selected = view.id(&first);
        assert_eq!(view.target(Some(selected)), None);
        assert_eq!(
            view.navigate(Some(selected), Direction::Previous),
            Some(second)
        );
    }

    #[test]
    fn missing_and_running_markers_disable_only_unreliable_copies() {
        let mut running = command(1, 2, 2, None);
        let view = view(vec![running], 0, 5);
        assert!(view.copy_range(&running, CopyKind::Command).is_some());
        assert_eq!(view.copy_range(&running, CopyKind::Output), None);

        running.output = None;
        assert_eq!(view.copy_range(&running, CopyKind::Command), None);
        assert_eq!(view.copy_range(&running, CopyKind::Output), None);

        let output_only = Command {
            input: None,
            output: Some(position(2, 0)),
            end: Some(position(3, 0)),
            ..running
        };
        assert_eq!(view.copy_range(&output_only, CopyKind::Command), None);
        assert!(view.copy_range(&output_only, CopyKind::Output).is_some());
    }

    #[test]
    fn invalid_order_and_partially_evicted_ranges_are_not_clipped() {
        let mut invalid = command(2, 3, 3, Some(4));
        invalid.output = Some(position(1, 0));
        let view = view(vec![invalid], 0, 5);
        assert_eq!(view.copy_range(&invalid, CopyKind::Command), None);
        assert_eq!(view.copy_range(&invalid, CopyKind::Output), None);

        let valid = command(2, 3, 3, Some(4));
        let evicted = self::tests::view(vec![valid], 3, 3);
        assert_eq!(evicted.copy_range(&valid, CopyKind::Command), None);
        assert_eq!(evicted.target(None), None);
    }

    #[test]
    fn reflow_generation_invalidates_an_old_selection_even_at_the_same_coordinates() {
        let command = command(2, 3, 3, Some(4));
        let before = View::at_generation(
            State {
                first_line: 0,
                commands: vec![command],
            },
            5,
            80,
            7,
        );
        let selected = before.id(&command);
        let after = View::at_generation(before.state.clone(), 5, 80, 8);
        assert_eq!(before.target(Some(selected)), Some(command));
        assert_eq!(after.target(Some(selected)), None);
        assert_eq!(after.target(None), Some(command));
    }

    #[test]
    fn logical_copy_preserves_hard_lines_and_joins_soft_wraps_without_prompts_or_ansi() {
        let mut parser = Parser::new(30.try_into().unwrap(), 24.try_into().unwrap(), 100);
        let mut shell = crate::shell::Commands::default();
        let long_url = format!("https://example.test/{}", "x".repeat(55));

        for (input, output, status) in [
            ("printf 'first\\nsecond\\n'", "first\r\nsecond\r\n", "0"),
            ("true", "", "9"),
            ("printf color", "\x1b[31mred\x1b[0m\r\n", "0"),
        ] {
            shell.osc(parser.screen(), &[b"133", b"A"]);
            parser.process(b"$ ");
            shell.osc(parser.screen(), &[b"133", b"B"]);
            parser.process(input.as_bytes());
            parser.process(b"\r\n");
            shell.osc(parser.screen(), &[b"133", b"C"]);
            parser.process(output.as_bytes());
            shell.osc(parser.screen(), &[b"133", b"D", status.as_bytes()]);
        }
        shell.osc(parser.screen(), &[b"133", b"A"]);
        parser.process(b"$ ");
        shell.osc(parser.screen(), &[b"133", b"B"]);
        parser.process(long_url.as_bytes());
        parser.process(b"\r\n");
        shell.osc(parser.screen(), &[b"133", b"C"]);
        parser.process(format!("{long_url}\r\nnext").as_bytes());
        shell.osc(parser.screen(), &[b"133", b"D", b"0"]);

        let state = shell.state().unwrap();
        let view = View::new(
            state,
            parser.screen().scrollback_len() + usize::from(parser.screen().size().0.get()),
            parser.screen().size().1.get(),
        );
        let first = view.state.commands[0];
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(&first, CopyKind::Command).unwrap()
            ),
            "printf 'first\\nsecond\\n'"
        );
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(&first, CopyKind::Output).unwrap()
            ),
            "first\nsecond"
        );
        assert_eq!(first.exit_code, Some(0));

        let empty = view.state.commands[1];
        assert_eq!(empty.exit_code, Some(9));
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(&empty, CopyKind::Output).unwrap()
            ),
            ""
        );
        let colored = view.state.commands[2];
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(&colored, CopyKind::Output).unwrap()
            ),
            "red"
        );
        let url = view.state.commands[3];
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(&url, CopyKind::Command).unwrap()
            ),
            long_url
        );
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(&url, CopyKind::Output).unwrap()
            ),
            format!("{long_url}\nnext")
        );
    }

    #[test]
    fn multiline_input_keeps_its_hard_newline() {
        let mut parser = Parser::new(6.try_into().unwrap(), 30.try_into().unwrap(), 0);
        let mut shell = crate::shell::Commands::default();
        shell.osc(parser.screen(), &[b"133", b"A"]);
        parser.process(b"$ ");
        shell.osc(parser.screen(), &[b"133", b"B"]);
        parser.process(b"printf 'one\r\ntwo'\r\n");
        shell.osc(parser.screen(), &[b"133", b"C"]);
        parser.process(b"one\r\ntwo");
        shell.osc(parser.screen(), &[b"133", b"D", b"0"]);
        let state = shell.state().unwrap();
        let view = View::new(state.clone(), 6, 30);
        let command = &state.commands[0];
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(command, CopyKind::Command).unwrap()
            ),
            "printf 'one\ntwo'"
        );
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(command, CopyKind::Output).unwrap()
            ),
            "one\ntwo"
        );
    }

    #[test]
    fn nonzero_column_end_includes_the_last_unterminated_line() {
        let mut parser = Parser::new(5.try_into().unwrap(), 20.try_into().unwrap(), 0);
        let mut shell = crate::shell::Commands::default();
        shell.osc(parser.screen(), &[b"133", b"A"]);
        parser.process(b"$ ");
        shell.osc(parser.screen(), &[b"133", b"B"]);
        parser.process(b"printf x\r\n");
        shell.osc(parser.screen(), &[b"133", b"C"]);
        parser.process(b"first\r\nlast");
        shell.osc(parser.screen(), &[b"133", b"D", b"0"]);
        let state = shell.state().unwrap();
        let view = View::new(state.clone(), 5, 20);
        assert_eq!(
            view.read(
                parser.screen(),
                view.copy_range(&state.commands[0], CopyKind::Output)
                    .unwrap()
            ),
            "first\nlast"
        );
    }

    #[test]
    fn command_shortcuts_are_platform_scoped_and_do_not_steal_plain_arrows() {
        use rune::Key;
        assert_eq!(shortcut(&KeyEvent::from(Key::Up)), None);
        let mods = if cfg!(target_os = "macos") {
            Mods::CMD
        } else {
            Mods::CTRL | Mods::ALT
        };
        assert_eq!(
            shortcut(&KeyEvent { key: Key::Up, mods }),
            Some(Action::Navigate(Direction::Previous))
        );
        let copy_mods = if cfg!(target_os = "macos") {
            Mods::CMD | Mods::ALT | Mods::SHIFT
        } else {
            Mods::CTRL | Mods::ALT | Mods::SHIFT
        };
        assert_eq!(
            shortcut(&KeyEvent {
                key: Key::Command('c'),
                mods: copy_mods,
            }),
            Some(Action::Copy(CopyKind::Command))
        );
        assert_eq!(
            shortcut(&KeyEvent {
                key: Key::Command('o'),
                mods: copy_mods,
            }),
            Some(Action::Copy(CopyKind::Output))
        );
    }

    #[test]
    fn menu_state_is_conservative_without_a_selected_command() {
        let state = AppState::with_config(crate::config::AppConfig::default());
        let id = 41;
        assert!(!state.command_available(id, Action::Navigate(Direction::Previous)));
        assert!(!state.command_available(id, Action::Copy(CopyKind::Output)));
    }
}
