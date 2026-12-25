//! Grouping changes only the view. Parked terminals live outside the visible tab order.
use super::*;
use crate::split::{Axis, Choice, Divider, Draft, Group, Layout};

impl PageView {
    pub fn group_of(&self, id: usize) -> Option<&Group<usize>> {
        self.groups.iter().find(|g| g.members.contains(&id))
    }

    pub fn active_group(&self) -> Option<&Group<usize>> {
        self.group_of(self.active?)
    }

    fn group_mut(&mut self) -> Option<&mut Group<usize>> {
        let id = self.active?;
        self.groups.iter_mut().find(|g| g.members.contains(&id))
    }

    /// A group occupies the first member's original tab position and remembers focus.
    pub fn units(&self) -> Vec<usize> {
        let mut result = Vec::with_capacity(self.tabs.len());
        for &tab in &self.tabs {
            match self.group_of(tab) {
                Some(g) if !result.contains(&g.focus) => result.push(g.focus),
                None => result.push(tab),
                _ => {}
            }
        }
        result
    }

    pub(super) fn visible_ids(&self, width: f32, height: f32) -> &[usize] {
        match self.active_group() {
            Some(g) if g.fits(width, height) => &g.members,
            _ => self.active.as_slice(),
        }
    }

    pub(super) fn focus(&mut self, id: usize) {
        self.active = Some(id);
        if let Some(group) = self.group_mut() {
            group.focus = id;
        }
    }

    pub(crate) fn remove_terminal(&mut self, id: usize) {
        let Some(index) = self.tabs.iter().position(|&tab| tab == id) else {
            return;
        };
        self.tabs.remove(index);
        let mut next = None;
        if let Some(group) = self.groups.iter_mut().find(|g| g.members.contains(&id)) {
            group.remove(id);
            next = group.members.first().map(|_| group.focus);
            self.groups.retain(|g| g.members.len() >= 2);
        }
        if self.active == Some(id) {
            self.active = next.or_else(|| {
                let tab = *self.tabs.get(index.saturating_sub(1))?;
                Some(self.group_of(tab).map_or(tab, |g| g.focus))
            });
        }
    }
}

impl AppState {
    pub fn visible_ids(&self) -> &[usize] {
        self.current_view()
            .map_or(&[], |v| v.visible_ids(self.main_width, self.main_height))
    }

    pub fn focused_slot(&self) -> usize {
        self.visible_ids()
            .iter()
            .position(|id| Some(*id) == self.focused_id())
            .unwrap_or(0)
    }

    pub fn active_group(&self) -> Option<&Group<usize>> {
        self.current_view()?.active_group()
    }

    pub fn activate_terminal(&mut self, id: usize) {
        let activate = {
            let Some(view) = self.pages.get(&self.config.active_page_id) else {
                return;
            };
            if !view.tabs.contains(&id) {
                return;
            }
            view.active != Some(id)
        };
        if activate {
            self.cancel_ime();
            self.scratchpad.clear_pad_ui_state();
            self.scratchpad.dock.editor_focused = false;
            self.mouse_report = None;
            self.wheel_accum = 0.;
            if let Some(view) = self.pages.get_mut(&self.config.active_page_id) {
                view.focus(id);
            }
            self.save();
        }
        if let Some(scope) = self.session_scope(id)
            && (self.scratchpad_open() || self.scratchpad_dock_visible())
        {
            self.scratchpad.sync_visible_for(&scope);
        }
        self.focus_requested = true;
    }

    pub fn focus_slot(&mut self, slot: usize) {
        if let Some(&id) = self.visible_ids().get(slot)
            && Some(id) != self.focused_id()
        {
            self.activate_terminal(id);
        }
    }

    pub fn cycle_terminal(&mut self, step: isize) {
        let Some(view) = self.current_view() else {
            return;
        };
        let units = view.units();
        let Some(i) = units.iter().position(|&tab| Some(tab) == view.active) else {
            return;
        };
        self.activate_terminal(
            units[(i as isize + step).rem_euclid(units.len() as isize) as usize],
        );
    }

    pub fn activate_index(&mut self, index: usize) {
        if let Some(id) = self
            .current_view()
            .and_then(|v| v.units().get(index).copied())
        {
            self.activate_terminal(id);
        }
    }

    pub fn open_split(&mut self) {
        let Some(view) = self.current_view().filter(|v| v.active.is_some()) else {
            self.add_terminal();
            return;
        };
        let group = view.active_group();
        let draft = Draft {
            options: view
                .tabs
                .iter()
                .filter(|&&id| {
                    view.group_of(id)
                        .is_none_or(|g| Some(g.focus) == view.active)
                })
                .copied()
                .map(Choice::Tab)
                .collect(),
            selected: group
                .map_or(view.active.as_slice(), |g| &g.members[..])
                .iter()
                .copied()
                .map(Choice::Tab)
                .collect(),
            layout: group.map_or(Layout::Grid, |g| g.layout),
            editing: group.map(|g| g.focus),
            error: None,
        };
        self.begin_panel();
        self.focus_form = false;
        self.panel = Panel::Split(Box::new(draft));
    }

    pub fn split_draft(&mut self) -> Option<&mut Draft> {
        if let Panel::Split(draft) = &mut self.panel {
            Some(draft)
        } else {
            None
        }
    }

    pub fn apply_split(&mut self) {
        let Panel::Split(draft) = &self.panel else {
            return;
        };
        if draft.selected.len() < 2 {
            return;
        }
        let Some(view) = self.current_view() else {
            return;
        };
        let Some(focused) = view.active else { return };
        let unavailable = |&choice: &Choice| match choice {
            Choice::New(_) => false,
            Choice::Tab(id) => {
                !view.tabs.contains(&id)
                    || view
                        .group_of(id)
                        .is_some_and(|g| Some(g.focus) != draft.editing)
            }
        };
        if draft.editing != view.active_group().map(|g| g.focus)
            || draft.selected.iter().any(unavailable)
        {
            self.open_split();
            return;
        }
        let page = self.active_page_id();
        // Only create the explicitly selected placeholders. If a later launch fails,
        // keep earlier launches as normal tabs and replace their placeholders on retry.
        while let Some(new) = self.split_draft().and_then(|d| {
            d.selected
                .iter()
                .find(|v| matches!(v, Choice::New(_)))
                .copied()
        }) {
            match self.spawn_terminal(&page, self.grid[0], StartDirectory::Current) {
                Ok(id) => {
                    self.pages.get_mut(&page).unwrap().tabs.push(id);
                    let draft = self.split_draft().unwrap();
                    for item in draft.options.iter_mut().chain(&mut draft.selected) {
                        if *item == new {
                            *item = Choice::Tab(id)
                        }
                    }
                }
                Err(error) => {
                    self.split_draft().unwrap().error = Some(error);
                    self.save();
                    return;
                }
            }
        }
        let Panel::Split(draft) = &self.panel else {
            return;
        };
        let members = draft
            .selected
            .iter()
            .filter_map(|&choice| match choice {
                Choice::Tab(id) => Some(id),
                _ => None,
            })
            .collect();
        let view = self.pages.get_mut(&page).unwrap();
        let mut group = Group::new(members, focused, draft.layout);
        if let Some(index) = view
            .groups
            .iter()
            .position(|g| Some(g.focus) == draft.editing)
        {
            let old = view.groups.remove(index);
            if old.layout == group.layout && old.members == group.members {
                group.sizes = old.sizes
            }
        }
        view.active = Some(group.focus);
        view.groups.push(group);
        self.close_panel();
        self.save();
    }

    pub fn dissolve(&mut self, id: usize) {
        if let Some(view) = self.pages.get_mut(&self.config.active_page_id)
            && let Some(index) = view.groups.iter().position(|g| g.members.contains(&id))
        {
            view.groups.remove(index);
            self.close_panel();
            self.save();
        }
    }

    /// Removes only `id` from its split group, returning it to a standalone tab without closing its PTY.
    /// Dissolves the group if fewer than two members remain.
    pub fn remove_from_split(&mut self, id: usize) {
        let Some(view) = self.pages.get_mut(&self.config.active_page_id) else {
            return;
        };
        let Some(index) = view.groups.iter().position(|g| g.members.contains(&id)) else {
            return;
        };
        if view.groups[index].members.len() <= 2 {
            view.groups.remove(index);
        } else {
            view.groups[index].remove(id);
            if view.active == Some(id) {
                view.active = Some(view.groups[index].focus);
            }
        }
        self.close_panel();
        self.save();
    }

    /// 1-key direct horizontal split (spawns a new terminal side-by-side to the right).
    pub fn split_right(&mut self) {
        self.split_direct(false);
    }

    /// 1-key direct vertical split (spawns a new terminal stacked below).
    pub fn split_down(&mut self) {
        self.split_direct(true);
    }

    fn split_direct(&mut self, down: bool) {
        if !matches!(self.panel, Panel::None) {
            self.close_panel();
        }
        if self.scratchpad_open() {
            self.close_scratchpad();
        }
        let Some(focused) = self.current_view().and_then(|v| v.active) else {
            self.add_terminal();
            return;
        };
        let page = self.active_page_id();
        let size = self
            .grid
            .first()
            .copied()
            .unwrap_or((INITIAL_ROWS, INITIAL_COLS));
        let new_id = match self.spawn_terminal(&page, size, StartDirectory::Current) {
            Ok(id) => id,
            Err(error) => {
                self.warn(error);
                return;
            }
        };
        let Some(view) = self.pages.get_mut(&page) else {
            return;
        };
        let insert_tab_at = view
            .tabs
            .iter()
            .position(|&t| t == focused)
            .map_or(view.tabs.len(), |i| i + 1);
        view.tabs.insert(insert_tab_at, new_id);
        if let Some(group) = view
            .groups
            .iter_mut()
            .find(|g| g.members.contains(&focused))
        {
            let pos = group
                .members
                .iter()
                .position(|&m| m == focused)
                .map_or(group.members.len(), |i| i + 1);
            group.members.insert(pos, new_id);
            if (group.layout == Layout::Rows && !down) || (group.layout == Layout::Columns && down)
            {
                group.layout = Layout::Grid;
            }
            group.sizes = crate::split::Sizes::default();
            group.zoomed = false;
            group.focus = new_id;
        } else {
            let layout = if down { Layout::Rows } else { Layout::Columns };
            view.groups
                .push(Group::new(vec![focused, new_id], new_id, layout));
        }
        self.activate_terminal(new_id);
    }

    pub fn toggle_zoom(&mut self, id: usize) {
        if let Some(view) = self.pages.get_mut(&self.config.active_page_id)
            && let Some(group) = view.group_mut().filter(|g| g.members.contains(&id))
        {
            group.zoomed = !group.zoomed;
            view.focus(id);
            self.cancel_ime();
            self.focus_requested = true;
            self.save();
        }
    }

    /// Moves a tab (or its entire split group) one visible tab slot left (`-1`) or right (`+1`),
    /// respecting the pinned/unpinned boundary.
    pub fn move_tab_unit(&mut self, id: usize, dir: isize) -> bool {
        if dir == 0 {
            return false;
        }
        let Some(view) = self.pages.get(&self.config.active_page_id) else {
            return false;
        };
        let unit_id = view.group_of(id).map_or(id, |g| g.focus);
        let units = view.units();
        let Some(pos) = units.iter().position(|&u| u == unit_id) else {
            return false;
        };
        let Some(next_pos) = pos.checked_add_signed(dir) else {
            return false;
        };
        if next_pos >= units.len() {
            return false;
        }
        if self.tab_group_pinned(units[pos]) != self.tab_group_pinned(units[next_pos]) {
            return false;
        }
        let Some(view) = self.pages.get_mut(&self.config.active_page_id) else {
            return false;
        };
        let mut blocks: Vec<Vec<usize>> = units
            .iter()
            .map(|&u| {
                if let Some(group) = view.group_of(u) {
                    view.tabs
                        .iter()
                        .copied()
                        .filter(|t| group.members.contains(t))
                        .collect()
                } else {
                    vec![u]
                }
            })
            .collect();
        blocks.swap(pos, next_pos);
        view.tabs = blocks.into_iter().flatten().collect();
        true
    }

    /// Tab drops only pair independent tabs. Already grouped tabs are never stolen.
    pub fn drop_tab(&mut self, id: usize, window_x: f32) {
        let Some(view) = self.pages.get_mut(&self.config.active_page_id) else {
            return;
        };
        if !view.tabs.contains(&id) || view.group_of(id).is_some() || view.active_group().is_some()
        {
            return;
        }
        let right = window_x > self.window_width - self.main_width / 2.;
        let Some(other) = view.active.filter(|&t| t != id).or_else(|| {
            // Only infer a partner when the choice is unambiguous.
            (view.tabs.len() == 2)
                .then(|| view.tabs.iter().copied().find(|&t| t != id))
                .flatten()
        }) else {
            self.open_split();
            return;
        };
        let members = if right {
            vec![other, id]
        } else {
            vec![id, other]
        };
        view.groups.push(Group::new(members, id, Layout::Grid));
        view.active = Some(id);
        self.focus_requested = true;
        self.save();
    }

    /// Used by deterministic screenshot scenes and session fixtures.
    pub fn open_right(&mut self) {
        self.open_split();
        if let Some(draft) = self.split_draft() {
            draft.add();
            self.apply_split();
            if let Some(&last) = self.active_group().and_then(|g| g.members.last()) {
                self.activate_terminal(last);
            }
        }
    }

    pub fn resize_split(&mut self, divider: Divider, drag: &rune::Drag) {
        let Some(group) = self
            .pages
            .get_mut(&self.config.active_page_id)
            .and_then(PageView::group_mut)
        else {
            return;
        };
        let (extent, delta) = if divider.vertical() {
            (self.main_width, drag.dx)
        } else {
            (self.main_height, drag.dy)
        };
        match drag.phase {
            rune::Phase::Down => self.divider_start = Some(group.resize_start(divider, extent)),
            rune::Phase::Move => {
                if let Some(start) = self.divider_start.filter(|s| s.divider == divider) {
                    start.apply(&mut group.sizes, delta)
                }
            }
            rune::Phase::Up => {
                if let Some(start) = self.divider_start.take().filter(|s| s.divider == divider) {
                    if drag.cancelled() {
                        start.restore(&mut group.sizes)
                    } else if drag.clicks >= 2 && delta.abs() < 4. {
                        start.reset(&mut group.sizes)
                    }
                }
                self.save();
            }
        }
    }

    /// Modified left/right step through members, even with one pane maximized.
    /// Modified up/down address rows. Plain arrows always reach the running program.
    pub(super) fn pane_navigation(&mut self, event: &KeyEvent) -> bool {
        if !event.mods.cmd || !event.mods.shift {
            return false;
        }
        let (forward, vertical) = match event.key {
            Key::Left => (false, false),
            Key::Right => (true, false),
            Key::Up => (false, true),
            Key::Down => (true, true),
            _ => return false,
        };
        let Some(group) = self
            .pages
            .get_mut(&self.config.active_page_id)
            .and_then(PageView::group_mut)
        else {
            return false;
        };
        let Some(i) = group.members.iter().position(|id| *id == group.focus) else {
            return false;
        };
        let Some((c, range)) = group
            .layout
            .ranges(group.members.len())
            .enumerate()
            .find(|(_, r)| r.contains(&i))
        else {
            return false;
        };
        if event.mods.alt {
            let (axis, slot, extent) = if vertical || group.layout == Layout::Rows {
                (Axis::Rows(c), i - range.start, self.main_height)
            } else {
                (Axis::Columns, c, self.main_width)
            };
            let n = group.count_on(axis);
            if n < 2 {
                return false;
            }
            let start = group.resize_start(
                Divider {
                    axis,
                    index: slot.min(n - 2),
                },
                extent,
            );
            start.apply(
                &mut group.sizes,
                if forward { 0.05 } else { -0.05 } * (extent - (n - 1) as f32).max(1.),
            );
            self.save();
        } else {
            let range = if vertical {
                range
            } else {
                0..group.members.len()
            };
            if range.len() < 2 {
                return false;
            }
            let next = if forward {
                (i + 1).min(range.end - 1)
            } else {
                i.saturating_sub(1).max(range.start)
            };
            let id = group.members[next];
            self.activate_terminal(id);
        }
        true
    }
}
