//! Pure, zero-I/O modal & overlay precedence state machine (`OverlayCore`).
//!
//! Unifies Retty's overlapping transient layers (`ConfirmDelete`, `ConfirmClose`,
//! `PendingPaste`, `PendingFileSend`, `Panel`, `ToolsDrawer`, `Rename`, `Search`,
//! `Scratchpad`, `IME preedit`) under one deterministic authority so terminal keystroke
//! and paste isolation hold across both single and stacked overlays.

/// Coarse panel layer matching `AppState::panel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PanelLayer {
    #[default]
    None,
    Settings,
    MachineForm,
    PageForm,
    ImportForm,
    Switcher,
    Split,
    MachineMenu,
    PageMenu,
    CommandMenu,
    TerminalMenu,
    RenameTerminal,
}

/// Topmost active UI layer that owns keyboard focus / Escape dismissal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverlayLayer {
    Terminal,
    Scratchpad,
    Search,
    Rename,
    ToolsDrawer,
    Panel(PanelLayer),
    PendingFileSend,
    PendingPaste,
    ConfirmClose,
    ConfirmDelete,
}

/// Immutable projection of all transient overlay flags in `AppState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct OverlaySnapshot {
    pub closing: bool,
    pub confirm_delete: bool,
    pub pending_paste: bool,
    pub pending_file_send: bool,
    pub panel: PanelLayer,
    pub tools_open: bool,
    pub search_open: bool,
    pub renaming: bool,
    pub scratchpad_open: bool,
    pub preedit_active: bool,
}

impl OverlaySnapshot {
    /// Highest-precedence visible layer (also defines Escape unwind order).
    pub fn active_layer(&self) -> OverlayLayer {
        if self.confirm_delete {
            OverlayLayer::ConfirmDelete
        } else if self.closing {
            OverlayLayer::ConfirmClose
        } else if self.pending_paste {
            OverlayLayer::PendingPaste
        } else if self.pending_file_send {
            OverlayLayer::PendingFileSend
        } else if self.panel != PanelLayer::None {
            OverlayLayer::Panel(self.panel)
        } else if self.tools_open {
            OverlayLayer::ToolsDrawer
        } else if self.renaming {
            OverlayLayer::Rename
        } else if self.search_open {
            OverlayLayer::Search
        } else if self.scratchpad_open {
            OverlayLayer::Scratchpad
        } else {
            OverlayLayer::Terminal
        }
    }

    /// True iff pasting directly into the focused terminal pane is safe.
    /// Zero modal, panel, drawer, search, rename, or scratchpad layer may be open.
    pub fn can_paste_to_terminal(&self) -> bool {
        !self.closing
            && !self.confirm_delete
            && !self.pending_paste
            && !self.pending_file_send
            && self.panel == PanelLayer::None
            && !self.tools_open
            && !self.search_open
            && !self.renaming
            && !self.scratchpad_open
    }

    /// True iff printable terminal keystrokes may be encoded to the focused PTY.
    pub fn allows_terminal_keystrokes(&self) -> bool {
        self.active_layer() == OverlayLayer::Terminal && !self.preedit_active
    }

    /// True iff file drop hover indicators over terminal panes must be suppressed.
    pub fn blocks_drop_hover(&self) -> bool {
        !self.can_paste_to_terminal()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverlayEvent {
    OpenSearch,
    CloseSearch,
    OpenPendingPaste,
    OpenPendingFileSend,
    OpenConfirmClose,
    OpenConfirmDelete,
    OpenRename,
    OpenPanel(PanelLayer),
    ToggleTools,
    ToggleScratchpad,
    SetPreedit(bool),
    /// User presses Escape: dismisses strictly the single topmost transient layer.
    Escape,
    /// User types a printable key: routes to PTY iff `allows_terminal_keystrokes()`.
    PrintableKey,
    /// User triggers paste: routes to PTY iff `can_paste_to_terminal() && !preedit_active`.
    PasteCommand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayEffect {
    RouteKeyToPty,
    RoutePasteToPty,
    Dismissed(OverlayLayer),
    SwallowedByOverlay(OverlayLayer),
    SwallowedByPreedit,
}

/// Pure, zero-I/O orthogonal overlay coordinator for verifying stacked modal invariants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayCore {
    state: OverlaySnapshot,
}

impl OverlayCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> OverlaySnapshot {
        self.state
    }

    pub fn active_layer(&self) -> OverlayLayer {
        self.state.active_layer()
    }

    pub fn step(&mut self, event: OverlayEvent) -> Vec<OverlayEffect> {
        match event {
            OverlayEvent::OpenSearch => {
                self.state.search_open = true;
                Vec::new()
            }
            OverlayEvent::CloseSearch => {
                self.state.search_open = false;
                Vec::new()
            }
            OverlayEvent::OpenPendingPaste => {
                self.state.pending_paste = true;
                Vec::new()
            }
            OverlayEvent::OpenPendingFileSend => {
                self.state.pending_file_send = true;
                Vec::new()
            }
            OverlayEvent::OpenConfirmClose => {
                self.state.closing = true;
                Vec::new()
            }
            OverlayEvent::OpenConfirmDelete => {
                self.state.confirm_delete = true;
                Vec::new()
            }
            OverlayEvent::OpenRename => {
                self.state.renaming = true;
                Vec::new()
            }
            OverlayEvent::OpenPanel(panel) => {
                self.state.panel = panel;
                Vec::new()
            }
            OverlayEvent::ToggleTools => {
                self.state.tools_open = !self.state.tools_open;
                Vec::new()
            }
            OverlayEvent::ToggleScratchpad => {
                self.state.scratchpad_open = !self.state.scratchpad_open;
                Vec::new()
            }
            OverlayEvent::SetPreedit(active) => {
                self.state.preedit_active = active;
                Vec::new()
            }
            OverlayEvent::Escape => match self.state.active_layer() {
                OverlayLayer::ConfirmDelete => {
                    self.state.confirm_delete = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::ConfirmDelete)]
                }
                OverlayLayer::ConfirmClose => {
                    self.state.closing = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::ConfirmClose)]
                }
                OverlayLayer::PendingPaste => {
                    self.state.pending_paste = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::PendingPaste)]
                }
                OverlayLayer::PendingFileSend => {
                    self.state.pending_file_send = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::PendingFileSend)]
                }
                OverlayLayer::Panel(p) => {
                    self.state.panel = PanelLayer::None;
                    vec![OverlayEffect::Dismissed(OverlayLayer::Panel(p))]
                }
                OverlayLayer::ToolsDrawer => {
                    self.state.tools_open = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::ToolsDrawer)]
                }
                OverlayLayer::Rename => {
                    self.state.renaming = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::Rename)]
                }
                OverlayLayer::Search => {
                    self.state.search_open = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::Search)]
                }
                OverlayLayer::Scratchpad => {
                    self.state.scratchpad_open = false;
                    vec![OverlayEffect::Dismissed(OverlayLayer::Scratchpad)]
                }
                OverlayLayer::Terminal => {
                    if self.state.preedit_active {
                        self.state.preedit_active = false;
                        vec![OverlayEffect::SwallowedByPreedit]
                    } else {
                        Vec::new()
                    }
                }
            },
            OverlayEvent::PrintableKey => {
                let layer = self.state.active_layer();
                if layer != OverlayLayer::Terminal {
                    vec![OverlayEffect::SwallowedByOverlay(layer)]
                } else if self.state.preedit_active {
                    vec![OverlayEffect::SwallowedByPreedit]
                } else {
                    vec![OverlayEffect::RouteKeyToPty]
                }
            }
            OverlayEvent::PasteCommand => {
                let layer = self.state.active_layer();
                if !self.state.can_paste_to_terminal() {
                    vec![OverlayEffect::SwallowedByOverlay(layer)]
                } else if self.state.preedit_active {
                    vec![OverlayEffect::SwallowedByPreedit]
                } else {
                    vec![OverlayEffect::RoutePasteToPty]
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacked_overlays_block_pty_keys_and_paste_until_fully_unwound() {
        let mut core = OverlayCore::new();
        core.step(OverlayEvent::OpenSearch);
        core.step(OverlayEvent::ToggleTools);
        core.step(OverlayEvent::OpenConfirmClose);

        assert_eq!(core.active_layer(), OverlayLayer::ConfirmClose);
        assert_eq!(
            core.step(OverlayEvent::PrintableKey),
            vec![OverlayEffect::SwallowedByOverlay(
                OverlayLayer::ConfirmClose
            )]
        );
        assert_eq!(
            core.step(OverlayEvent::PasteCommand),
            vec![OverlayEffect::SwallowedByOverlay(
                OverlayLayer::ConfirmClose
            )]
        );

        assert_eq!(
            core.step(OverlayEvent::Escape),
            vec![OverlayEffect::Dismissed(OverlayLayer::ConfirmClose)]
        );
        assert_eq!(core.active_layer(), OverlayLayer::ToolsDrawer);
        assert!(!core.snapshot().can_paste_to_terminal());

        assert_eq!(
            core.step(OverlayEvent::Escape),
            vec![OverlayEffect::Dismissed(OverlayLayer::ToolsDrawer)]
        );
        assert_eq!(core.active_layer(), OverlayLayer::Search);
        assert!(!core.snapshot().allows_terminal_keystrokes());

        assert_eq!(
            core.step(OverlayEvent::Escape),
            vec![OverlayEffect::Dismissed(OverlayLayer::Search)]
        );
        assert_eq!(core.active_layer(), OverlayLayer::Terminal);
        assert_eq!(
            core.step(OverlayEvent::PrintableKey),
            vec![OverlayEffect::RouteKeyToPty]
        );
        assert_eq!(
            core.step(OverlayEvent::PasteCommand),
            vec![OverlayEffect::RoutePasteToPty]
        );
    }
}
