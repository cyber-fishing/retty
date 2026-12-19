//! Seamless migration of a pre-bound `PadKey::Pty(terminal)` local draft into a
//! newly bound `PadKey::Conversation(conversation)` when an Agent upgrades a live terminal.

use super::Scratchpad;
use crate::core::agent_pad::{ConversationId, Effect as CoreEffect, Event as CoreEvent, PadKey};
use std::collections::HashMap;

impl Scratchpad {
    pub(crate) fn configure(&mut self, reply_prefs: String, auto_open_on_bind: bool) {
        self.core.set_auto_open_on_bind(auto_open_on_bind);
        self.set_reply_prefs(reply_prefs);
    }

    /// Executes Scratchpad-local effects (`LoadPad`, `AdoptLocalPad`, `SavePad`,
    /// `CancelPadUploads`, `FetchHistory`, `ClearPadUiState`, `ArchiveError`) and returns
    /// remaining App effects.
    pub(crate) fn apply_pad_effects(&mut self, effects: Vec<CoreEffect>) -> Vec<CoreEffect> {
        let mut remaining = Vec::new();
        for effect in effects {
            match effect {
                CoreEffect::LoadPad(key) => {
                    let outcome = self.load_conversation_from_disk(&key);
                    let follow = self.core.step(CoreEvent::PadLoaded {
                        conversation: key,
                        outcome,
                    });
                    for e in follow {
                        if let CoreEffect::ArchiveError(msg) = e {
                            self.record_archive_error(msg);
                        } else {
                            remaining.push(e);
                        }
                    }
                }
                CoreEffect::AdoptLocalPad {
                    terminal,
                    conversation,
                } => self.adopt_local_pad(terminal, &conversation),
                CoreEffect::SavePad(key) => self.checkpoint_conversation(&key),
                CoreEffect::CancelPadUploads(key) => self.cancel_pad_uploads(&key),
                CoreEffect::FetchHistory {
                    terminal,
                    conversation,
                    daemon_session_id,
                    binding_id,
                    writer_id,
                    machine,
                } => {
                    #[cfg(unix)]
                    self.spawn_history_fetch(
                        terminal,
                        &conversation,
                        &daemon_session_id,
                        &binding_id,
                        &writer_id,
                        &machine,
                    );
                    #[cfg(not(unix))]
                    let _ = (
                        terminal,
                        conversation,
                        daemon_session_id,
                        binding_id,
                        writer_id,
                        machine,
                    );
                }
                CoreEffect::ClearPadUiState => self.clear_pad_ui_state(),
                CoreEffect::ArchiveError(msg) => self.record_archive_error(msg),
                other => remaining.push(other),
            }
        }
        remaining
    }

    /// Adopts any non-empty pre-bound Composer draft, committed `sent_steps`, and pins
    /// from `PadKey::Pty(terminal)` into `PadKey::Conversation(conversation)`.
    ///
    /// Called immediately after `LoadPad(conversation)` so archived turns stay intact
    /// while a user's just-sent first prompt (sent before `SessionStart` fired) lands
    /// seamlessly on the newly bound conversation Timeline.
    pub(crate) fn adopt_local_pad(&mut self, terminal: usize, conversation: &ConversationId) {
        let Some(local) = self.pads.remove(&PadKey::Pty(terminal)) else {
            return;
        };
        let has_content = !local.sent_steps.is_empty()
            || !local.composer.is_empty()
            || !local.pinned_keys.is_empty();
        if !has_content {
            return;
        }

        let target = self
            .pads
            .entry(PadKey::Conversation(conversation.clone()))
            .or_default();
        let target_was_empty = target.sent_steps.is_empty()
            && target.composer.is_empty()
            && target.pinned_keys.is_empty();

        let mut id_map: HashMap<u64, u64> = HashMap::new();
        for mut step in local.sent_steps {
            let old_id = step.id;
            let new_id = target.next_step_id;
            target.next_step_id += 1;
            step.id = new_id;
            id_map.insert(old_id, new_id);
            target.sent_steps.push(step);
        }

        for key in local.pinned_keys {
            let mapped = key
                .strip_prefix("sent:")
                .and_then(|raw| raw.parse::<u64>().ok())
                .and_then(|old_id| id_map.get(&old_id))
                .map(|new_id| format!("sent:{new_id}"))
                .unwrap_or(key);
            target.pinned_keys.insert(mapped);
        }

        if !local.composer.is_empty() {
            if target.composer.is_empty() {
                target.composer = local.composer;
            } else {
                if !local.composer.edit.text.trim().is_empty() {
                    let mut merged = target.composer.edit.text.clone();
                    if !merged.is_empty() && !merged.ends_with('\n') {
                        merged.push_str("\n\n");
                    }
                    merged.push_str(&local.composer.edit.text);
                    target.composer.replace_text(&merged);
                }
                target
                    .composer
                    .attachments
                    .extend(local.composer.attachments);
            }
        }

        if target_was_empty {
            target.layout = local.layout;
            target.spine_open = local.spine_open;
            target.pinned_only = local.pinned_only;
            target.split_ratio = local.split_ratio;
        }
        if let Some(sel) = local.selected_step {
            let mapped = sel
                .strip_prefix("sent:")
                .and_then(|raw| raw.parse::<u64>().ok())
                .and_then(|old_id| id_map.get(&old_id))
                .map(|new_id| format!("sent:{new_id}"))
                .unwrap_or(sel);
            if target.selected_step.is_none() || !id_map.is_empty() {
                target.selected_step = Some(mapped);
            }
        }

        self.core.mark_dirty(conversation.clone());
    }
}
