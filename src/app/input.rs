//! Terminal keys, shortcuts, IME composition and paste confirmation.
use super::*;
use rune::ClipboardContent;

impl AppState {
    /// Read-only projection of all overlapping transient layers into `retty_core::overlay`.
    pub(crate) fn overlay_snapshot(&self) -> crate::core::overlay::OverlaySnapshot {
        use crate::core::overlay::{OverlaySnapshot, PanelLayer};
        let panel = match &self.panel {
            Panel::None => PanelLayer::None,
            Panel::Split(_) => PanelLayer::Split,
            Panel::Switcher { .. } => PanelLayer::Switcher,
            Panel::MachineMenu(_) => PanelLayer::MachineMenu,
            Panel::PageMenu(_) => PanelLayer::PageMenu,
            Panel::CommandMenu { .. } => PanelLayer::CommandMenu,
            Panel::TerminalMenu(_) => PanelLayer::TerminalMenu,
            Panel::RenameTerminal(_) => PanelLayer::RenameTerminal,
            Panel::Machine(_) => PanelLayer::MachineForm,
            Panel::Page(_) => PanelLayer::PageForm,
            Panel::Settings(_) => PanelLayer::Settings,
            Panel::Import(_) => PanelLayer::ImportForm,
        };
        OverlaySnapshot {
            closing: self.closing.is_some(),
            confirm_delete: self.confirm_delete.is_some(),
            pending_paste: self.pending_paste.is_some(),
            pending_file_send: self.pending_file_send.is_some(),
            panel,
            tools_open: self.tools_open,
            search_open: self.search.is_some(),
            renaming: self.renaming.is_some(),
            scratchpad_open: self.scratchpad_open() || self.scratchpad_dock_captures_input(),
            preedit_active: !self.preedit.is_empty(),
        }
    }

    pub(crate) fn can_paste(&self, id: usize) -> bool {
        self.overlay_snapshot().can_paste_to_terminal()
            && self.focused_id() == Some(id)
            && self.session(id).is_some_and(|s| s.alive())
    }

    #[cfg(unix)]
    pub(super) fn start_preparation(
        &mut self,
        id: usize,
        prepare: impl FnOnce(
            Option<crate::upload::Target>,
            &crate::upload::Cancellation,
        ) -> Result<String, String>
        + Send
        + 'static,
    ) {
        let can_paste = self.can_paste(id);
        if !can_paste {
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
        let instance = session.instance();
        let effects = self
            .paste_core
            .step(crate::core::paste_guard::PasteEvent::StartUpload {
                terminal: id,
                session_instance: instance,
                input_version: version,
                can_paste,
            });
        let mut spawn_guard = None;
        for effect in effects {
            if let crate::core::paste_guard::PasteEffect::SpawnUpload { guard } = effect {
                spawn_guard = Some(guard);
            } else {
                self.apply_paste_effects(vec![effect]);
            }
        }
        let Some(guard) = spawn_guard else {
            return;
        };
        let cancel = crate::upload::Cancellation::default();
        self.upload_cancels.insert(id, cancel.clone());
        let sender = self.paste_tx.clone();
        let wake = self.wake.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("retty-paste".into())
            .spawn(move || {
                let result = prepare(target, &cancel);
                let _ = sender.send(crate::file_drop::Completion {
                    terminal: guard.terminal,
                    input_version: guard.input_version,
                    session: guard.session_instance,
                    job: guard.job_id,
                    result,
                });
                crate::terminal::wake(&wake);
            })
        {
            self.upload_cancels.remove(&id);
            let follow = self
                .paste_core
                .step(crate::core::paste_guard::PasteEvent::SpawnFailed {
                    terminal: id,
                    job_id: guard.job_id,
                    error: error.to_string(),
                });
            self.apply_paste_effects(follow);
        }
    }

    #[cfg(unix)]
    pub(crate) fn cancel_upload(&mut self, id: usize) {
        let effects = self
            .paste_core
            .step(crate::core::paste_guard::PasteEvent::CancelUpload { terminal: id });
        self.apply_paste_effects(effects);
    }

    pub fn has_selection(&self, id: usize) -> bool {
        self.selections.get(&id).is_some_and(|sel| !sel.is_empty())
    }

    pub fn copy_selection_of(&mut self, id: usize, tx: &mut Tx) {
        self.activate_terminal(id);
        #[cfg(unix)]
        if let Some(sel) = self.selections.get(&id).filter(|sel| !sel.is_empty()) {
            let range = sel.range();
            if let Some(session) = self.session(id)
                && (range.0.0 < session.top_line()
                    || range.1.0 >= session.top_line() + usize::from(session.size().0))
                && self.request_text(id, crate::history::Action::Copy(range))
            {
                return;
            }
        }
        if let Some(text) = self.selected_text()
            && !text.is_empty()
        {
            tx.copy(text);
            self.acknowledge(tr!("terminal.copied"));
        }
    }

    pub fn copy_screen_of(&mut self, id: usize, tx: &mut Tx) {
        self.activate_terminal(id);
        if let Some(text) = self.session(id).map(TerminalSession::contents)
            && !text.is_empty()
        {
            tx.copy(text);
            self.acknowledge(tr!("terminal.copied"));
        }
    }

    pub fn paste_from_clipboard_into(&mut self, id: usize, tx: &mut Tx) {
        self.activate_terminal(id);
        tx.read_clipboard(move |s: &mut AppState, data, _| s.paste_clipboard(id, data));
    }

    pub fn paste_clipboard(&mut self, id: usize, content: &ClipboardContent) {
        if !self.can_paste(id) {
            return;
        }
        #[cfg(unix)]
        if let Some(payload) = crate::paste::Payload::from_clipboard(content) {
            self.start_preparation(id, move |target, cancel| {
                payload.prepare_cancellable(target, cancel)
            });
            return;
        }
        self.paste_for(id, content.text());
    }

    /// Clears the local marked text and invalidates a delayed OS commit. Rune
    /// owns cancellation of the platform composition itself.
    pub(crate) fn cancel_ime(&mut self) {
        if self.ime_owner.is_some() || !self.preedit.is_empty() {
            self.ime_cancelled = true;
        }
        self.preedit.clear();
        self.preedit_cursor = None;
    }

    fn request_ime_reset(&mut self, tx: Option<&mut Tx>) {
        self.ime_reset_pending = true;
        self.ime_reset_shown.set(false);
        if let Some(tx) = tx {
            tx.wake_after(Duration::from_millis(16));
        }
    }

    fn send_committed_text(&mut self, id: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        // A newline in dictation would execute a command in an unbracketed
        // shell. Apply the same confirmation policy as for a multiline paste.
        if text.contains(['\r', '\n']) {
            self.paste_for(id, text);
            return;
        }
        self.selections.remove(&id);
        if let Some(session) = self.session_mut(id).filter(|s| s.alive()) {
            session.scroll_to(0);
            session.send(text.as_bytes().to_vec());
        }
    }

    /// Commits active marked text directly to the focused terminal and resets host IME state.
    /// Recovers from macOS Dictation / IME sessions where `insertText:` was dropped (e.g.
    /// multi-line dictation containing `\n`) and left marked text stuck in preedit.
    pub fn commit_preedit(&mut self, tx: Option<&mut Tx>) -> bool {
        if self.preedit.is_empty() {
            return false;
        }
        let text = std::mem::take(&mut self.preedit);
        self.preedit_cursor = None;
        self.ime_cancelled = true;
        self.ime_owner = None;
        self.request_ime_reset(tx);
        if self.terminal_active()
            && let Some(id) = self.focused_id()
        {
            self.send_committed_text(id, &text);
        }
        true
    }

    /// Discards active marked text without sending it and resets host IME state.
    pub fn discard_preedit(&mut self, tx: Option<&mut Tx>) -> bool {
        if self.preedit.is_empty() && self.ime_owner.is_none() {
            return false;
        }
        self.cancel_ime();
        self.ime_owner = None;
        self.request_ime_reset(tx);
        true
    }

    /// Handles a key pressed in a terminal pane. Returns whether it was consumed.
    pub fn pane_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        // Ignore any late key events routed to the pane while its editor takes focus.
        if self.scratchpad_open() || self.scratchpad_dock_captures_input() {
            return false;
        }
        if self.closing.is_some() {
            return true;
        }
        if self.paste_key(event) {
            return true;
        }
        if !self.preedit.is_empty() {
            let multiline = self.preedit.contains(['\n', '\r']);
            let ctrl_letter = |ch: &str| {
                event.mods.ctrl
                    && !event.mods.alt
                    && !event.mods.shift
                    && matches!(&event.key, Key::Text(text) if text.eq_ignore_ascii_case(ch))
            };
            // Explicit recovery shortcuts work for any stuck dictation or composition.
            // Note: Rune swallows Enter/Escape globally while AppComposition is active, so
            // Cmd+J / Ctrl+J (commit) and Cmd+. / Ctrl+G (discard) provide guaranteed keyboard
            // recovery while the host owns the composition.
            if event.is_command('j')
                || ctrl_letter("j")
                || (event.key == Key::Enter
                    && (event.mods.cmd
                        || event.mods.ctrl
                        || (multiline && event.mods == rune::Mods::NONE)))
            {
                return self.commit_preedit(Some(tx));
            }
            if event.is_command('.')
                || ctrl_letter("g")
                || (event.key == Key::Escape
                    && (event.mods.shift || (multiline && event.mods == rune::Mods::NONE)))
            {
                return self.discard_preedit(Some(tx));
            }
            // Native hosts normally keep these keys inside an active composition.
            // Also enforce that boundary here so a platform event race cannot run a
            // command or erase shell input while the candidate window owns the key.
            if event.mods == rune::Mods::NONE
                && matches!(
                    event.key,
                    Key::Text(_)
                        | Key::Enter
                        | Key::Backspace
                        | Key::Escape
                        | Key::Tab
                        | Key::Up
                        | Key::Down
                        | Key::Left
                        | Key::Right
                )
            {
                return true;
            }
        }
        // An empty preedit can immediately precede its Commit. Once an ordinary
        // key arrives instead, that composition has really ended.
        if self.preedit.is_empty() && !self.ime_cancelled {
            self.ime_owner = None;
        }
        if self.tools_open || !matches!(self.panel, Panel::None) {
            return false;
        }
        // Reserve the standard context-menu keys instead of encoding them into
        // the foreground program. The same tab action handles mouse and keys.
        if matches!(event.key, Key::ContextMenu)
            || (event.mods.shift && matches!(event.key, Key::Function(10)))
        {
            return false;
        }
        // Focus can move several times before the next layout/focus transaction.
        // Key events must follow the selected session, including during a zoom.
        let slot = self.focused_slot();
        let Some(id) = self.focused_id() else {
            return false;
        };
        let mods = event.mods;
        if let Some(action) = crate::command_blocks::shortcut_with(event, &self.config.shortcuts) {
            self.command_action(id, action, tx);
            return true;
        }
        if self.pane_navigation(event) {
            return true;
        }
        if crate::shortcuts::match_action(
            &self.config.shortcuts,
            event,
            crate::shortcuts::ShortcutAction::visible(),
        )
        .is_some()
        {
            return false;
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
            let input_version = session.input_version();
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            let (preview, lines) = crate::paste::preview(&text);
            self.pending_paste = Some(PendingPaste {
                id,
                input_version,
                preview,
                lines,
                text,
            });
            self.cancel_ime();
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
            && self.session(paste.id).is_some_and(|session| {
                session.alive() && session.input_version() == paste.input_version
            })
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

    fn file_send_key(&mut self, event: &KeyEvent) -> bool {
        if self.pending_file_send.is_none() {
            return false;
        }
        if event.key == Key::Escape {
            self.finish_file_send(false);
        } else if event.key == Key::Enter && (event.mods.cmd || event.mods.ctrl) {
            self.finish_file_send(true);
        }
        true
    }

    /// AppKit can finish a composition and dispatch its click in one frame.
    /// Rune can rebuild the view between those events. Keep that click from
    /// activating a link or reporting a mouse press under the visible text.
    pub(crate) fn on_ime(&mut self, event: &rune::Ime, tx: &mut Tx) -> bool {
        let active = self.ime_owner.filter(|_| !self.preedit.is_empty());
        let handled = self.ime(event);
        if let Some(id) = active
            && self.preedit.is_empty()
        {
            self.ime_finished = Some((id, tx.clock()));
        }
        handled
    }

    pub(crate) fn ime_owns_pointer(&self, id: usize, tx: &Tx) -> bool {
        (self.ime_owner == Some(id) && !self.preedit.is_empty())
            || self.ime_finished == Some((id, tx.clock()))
    }

    pub(crate) fn terminal_composing(&self) -> bool {
        self.ime_owner.is_some() && !self.ime_cancelled
    }

    /// Input-method events for the terminal that opened the composition.
    pub fn ime(&mut self, event: &rune::Ime) -> bool {
        if self.pending_paste.is_some()
            || self.pending_file_send.is_some()
            || self.closing.is_some()
        {
            self.cancel_ime();
            return true;
        }
        match event {
            rune::Ime::Preedit(text, ..) if text.is_empty() => {
                // Keep the owner until Commit: several platforms clear marked
                // text immediately before committing the selected candidate.
                self.preedit.clear();
                self.preedit_cursor = None;
                true
            }
            rune::Ime::Preedit(text, cursor, _) => {
                let id = self.focused_id().filter(|id| {
                    self.terminal_active() && self.session(*id).is_some_and(|s| s.alive())
                });
                let Some(id) = id else {
                    self.cancel_ime();
                    return true;
                };
                if self.ime_owner != Some(id) || self.ime_cancelled {
                    self.ime_owner = Some(id);
                    self.ime_cancelled = false;
                }
                self.preedit.clone_from(text);
                self.preedit_cursor = cursor.map(|(start, _)| start);
                if let Some(session) = self.session_mut(id) {
                    session.scroll_to(0);
                }
                true
            }
            rune::Ime::Commit(text) => {
                let owner = self.ime_owner.take();
                let cancelled = std::mem::take(&mut self.ime_cancelled);
                self.preedit.clear();
                self.preedit_cursor = None;
                let focused = self.focused_id();
                if cancelled
                    || !self.terminal_active()
                    || owner.is_some_and(|owner| Some(owner) != focused)
                {
                    return true;
                }
                if let Some(id) = focused {
                    self.send_committed_text(id, text);
                }
                true
            }
            rune::Ime::Disabled => {
                self.preedit.clear();
                self.preedit_cursor = None;
                self.ime_owner = None;
                self.ime_cancelled = false;
                true
            }
            _ => false,
        }
    }

    /// Application shortcuts, reached when the terminal didn't consume the key.
    pub fn shortcut(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.freeze_modal_open() {
            if event.key == Key::Escape || event.is_command('w') {
                self.cancel_freeze();
            }
            return true;
        }
        if self.paste_key(event) || self.file_send_key(event) {
            return true;
        }
        if self.confirming_removal() {
            if event.key == Key::Escape || event.is_command('w') {
                #[cfg(unix)]
                if let Some(id) = self.inbox.confirm_remove {
                    let key = match self
                        .inbox
                        .entries
                        .iter()
                        .find(|entry| entry.record.file.id == id)
                        .map(|entry| &entry.phase)
                    {
                        Some(crate::inbox::Phase::Received) => format!("more-file-{id}"),
                        Some(crate::inbox::Phase::Offline) => format!("discard-{id}"),
                        _ => format!("cancel-file-{id}"),
                    };
                    tx.focus(key, true);
                } else if self.inbox.confirm_clear.is_some() {
                    tx.focus("inbox-clear", true);
                }
                self.back();
            }
            return true;
        }
        if self.record_shortcut_event(event) {
            return true;
        }
        if self.tools_open {
            use crate::shortcuts::ShortcutAction;
            if event.key == Key::Escape || event.is_command('w') {
                self.back();
                return true;
            }
            if let Some(action) = crate::shortcuts::match_action(
                &self.config.shortcuts,
                event,
                &[
                    ShortcutAction::ToggleScratchpad,
                    ShortcutAction::ToggleScratchpadDock,
                    ShortcutAction::ToggleTools,
                    ShortcutAction::ToggleSidebar,
                    ShortcutAction::OpenNotifications,
                    ShortcutAction::NextAttention,
                    #[cfg(unix)]
                    ShortcutAction::OpenInbox,
                    ShortcutAction::OpenSettings,
                ],
            ) {
                match action {
                    ShortcutAction::ToggleScratchpad if self.scratchpad_available() => {
                        self.close_drawer();
                        self.toggle_scratchpad();
                        return true;
                    }
                    ShortcutAction::ToggleScratchpadDock if self.scratchpad_available() => {
                        self.close_drawer();
                        self.toggle_scratchpad_dock();
                        return true;
                    }
                    ShortcutAction::ToggleTools | ShortcutAction::ToggleSidebar => {
                        self.close_drawer();
                        return true;
                    }
                    ShortcutAction::OpenNotifications => {
                        if self.notifications_open() {
                            self.close_drawer();
                        } else {
                            self.select_drawer_tab(crate::app::DrawerTab::Notifications);
                        }
                        return true;
                    }
                    ShortcutAction::NextAttention => {
                        self.jump_next_attention();
                        return true;
                    }
                    #[cfg(unix)]
                    ShortcutAction::OpenInbox => {
                        if self.inbox_open() {
                            self.close_drawer();
                        } else {
                            self.select_drawer_tab(crate::app::DrawerTab::Inbox);
                        }
                        return true;
                    }
                    ShortcutAction::OpenSettings => {
                        self.open_settings();
                        return true;
                    }
                    _ => {}
                }
            }
            #[cfg(unix)]
            if self.inbox_open()
                && (crate::shortcuts::matches_action(
                    &self.config.shortcuts,
                    ShortcutAction::Find,
                    event,
                ) || event.is_command('f'))
                && !(self.inbox.entries.is_empty() && self.inbox.sent.is_empty())
            {
                if self.inbox.filter == crate::inbox::Filter::Servers {
                    self.inbox.select(crate::inbox::Filter::All);
                }
                self.inbox.search_open = true;
                tx.focus("inbox-find", false);
                return true;
            }
            return false;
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
            } else if event.is_command('s')
                || (event.mods.cmd && event.key == Key::Enter)
                || (matches!(self.panel, Panel::RenameTerminal(_)) && event.key == Key::Enter)
            {
                self.submit_form();
            } else {
                return false;
            }
            return true;
        }
        if self.renaming.is_some() {
            return false;
        }
        if self.search.is_some() {
            use crate::shortcuts::ShortcutAction;
            if let Some(action) = crate::shortcuts::match_action(
                &self.config.shortcuts,
                event,
                &[
                    ShortcutAction::Find,
                    ShortcutAction::FindNext,
                    ShortcutAction::FindPrev,
                ],
            ) {
                match action {
                    ShortcutAction::Find => self.open_search(tx),
                    ShortcutAction::FindNext => self.search_step(true),
                    ShortcutAction::FindPrev => self.search_step(false),
                    _ => {}
                }
                return true;
            }
            if !event.mods.cmd {
                return false;
            }
        }
        if self.scratchpad_open() || self.scratchpad_dock_captures_input() {
            use crate::shortcuts::ShortcutAction;
            if self.scratchpad.zoom_target.is_some() {
                if let Some(close) = self.scratchpad.lightbox.on_key(event) {
                    if close {
                        self.scratchpad.close_zoom();
                    }
                    return true;
                }
                return false;
            }
            if event.key == Key::Escape {
                self.back();
                return true;
            }
            if event.mods.cmd
                && event.key == Key::Enter
                && let Some(id) = self.focused_id()
                && self.scratchpad.can_shortcut_inject(id)
            {
                let bound = self.registered_scope(id).is_some();
                let auto_submit = if bound {
                    !event.mods.shift
                } else {
                    event.mods.shift
                };
                if auto_submit {
                    self.inject_scratchpad();
                } else {
                    self.inject_scratchpad_only();
                }
                return true;
            }
            if let Some(action) = crate::shortcuts::match_action(
                &self.config.shortcuts,
                event,
                &[
                    ShortcutAction::ToggleScratchpad,
                    ShortcutAction::ToggleScratchpadDock,
                    ShortcutAction::AddTerminal,
                    ShortcutAction::ToggleSidebar,
                    ShortcutAction::ToggleTools,
                    ShortcutAction::OpenSettings,
                    ShortcutAction::QuickSwitch,
                    ShortcutAction::OpenNotifications,
                    ShortcutAction::NextAttention,
                    #[cfg(unix)]
                    ShortcutAction::OpenInbox,
                    ShortcutAction::NextTerminal,
                    ShortcutAction::PrevTerminal,
                ],
            ) {
                match action {
                    ShortcutAction::ToggleScratchpad if self.scratchpad_available() => {
                        self.toggle_scratchpad();
                    }
                    ShortcutAction::ToggleScratchpadDock if self.scratchpad_available() => {
                        self.toggle_scratchpad_dock();
                    }
                    ShortcutAction::AddTerminal => self.add_terminal(),
                    ShortcutAction::ToggleTools => self.toggle_tools(),
                    ShortcutAction::ToggleSidebar => {
                        self.sidebar_open = !self.sidebar_open;
                        self.save();
                    }
                    ShortcutAction::OpenSettings => self.open_settings(),
                    ShortcutAction::QuickSwitch => self.open_switcher(),
                    ShortcutAction::OpenNotifications => self.open_notifications(),
                    ShortcutAction::NextAttention => {
                        self.jump_next_attention();
                    }
                    #[cfg(unix)]
                    ShortcutAction::OpenInbox => self.open_inbox(),
                    ShortcutAction::NextTerminal => self.cycle_terminal(1),
                    ShortcutAction::PrevTerminal => self.cycle_terminal(-1),
                    _ => return false,
                }
                return true;
            }
            let linux_shortcut = !cfg!(target_os = "macos") && event.mods.ctrl && event.mods.cmd;
            if linux_shortcut && !event.mods.shift {
                return false;
            }
            if let rune::Key::Command(digit @ '1'..='9') = event.key {
                self.activate_index(digit as usize - '1' as usize);
                return true;
            }
            return false;
        }
        if self.search.is_none()
            && let Some(action) =
                crate::command_blocks::shortcut_with(event, &self.config.shortcuts)
        {
            if let Some(id) = self.focused_id() {
                self.command_action(id, action, tx);
                return true;
            }
            return false;
        }
        if self.search.is_none() && self.pane_navigation(event) {
            return true;
        }
        if matches!(event.key, Key::ContextMenu)
            || (event.mods.shift && matches!(event.key, Key::Function(10)))
        {
            if let Some(id) = self.focused_id() {
                self.open_terminal_menu(id);
            }
            return true;
        }
        {
            use crate::shortcuts::ShortcutAction;
            if let Some(action) = crate::shortcuts::match_action(
                &self.config.shortcuts,
                event,
                &[
                    ShortcutAction::AddTerminal,
                    ShortcutAction::CloseTerminal,
                    ShortcutAction::NewPage,
                    ShortcutAction::OpenSplit,
                    ShortcutAction::SplitRight,
                    ShortcutAction::SplitDown,
                    ShortcutAction::ToggleSidebar,
                    ShortcutAction::ToggleTools,
                    ShortcutAction::Find,
                    ShortcutAction::FindNext,
                    ShortcutAction::FindPrev,
                    ShortcutAction::ZoomIn,
                    ShortcutAction::ZoomOut,
                    ShortcutAction::ZoomReset,
                    ShortcutAction::QuickSwitch,
                    ShortcutAction::ClearHistory,
                    ShortcutAction::OpenSettings,
                    ShortcutAction::OpenNotifications,
                    ShortcutAction::NextAttention,
                    #[cfg(unix)]
                    ShortcutAction::OpenInbox,
                    ShortcutAction::ToggleScratchpad,
                    ShortcutAction::ToggleScratchpadDock,
                    ShortcutAction::NextTerminal,
                    ShortcutAction::PrevTerminal,
                ],
            ) {
                match action {
                    ShortcutAction::AddTerminal => self.add_terminal(),
                    ShortcutAction::CloseTerminal => self.close_focused(),
                    ShortcutAction::NewPage => {
                        let machine = self.config.active_page().machine_id.clone();
                        self.new_page(&machine);
                    }
                    ShortcutAction::OpenSplit => self.open_split(),
                    ShortcutAction::SplitRight => self.split_right(),
                    ShortcutAction::SplitDown => self.split_down(),
                    ShortcutAction::ToggleSidebar => {
                        self.sidebar_open = !self.sidebar_open;
                        self.save();
                    }
                    ShortcutAction::ToggleTools => self.toggle_tools(),
                    ShortcutAction::Find => self.open_search(tx),
                    ShortcutAction::FindNext => self.search_step(true),
                    ShortcutAction::FindPrev => self.search_step(false),
                    ShortcutAction::ZoomIn => self.zoom(1.0),
                    ShortcutAction::ZoomOut => self.zoom(-1.0),
                    ShortcutAction::ZoomReset => self.zoom(0.0),
                    ShortcutAction::QuickSwitch => self.open_switcher(),
                    ShortcutAction::ClearHistory => self.clear_history(),
                    ShortcutAction::OpenSettings => self.open_settings(),
                    ShortcutAction::OpenNotifications => self.open_notifications(),
                    ShortcutAction::NextAttention => {
                        self.jump_next_attention();
                    }
                    #[cfg(unix)]
                    ShortcutAction::OpenInbox => self.open_inbox(),
                    ShortcutAction::ToggleScratchpad => {
                        if self.scratchpad_available() {
                            self.open_scratchpad();
                        } else {
                            return false;
                        }
                    }
                    ShortcutAction::ToggleScratchpadDock => {
                        if self.scratchpad_available() {
                            self.toggle_scratchpad_dock();
                        } else {
                            return false;
                        }
                    }
                    ShortcutAction::NextTerminal => self.cycle_terminal(1),
                    ShortcutAction::PrevTerminal => self.cycle_terminal(-1),
                    _ => return false,
                }
                return true;
            }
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
                if !alt && let Some(sel) = self.selections.get(&id).filter(|sel| !sel.is_empty()) {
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
            let text = if !alt {
                self.selected_text().or_else(|| {
                    (linux_shortcut || shift)
                        .then(|| self.focused_session().map(TerminalSession::contents))
                        .flatten()
                })
            } else {
                self.recent_output(200)
            };
            match text {
                Some(text) if !text.is_empty() => {
                    tx.copy(text);
                    self.acknowledge(tr!("terminal.copied"));
                }
                _ if !shift
                    && !alt
                    && self.focused_session().is_some_and(|s| {
                        s.screen().mouse_protocol_mode() != retty_vt::MouseProtocolMode::None
                    }) =>
                {
                    self.acknowledge(tr!("terminal.mouseCopyHint"));
                }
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
