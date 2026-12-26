//! Desktop Shell adapter bridging `Scratchpad` (Retty Canvas) onto `AppState`.

use std::path::PathBuf;

use rune::ClipboardContent;

use super::{
    CanvasLayout, DOCK_MIN_WIDTH, LONG_DRAFT_BYTES, PendingSubmit, SUBMIT_DELAY_SECS, Scratchpad,
    is_text_like_path,
};
use crate::app::{AppState, Panel};

impl AppState {
    fn canvas_narrow_viewport(&self) -> bool {
        self.main_width > 0.0 && self.main_width < DOCK_MIN_WIDTH
    }

    /// True when the focused session's Canvas is shown as a full-pane overlay
    /// (explicitly `Full`, or `Docked` on a narrow viewport).
    pub fn scratchpad_open(&self) -> bool {
        self.focused_id().is_some_and(|id| {
            self.session(id).is_some_and(|s| s.alive())
                && match self.scratchpad.layout(id) {
                    CanvasLayout::Full => true,
                    CanvasLayout::Docked => self.canvas_narrow_viewport(),
                    CanvasLayout::Closed => false,
                }
        })
    }

    /// True when the focused session's Canvas is docked side-by-side beside the terminal.
    pub fn scratchpad_dock_visible(&self) -> bool {
        !self.scratchpad_open()
            && self.focused_id().is_some_and(|id| {
                self.session(id).is_some_and(|s| s.alive())
                    && self.scratchpad.is_docked(id)
                    && !self.canvas_narrow_viewport()
            })
    }

    pub fn scratchpad_dock_captures_input(&self) -> bool {
        self.scratchpad_dock_visible()
            && (self.scratchpad.dock.editor_focused || self.scratchpad.zoom_target.is_some())
    }

    pub fn scratchpad_unread_for_tab(&self, id: usize) -> usize {
        self.scratchpad.unread(id)
    }

    /// Opens the focused session's Canvas in `Docked` mode (preserving `Full` if already full).
    pub fn open_scratchpad(&mut self) {
        let Some(id) = self.focused_id() else {
            return;
        };
        if !self.session(id).is_some_and(|s| s.alive()) {
            return;
        }
        self.begin_panel();
        self.focus_form = false;
        self.panel = Panel::None;
        let next = if self.scratchpad.is_open_full(id) {
            CanvasLayout::Full
        } else {
            CanvasLayout::Docked
        };
        self.scratchpad.set_layout(id, next);
        self.scratchpad.dock.editor_focused = true;
        self.focus_requested = true;
    }

    pub fn close_scratchpad(&mut self) {
        if let Some(id) = self.focused_id() {
            self.scratchpad.set_layout(id, CanvasLayout::Closed);
        }
        self.scratchpad.dock.editor_focused = false;
        self.scratchpad.clear_ui_transient();
        self.focus_requested = true;
    }

    /// Primary Canvas toggle: `Closed -> Docked`, `Docked | Full -> Closed`.
    pub fn toggle_scratchpad(&mut self) {
        let Some(id) = self.focused_id() else {
            return;
        };
        if self.scratchpad.layout(id) == CanvasLayout::Closed {
            self.open_scratchpad();
        } else {
            self.close_scratchpad();
        }
    }

    /// Layout toggle: `Closed -> Docked`, `Docked -> Full`, `Full -> Docked`.
    pub fn toggle_scratchpad_dock(&mut self) {
        let Some(id) = self.focused_id() else {
            return;
        };
        if !self.session(id).is_some_and(|s| s.alive()) {
            return;
        }
        self.begin_panel();
        self.focus_form = false;
        self.panel = Panel::None;
        let next = match self.scratchpad.layout(id) {
            CanvasLayout::Closed => CanvasLayout::Docked,
            CanvasLayout::Docked => CanvasLayout::Full,
            CanvasLayout::Full => CanvasLayout::Docked,
        };
        self.scratchpad.set_layout(id, next);
        self.scratchpad.dock.editor_focused = true;
        self.focus_requested = true;
    }

    pub fn open_text_in_canvas(&mut self, id: usize, text: String) {
        if text.trim().is_empty() || !self.session(id).is_some_and(|s| s.alive()) {
            self.warn(tr!("canvas.selectionEmpty"));
            return;
        }
        self.begin_panel();
        self.focus_form = false;
        self.panel = Panel::None;
        self.scratchpad
            .push_artifact(id, String::new(), text, None, true);
        self.scratchpad.dock.editor_focused = true;
        self.focus_requested = true;
    }

    pub fn open_selection_in_canvas(&mut self, id: usize) {
        self.activate_terminal(id);
        #[cfg(unix)]
        if let Some(sel) = self.selections.get(&id).filter(|sel| !sel.is_empty()) {
            let range = sel.range();
            if let Some(session) = self.session(id)
                && (range.0.0 < session.top_line()
                    || range.1.0 >= session.top_line() + usize::from(session.size().0))
                && self.request_text(id, crate::history::Action::SendToCanvas(range))
            {
                return;
            }
        }
        if let Some(text) = self.selected_text()
            && !text.trim().is_empty()
        {
            self.open_text_in_canvas(id, text);
        } else {
            self.warn(tr!("canvas.selectionEmpty"));
        }
    }

    pub fn quote_canvas_block(&mut self, id: usize, block: String) {
        self.scratchpad.quote_block(id, &block);
        self.scratchpad.dock.editor_focused = true;
    }

    pub fn inject_scratchpad(&mut self) {
        self.deliver_composer(true);
    }

    pub fn inject_scratchpad_only(&mut self) {
        self.deliver_composer(false);
    }

    pub fn send_canvas_diff(&mut self, auto_submit: bool) {
        let Some(id) = self.focused_id() else {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        };
        let Some(diff) = self
            .scratchpad
            .canvas(id)
            .active()
            .and_then(|a| a.unified_diff())
        else {
            self.warn(tr!("canvas.noDiff"));
            return;
        };
        let fenced = format!("```diff\n{diff}```");
        if self.deliver_canvas_text(id, fenced, false, auto_submit, false) {
            self.acknowledge(tr!("canvas.diffSent"));
        }
    }

    pub fn send_canvas_full(&mut self, auto_submit: bool) {
        let Some(id) = self.focused_id() else {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        };
        let Some(text) = self
            .scratchpad
            .canvas(id)
            .active()
            .map(|a| a.source.text.clone())
        else {
            return;
        };
        if text.trim().is_empty() {
            self.warn(tr!("scratchpad.empty"));
            return;
        }
        if self.deliver_canvas_text(id, text, false, auto_submit, false) {
            self.acknowledge(tr!("canvas.fullSent"));
        }
    }

    fn deliver_composer(&mut self, auto_submit: bool) {
        let Some(id) = self.focused_id() else {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        };
        let payload = match self.scratchpad.build_injection_payload(id) {
            Ok(p) => p,
            Err(err) => {
                self.warn(err);
                return;
            }
        };
        let force_file = self.scratchpad.effective_as_file(id);
        self.deliver_canvas_text(id, payload.wire_text, force_file, auto_submit, true);
    }

    fn deliver_canvas_text(
        &mut self,
        id: usize,
        wire_text: String,
        force_file: bool,
        auto_submit: bool,
        clear_composer: bool,
    ) -> bool {
        let Some((alive, has_pending, session_instance, input_version, is_local, machine_id)) =
            self.session(id).map(|s| {
                let page_machine = self
                    .config
                    .page(&s.page_id)
                    .map(|p| p.machine_id.clone())
                    .unwrap_or_else(|| self.config.active_page().machine_id.clone());
                let is_local = self
                    .config
                    .machine(&page_machine)
                    .is_none_or(|m| m.is_local());
                (
                    s.alive(),
                    s.has_pending_input(),
                    s.instance(),
                    s.input_version(),
                    is_local,
                    page_machine,
                )
            })
        else {
            self.warn(tr!("scratchpad.noTerminal"));
            return false;
        };
        if !alive {
            self.warn(tr!("scratchpad.noTerminal"));
            return false;
        }
        if has_pending {
            self.warn(tr!("scratchpad.promptBusy"));
            return false;
        }
        let stage_as_file = force_file || wire_text.len() > LONG_DRAFT_BYTES;
        if stage_as_file {
            if is_local {
                match Scratchpad::stage_local_draft(&wire_text) {
                    Ok(path) => {
                        self.paste_and_maybe_submit(
                            id,
                            &path,
                            session_instance,
                            input_version,
                            auto_submit,
                            clear_composer,
                        );
                        return true;
                    }
                    Err(err) => {
                        self.warn(err);
                        return false;
                    }
                }
            }
            #[cfg(unix)]
            {
                let Some(machine) = self.config.machine(&machine_id).cloned() else {
                    self.warn(tr!("scratchpad.noTerminal"));
                    return false;
                };
                if !machine.remote_daemon {
                    self.warn(tr!("paste.cacheNeedsDaemon"));
                    return false;
                }
                let target =
                    match crate::upload::Target::new(&machine, self.hosts.control(&machine.id)) {
                        Ok(t) => t,
                        Err(err) => {
                            self.warn(err);
                            return false;
                        }
                    };
                if let Err(err) = self.scratchpad.spawn_remote_stage(
                    super::StageRequest {
                        terminal: id,
                        session_instance,
                        input_version,
                        wire_text,
                        auto_submit,
                        clear_composer,
                    },
                    target,
                ) {
                    self.warn(err.to_string());
                    return false;
                }
                return true;
            }
            #[cfg(not(unix))]
            {
                let _ = machine_id;
            }
        }
        self.paste_and_maybe_submit(
            id,
            &wire_text,
            session_instance,
            input_version,
            auto_submit,
            clear_composer,
        );
        true
    }

    fn paste_and_maybe_submit(
        &mut self,
        id: usize,
        text: &str,
        session_instance: u64,
        pre_input_version: u64,
        auto_submit: bool,
        clear_composer: bool,
    ) {
        let Some(session) = self.session(id) else {
            return;
        };
        if !session.alive()
            || session.instance() != session_instance
            || session.input_version() != pre_input_version
        {
            return;
        }
        session.paste(text);
        let post_version = session.input_version();
        if clear_composer {
            self.scratchpad.canvas_mut(id).composer.clear();
        }
        if auto_submit {
            self.scratchpad.schedule_submit(PendingSubmit {
                terminal: id,
                session_instance,
                input_version: post_version,
                due_at: self.last_clock + SUBMIT_DELAY_SECS,
            });
        }
        // Keep Canvas docked on the right (or Full if user expanded it) for seamless iteration.
        self.focus_requested = true;
    }

    #[cfg(unix)]
    pub(crate) fn finish_staged_injection(&mut self, done: super::StagedInjection) {
        match done.result {
            Ok(path) => {
                self.paste_and_maybe_submit(
                    done.terminal,
                    &path,
                    done.session_instance,
                    done.input_version,
                    done.auto_submit,
                    done.clear_composer,
                );
            }
            Err(err) => self.warn(err),
        }
    }

    pub(crate) fn tick_canvas_submits(&mut self, clock: f64) -> bool {
        let due = self.scratchpad.take_due_submits(clock);
        if due.is_empty() {
            return false;
        }
        let mut fired = false;
        for submit in due {
            if let Some(session) = self.session(submit.terminal)
                && session.alive()
                && session.instance() == submit.session_instance
                && session.input_version() == submit.input_version
            {
                session.send(b"\r");
                fired = true;
            }
        }
        fired
    }

    pub fn accepts_scratchpad_drop(&self, paths: &[PathBuf]) -> bool {
        if !(self.scratchpad_open() || self.scratchpad_dock_visible()) || paths.is_empty() {
            return false;
        }
        #[cfg(unix)]
        {
            crate::file_drop::acceptable_paths(paths)
        }
        #[cfg(not(unix))]
        {
            paths.len() <= 256
                && paths
                    .iter()
                    .all(|p| p.to_str().is_some_and(|s| !s.chars().any(char::is_control)))
        }
    }

    pub fn drop_scratchpad_files(&mut self, files: Vec<PathBuf>) {
        self.scratchpad.drop_hover = false;
        if !self.accepts_scratchpad_drop(&files) {
            return;
        }
        let Some(session_id) = self.focused_id() else {
            return;
        };
        if files.len() == 1 && is_text_like_path(&files[0]) {
            let path = &files[0];
            let title = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("note.md")
                .to_owned();
            match self
                .scratchpad
                .open_markdown_file(session_id, path, &title, true)
            {
                Ok(_) => {
                    self.scratchpad.dock.editor_focused = true;
                    return;
                }
                Err(err) => {
                    self.warn(err);
                    return;
                }
            }
        }
        #[cfg(unix)]
        {
            let target_host = self.config.active_page().machine_id.clone();
            let remote_machine = self
                .config
                .machine(&target_host)
                .filter(|m| !m.is_local())
                .cloned();
            let remote_target = if let Some(machine) = remote_machine {
                if !machine.remote_daemon {
                    self.warn(tr!("paste.cacheNeedsDaemon"));
                    return;
                }
                match crate::upload::Target::new(&machine, self.hosts.control(&machine.id)) {
                    Ok(target) => Some(target),
                    Err(err) => {
                        self.warn(err);
                        return;
                    }
                }
            } else {
                None
            };
            self.scratchpad
                .stage_dropped_files(session_id, files, remote_target);
        }
        #[cfg(not(unix))]
        {
            self.scratchpad.stage_dropped_files(session_id, files);
        }
    }

    pub fn focus_terminal_from_dock(&mut self) {
        self.scratchpad.dock.editor_focused = false;
        self.focus_requested = true;
    }

    pub fn paste_into_scratchpad(&mut self, id: usize, content: &ClipboardContent) -> bool {
        let paths = content.files();
        if !paths.is_empty() {
            self.drop_scratchpad_files(paths.to_vec());
            return true;
        }
        if let Some(img) = content.image() {
            match Scratchpad::save_clipboard_png(img.png()) {
                Ok(path) => {
                    self.drop_scratchpad_files(vec![path]);
                    return true;
                }
                Err(err) => {
                    self.warn(err);
                    return true;
                }
            }
        }
        let text = content.text();
        if !text.is_empty() {
            let canvas = self.scratchpad.canvas_mut(id);
            super::editor::insert_text_at_cursor(&mut canvas.composer.edit, text, false);
            return true;
        }
        #[cfg(target_os = "linux")]
        if let Some(media) = crate::paste::read_linux_clipboard_media() {
            match media {
                crate::paste::LinuxClipboardMedia::Files(files) => {
                    self.drop_scratchpad_files(files);
                    return true;
                }
                crate::paste::LinuxClipboardMedia::Png(bytes) => {
                    match Scratchpad::save_clipboard_png(&bytes) {
                        Ok(path) => self.drop_scratchpad_files(vec![path]),
                        Err(err) => self.warn(err),
                    }
                    return true;
                }
            }
        }
        false
    }

    #[cfg(unix)]
    pub fn open_inbox_file_in_scratchpad(&mut self, id: retty_daemon::TransferId) {
        let Some(session_id) = self.focused_id() else {
            return;
        };
        let Some((path, name)) = self
            .inbox
            .entries
            .iter()
            .find(|e| e.record.file.id == id && e.phase == crate::inbox::Phase::Received)
            .map(|e| (e.record.path(&self.inbox.root), e.record.file.name.clone()))
        else {
            return;
        };
        match self
            .scratchpad
            .open_markdown_file(session_id, &path, &name, true)
        {
            Ok(_) => {
                self.inbox.mark_read(id);
                self.open_scratchpad();
            }
            Err(err) => self.warn(err),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn has_pending_submits(&self) -> bool {
        self.scratchpad.has_pending_submits()
    }
}
