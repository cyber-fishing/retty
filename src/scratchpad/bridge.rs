//! Desktop Shell adapter executing `AgentPadCore` effects on `AppState`.

use crate::app::AppState;
use crate::core::agent_pad::TargetGuard;

impl AppState {
    pub const DOCK_MIN_WORKSPACE_WIDTH: f32 = 680.0;

    pub fn session_scope(&self, id: usize) -> Option<crate::scratchpad::SessionScope> {
        let session = self.session(id)?;
        let host = self
            .config
            .page(&session.page_id)
            .map(|p| p.machine_id.clone())
            .unwrap_or_else(|| "local".into());
        let daemon_id = session.daemon_id().map(|d| d.to_string());
        let mut scope = crate::scratchpad::SessionScope {
            session_id: id,
            host,
            daemon_id,
            conversation_key: None,
        };
        scope.conversation_key = self
            .scratchpad
            .agent_for_scope(&scope)
            .and_then(|a| a.conversation_key.clone());
        Some(scope)
    }

    pub fn focused_scratchpad_scope(&self) -> Option<crate::scratchpad::SessionScope> {
        self.focused_id().and_then(|id| self.session_scope(id))
    }

    pub fn registered_scope(&self, id: usize) -> Option<crate::scratchpad::SessionScope> {
        if !self.session(id)?.alive() {
            return None;
        }
        let scope = self.session_scope(id)?;
        self.scratchpad.agent_for_scope(&scope)?;
        Some(scope)
    }

    pub fn live_scratchpad_scope(&self, id: usize) -> Option<crate::scratchpad::SessionScope> {
        self.session(id)?.alive().then(|| self.session_scope(id))?
    }

    pub fn scratchpad_dock_enabled(&self) -> bool {
        self.config.agent_integration
            && self.focused_id().is_some_and(|id| {
                self.scratchpad.dock.is_open(id) && self.session(id).is_some_and(|s| s.alive())
            })
    }

    pub fn scratchpad_dock_visible(&self) -> bool {
        let workspace_w = self.window_width
            - if self.sidebar_open {
                crate::ui::sidebar_width(self.window_width)
            } else {
                0.0
            };
        !self.scratchpad_open()
            && self.scratchpad_dock_enabled()
            && workspace_w >= Self::DOCK_MIN_WORKSPACE_WIDTH
    }

    pub fn scratchpad_dock_captures_input(&self) -> bool {
        self.scratchpad_dock_visible()
            && (self.scratchpad.dock.editor_focused || self.scratchpad.zoom_target.is_some())
    }

    pub fn open_scratchpad_dock(&mut self) {
        if !self.config.agent_integration {
            return;
        }
        self.sync_agent_pad_core(None);
        let Some(scope) = self
            .focused_id()
            .and_then(|id| self.live_scratchpad_scope(id))
        else {
            return;
        };
        let id = scope.session_id;
        self.begin_panel();
        self.focus_form = false;
        self.panel = crate::app::Panel::None;
        self.scratchpad.close_for(id);
        self.scratchpad.dock.set_open(id, true);
        self.scratchpad.dock.editor_focused = false;
        self.scratchpad.sync_visible_for(&scope);
        self.focus_requested = true;
    }

    pub fn toggle_scratchpad_dock(&mut self) {
        if self.scratchpad_open() {
            self.open_scratchpad_dock();
        } else if self.scratchpad_dock_enabled() {
            self.close_scratchpad();
        } else {
            self.open_scratchpad_dock();
        }
    }

    pub fn focus_terminal_from_dock(&mut self) {
        if self.scratchpad.dock.editor_focused {
            self.scratchpad.dock.editor_focused = false;
            self.focus_requested = true;
        }
    }

    pub(crate) fn scratchpad_interactive(&self) -> bool {
        self.window_focused && self.scratchpad_visible()
    }

    fn scratchpad_visible(&self) -> bool {
        (self.scratchpad_open() || self.scratchpad_dock_visible())
            && self.pane_unobscured()
            && self.scratchpad.zoom_target.is_none()
    }

    pub(crate) fn terminal_snapshot(
        &self,
        id: usize,
    ) -> Option<crate::core::agent_pad::TerminalSnapshot> {
        let session = self.session(id)?;
        let host = self
            .config
            .page(&session.page_id)
            .map(|p| p.machine_id.clone())
            .unwrap_or_else(|| "local".into());
        Some(crate::core::agent_pad::TerminalSnapshot {
            terminal: id,
            host,
            daemon_id: session.daemon_id().map(|d| d.to_string()),
            alive: session.alive(),
            session_instance: session.instance(),
            input_version: session.input_version(),
            has_pending_input: session.has_pending_input(),
            bracketed_paste: session.screen().bracketed_paste(),
            is_remote: session.is_remote(),
            hosted_remote: session.hosted_remote,
        })
    }

    pub(crate) fn terminal_snapshots(&self) -> Vec<crate::core::agent_pad::TerminalSnapshot> {
        self.sessions
            .iter()
            .filter_map(|s| self.terminal_snapshot(s.id))
            .collect()
    }

    pub(crate) fn apply_agent_integration_setting(&mut self) {
        let enabled = self.config.agent_integration;
        self.scratchpad
            .core
            .set_auto_open_on_bind(enabled && self.config.auto_open_scratchpad);
        let prefs = if enabled {
            self.config
                .effective_reply_prefs(self.config.appearance.language.messages())
        } else {
            String::new()
        };
        self.scratchpad.set_reply_prefs(prefs);
        if !enabled {
            let ids: Vec<usize> = self.sessions.iter().map(|s| s.id).collect();
            for id in ids {
                self.scratchpad.close_for(id);
                self.scratchpad.dock.set_open(id, false);
            }
            self.scratchpad.dock.editor_focused = false;
            self.scratchpad.close_zoom();
            self.focus_requested = true;
        }
        self.sync_agent_pad_core(None);
    }

    pub(crate) fn sync_agent_pad_core(&mut self, tx: Option<&mut rune::Tx>) -> bool {
        let terminals = self.terminal_snapshots();
        let agents = if self.config.agent_integration {
            self.scratchpad.agent_lease_sources()
        } else {
            Vec::new()
        };
        let focused = self.focused_id();
        let ui_obscured =
            !self.window_focused || !self.pane_unobscured() || self.terminal_composing();
        let effects = self
            .scratchpad
            .core
            .step(crate::core::agent_pad::Event::Sync {
                terminals,
                agents,
                focused,
                ui_obscured,
            });
        let changed = !effects.is_empty();
        self.apply_agent_pad_effects(effects, tx) || changed
    }

    pub(crate) fn tick_agent_pad_core(&mut self, clock: f64, tx: &mut rune::Tx) -> bool {
        let terminals = self.terminal_snapshots();
        let effects = self
            .scratchpad
            .core
            .step(crate::core::agent_pad::Event::Tick { clock, terminals });
        self.apply_agent_pad_effects(effects, Some(tx))
    }

    pub(crate) fn apply_agent_pad_effects(
        &mut self,
        effects: Vec<crate::core::agent_pad::Effect>,
        mut tx: Option<&mut rune::Tx>,
    ) -> bool {
        use crate::core::agent_pad::{AckKind, Effect, WarnKind};

        let mut changed = false;
        let remaining = self.scratchpad.apply_pad_effects(effects);
        for effect in remaining {
            match effect {
                Effect::PasteAndCommit {
                    terminal,
                    text,
                    writer_id,
                    payload,
                    as_file,
                    auto_submit,
                } => {
                    changed |= self.execute_paste_and_commit(
                        terminal,
                        &text,
                        writer_id,
                        payload,
                        as_file,
                        auto_submit,
                        tx.as_deref_mut(),
                    );
                }
                Effect::StageLocalAndPaste {
                    terminal,
                    writer_id,
                    payload,
                    auto_submit,
                } => match crate::scratchpad::Scratchpad::stage_local_draft(&payload.wire_text) {
                    Ok(quoted_path) => {
                        changed |= self.execute_paste_and_commit(
                            terminal,
                            &quoted_path,
                            writer_id,
                            payload,
                            true,
                            auto_submit,
                            tx.as_deref_mut(),
                        );
                    }
                    Err(err) => self.warn(err),
                },
                Effect::StageRemoteDraft {
                    tx_id,
                    guard,
                    payload,
                    auto_submit,
                } => {
                    #[cfg(unix)]
                    {
                        let page_id = self.session(guard.terminal).map(|s| s.page_id.clone());
                        let machine = page_id
                            .as_deref()
                            .and_then(|pid| self.config.page(pid))
                            .and_then(|p| self.config.machine(&p.machine_id))
                            .cloned();
                        let result = match machine {
                            Some(machine) => {
                                match crate::upload::Target::new(
                                    &machine,
                                    self.hosts.control(&machine.id),
                                ) {
                                    Ok(target) => self
                                        .scratchpad
                                        .spawn_remote_stage(
                                            tx_id,
                                            guard.clone(),
                                            payload,
                                            auto_submit,
                                            target,
                                        )
                                        .map_err(|e| e.to_string()),
                                    Err(err) => Err(err),
                                }
                            }
                            None => Err(tr!("scratchpad.noTerminal").into()),
                        };
                        if let Err(error) = result {
                            let follow = self.scratchpad.core.step(
                                crate::core::agent_pad::Event::StageStartFailed {
                                    tx_id,
                                    terminal: guard.terminal,
                                    error,
                                },
                            );
                            changed |= self.apply_agent_pad_effects(follow, tx.as_deref_mut());
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = (tx_id, guard, payload, auto_submit);
                    }
                }
                Effect::SendEnter { terminal } => {
                    if let Some(session) = self.session(terminal).filter(|s| s.alive()) {
                        session.send(b"\r".to_vec());
                        if self.focused_id() == Some(terminal) {
                            self.acknowledge(tr!("scratchpad.submitted"));
                        }
                        changed = true;
                    }
                }
                Effect::AutoOpenedPad { terminal } => {
                    if let Some(scope) = self.session_scope(terminal) {
                        self.scratchpad.sync_visible_for(&scope);
                    }
                    self.focus_requested = true;
                    changed = true;
                }
                Effect::FocusTerminal => {
                    self.focus_requested = true;
                    changed = true;
                }
                Effect::WakeAfter(delay) => {
                    if let Some(tx) = tx.as_deref_mut() {
                        tx.wake_after(delay);
                    }
                }
                Effect::Acknowledge(kind) => {
                    let msg = match kind {
                        // Spawning the upload can fail synchronously. Keep that error visible.
                        AckKind::Staging
                            if !self
                                .focused_id()
                                .is_some_and(|id| self.scratchpad.is_injecting(id)) =>
                        {
                            continue;
                        }
                        AckKind::Staging => tr!("scratchpad.staging"),
                        AckKind::Injected => tr!("scratchpad.injected"),
                        AckKind::InjectedFile => tr!("scratchpad.injectedFile"),
                        AckKind::InsertedOnly => tr!("scratchpad.insertedOnly"),
                        AckKind::InsertedFileOnly => tr!("scratchpad.insertedFileOnly"),
                    };
                    self.acknowledge(msg);
                    changed = true;
                }
                Effect::Warn(kind) => {
                    match kind {
                        WarnKind::NoTerminal => self.warn(tr!("scratchpad.noTerminal")),
                        WarnKind::PromptBusy => self.warn(tr!("scratchpad.promptBusy")),
                        WarnKind::CacheNeedsDaemon => self.warn(tr!("paste.cacheNeedsDaemon")),
                        WarnKind::TargetChanged => self.warn(tr!("scratchpad.targetChanged")),
                        WarnKind::Custom(msg) => self.warn(msg),
                    }
                    changed = true;
                }
                Effect::LoadPad(_)
                | Effect::AdoptLocalPad { .. }
                | Effect::SavePad(_)
                | Effect::CancelPadUploads(_)
                | Effect::FetchHistory { .. }
                | Effect::ClearPadUiState
                | Effect::ArchiveError(_) => {}
            }
        }
        changed
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_paste_and_commit(
        &mut self,
        terminal: usize,
        text: &str,
        writer_id: String,
        payload: crate::core::agent_pad::DeliveryPayload,
        as_file: bool,
        auto_submit: bool,
        tx: Option<&mut rune::Tx>,
    ) -> bool {
        let Some(session) = self.session(terminal).filter(|s| s.alive()) else {
            return false;
        };
        let session_instance = session.instance();
        session.paste(text);
        let post_paste_input_version = session.input_version();
        self.scratchpad.commit_injected_step(
            terminal,
            payload.display_text,
            payload.attachment_names,
            text,
        );
        let follow = self
            .scratchpad
            .core
            .step(crate::core::agent_pad::Event::PasteCommitted {
                terminal,
                session_instance,
                post_paste_input_version,
                writer_id,
                as_file,
                auto_submit,
            });
        self.apply_agent_pad_effects(follow, tx);
        true
    }

    pub(crate) fn deliver_scratchpad(&mut self, auto_submit: bool) {
        self.sync_agent_pad_core(None);
        let ui_ready = self.scratchpad_interactive();
        if !ui_ready {
            return;
        }
        let Some(id) = self.focused_id() else {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        };
        let Some(terminal) = self.terminal_snapshot(id) else {
            self.warn(tr!("scratchpad.noTerminal"));
            return;
        };
        let payload = match self.scratchpad.build_injection_payload(id) {
            Ok(payload) => payload,
            Err(err) => {
                self.warn(err);
                return;
            }
        };
        let deliver_as_file = self.scratchpad.effective_as_file(id);
        let effects = self
            .scratchpad
            .core
            .step(crate::core::agent_pad::Event::DeliverDraft(
                crate::core::agent_pad::DeliveryRequest {
                    terminal,
                    ui_ready,
                    payload,
                    deliver_as_file,
                    auto_submit,
                },
            ));
        self.apply_agent_pad_effects(effects, None);
        if !auto_submit && self.scratchpad_dock_visible() {
            self.scratchpad.dock.editor_focused = false;
            self.focus_requested = true;
        }
    }

    /// Recheck the entire destination after a potentially slow remote file upload.
    #[cfg(unix)]
    pub(crate) fn finish_staged_injection(&mut self, done: crate::scratchpad::StagedInjection) {
        self.sync_agent_pad_core(None);
        let id = done.terminal;
        let auto_submit = done.auto_submit;
        let current_terminal = self.terminal_snapshot(id);
        let ui_ready = self.focused_id() == Some(id) && self.scratchpad_interactive();
        let current_payload = self.scratchpad.build_injection_payload(id).ok();
        let staged_guard = crate::core::agent_pad::TargetGuard {
            terminal: id,
            session_instance: done.session_instance,
            input_version: done.input_version,
            writer_id: done.agent_id,
            payload_fingerprint: Some(done.payload.fingerprint()),
        };
        let effects = self
            .scratchpad
            .core
            .step(crate::core::agent_pad::Event::DraftStaged {
                tx_id: done.tx_id,
                staged_guard,
                payload: done.payload,
                auto_submit: done.auto_submit,
                result: done.result,
                current_terminal,
                ui_ready,
                current_payload,
            });
        self.apply_agent_pad_effects(effects, None);
        if !auto_submit && self.scratchpad_dock_visible() {
            self.scratchpad.dock.editor_focused = false;
            self.focus_requested = true;
        }
    }

    /// Handles clipboard paste inside the Scratchpad Composer:
    /// - Copied files or screenshot images are staged into Composer attachments (with remote
    ///   upload when targeting SSH) and immediately decoded for live thumbnail preview.
    /// - Plain text returns `false` so `TextArea` inserts it natively at cursor with Undo.
    pub fn paste_into_scratchpad(
        &mut self,
        session_id: usize,
        content: &rune::ClipboardContent,
    ) -> bool {
        if !(self.scratchpad_open() || self.scratchpad_dock_captures_input())
            || self.focused_id() != Some(session_id)
        {
            return false;
        }
        if !content.files().is_empty() {
            let files = content.files().to_vec();
            self.drop_scratchpad_files(files);
            self.focus_requested = true;
            return true;
        }
        if let Some(img) = content.image() {
            match crate::scratchpad::Scratchpad::save_clipboard_png(img.png()) {
                Ok(path) => {
                    self.drop_scratchpad_files(vec![path]);
                    self.focus_requested = true;
                }
                Err(err) => self.warn(err),
            }
            return true;
        }
        #[cfg(target_os = "linux")]
        if content.is_empty()
            && let Some(media) = crate::paste::read_linux_clipboard_media()
        {
            match media {
                crate::paste::LinuxClipboardMedia::Files(files) => {
                    self.drop_scratchpad_files(files);
                    self.focus_requested = true;
                }
                crate::paste::LinuxClipboardMedia::Png(bytes) => {
                    match crate::scratchpad::Scratchpad::save_clipboard_png(&bytes) {
                        Ok(path) => {
                            self.drop_scratchpad_files(vec![path]);
                            self.focus_requested = true;
                        }
                        Err(err) => self.warn(err),
                    }
                }
            }
            return true;
        }
        false
    }

    pub(crate) fn scratchpad_picker_target(&self) -> Option<TargetGuard> {
        // The native picker may still own OS focus when it returns the paths.
        let id = self.focused_id().filter(|_| self.scratchpad_visible())?;
        self.scratchpad
            .core
            .current_enter_guard(self.terminal_snapshot(id).as_ref())
    }

    pub(crate) fn finish_scratchpad_picker(
        &mut self,
        target: &TargetGuard,
        paths: Vec<std::path::PathBuf>,
    ) {
        if self.scratchpad_picker_target().as_ref() == Some(target) {
            self.drop_scratchpad_files(paths);
            self.focus_requested = true;
        }
    }

    /// Opens the OS native multi-file dialog to attach images or arbitrary files to the
    /// active Scratchpad Composer.
    pub fn open_scratchpad_file_picker(&mut self, images_only: bool, tx: &mut rune::Tx) {
        let Some(target) = self.scratchpad_picker_target() else {
            return;
        };
        let mut opts = rune::FileDialogOptions {
            title: if images_only {
                tr!("scratchpad.pickImages").into()
            } else {
                tr!("scratchpad.pickFiles").into()
            },
            ..Default::default()
        };
        if images_only {
            opts = opts.filter(
                tr!("scratchpad.imageFilter"),
                &["png", "jpg", "jpeg", "webp", "gif", "svg", "bmp"],
            );
        }
        tx.open_files(opts, move |s: &mut AppState, result, _| match result {
            Ok(Some(paths)) if !paths.is_empty() => {
                s.finish_scratchpad_picker(&target, paths);
            }
            Ok(_) => {}
            Err(e) if s.scratchpad_picker_target().as_ref() == Some(&target) => {
                s.warn(tr!("file.dialogError", error = format_args!("{e:?}")))
            }
            Err(_) => {}
        });
    }
}
