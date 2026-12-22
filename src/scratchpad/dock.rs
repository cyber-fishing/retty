//! Side-by-side docked `Terminal + Scratchpad` state and text-summary helpers.

use std::collections::{HashMap, HashSet};

use rune::{Drag, Phase};

pub(crate) const DEFAULT_DOCK_RATIO: f32 = 0.46;
const MIN_DOCK_RATIO: f32 = 0.28;
const MAX_DOCK_RATIO: f32 = 0.68;

/// Per-tab side-by-side docked Scratchpad state (live PTY on left, Scratchpad on right).
#[derive(Default)]
pub(crate) struct DockState {
    open_tabs: HashSet<usize>,
    ratios: HashMap<usize, f32>,
    /// Whether keyboard focus & clipboard paste belong to the docked Scratchpad Composer
    /// rather than the live Terminal PTY on the left.
    pub editor_focused: bool,
    pub container_width: f32,
    drag_start: Option<(usize, f32)>,
}

impl DockState {
    pub fn is_open(&self, id: usize) -> bool {
        self.open_tabs.contains(&id)
    }

    pub fn set_open(&mut self, id: usize, open: bool) {
        if open {
            self.open_tabs.insert(id);
        } else {
            self.open_tabs.remove(&id);
        }
    }

    pub fn ratio(&self, id: usize) -> f32 {
        self.ratios
            .get(&id)
            .copied()
            .unwrap_or(DEFAULT_DOCK_RATIO)
            .clamp(MIN_DOCK_RATIO, MAX_DOCK_RATIO)
    }

    pub fn remove_session(&mut self, id: usize) {
        self.open_tabs.remove(&id);
        self.ratios.remove(&id);
        if self.drag_start.is_some_and(|(sid, _)| sid == id) {
            self.drag_start = None;
        }
    }

    pub fn resize_divider(&mut self, id: usize, drag: &Drag) {
        match drag.phase {
            Phase::Down => {
                self.drag_start = Some((id, self.ratio(id)));
            }
            Phase::Move => {
                let Some((sid, start_ratio)) = self.drag_start else {
                    return;
                };
                if sid != id || self.container_width <= 1.0 {
                    return;
                }
                // Dragging the divider right shrinks the right-hand Scratchpad pane.
                let next = (start_ratio - drag.dx / self.container_width)
                    .clamp(MIN_DOCK_RATIO, MAX_DOCK_RATIO);
                self.ratios.insert(id, next);
            }
            Phase::Up => {
                let start = self.drag_start.take();
                if let Some((sid, start_ratio)) = start
                    && sid == id
                {
                    if drag.cancelled() {
                        self.ratios.insert(id, start_ratio);
                    } else if drag.clicks >= 2 && drag.dx.abs() < 4.0 {
                        self.ratios.insert(id, DEFAULT_DOCK_RATIO);
                    }
                }
            }
        }
    }
}

pub(super) fn clean_heading_line(line: &str) -> String {
    let mut s = line.trim();
    loop {
        if let Some(rest) = s.strip_prefix('#') {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix('>') {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- [ ] ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- [x] ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- [X] ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("- ") {
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix("* ") {
            s = rest.trim_start();
        } else {
            break;
        }
    }
    s.trim().to_owned()
}

pub(super) fn summarize_text(text: &str, limit: usize) -> String {
    if let Some(first) = text
        .lines()
        .map(clean_heading_line)
        .find(|line| !line.is_empty())
    {
        return truncate_chars(&first, limit);
    }
    String::new()
}

pub(super) fn truncate_chars(s: &str, limit: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
