//! Terminal keys, shortcuts, IME composition and paste confirmation.
use super::*;

impl AppState {
    /// Handles a key pressed in a terminal pane. Returns whether it was consumed.
    pub fn pane_key(&mut self, slot: usize, event: &KeyEvent) -> bool {
        if self.paste_key(event) {
            return true;
        }
        let (primary, secondary) = self.visible();
        let Some(id) = (if slot == 0 { primary } else { secondary }) else {
            return false;
        };
        let mods = event.mods;
        if self.pane_navigation(event) {
            return true;
        }
        if !cfg!(target_os = "macos")
            && mods.ctrl
            && mods.cmd
            && ((mods.shift && matches!(event.key, Key::Command(_))) || event.is_command(','))
        {
            return false;
        }
        // History scrolling stays in the app.
        if mods.shift && !mods.cmd && !mods.ctrl {
            let page = i32::from(self.grid[slot.min(1)].0.saturating_sub(1).max(1));
            let delta = match event.key {
                Key::PageUp => Some(page),
                Key::PageDown => Some(-page),
                Key::Up => Some(1),
                Key::Down => Some(-1),
                _ => None,
            };
            if let Some(delta) = delta
                && let Some(session) = self.session_mut(id)
                && !session.screen().alternate_screen()
            {
                session.scroll_by(delta as isize);
                return true;
            }
        }
        let Some(session) = self.session(id) else {
            return false;
        };
        if matches!(session.status(), SessionStatus::Connecting(_)) {
            return false;
        }
        if !session.alive() {
            if mods.cmd || mods.ctrl {
                return false;
            }
            match &event.key {
                Key::Enter => self.close_terminal(id),
                Key::Text(text) if text.eq_ignore_ascii_case("r") => self.restart_terminal(id),
                _ => return false,
            }
            return true;
        }
        let Some(bytes) = encode_key(event, KeyModes::of(session.screen())) else {
            return false;
        };
        let scrolled = session.scroll_offset() > 0;
        self.selections.remove(&id);
        if scrolled && let Some(session) = self.session_mut(id) {
            session.scroll_to(0);
        }
        if let Some(session) = self.session(id) {
            session.send(bytes);
        }
        true
    }

    pub fn paste_for(&mut self, id: usize, text: &str) {
        if text.is_empty()
            || !matches!(self.panel, Panel::None)
            || self.search.is_some()
            || self.renaming.is_some()
        {
            return;
        }
        let Some(session) = self.session(id).filter(|s| s.alive()) else {
            return;
        };
        if self.pending_paste.is_some() || self.focused_id() != Some(id) {
            return;
        }
        if self.config.confirm_paste
            && text.contains(['\r', '\n'])
            && !session.screen().bracketed_paste()
        {
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            let preview = text
                .chars()
                .take(90)
                .map(|c| match c {
                    '\n' => '↵',
                    c if c.is_control() => ' ',
                    c => c,
                })
                .collect();
            self.pending_paste = Some(PendingPaste {
                id,
                preview,
                lines: text.lines().count(),
                text,
            });
            self.preedit.clear();
            return;
        }
        self.paste_into(id, text);
    }

    fn paste_into(&mut self, id: usize, text: &str) {
        if self.focused_id() != Some(id) {
            return;
        }
        self.selections.remove(&id);
        if let Some(session) = self.session_mut(id).filter(|s| s.alive()) {
            if session.scroll_offset() > 0 {
                session.scroll_to(0);
            }
            session.paste(text);
        }
    }

    pub fn finish_paste(&mut self, accept: bool) {
        if let Some(paste) = self.pending_paste.take()
            && accept
        {
            self.paste_into(paste.id, &paste.text);
        }
        self.focus_requested = true;
    }

    fn paste_key(&mut self, event: &KeyEvent) -> bool {
        if self.pending_paste.is_none() {
            return false;
        }
        if event.key == Key::Escape {
            self.finish_paste(false);
        } else if event.key == Key::Enter && (event.mods.cmd || event.mods.ctrl) {
            self.finish_paste(true);
        }
        // An accidental Enter or continued typing must not go to the shell.
        true
    }

    /// Input-method events for the focused terminal.
    pub fn ime(&mut self, event: &rune::Ime) -> bool {
        if self.pending_paste.is_some() {
            return true;
        }
        if !matches!(self.panel, Panel::None) || self.search.is_some() || self.renaming.is_some() {
            return false;
        }
        match event {
            rune::Ime::Preedit(text, ..) => {
                self.preedit.clone_from(text);
                true
            }
            rune::Ime::Commit(text) => {
                self.preedit.clear();
                if let Some(id) = self.focused_id() {
                    self.selections.remove(&id);
                    if let Some(session) = self.session_mut(id) {
                        session.scroll_to(0);
                        session.send(text.as_bytes().to_vec());
                    }
                }
                true
            }
            rune::Ime::Disabled => {
                self.preedit.clear();
                true
            }
            _ => false,
        }
    }

    /// The pane clicked or focused by the user.
    pub fn focus_slot(&mut self, slot: usize) {
        // When narrow the right-hand terminal occupies slot zero; clicking it keeps focus.
        let secondary = if self.split_visible() {
            slot == 1
        } else {
            self.focus_secondary && self.active_view().secondary.is_some()
        };
        if self.focus_secondary != secondary {
            self.focus_secondary = secondary;
            self.preedit.clear();
            self.save();
        }
    }

    /// Shift + the platform command modifier + an arrow moves between panes.
    /// Plain arrows and Ctrl+arrows are reserved for line editing and TUIs.
    fn pane_navigation(&mut self, event: &KeyEvent) -> bool {
        let right = match event.key {
            Key::Left => false,
            Key::Right => true,
            _ => return false,
        };
        if !event.mods.cmd || !event.mods.shift || self.active_view().secondary.is_none() {
            return false;
        }
        if event.mods.alt {
            let view = self.pages.get_mut(&self.config.active_page_id).unwrap();
            let ratio = view.split_percent.unwrap_or(50);
            view.split_percent = Some(if right {
                (ratio + 5).min(70)
            } else {
                ratio.saturating_sub(5).max(30)
            });
        } else {
            self.focus_secondary = right;
            self.preedit.clear();
            self.focus_requested = true;
        }
        self.save();
        true
    }

    /// Application shortcuts, reached when the terminal didn't consume the key.
    pub fn shortcut(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.paste_key(event) {
            return true;
        }
        #[cfg(unix)]
        if matches!(self.panel, Panel::Inbox) {
            if (event.key == Key::Escape || event.is_command('w'))
                && self.inbox.preview.take().is_some()
            {
                return true;
            }
            if event.key == Key::Escape && self.inbox.confirm_remove.take().is_some() {
                return true;
            }
            if event.is_command('f') && !self.inbox.entries.is_empty() {
                self.inbox.preview = None;
                if self.inbox.filter == crate::inbox::Filter::Servers {
                    self.inbox.select(crate::inbox::Filter::All);
                }
                tx.focus("inbox-find", false);
                return true;
            }
        }
        if let Panel::Import(form) = &self.panel
            && event.is_command('f')
            && form.rows.len() >= crate::import::FILTER_AT
        {
            tx.focus("import-filter", false);
            return true;
        }
        if !matches!(self.panel, Panel::None) {
            if event.key == Key::Escape || event.is_command(',') || event.is_command('w') {
                self.dismiss_panel();
            } else if event.is_command('s') || (event.mods.cmd && event.key == Key::Enter) {
                self.submit_form();
            } else {
                return false;
            }
            return true;
        }
        if self.renaming.is_some() || self.search.is_some() && !event.mods.cmd {
            return false;
        }
        if self.search.is_none() && self.pane_navigation(event) {
            return true;
        }
        let linux_shortcut = !cfg!(target_os = "macos") && event.mods.ctrl && event.mods.cmd;
        // Ctrl alone belongs to the foreground application, even with a lost tab or no pane.
        if linux_shortcut && !event.mods.shift && !event.is_command(',') {
            return false;
        }
        let shift = if linux_shortcut {
            event.mods.alt
        } else {
            event.mods.shift
        };
        let alt = event.mods.alt;
        if event.mods.cmd && alt && matches!(event.key, Key::Up | Key::Down) {
            let page = self.active_page_id();
            let delta = if event.key == Key::Up { -1 } else { 1 };
            if self.config.move_page(&page, delta) {
                self.save();
            }
        } else if event.is_command('t') {
            self.add_terminal();
        } else if event.is_command('w') {
            self.close_focused();
        } else if event.is_command('d') {
            if shift {
                self.toggle_right();
            } else {
                self.open_right();
            }
        } else if event.is_command('n') {
            let machine = self.config.active_page().machine_id.clone();
            self.new_page(&machine);
        } else if event.is_command('b') {
            if shift {
                self.tools_open = !self.tools_open;
            } else {
                self.sidebar_open = !self.sidebar_open;
            }
            self.save();
        } else if event.is_command('f') {
            self.open_search(tx);
        } else if event.is_command('g') {
            self.search_step(!shift);
        } else if event.is_command('=') || event.is_command('+') {
            self.zoom(1.0);
        } else if event.is_command('-') {
            self.zoom(-1.0);
        } else if event.is_command('0') {
            self.zoom(0.0);
        } else if event.is_command('k') {
            self.clear_history();
        } else if event.is_command(',') {
            self.open_settings();
        } else if event.is_command('i') && event.mods.shift {
            self.open_inbox();
        } else if event.is_command(']') || (shift && event.is_command('}')) {
            self.cycle_terminal(1);
        } else if event.is_command('[') || (shift && event.is_command('{')) {
            self.cycle_terminal(-1);
        } else if event.is_command('v') && self.search.is_none() {
            // Pin delayed OS reads to the tab that requested the paste.
            if let Some(id) = self.focused_id() {
                tx.read_clipboard(move |s: &mut AppState, data, _| s.paste_for(id, data.text()));
            }
        } else if event.is_command('c') {
            #[cfg(unix)]
            if let Some(id) = self.focused_id() {
                use crate::history::Action;
                if alt && !shift && self.request_text(id, Action::Recent(200)) {
                    return true;
                }
                if !shift
                    && !alt
                    && let Some(sel) = self.selections.get(&id).filter(|sel| !sel.is_empty())
                {
                    let range = sel.range();
                    if let Some(session) = self.session(id)
                        && (range.0.0 < session.top_line()
                            || range.1.0 >= session.top_line() + usize::from(session.size().0))
                        && self.request_text(id, Action::Copy(range))
                    {
                        return true;
                    }
                }
            }
            let text = if linux_shortcut && !alt {
                self.selected_text()
                    .or_else(|| self.focused_session().map(TerminalSession::contents))
            } else if shift {
                self.focused_session().map(TerminalSession::contents)
            } else if alt {
                self.recent_output(200)
            } else {
                self.selected_text()
            };
            match text {
                Some(text) if !text.is_empty() => tx.copy(text),
                _ => return false,
            }
        } else if event.is_command('a') {
            self.select_all();
        } else if let rune::Key::Command(digit @ '1'..='9') = event.key {
            self.activate_index(digit as usize - '1' as usize);
        } else {
            return false;
        }
        true
    }
}
