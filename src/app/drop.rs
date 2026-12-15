//! Native file drops resolve their destination from the actual pane, including
//! a non-focused member of a split. No filesystem work runs during hover.
use super::*;

impl AppState {
    pub(crate) fn accepts_file_drop(&self, id: usize, paths: &[PathBuf]) -> bool {
        if self.closing.is_some()
            || !matches!(self.panel, Panel::None)
            || self.tools_open
            || self.search.is_some()
            || self.renaming.is_some()
            || self.pending_paste.is_some()
            || self.pending_file_send.is_some()
            || self.uploading.contains(&id)
            || !self.visible_ids().contains(&id)
            || !crate::file_drop::acceptable_paths(paths)
        {
            return false;
        }
        let Some(session) = self.session(id).filter(|session| session.alive()) else {
            return false;
        };
        if !session.is_remote() {
            return true;
        }
        if !session.hosted_remote {
            return false;
        }
        self.config
            .page(&session.page_id)
            .and_then(|page| self.config.machine(&page.machine_id))
            .is_some_and(|machine| {
                crate::upload::Target::new(machine, self.hosts.control(&machine.id)).is_ok()
            })
    }

    pub(crate) fn file_drop_hover(&mut self, id: usize, over: bool) {
        if over {
            self.file_drop_hover = Some(id);
        } else if self.file_drop_hover == Some(id) {
            self.file_drop_hover = None;
        }
    }

    pub(crate) fn drop_files(&mut self, id: usize, files: &[PathBuf]) {
        if self.file_drop_hover == Some(id) {
            self.file_drop_hover = None;
        }
        if !self.accepts_file_drop(id, files) {
            return;
        }
        // Paste completion retains its existing focus guard. Focus the actual
        // drop target once, before capturing its session and input versions.
        self.activate_terminal(id);
        let files = files.to_vec();
        self.start_preparation(id, move |target, cancel| {
            crate::file_drop::prepare(files, target, cancel)
        });
    }
}
