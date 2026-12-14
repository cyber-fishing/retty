//! Terminal keys, shortcuts, IME composition and paste confirmation.
use super::*;
use rune::ClipboardContent;

impl AppState {
    pub(crate) fn can_paste(&self, id: usize) -> bool {
        self.closing.is_none()
            && matches!(self.panel, Panel::None)
            && !self.tools_open
            && self.search.is_none()
            && self.renaming.is_none()
            && self.pending_paste.is_none()
            && self.focused_id() == Some(id)
            && self.session(id).is_some_and(|s| s.alive())
    }

    pub fn paste_clipboard(&mut self, id: usize, content: &ClipboardContent) {
        if !self.can_paste(id) {
            return;
        }
        #[cfg(unix)]
        if let Some(payload) = crate::paste::Payload::from_clipboard(content) {
            if self.uploading.contains(&id) {
                self.acknowledge(tr!("paste.busy"));
                return;
            }
            let Some(session) = self.session(id) else {
                return;
            };
            let target = if session.is_remote() {
                let Some(machine) = self
                    .config
                    .page(&session.page_id)
                    .and_then(|p| self.config.machine(&p.machine_id))
                else {
                    return;
                };
                if !session.hosted_remote {
                    self.warn(tr!("paste.cacheNeedsDaemon"));
                    return;
                }
                match crate::upload::Target::new(machine, self.hosts.control(&machine.id)) {
                    Ok(target) => Some(target),
                    Err(error) => {
                        self.warn(error);
                        return;
                    }
                }
            } else {
                None
            };
            let version = session.input_version();
            self.deferred.remove(&id);
            let sender = self.paste_tx.clone();
            let wake = self.wake.clone();
            self.uploading.insert(id);
            if let Err(e) = std::thread::Builder::new()
                .name("retty-paste".into())
                .spawn(move || {
                    let _ = sender.send((id, version, payload.prepare(target)));
                    crate::terminal::wake(&wake);
                })
            {
                self.uploading.remove(&id);
                self.warn(tr!("paste.cacheFailed", error = e));
            }
            return;
        }
        self.paste_for(id, content.text());
    }

    /// Handles a key pressed in a terminal pane. Returns whether it was consumed.
    pub fn pane_key(&mut self, event: &KeyEvent) -> bool {
        if self.closing.is_some() {
            return true;
        }
        if self.paste_key(event) {
            return true;
        }
        if self.tools_open || !matches!(self.panel, Panel::None) {
            return false;
        }
        // Focus can move several times before the next layout/focus transaction.
        // Key events must follow the selected session, including during a zoom.
        let slot = self.focused_slot();
        let Some(id) = self.focused_id() else {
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
        // Enhanced-input TUIs use Shift+Up/Down to navigate or select.
        // Keep Shift+PageUp/PageDown available for scrollback.
        if mods.shift && !mods.cmd && !mods.ctrl {
            let page = i32::from(
                self.grid
                    .get(slot)
                    .unwrap_or(&self.grid[0])
                    .0
                    .saturating_sub(1)
                    .max(1),
            );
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
                && (matches!(event.key, Key::PageUp | Key::PageDown)
                    || (session.screen().keyboard_flags() == 0
                        && session.screen().modify_other_keys() == 0))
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
        if text.is_empty() || !self.can_paste(id) {
            return;
        }
        let Some(session) = self.session(id) else {
            return;
        };
        if self.config.confirm_paste
            && text.contains(['\r', '\n'])
            && !session.screen().bracketed_paste()
        {
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            let preview = text
                .lines()
                .take(4)
                .map(|line| {
                    line.chars()
                        .take(100)
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect::<String>()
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
        if self.pending_paste.is_some() || self.closing.is_some() {
            return true;
        }
        if self.tools_open
            || !matches!(self.panel, Panel::None)
            || self.search.is_some()
            || self.renaming.is_some()
        {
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

    /// Application shortcuts, reached when the terminal didn't consume the key.
    pub fn shortcut(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.paste_key(event) {
            return true;
        }
        if self.confirming_removal() {
            if event.key == Key::Escape || event.is_command('w') {
                self.back();
            }
            return true;
        }
        if self.tools_open {
            if event.key == Key::Escape || event.is_command('b') || event.is_command('w') {
                self.toggle_tools();
                return true;
            }
            if event.is_command(',') {
                self.open_settings();
                return true;
            }
            return false;
        }
        #[cfg(unix)]
        if matches!(self.panel, Panel::Inbox) {
            if event.key == Key::Escape || event.is_command('w') {
                self.back();
                return true;
            }
            if event.is_command('f')
                && !(self.inbox.entries.is_empty() && self.inbox.sent.is_empty())
            {
                if self.inbox.filter == crate::inbox::Filter::Servers {
                    self.inbox.select(crate::inbox::Filter::All);
                }
                self.inbox.search_open = true;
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
        if let Panel::Split(draft) = &mut self.panel {
            if event.key == Key::Enter {
                self.apply_split();
                return true;
            }
            if let Key::Text(text) = &event.key
                && event.mods == rune::Mods::NONE
                && let [digit @ b'1'..=b'9'] = text.as_bytes()
            {
                if let Some(&choice) = draft.options.get(usize::from(*digit - b'1')) {
                    draft.toggle(choice);
                    tx.scroll_into_view(choice.picker_key());
                }
                return true;
            }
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
            self.open_split();
        } else if event.is_command('n') {
            let machine = self.config.active_page().machine_id.clone();
            self.new_page(&machine);
        } else if event.is_command('b') {
            if shift {
                self.toggle_tools();
                return true;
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
            if shift {
                self.clear_history();
            } else {
                self.open_switcher();
            }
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
                tx.read_clipboard(move |s: &mut AppState, data, _| s.paste_clipboard(id, data));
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
